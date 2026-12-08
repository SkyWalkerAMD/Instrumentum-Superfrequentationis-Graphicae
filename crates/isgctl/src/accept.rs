use crate::args::View;
use crate::client::{Error, Session};
use crate::output;
use isg_protocol::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::{sleep, Instant};

#[cfg(test)]
mod tests;

pub struct Options {
    pub mode: AcceptanceMode,
    pub device: Option<PciBdf>,
    pub seconds: u32,
}

const STEPS: [&str; 6] = [
    "connection",
    "probe_caps",
    "baseline",
    "trial_write_readback",
    "watchdog_rollback",
    "external_fan_ownership",
];

/// Only constants from this module can enter public acceptance evidence.
#[derive(Clone, Copy, Debug)]
struct Issue(StepOutcome, &'static str);
type Check<T> = Result<T, Issue>;

fn failed(reason: &'static str) -> Issue {
    Issue(StepOutcome::Failed, reason)
}
fn unsupported(reason: &'static str) -> Issue {
    Issue(StepOutcome::Unsupported, reason)
}

impl From<Error> for Issue {
    fn from(error: Error) -> Self {
        match error {
            Error::Remote(e) => match e.code {
                -32003 => failed("permission_denied"),
                -32004 | -32601 => unsupported("capability_unavailable"),
                -32005 => failed("device_lost"),
                -32009 => failed("control_conflict"),
                -32010 => failed("input_stale"),
                -32011 => failed("deadline_expired"),
                -32012 => failed("readback_failed"),
                -32001 => failed("backend_unavailable"),
                _ => failed("daemon_error"),
            },
            Error::Connection(_) => failed("connection_unavailable"),
            _ => failed("invalid_daemon_reply"),
        }
    }
}

fn collect<T>(
    report: &mut AcceptanceReport,
    index: usize,
    success: &'static str,
    result: Check<T>,
) -> Option<T> {
    let (outcome, reason, value) = match result {
        Ok(v) => (StepOutcome::Passed, success, Some(v)),
        Err(Issue(outcome, reason)) => (outcome, reason, None),
    };
    report.steps[index].outcome = outcome;
    report.steps[index].reason = reason.into();
    value
}

pub(crate) async fn run(
    socket: &Path,
    opts: Options,
    json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
    let report = evaluate(&opts, Session::connect(socket).await).await;
    let value = serde_json::to_value(&report).map_err(|e| Error::Protocol(e.to_string()))?;
    output::result(out, &value, View::Fields, json).map_err(Error::Output)?;
    Ok(report.passed)
}

async fn evaluate(opts: &Options, session: Result<Session, Error>) -> AcceptanceReport {
    let mut report = AcceptanceReport {
        version: 1,
        mode: opts.mode,
        reversible_trial_secs: opts.seconds,
        passed: false,
        steps: STEPS
            .iter()
            .map(|s| AcceptanceStep {
                step: (*s).into(),
                outcome: StepOutcome::Skipped,
                reason: "prerequisite_unmet".into(),
            })
            .collect(),
    };
    match session {
        Ok(mut session) => verify(&mut session, opts, &mut report).await,
        Err(e) => {
            collect::<()>(&mut report, 0, "", Err(e.into()));
        }
    }
    report.passed = report
        .steps
        .iter()
        .all(|s| s.outcome == StepOutcome::Passed);
    report
}

async fn verify(session: &mut Session, opts: &Options, report: &mut AcceptanceReport) {
    let Some(can_write) = collect(
        report,
        0,
        "mode_verified",
        connection(session, opts.mode).await,
    ) else {
        return;
    };
    let Some((caps, peers)) = collect(
        report,
        1,
        "device_identity_verified",
        probe(session, opts).await,
    ) else {
        return;
    };
    let Some(baseline) = collect(
        report,
        2,
        "baseline_read",
        baseline(session, &caps, opts.mode, &peers).await,
    ) else {
        return;
    };
    if !can_write {
        collect::<()>(report, 3, "", Err(failed("permission_denied")));
        return;
    }
    let transaction = match transaction_id() {
        Ok(id) => id,
        Err(issue) => {
            collect::<()>(report, 3, "", Err(issue));
            return;
        }
    };
    let observed = collect(
        report,
        3,
        "changed_value_read_back",
        start_trial(session, opts, &caps, &baseline, &transaction).await,
    );
    // A failed independent readback may leave our changed setting in a pending
    // journal. Observe that journal through withdrawal even when this run fails.
    let verified_write = observed.is_some();
    let deadline = match observed {
        Some(deadline) => deadline,
        None => {
            let Ok(w) = watchdog(session, &caps.identity.bdf).await else {
                return;
            };
            if w.transaction.as_deref() != Some(&transaction) {
                return;
            }
            if matches!(
                w.phase,
                Some(TrialPhase::RecoveryClaimed | TrialPhase::NeedsRecovery)
            ) {
                collect::<()>(report, 4, "", Err(failed("watchdog_recovery_incomplete")));
                return;
            }
            match pending_deadline(&w, &transaction, opts.seconds, baseline.observed_ns) {
                Ok(deadline) => deadline,
                Err(issue) => {
                    collect::<()>(report, 4, "", Err(issue));
                    return;
                }
            }
        }
    };
    let trial = TrialObservation {
        transaction,
        deadline,
    };
    let restored = collect(
        report,
        4,
        "deadline_and_baseline_verified",
        rollback(session, opts, &caps, &baseline, &trial, &peers).await,
    )
    .is_some();
    if restored && verified_write {
        collect(
            report,
            5,
            "external_target_preserved",
            fan_guard(session, opts.mode, &caps).await,
        );
    }
}

fn mode_matches(mode: AcceptanceMode, reported: &str) -> bool {
    matches!(
        (mode, reported),
        (AcceptanceMode::Sim, "sim") | (AcceptanceMode::Hardware, "nvml")
    )
}

async fn connection(session: &mut Session, mode: AcceptanceMode) -> Check<bool> {
    let who: WhoAmI = session.request("whoami", EmptyParams {}).await?;
    if who.sim_mode != (mode == AcceptanceMode::Sim) {
        return Err(failed("mode_mismatch"));
    }
    if who.can_write != (who.effective_role == EffectiveRole::Administrator) {
        return Err(failed("inconsistent_role"));
    }
    Ok(who.can_write)
}

async fn probe(session: &mut Session, opts: &Options) -> Check<(DeviceCaps, Vec<PciBdf>)> {
    let result: ProbeResult = match session.request("probe-caps", Query::default()).await {
        Ok(probe) => probe,
        // Large physical inventories can exceed one daemon frame. An explicitly
        // selected PCI address still permits a bounded capability and identity check.
        Err(Error::Remote(e))
            if e.code == -32603 && e.message == "result exceeds frame limit; select a device" =>
        {
            let selected = opts
                .device
                .as_ref()
                .ok_or(failed("device_selection_required"))?;
            if opts.mode == AcceptanceMode::Sim {
                return Err(failed("shared_sim_inventory_unavailable"));
            }
            let scoped: ProbeResult = session
                .request(
                    "probe-caps",
                    Query {
                        device: Some(selected.clone()),
                    },
                )
                .await?;
            if !matches!(scoped.devices.as_slice(), [c] if &c.identity.bdf == selected) {
                return Err(failed("ambiguous_device_identity"));
            }
            scoped
        }
        Err(e) => return Err(e.into()),
    };
    if !mode_matches(opts.mode, &result.mode) {
        return Err(failed("mode_mismatch"));
    }
    let devices = result.devices;
    if devices.is_empty() {
        return Err(unsupported("no_device"));
    }
    let mut addresses = BTreeSet::new();
    let mut uuids = BTreeSet::new();
    if devices.iter().any(|cap| {
        cap.identity.uuid.is_empty()
            || !addresses.insert(&cap.identity.bdf)
            || !uuids.insert(&cap.identity.uuid)
    }) {
        return Err(failed("ambiguous_device_identity"));
    }
    let selected = match &opts.device {
        Some(bdf) => devices
            .iter()
            .find(|c| &c.identity.bdf == bdf)
            .ok_or(failed("selected_device_missing"))?,
        None if devices.len() == 1 => &devices[0],
        // The simulator's documented primary fixture may be selected automatically.
        None if opts.mode == AcceptanceMode::Sim => devices
            .iter()
            .find(|c| {
                c.identity.bdf.as_str() == "0000:21:00.0"
                    && c.identity.uuid == "GPU-00000000-0000-4000-8000-00000000000a"
            })
            .ok_or(failed("device_selection_required"))?,
        None => return Err(failed("device_selection_required")),
    };
    let peers = devices
        .iter()
        .filter(|d| d.identity.bdf != selected.identity.bdf)
        .map(|c| c.identity.bdf.clone())
        .collect();
    Ok((selected.clone(), peers))
}

struct Snapshot {
    settings: BTreeMap<Field, Setting>,
    pending: Option<String>,
}

async fn snapshot(
    session: &mut Session,
    caps: &DeviceCaps,
    mode: AcceptanceMode,
) -> Check<Snapshot> {
    let mut result: StatusResult = session
        .request(
            "status",
            Query {
                device: Some(caps.identity.bdf.clone()),
            },
        )
        .await?;
    if !mode_matches(mode, &result.mode) {
        return Err(failed("mode_mismatch"));
    }
    if result.sleeping {
        return Err(failed("device_sleeping"));
    }
    if result.devices.len() != 1 {
        return Err(failed("device_identity_changed"));
    }
    let current = result.devices.remove(0);
    if current.identity != caps.identity {
        return Err(failed("device_identity_changed"));
    }
    if current.maintenance {
        return Err(failed("maintenance_active"));
    }
    let mut settings = BTreeMap::new();
    for setting in current.settings {
        if settings.insert(setting.field(), setting).is_some() {
            return Err(failed("ambiguous_baseline"));
        }
    }
    if settings.is_empty() {
        return Err(unsupported("baseline_unavailable"));
    }
    Ok(Snapshot {
        settings,
        pending: current.pending_transaction,
    })
}

fn device(bdf: &PciBdf) -> DeviceParams {
    DeviceParams {
        device: bdf.clone(),
    }
}

async fn watchdog(session: &mut Session, bdf: &PciBdf) -> Check<WatchdogStatus> {
    let status: WatchdogStatus = session.request("watchdog-status", device(bdf)).await?;
    if &status.device != bdf {
        return Err(failed("device_identity_changed"));
    }
    Ok(status)
}

fn idle(w: &WatchdogStatus) -> bool {
    w.transaction.is_none()
        && w.phase.is_none()
        && w.deadline_mono_ns.is_none()
        && w.remaining_ms.is_none()
}

async fn ready(session: &mut Session, bdf: &PciBdf) -> Check<u64> {
    let w = watchdog(session, bdf).await?;
    if !idle(&w) {
        return Err(failed("trial_already_active"));
    }
    let scan: ScanProgress = session.request("scan-status", device(bdf)).await?;
    if &scan.device != bdf {
        return Err(failed("device_identity_changed"));
    }
    match scan.phase {
        ScanPhase::Idle => {}
        ScanPhase::Cancelled | ScanPhase::Aborted | ScanPhase::Completed if scan.restored => {}
        _ => return Err(failed("scanner_busy_or_unrestored")),
    }
    Ok(w.observed_mono_ns)
}

struct Baseline {
    snapshot: Snapshot,
    observed_ns: u64,
}

async fn baseline(
    session: &mut Session,
    cap: &DeviceCaps,
    mode: AcceptanceMode,
    peers: &[PciBdf],
) -> Check<Baseline> {
    let snap = snapshot(session, cap, mode).await?;
    if snap.pending.is_some() {
        return Err(failed("trial_already_active"));
    }
    let bdf = &cap.identity.bdf;
    let boot: BootGuardStatus = session.request("bootguard-status", device(bdf)).await?;
    if boot.device != *bdf {
        return Err(failed("device_identity_changed"));
    }
    if boot.inhibited || boot.maintenance || boot.pending_transaction.is_some() {
        return Err(failed("startup_guard_active"));
    }
    let guard: GuardDetail = session.request("safeguard-detail", device(bdf)).await?;
    if guard.device != *bdf {
        return Err(failed("device_identity_changed"));
    }
    if guard.protection_ceiling_mw.is_some() {
        return Err(failed("safeguard_active"));
    }
    if mode == AcceptanceMode::Sim {
        // The virtual clock belongs to the whole device service.
        for peer in peers {
            ready(session, peer).await?;
        }
    }
    Ok(Baseline {
        snapshot: snap,
        observed_ns: ready(session, bdf).await?,
    })
}

fn target(caps: &DeviceCaps, settings: &BTreeMap<Field, Setting>) -> Check<(Setting, Setting)> {
    if let (Some(power), Some(before @ Setting::PowerLimit { mw })) =
        (&caps.power, settings.get(&Field::PowerLimit))
    {
        let writable = caps
            .capabilities
            .get("power.write")
            .is_some_and(|s| matches!(s.as_str(), "untested" | "verified" | "available"));
        if writable
            && power.min_mw > 0
            && (power.min_mw..=power.max_mw).contains(mw)
            && (power.min_mw..=power.max_mw).contains(&power.default_mw)
        {
            let step = power.step_mw.unwrap_or(1000);
            if step > 0
                && mw
                    .checked_sub(step)
                    .is_some_and(|lower| lower >= power.min_mw)
            {
                return Ok((before.clone(), Setting::PowerLimit { mw: mw - step }));
            }
        }
    }
    for offset in &caps.offsets {
        if offset.domain != ClockDomain::Graphics
            || !matches!(
                offset.write_support,
                WriteSupport::Untested | WriteSupport::Verified
            )
        {
            continue;
        }
        let field = Field::ClockOffset {
            domain: offset.domain,
            pstate: offset.pstate,
        };
        let Some(before @ Setting::ClockOffset { mhz, .. }) = settings.get(&field) else {
            continue;
        };
        let Some(step) = i32::try_from(offset.step_mhz.unwrap_or(1))
            .ok()
            .filter(|s| *s > 0)
        else {
            continue;
        };
        if let Some(lower) = mhz
            .checked_sub(step)
            .filter(|m| *m >= offset.min_mhz && *mhz <= offset.max_mhz)
        {
            return Ok((
                before.clone(),
                Setting::ClockOffset {
                    domain: offset.domain,
                    pstate: offset.pstate,
                    mhz: lower,
                },
            ));
        }
    }
    Err(unsupported("no_reversible_setting"))
}

struct TrialObservation {
    transaction: String,
    deadline: u64,
}

fn transaction_id() -> Check<String> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| failed("clock_unavailable"))?
        .as_nanos();
    Ok(format!("accept-{:x}-{nonce:x}", std::process::id()))
}

