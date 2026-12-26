use crate::args::View;
use crate::client::{Error, Session};
use crate::output;
use isg_protocol::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::{sleep, Instant};

#[cfg(test)]
mod tests;

pub(crate) const DEFAULT_STRESS_WORK: u64 = 65_539;
pub(crate) const MIN_STRESS_TIMEOUT_MS: u64 = 1_000;
pub(crate) const DEFAULT_STRESS_TIMEOUT_MS: u64 = 30_000;

const SIM_PRIMARY_BDF: &str = "0000:21:00.0";
const SIM_PRIMARY_UUID: &str = "GPU-00000000-0000-4000-8000-00000000000a";

#[cfg(test)]
const STRESS_POLL_INTERVAL: Duration = Duration::from_millis(1);
#[cfg(not(test))]
const STRESS_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[cfg(test)]
const STRESS_GRACE: Duration = Duration::from_millis(20);
#[cfg(not(test))]
const STRESS_GRACE: Duration = Duration::from_secs(5);

static NEXT_TX: AtomicU64 = AtomicU64::new(0);

pub struct Options {
    pub mode: AcceptanceMode,
    pub device: Option<PciBdf>,
    pub seconds: u32,
    pub readonly: bool,
    pub stress_work: u64,
    pub stress_timeout_ms: u64,
}

const NV_STEPS: [&str; 6] = [
    "connection",
    "probe_caps",
    "baseline",
    "trial_write_readback",
    "watchdog_rollback",
    "external_fan_ownership",
];

const AMD_STEPS: [&str; 7] = [
    "connection",
    "gpu_inventory",
    "gpu_observations",
    "amd_tuning_read",
    "amd_write_rejection",
    "stress_vram",
    "stress_interconnect",
];

const READONLY_BASE_STEPS: [&str; 3] = ["connection", "gpu_inventory", "gpu_observations"];
const READONLY_NV_TAIL: [&str; 2] = ["probe_caps", "baseline"];
const READONLY_AMD_TAIL: [&str; 2] = ["amd_tuning_read", "amd_write_rejection"];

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

fn skipped_step(step: &str) -> AcceptanceStep {
    AcceptanceStep {
        step: step.into(),
        outcome: StepOutcome::Skipped,
        reason: "prerequisite_unmet".into(),
    }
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
    let mut report = if opts.readonly {
        AcceptanceReport {
            version: 1,
            mode: opts.mode,
            profile: Some(AcceptanceProfile::V04Readonly),
            reversible_trial_secs: 0,
            passed: false,
            steps: READONLY_BASE_STEPS
                .iter()
                .map(|s| skipped_step(s))
                .collect(),
        }
    } else {
        AcceptanceReport {
            version: 1,
            mode: opts.mode,
            profile: None,
            reversible_trial_secs: opts.seconds,
            passed: false,
            steps: NV_STEPS.iter().map(|s| skipped_step(s)).collect(),
        }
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
    let resolved = match resolve_inventory(session, opts).await {
        Ok(InventoryResolution::LegacyFallback) => {
            verify_nvidia(session, opts, report, can_write, None).await;
            return;
        }
        Ok(InventoryResolution::Resolved(gpu)) => gpu,
        Err(issue) => {
            collect::<()>(report, 1, "", Err(issue));
            return;
        }
    };
    match (resolved.binding.vendor, opts.readonly) {
        (GpuVendor::Nvidia, false) => {
            verify_nvidia(session, opts, report, can_write, Some(&resolved.binding)).await;
        }
        (GpuVendor::Nvidia, true) => {
            collect(report, 1, "device_binding_verified", Ok(()));
            report
                .steps
                .extend(READONLY_NV_TAIL.iter().map(|s| skipped_step(s)));
            verify_nvidia_readonly(session, opts, report, &resolved).await;
        }
        (GpuVendor::Amd, false) => {
            report.profile = Some(AcceptanceProfile::AmdV04);
            report.reversible_trial_secs = 0;
            report.steps = AMD_STEPS.iter().map(|s| skipped_step(s)).collect();
            collect(report, 0, "mode_verified", Ok(()));
            collect(report, 1, "device_binding_verified", Ok(()));
            verify_amd(session, opts, report, can_write, &resolved).await;
        }
        (GpuVendor::Amd, true) => {
            collect(report, 1, "device_binding_verified", Ok(()));
            report
                .steps
                .extend(READONLY_AMD_TAIL.iter().map(|s| skipped_step(s)));
            let _ = verify_amd_prefix(session, opts, report, can_write, &resolved).await;
        }
    }
}

enum InventoryResolution {
    LegacyFallback,
    Resolved(GpuObservation),
}

fn expected_provider(vendor: GpuVendor, mode: AcceptanceMode) -> &'static str {
    match (vendor, mode) {
        (GpuVendor::Amd, AcceptanceMode::Hardware) => "amdgpu-sysfs",
        (GpuVendor::Amd, AcceptanceMode::Sim) => "sim-amdgpu",
        (GpuVendor::Nvidia, AcceptanceMode::Hardware) => "nvml",
        (GpuVendor::Nvidia, AcceptanceMode::Sim) => "sim.nvml",
    }
}