async fn start_trial(
    session: &mut Session,
    opts: &Options,
    cap: &DeviceCaps,
    base: &Baseline,
    transaction: &str,
) -> Check<u64> {
    let (before, requested) = target(cap, &base.snapshot.settings)?;
    let bdf = &cap.identity.bdf;
    let request = ApplyParams {
        device: bdf.clone(),
        settings: vec![requested.clone()],
        transaction: transaction.to_owned(),
        timeout_s: opts.seconds,
    };
    let report: ApplyReport = session.request("apply", &request).await?;
    if report.bdf != *bdf || report.transaction != transaction {
        return Err(failed("trial_identity_mismatch"));
    }
    match report.outcome {
        ApplyOutcome::Applied if report.pending_confirmation => {}
        ApplyOutcome::Restored => return Err(failed("trial_failed_and_reverted")),
        ApplyOutcome::Partial => return Err(failed("trial_recovery_incomplete")),
        ApplyOutcome::Unknown => return Err(failed("trial_outcome_unknown")),
        _ => return Err(failed("trial_not_applied")),
    }
    if !matches!(report.steps.as_slice(), [step] if step.attempted && !step.restored
        && step.before.as_ref() == Some(&before) && step.requested == requested
        && step.readback.as_ref() == Some(&requested))
    {
        return Err(failed("trial_readback_mismatch"));
    }
    let fresh = snapshot(session, cap, opts.mode).await?;
    let mut expected = base.snapshot.settings.clone();
    expected.insert(requested.field(), requested);
    if fresh.pending.as_deref() != Some(transaction) || fresh.settings != expected {
        return Err(failed("trial_readback_mismatch"));
    }
    let w = watchdog(session, bdf).await?;
    pending_deadline(&w, transaction, opts.seconds, base.observed_ns)
}