fn cross_mode_provider(vendor: GpuVendor, mode: AcceptanceMode) -> &'static str {
    match (vendor, mode) {
        (GpuVendor::Amd, AcceptanceMode::Hardware) => "sim-amdgpu",
        (GpuVendor::Amd, AcceptanceMode::Sim) => "amdgpu-sysfs",
        (GpuVendor::Nvidia, AcceptanceMode::Hardware) => "sim.nvml",
        (GpuVendor::Nvidia, AcceptanceMode::Sim) => "nvml",
    }
}

fn validate_selected_inventory(selected: &GpuObservation, mode: AcceptanceMode) -> Check<()> {
    if selected.binding.generation == 0 {
        return Err(failed("invalid_daemon_reply"));
    }
    if selected.binding.vendor == GpuVendor::Nvidia
        && selected.binding.uuid.as_deref().is_none_or(str::is_empty)
    {
        return Err(failed("ambiguous_device_identity"));
    }
    let expected = expected_provider(selected.binding.vendor, mode);
    if selected.provider == expected {
        Ok(())
    } else if selected.provider == cross_mode_provider(selected.binding.vendor, mode) {
        Err(failed("mode_mismatch"))
    } else {
        Err(failed("unexpected_provider"))
    }
}

async fn resolve_inventory(session: &mut Session, opts: &Options) -> Check<InventoryResolution> {
    let expect_sim = opts.mode == AcceptanceMode::Sim;
    let query = GpuQuery {
        device: opts.device.clone(),
        require_sim: expect_sim,
    };
    let inventory: GpuObservations = match session.request("gpu.inventory", &query).await {
        Ok(inv) => inv,
        Err(Error::Remote(e)) if e.code == -32601 => {
            if opts.readonly {
                return Err(unsupported("capability_unavailable"));
            }
            return Ok(InventoryResolution::LegacyFallback);
        }
        Err(e) if e.result_exceeds_frame_limit() || e.gpu_observations_exceed_frame_limit() => {
            return Err(if opts.device.is_none() {
                failed("device_selection_required")
            } else {
                failed("invalid_daemon_reply")
            });
        }
        Err(Error::Remote(e)) if e.code == -32005 && opts.device.is_some() => {
            return Err(failed("selected_device_missing"));
        }
        Err(e) => return Err(e.into()),
    };
    if inventory.simulated != expect_sim {
        return Err(failed("mode_mismatch"));
    }
    let mut addresses = BTreeSet::new();
    if inventory
        .devices
        .iter()
        .any(|gpu| !addresses.insert(&gpu.binding.bdf))
    {
        return Err(failed("ambiguous_device_identity"));
    }
    if let Some(bdf) = &opts.device {
        if inventory.devices.is_empty() {
            return Err(failed("selected_device_missing"));
        }
        if inventory.devices.len() != 1 || inventory.devices[0].binding.bdf != *bdf {
            return Err(failed("ambiguous_device_identity"));
        }
    }
    if query.validate_inventory_response(&inventory).is_err() {
        return Err(failed("invalid_daemon_reply"));
    }
    let selected = match &opts.device {
        Some(bdf) => inventory
            .devices
            .iter()
            .find(|d| &d.binding.bdf == bdf)
            .ok_or(failed("selected_device_missing"))?,
        None if inventory.devices.is_empty() => return Err(unsupported("no_device")),
        None if inventory.devices.len() == 1 => &inventory.devices[0],
        None if expect_sim => inventory
            .devices
            .iter()
            .find(|d| {
                d.binding.vendor == GpuVendor::Nvidia
                    && d.binding.bdf.as_str() == SIM_PRIMARY_BDF
                    && d.binding.uuid.as_deref() == Some(SIM_PRIMARY_UUID)
            })
            .ok_or(failed("device_selection_required"))?,
        None => return Err(failed("device_selection_required")),
    };
    validate_selected_inventory(selected, opts.mode)?;
    Ok(InventoryResolution::Resolved(selected.clone()))
}