fn pending_deadline(w: &WatchdogStatus, tx: &str, seconds: u32, earliest: u64) -> Check<u64> {
    let deadline = w.deadline_mono_ns.ok_or(failed("watchdog_unarmed"))?;
    let started = deadline
        .checked_sub(u64::from(seconds) * 1_000_000_000)
        .ok_or(failed("watchdog_deadline_mismatch"))?;
    if w.transaction.as_deref() != Some(tx)
        || w.phase != Some(TrialPhase::Pending)
        || started < earliest
        || started > w.observed_mono_ns
        || deadline <= w.observed_mono_ns
        || w.remaining_ms != Some((deadline - w.observed_mono_ns).div_ceil(1_000_000))
    {
        return Err(failed("watchdog_deadline_mismatch"));
    }
    Ok(deadline)
}

#[derive(Deserialize)]
struct Injection {
    injected: bool,
}

async fn inject(session: &mut Session, bdf: &PciBdf, fault: SimFault) -> Check<()> {
    let ack: Injection = session
        .request(
            "sim-inject",
            InjectParams {
                device: bdf.clone(),
                fault,
            },
        )
        .await?;
    if !ack.injected {
        return Err(failed("simulation_event_unverified"));
    }
    Ok(())
}

async fn advance_to_deadline(
    session: &mut Session,
    bdf: &PciBdf,
    tx: &str,
    deadline: u64,
    prior: &WatchdogStatus,
    peers: &[PciBdf],
) -> Check<()> {
    let ms = deadline
        .saturating_sub(prior.observed_mono_ns)
        .div_ceil(1_000_000);
    if ms > 1 {
        for peer in peers {
            ready(session, peer).await?;
        }
        inject(session, bdf, SimFault::Advance { ms: ms - 1 }).await?;
        let before = watchdog(session, bdf).await?;
        if before.transaction.as_deref() != Some(tx)
            || before.phase != Some(TrialPhase::Pending)
            || before.deadline_mono_ns != Some(deadline)
            || before.observed_mono_ns >= deadline
        {
            return Err(failed("watchdog_withdrew_early"));
        }
    }
    if ms > 0 {
        for peer in peers {
            ready(session, peer).await?;
        }
        inject(session, bdf, SimFault::Advance { ms: 1 }).await?;
    }
    Ok(())
}

async fn rollback(
    session: &mut Session,
    opts: &Options,
    cap: &DeviceCaps,
    base: &Baseline,
    trial: &TrialObservation,
    peers: &[PciBdf],
) -> Check<()> {
    let bdf = &cap.identity.bdf;
    let mut w = watchdog(session, bdf).await?;
    let deadline = trial.deadline;
    if opts.mode == AcceptanceMode::Sim {
        if pending_deadline(&w, &trial.transaction, opts.seconds, base.observed_ns)? != deadline {
            return Err(failed("watchdog_deadline_mismatch"));
        }
        advance_to_deadline(session, bdf, &trial.transaction, deadline, &w, peers).await?;
        w = watchdog(session, bdf).await?;
    }
    let wait_until = Instant::now()
        + Duration::from_nanos(deadline.saturating_sub(w.observed_mono_ns))
        + Duration::from_secs(5);
    loop {
        if idle(&w) {
            if w.observed_mono_ns < deadline {
                return Err(failed("watchdog_withdrew_early"));
            }
            break;
        }
        if w.transaction.as_deref() != Some(&trial.transaction)
            || w.phase != Some(TrialPhase::Pending)
            || w.deadline_mono_ns != Some(deadline)
        {
            return Err(failed("watchdog_recovery_unverified"));
        }
        if Instant::now() >= wait_until {
            return Err(failed("watchdog_rollback_timeout"));
        }
        sleep(Duration::from_millis(100)).await;
        let next = watchdog(session, bdf).await?;
        if next.observed_mono_ns < w.observed_mono_ns {
            return Err(failed("clock_regressed"));
        }
        w = next;
    }
    let fresh = snapshot(session, cap, opts.mode).await?;
    if fresh.pending.is_some() || fresh.settings != base.snapshot.settings {
        return Err(failed("baseline_not_restored"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct FanChannel {
    index: u32,
}

#[derive(Deserialize)]
struct Fans {
    device: PciBdf,
    settings: Vec<Setting>,
    owners: Vec<FanOwner>,
    active: Vec<FanChannel>,
    saved: Vec<(u32, FanPolicy)>,
}

impl Fans {
    fn available(&self, index: u32) -> bool {
        !self.owners.iter().any(|o| o.index == index)
            && !self.active.iter().any(|p| p.index == index)
            && !self.saved.iter().any(|p| p.0 == index)
    }
    fn setting(&self, index: u32) -> Option<&Setting> {
        self.settings
            .iter()
            .find(|f| f.field() == Field::Fan { index })
    }
}

async fn fans(session: &mut Session, mode: AcceptanceMode, cap: &DeviceCaps) -> Check<Fans> {
    let snap = snapshot(session, cap, mode).await?;
    if snap.pending.is_some() {
        return Err(failed("trial_already_active"));
    }
    let f: Fans = session
        .request(
            "fan",
            FanRequest::Status {
                device: cap.identity.bdf.clone(),
            },
        )
        .await?;
    let mut indices = BTreeSet::new();
    if f.device != cap.identity.bdf
        || f.owners.iter().any(|o| o.identity != cap.identity)
        || f.settings.iter().any(|s| {
            !matches!(s, Setting::Fan { .. })
                || !indices.insert(s.field())
                || snap.settings.get(&s.field()) != Some(s)
        })
    {
        return Err(failed("fan_state_changed"));
    }
    Ok(f)
}

async fn guarded_release(
    session: &mut Session,
    mode: AcceptanceMode,
    cap: &DeviceCaps,
    index: u32,
    external: &Setting,
) -> Check<()> {
    let before = fans(session, mode, cap).await?;
    if !before.available(index) || before.setting(index) != Some(external) {
        return Err(failed("fan_state_changed"));
    }
    let result: Result<Value, Error> = session
        .request(
            "fan",
            FanRequest::Auto {
                device: cap.identity.bdf.clone(),
                index,
            },
        )
        .await;
    match result {
        Err(Error::Remote(e))
            if e.code == -32009 && e.message == "fan is under external manual control" => {}
        Err(e) => return Err(e.into()),
        Ok(_) => return Err(failed("external_fan_guard_not_observed")),
    }
    let after = fans(session, mode, cap).await?;
    if !after.available(index) || after.setting(index) != Some(external) {
        return Err(failed("external_fan_changed"));
    }
    Ok(())
}

async fn fan_guard(session: &mut Session, mode: AcceptanceMode, cap: &DeviceCaps) -> Check<()> {
    let initial = fans(session, mode, cap).await?;
    let available: Vec<_> = cap
        .fans
        .iter()
        .filter(|f| f.restore_auto && initial.available(f.index))
        .collect();
    // A naturally occurring externally controlled channel works in either mode.
    for fan in &available {
        if let Some(
            s @ Setting::Fan {
                percent: Some(p), ..
            },
        ) = initial.setting(fan.index)
        {
            if *p <= 100 {
                return guarded_release(session, mode, cap, fan.index, s).await;
            }
        }
    }
    if mode == AcceptanceMode::Hardware {
        return Err(unsupported("external_fan_not_observed"));
    }
    let fan = available
        .into_iter()
        .find(|f| {
            f.manual
                && f.min_percent <= f.max_percent
                && f.max_percent <= 100
                && matches!(
                    initial.setting(f.index),
                    Some(Setting::Fan { percent: None, .. })
                )
        })
        .ok_or(unsupported("sim_fan_fixture_unavailable"))?;
    let baseline = Setting::Fan {
        index: fan.index,
        percent: None,
    };
    let external = Setting::Fan {
        index: fan.index,
        percent: Some(77u8.clamp(fan.min_percent, fan.max_percent)),
    };
    let bdf = &cap.identity.bdf;
    let tested = async {
        inject(
            session,
            bdf,
            SimFault::ExternalWrite {
                setting: external.clone(),
            },
        )
        .await?;
        guarded_release(session, mode, cap, fan.index, &external).await
    }
    .await;
    // Withdraw only this simulated fixture; preserve any concurrent owner or new target.
    let current = fans(session, mode, cap).await?;
    if !current.available(fan.index) {
        return Err(failed("sim_fan_fixture_changed"));
    }
    if current.setting(fan.index) != Some(&baseline) {
        if current.setting(fan.index) != Some(&external) {
            return Err(failed("sim_fan_fixture_changed"));
        }
        inject(
            session,
            bdf,
            SimFault::ExternalWrite {
                setting: baseline.clone(),
            },
        )
        .await?;
        let final_state = fans(session, mode, cap).await?;
        if !final_state.available(fan.index) || final_state.setting(fan.index) != Some(&baseline) {
            return Err(failed("sim_fan_fixture_not_restored"));
        }
    }
    tested
}