async fn verify_nvidia(
    session: &mut Session,
    opts: &Options,
    report: &mut AcceptanceReport,
    can_write: bool,
    expected_binding: Option<&GpuBinding>,
) {
    let Some((caps, peers)) = collect(
        report,
        1,
        "device_identity_verified",
        probe(session, opts, expected_binding).await,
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
    let (observed, last_tx) = match start_trial(session, opts, &caps, &baseline).await {
        Ok(trial) => (
            collect(report, 3, "changed_value_read_back", Ok(trial)),
            None,
        ),
        Err((tx, issue)) => {
            collect::<()>(report, 3, "", Err(issue));
            (None, tx)
        }
    };
    // A failed independent readback may leave our changed setting in a pending
    // journal. Observe that journal through withdrawal even when this run fails.
    let verified_write = observed.is_some();
    let trial = match observed {
        Some(trial) => trial,
        None => {
            let Some(transaction) = last_tx else {
                return;
            };
            let Ok(w) = watchdog(session, &caps.identity.bdf).await else {
                return;
            };
            if w.transaction.as_deref() != Some(transaction.as_str()) {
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
                Ok(deadline) => TrialObservation {
                    transaction,
                    deadline,
                },
                Err(issue) => {
                    collect::<()>(report, 4, "", Err(issue));
                    return;
                }
            }
        }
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

async fn verify_nvidia_readonly(
    session: &mut Session,
    opts: &Options,
    report: &mut AcceptanceReport,
    gpu: &GpuObservation,
) {
    let Some(_) = collect(
        report,
        2,
        "telemetry_observed",
        observe_gpu(session, opts.mode, gpu, false).await,
    ) else {
        return;
    };
    let Some(caps) = collect(
        report,
        3,
        "device_identity_verified",
        probe_scoped(session, opts.mode, &gpu.binding).await,
    ) else {
        return;
    };
    collect(
        report,
        4,
        "baseline_read",
        baseline(session, &caps, opts.mode, &[]).await,
    );
}

enum AmdReadOutcome {
    Unsupported,
    Abort(Issue),
}

async fn verify_amd_prefix(
    session: &mut Session,
    opts: &Options,
    report: &mut AcceptanceReport,
    can_write: bool,
    gpu: &GpuObservation,
) -> bool {
    let Some(_) = collect(
        report,
        2,
        "telemetry_observed",
        observe_gpu(session, opts.mode, gpu, true).await,
    ) else {
        return false;
    };
    let observed_tuning = match read_amd_tuning(session, opts.mode, gpu).await {
        Ok(state) => {
            collect(report, 3, "tuning_read_verified", Ok(()));
            Some(state)
        }
        Err(AmdReadOutcome::Unsupported) => {
            collect::<()>(
                report,
                3,
                "",
                Err(unsupported("amd_tuning_read_unsupported")),
            );
            None
        }
        Err(AmdReadOutcome::Abort(issue)) => {
            collect::<()>(report, 3, "", Err(issue));
            return false;
        }
    };
    if opts.mode == AcceptanceMode::Sim && can_write {
        collect::<()>(
            report,
            4,
            "",
            Err(unsupported("simulated_amd_write_enabled")),
        );
        return true;
    }
    if !can_write && !opts.readonly {
        collect::<()>(report, 4, "", Err(failed("permission_denied")));
        return false;
    }
    match amd_write_rejection(session, opts.mode, can_write, gpu, observed_tuning.as_ref()).await {
        Ok(reason) => {
            collect(report, 4, reason, Ok(()));
            true
        }
        Err(issue) => {
            collect::<()>(report, 4, "", Err(issue));
            false
        }
    }
}

async fn verify_amd(
    session: &mut Session,
    opts: &Options,
    report: &mut AcceptanceReport,
    can_write: bool,
    gpu: &GpuObservation,
) {
    if !verify_amd_prefix(session, opts, report, can_write, gpu).await {
        return;
    }
    if !can_write {
        collect::<()>(report, 5, "", Err(failed("permission_denied")));
        return;
    }
    let vram_ok = collect(
        report,
        5,
        "vram_workload_verified",
        run_amd_stress(session, opts, gpu, StressWorkload::Vram).await,
    )
    .is_some();
    if vram_ok {
        collect(
            report,
            6,
            "interconnect_workload_verified",
            run_amd_stress(session, opts, gpu, StressWorkload::Interconnect).await,
        );
    }
}

async fn observe_gpu(
    session: &mut Session,
    mode: AcceptanceMode,
    expected: &GpuObservation,
    require_direct_read: bool,
) -> Check<GpuObservation> {
    let expect_sim = mode == AcceptanceMode::Sim;
    let query = GpuQuery {
        device: Some(expected.binding.bdf.clone()),
        require_sim: expect_sim,
    };
    let mut obs: GpuObservations = session.request("gpu.observations", &query).await?;
    if obs.simulated != expect_sim {
        return Err(failed("mode_mismatch"));
    }
    if query.validate_response(&obs).is_err() {
        return Err(failed("invalid_daemon_reply"));
    }
    if obs.devices.len() != 1 {
        return Err(failed("device_identity_changed"));
    }
    let gpu = obs.devices.remove(0);
    if gpu.binding != expected.binding {
        return Err(failed("device_identity_changed"));
    }
    let expected_prov = expected_provider(expected.binding.vendor, mode);
    if gpu.provider != expected_prov {
        return Err(
            if gpu.provider == cross_mode_provider(expected.binding.vendor, mode) {
                failed("mode_mismatch")
            } else {
                failed("unexpected_provider")
            },
        );
    }
    if gpu.readings.is_empty() {
        return Err(failed("telemetry_unavailable"));
    }
    let has_primary_ok = gpu.readings.iter().any(|r| {
        let basis_ok = if require_direct_read {
            r.time_basis == TimeBasis::DirectRead
        } else {
            r.time_basis != TimeBasis::Unknown
        };
        r.key.provider == expected_prov
            && r.status == SampleStatus::Ok
            && r.value.is_some_and(f64::is_finite)
            && r.collected_at_mono_ns.is_some()
            && basis_ok
            && r.ttl_ns > 0
    });
    if !has_primary_ok {
        return Err(failed("telemetry_unavailable"));
    }
    Ok(gpu)
}

fn range_contains(range: Option<AmdRange>, value: i64) -> bool {
    match range {
        None => true,
        Some(r) => r.min <= r.max && (i64::from(r.min)..=i64::from(r.max)).contains(&value),
    }
}

fn validate_amd_tuning_state(
    state: &AmdTuningState,
    mode: AcceptanceMode,
    expected: &GpuBinding,
) -> Check<()> {
    if state.simulated != (mode == AcceptanceMode::Sim) {
        return Err(failed("mode_mismatch"));
    }
    if &state.binding != expected {
        return Err(failed("device_identity_changed"));
    }
    if state.tuning.validate().is_err() {
        return Err(failed("invalid_daemon_reply"));
    }
    let caps = &state.capabilities;
    if !range_contains(caps.core_min_mhz, i64::from(state.tuning.core_min_mhz))
        || !range_contains(caps.core_max_mhz, i64::from(state.tuning.core_max_mhz))
        || !range_contains(
            caps.voltage_offset_mv,
            i64::from(state.tuning.voltage_offset_mv),
        )
        || state.tuning.fan_curve.iter().any(|anchor| {
            !range_contains(caps.fan_temperature_c, i64::from(anchor.temperature_c))
                || !range_contains(caps.fan_duty_percent, i64::from(anchor.duty_percent))
        })
    {
        return Err(failed("invalid_daemon_reply"));
    }
    Ok(())
}

async fn read_amd_tuning_state(
    session: &mut Session,
    mode: AcceptanceMode,
    gpu: &GpuObservation,
) -> Check<AmdTuningState> {
    let req = AmdTuningRead {
        binding: gpu.binding.clone(),
        require_sim: mode == AcceptanceMode::Sim,
    };
    let state: AmdTuningState = session.request("amd.tuning.read", &req).await?;
    validate_amd_tuning_state(&state, mode, &gpu.binding)?;
    Ok(state)
}

async fn read_amd_tuning(
    session: &mut Session,
    mode: AcceptanceMode,
    gpu: &GpuObservation,
) -> Result<AmdTuningState, AmdReadOutcome> {
    let req = AmdTuningRead {
        binding: gpu.binding.clone(),
        require_sim: mode == AcceptanceMode::Sim,
    };
    let state: AmdTuningState = match session.request("amd.tuning.read", &req).await {
        Ok(state) => state,
        Err(Error::Remote(e)) if e.code == -32004 => return Err(AmdReadOutcome::Unsupported),
        Err(e) => return Err(AmdReadOutcome::Abort(e.into())),
    };
    validate_amd_tuning_state(&state, mode, &gpu.binding).map_err(AmdReadOutcome::Abort)?;
    Ok(state)
}

fn fallback_amd_tuning() -> AmdTuning {
    AmdTuning {
        core_min_mhz: 500,
        core_max_mhz: 1500,
        voltage_offset_mv: 0,
        fan_curve: [(30, 20), (45, 35), (60, 55), (75, 75), (85, 90)].map(
            |(temperature_c, duty_percent)| AmdFanAnchor {
                temperature_c,
                duty_percent,
            },
        ),
    }
}

async fn amd_write_rejection(
    session: &mut Session,
    mode: AcceptanceMode,
    can_write: bool,
    gpu: &GpuObservation,
    observed: Option<&AmdTuningState>,
) -> Check<&'static str> {
    let request = AmdTuningWrite {
        binding: gpu.binding.clone(),
        require_sim: mode == AcceptanceMode::Sim,
        tuning: observed
            .map(|state| state.tuning.clone())
            .unwrap_or_else(fallback_amd_tuning),
        clamp: false,
    };
    if request.validate().is_err() {
        return Err(failed("invalid_daemon_reply"));
    }
    let reply: Result<Value, Error> = session.request("amd.tuning.write", &request).await;
    let success_reason = if !can_write {
        match reply {
            Ok(_) => return Err(failed("unexpected_physical_write_accepted")),
            Err(Error::Remote(e)) if e.code == -32003 => "monitor_write_denied",
            Err(Error::Remote(_)) => return Err(failed("unexpected_write_rejection_code")),
            Err(e) => return Err(e.into()),
        }
    } else {
        match reply {
            Ok(_) => return Err(failed("unexpected_physical_write_accepted")),
            Err(Error::Remote(e)) if e.code == -32004 => "physical_write_rejected",
            Err(Error::Remote(e)) if e.code == -32003 => return Err(failed("permission_denied")),
            Err(Error::Remote(e)) if e.code == -32005 => return Err(failed("device_lost")),
            Err(Error::Remote(_)) => return Err(failed("unexpected_write_rejection_code")),
            Err(e) => return Err(e.into()),
        }
    };
    observe_gpu(session, mode, gpu, true).await?;
    if let Some(before) = observed {
        let after = read_amd_tuning_state(session, mode, gpu).await?;
        if after != *before {
            return Err(failed("amd_state_changed"));
        }
    }
    Ok(success_reason)
}

fn decode_stress_status(raw: Value, expect_sim: bool) -> Check<StressStatus> {
    if let Ok(status) = serde_json::from_value::<StressStatus>(raw.clone()) {
        return Ok(status);
    }
    if raw
        .get("simulated")
        .and_then(Value::as_bool)
        .is_some_and(|sim| sim != expect_sim)
    {
        return Err(failed("mode_mismatch"));
    }
    if let Some(backend) = raw.get("backend").and_then(Value::as_str) {
        let backend_mismatch = if expect_sim {
            backend != "simulator"
        } else {
            backend != "vulkan_hardware"
        };
        if backend_mismatch {
            return Err(failed("unexpected_compute_backend"));
        }
    }
    let workload = raw.get("workload").and_then(Value::as_str);
    let has_vram = raw.get("vram_gib_s").is_some_and(|v| !v.is_null());
    let has_interconnect = raw.get("interconnect_gb_s").is_some_and(|v| !v.is_null());
    let time_basis = raw
        .pointer("/measurement/time_basis")
        .and_then(Value::as_str);
    if (workload == Some("vram") && (has_interconnect || time_basis == Some("host_round_trip")))
        || (workload == Some("interconnect")
            && (has_vram || time_basis == Some("device_timestamp")))
    {
        return Err(failed("bandwidth_unit_mismatch"));
    }
    Err(failed("invalid_daemon_reply"))
}

fn validate_stress_progress(
    status: &StressStatus,
    plan: &StressPlan,
    expect_sim: bool,
    run_id: u64,
    min_work: u64,
) -> Check<()> {
    if status.validate().is_err() {
        return Err(failed("invalid_daemon_reply"));
    }
    if status.simulated != expect_sim {
        return Err(failed("mode_mismatch"));
    }
    if status.binding != plan.binding {
        return Err(failed("device_identity_changed"));
    }
    if status.run_id != run_id
        || status.workload != plan.workload
        || status.expected_min_work != plan.expected_min_work
        || status.completed_work < min_work
    {
        return Err(failed("invalid_daemon_reply"));
    }
    Ok(())
}

fn map_termination(reason: TerminationReason) -> Check<()> {
    match reason {
        TerminationReason::Completed => Ok(()),
        TerminationReason::Unsupported => Err(unsupported("compute_backend_unsupported")),
        TerminationReason::DataMismatch => Err(failed("stress_data_mismatch")),
        TerminationReason::TimedOut => Err(failed("stress_timed_out")),
        TerminationReason::WorkerExit => Err(failed("compute_worker_exit")),
        TerminationReason::DeviceLost => Err(failed("device_lost")),
        TerminationReason::GpuHang => Err(failed("gpu_hang")),
        TerminationReason::DriverReset => Err(failed("driver_reset")),
        TerminationReason::OutOfMemory => Err(failed("out_of_memory")),
        TerminationReason::InsufficientWork => Err(failed("insufficient_work")),
        TerminationReason::Cancelled => Err(failed("stress_cancelled")),
        TerminationReason::ProtocolError => Err(failed("stress_protocol_error")),
    }
}

fn validate_stress_units(status: &StressStatus) -> Check<()> {
    let (reported, opposite, expected_basis) = match status.workload {
        StressWorkload::Vram => (
            status.vram_gib_s,
            status.interconnect_gb_s,
            BandwidthTimeBasis::DeviceTimestamp,
        ),
        StressWorkload::Interconnect => (
            status.interconnect_gb_s,
            status.vram_gib_s,
            BandwidthTimeBasis::HostRoundTrip,
        ),
    };
    if opposite.is_some() {
        return Err(failed("bandwidth_unit_mismatch"));
    }
    match (reported, status.measurement) {
        (None, None) => Ok(()),
        (Some(rate), Some(sample)) => {
            if !rate.is_finite()
                || rate <= 0.0
                || sample.time_basis != expected_basis
                || status.workload.bytes_for_work(status.completed_work) != Some(sample.bytes)
            {
                return Err(failed("bandwidth_unit_mismatch"));
            }
            let Some(expected) = sample.rate(status.workload) else {
                return Err(failed("bandwidth_unit_mismatch"));
            };
            if (rate - expected).abs() > 4.0 * f64::EPSILON * expected {
                return Err(failed("bandwidth_unit_mismatch"));
            }
            Ok(())
        }
        _ => Err(failed("bandwidth_unit_mismatch")),
    }
}

async fn run_amd_stress(
    session: &mut Session,
    opts: &Options,
    gpu: &GpuObservation,
    workload: StressWorkload,
) -> Check<()> {
    let expect_sim = opts.mode == AcceptanceMode::Sim;
    let plan = StressPlan {
        binding: gpu.binding.clone(),
        workload,
        expected_min_work: opts.stress_work,
        timeout_ms: opts.stress_timeout_ms,
        seed: 17,
        require_sim: expect_sim,
    };
    if plan.validate().is_err() {
        return Err(failed("invalid_daemon_reply"));
    }
    let raw: Value = match session.request("stress.start", &plan).await {
        Ok(value) => value,
        Err(Error::Remote(e)) if e.code == -32004 => {
            return Err(unsupported("compute_backend_unsupported"));
        }
        Err(e) => return Err(e.into()),
    };
    let mut status = decode_stress_status(raw, expect_sim)?;
    let run_id = status.run_id;
    validate_stress_progress(&status, &plan, expect_sim, run_id, 0)?;
    let mut last_work = status.completed_work;
    let lookup = StressLookup {
        binding: gpu.binding.clone(),
        run_id,
        require_sim: expect_sim,
    };
    let deadline = Instant::now() + Duration::from_millis(opts.stress_timeout_ms) + STRESS_GRACE;
    while status.termination_reason.is_none() {
        if Instant::now() >= deadline {
            let _: Result<Value, Error> = session.request("stress.cancel", &lookup).await;
            return Err(failed("stress_timed_out"));
        }
        sleep(STRESS_POLL_INTERVAL).await;
        let raw: Value = session.request("stress.status", &lookup).await?;
        status = decode_stress_status(raw, expect_sim)?;
        validate_stress_progress(&status, &plan, expect_sim, run_id, last_work)?;
        last_work = status.completed_work;
    }
    let reason = status
        .termination_reason
        .ok_or(failed("invalid_daemon_reply"))?;
    map_termination(reason)?;
    let expected_backend = if expect_sim {
        ComputeBackend::Simulator
    } else {
        ComputeBackend::VulkanHardware
    };
    if status.backend != Some(expected_backend) {
        return Err(failed("unexpected_compute_backend"));
    }
    if status.data_errors != 0 {
        return Err(failed("stress_data_mismatch"));
    }
    if status.completed_work < opts.stress_work {
        return Err(failed("insufficient_work"));
    }
    validate_stress_units(&status)?;
    if !status.passed() {
        return Err(failed("stress_failed"));
    }
    observe_gpu(session, opts.mode, gpu, true).await?;
    Ok(())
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

async fn probe_scoped(
    session: &mut Session,
    mode: AcceptanceMode,
    binding: &GpuBinding,
) -> Check<DeviceCaps> {
    let mut result: ProbeResult = session
        .request(
            "probe-caps",
            Query {
                device: Some(binding.bdf.clone()),
            },
        )
        .await?;
    if !mode_matches(mode, &result.mode) {
        return Err(failed("mode_mismatch"));
    }
    if result.devices.len() != 1 {
        return Err(failed("ambiguous_device_identity"));
    }
    let cap = result.devices.remove(0);
    if cap.identity.uuid.is_empty()
        || cap.identity.bdf != binding.bdf
        || binding.uuid.as_deref() != Some(cap.identity.uuid.as_str())
    {
        return Err(failed("device_identity_changed"));
    }
    Ok(cap)
}

async fn probe(
    session: &mut Session,
    opts: &Options,
    expected_binding: Option<&GpuBinding>,
) -> Check<(DeviceCaps, Vec<PciBdf>)> {
    let target_bdf = opts
        .device
        .as_ref()
        .or_else(|| expected_binding.map(|b| &b.bdf));
    let result: ProbeResult = match session.request("probe-caps", Query::default()).await {
        Ok(probe) => probe,
        // Large physical inventories can exceed one daemon frame. An explicitly
        // selected PCI address still permits a bounded capability and identity check.
        Err(e) if e.result_exceeds_frame_limit() => {
            let selected = target_bdf.ok_or(failed("device_selection_required"))?;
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
    let selected = match target_bdf {
        Some(bdf) => devices
            .iter()
            .find(|c| &c.identity.bdf == bdf)
            .ok_or(failed("selected_device_missing"))?,
        None if devices.len() == 1 => &devices[0],
        // The simulator's documented primary fixture may be selected automatically.
        None if opts.mode == AcceptanceMode::Sim => devices
            .iter()
            .find(|c| {
                c.identity.bdf.as_str() == SIM_PRIMARY_BDF && c.identity.uuid == SIM_PRIMARY_UUID
            })
            .ok_or(failed("device_selection_required"))?,
        None => return Err(failed("device_selection_required")),
    };
    if let Some(binding) = expected_binding {
        if selected.identity.bdf != binding.bdf
            || binding.uuid.as_deref() != Some(selected.identity.uuid.as_str())
        {
            return Err(failed("device_identity_changed"));
        }
    }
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

fn candidates(
    caps: &DeviceCaps,
    settings: &BTreeMap<Field, Setting>,
) -> Check<Vec<(Setting, Setting)>> {
    if let (Some(power), Some(before @ Setting::PowerLimit { mw })) =
        (&caps.power, settings.get(&Field::PowerLimit))
    {
        let writable = caps.capabilities.get("power.write").is_some_and(|s| {
            matches!(s.as_str(), "untested" | "verified" | "available")
                || s.starts_with("verified:")
        });
        if writable
            && power.min_mw > 0
            && (power.min_mw..=power.max_mw).contains(mw)
            && (power.min_mw..=power.max_mw).contains(&power.default_mw)
        {
            match power.step_mw {
                Some(step) => {
                    if step > 0 {
                        if let Some(lower) = mw.checked_sub(step).filter(|&l| l >= power.min_mw) {
                            return Ok(vec![(before.clone(), Setting::PowerLimit { mw: lower })]);
                        }
                    }
                }
                None => {
                    let mut list = Vec::new();
                    for step in [1_000_u32, 5_000, 10_000] {
                        if let Some(lower) = mw.checked_sub(step).filter(|&l| l >= power.min_mw) {
                            list.push((before.clone(), Setting::PowerLimit { mw: lower }));
                        }
                    }
                    if !list.is_empty() {
                        return Ok(list);
                    }
                }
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
        if !(offset.min_mhz..=offset.max_mhz).contains(mhz) {
            continue;
        }
        match offset.step_mhz {
            Some(raw_step) => {
                let Some(step) = i32::try_from(raw_step).ok().filter(|s| *s > 0) else {
                    continue;
                };
                if let Some(lower) = mhz.checked_sub(step).filter(|&m| m >= offset.min_mhz) {
                    return Ok(vec![(
                        before.clone(),
                        Setting::ClockOffset {
                            domain: offset.domain,
                            pstate: offset.pstate,
                            mhz: lower,
                        },
                    )]);
                }
            }
            None => {
                let mut list = Vec::new();
                for step in [15_i32, 30] {
                    if let Some(lower) = mhz.checked_sub(step).filter(|&m| m >= offset.min_mhz) {
                        list.push((
                            before.clone(),
                            Setting::ClockOffset {
                                domain: offset.domain,
                                pstate: offset.pstate,
                                mhz: lower,
                            },
                        ));
                    }
                }
                if list.is_empty() {
                    if let Some(lower) = mhz.checked_sub(1).filter(|&m| m >= offset.min_mhz) {
                        list.push((
                            before.clone(),
                            Setting::ClockOffset {
                                domain: offset.domain,
                                pstate: offset.pstate,
                                mhz: lower,
                            },
                        ));
                    }
                }
                if !list.is_empty() {
                    return Ok(list);
                }
            }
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
    let seq = NEXT_TX.fetch_add(1, Ordering::Relaxed);
    Ok(format!("accept-{:x}-{nonce:x}-{seq:x}", std::process::id()))
}

async fn start_trial(
    session: &mut Session,
    opts: &Options,
    cap: &DeviceCaps,
    base: &Baseline,
) -> Result<TrialObservation, (Option<String>, Issue)> {
    let list = candidates(cap, &base.snapshot.settings).map_err(|issue| (None, issue))?;
    let bdf = &cap.identity.bdf;
    let total = list.len();
    for (idx, (before, requested)) in list.into_iter().enumerate() {
        let transaction = transaction_id().map_err(|issue| (None, issue))?;
        let request = ApplyParams {
            device: bdf.clone(),
            settings: vec![requested.clone()],
            transaction: transaction.clone(),
            timeout_s: opts.seconds,
        };
        let report: ApplyReport = session
            .request("apply", &request)
            .await
            .map_err(|e| (Some(transaction.clone()), e.into()))?;
        if report.bdf != *bdf || report.transaction != transaction {
            return Err((Some(transaction), failed("trial_identity_mismatch")));
        }
        match report.outcome {
            ApplyOutcome::Applied if report.pending_confirmation => {}
            ApplyOutcome::Restored => {
                if idx + 1 < total {
                    let fresh = snapshot(session, cap, opts.mode)
                        .await
                        .map_err(|issue| (Some(transaction.clone()), issue))?;
                    if fresh.pending.is_some() || fresh.settings != base.snapshot.settings {
                        return Err((Some(transaction), failed("baseline_not_restored")));
                    }
                    continue;
                }
                return Err((Some(transaction), failed("trial_failed_and_reverted")));
            }
            ApplyOutcome::Partial => {
                return Err((Some(transaction), failed("trial_recovery_incomplete")));
            }
            ApplyOutcome::Unknown => {
                return Err((Some(transaction), failed("trial_outcome_unknown")));
            }
            _ => {
                return Err((Some(transaction), failed("trial_not_applied")));
            }
        }
        let [step] = report.steps.as_slice() else {
            return Err((Some(transaction), failed("trial_readback_mismatch")));
        };
        let Some(observed) = step.readback.as_ref() else {
            return Err((Some(transaction), failed("trial_readback_mismatch")));
        };
        if !step.attempted
            || step.restored
            || step.before.as_ref() != Some(&before)
            || step.requested != requested
            || observed == &before
            || !cap.matches_readback(&requested, observed)
        {
            return Err((Some(transaction), failed("trial_readback_mismatch")));
        }
        let fresh = snapshot(session, cap, opts.mode)
            .await
            .map_err(|issue| (Some(transaction.clone()), issue))?;
        let mut expected = base.snapshot.settings.clone();
        expected.insert(requested.field(), observed.clone());
        if fresh.pending.as_deref() != Some(transaction.as_str()) || fresh.settings != expected {
            return Err((Some(transaction), failed("trial_readback_mismatch")));
        }
        let w = watchdog(session, bdf)
            .await
            .map_err(|issue| (Some(transaction.clone()), issue))?;
        let deadline = pending_deadline(&w, &transaction, opts.seconds, base.observed_ns)
            .map_err(|issue| (Some(transaction.clone()), issue))?;
        return Ok(TrialObservation {
            transaction,
            deadline,
        });
    }
    Err((None, unsupported("no_reversible_setting")))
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
