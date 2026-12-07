use crate::{find_device, same_binding, GpuBackend, LEGACY_GLOBAL_PSTATE};
use isg_protocol::*;
use std::collections::{BTreeMap, BTreeSet};

/// Scoped to one backend session. The daemon additionally journals trials across process exits.
#[derive(Debug, Default)]
pub struct TransactionCache {
    entries: BTreeMap<(PciBdf, String), Receipt>,
}
#[derive(Debug)]
struct Receipt {
    identity: DeviceIdentity,
    settings: Vec<Setting>,
    timeout_s: u32,
    report: ApplyReport,
}

pub struct PreparedTransaction {
    pub identity: DeviceIdentity,
    pub report: ApplyReport,
    pub caps: DeviceCaps,
}

/// Persistence and policy checks belong to the process that owns this card.
pub trait TransactionJournal {
    fn before_write(
        &mut self,
        _index: usize,
        _requested: &Setting,
        _before: &Setting,
    ) -> IsgResult<()> {
        Ok(())
    }
    fn claim_rollback(&mut self) -> IsgResult<bool> {
        Ok(true)
    }
    fn allow_restore(&mut self, _setting: &Setting) -> IsgResult<()> {
        Ok(())
    }
}
impl TransactionJournal for () {}

fn offset(caps: &DeviceCaps, domain: ClockDomain, pstate: u32) -> IsgResult<&OffsetCaps> {
    let api = if pstate == LEGACY_GLOBAL_PSTATE {
        OffsetApi::LegacyVfOffset
    } else {
        OffsetApi::ClockOffsets
    };
    caps.offsets
        .iter()
        .find(|o| o.domain == domain && o.pstate == pstate && o.api == api)
        .ok_or_else(|| {
            IsgError::unsupported("requested clock domain and P-state scope unavailable")
        })
}

/// Validate requested units, range and write direction without making a trial write.
pub fn validate_setting(caps: &DeviceCaps, setting: &Setting) -> IsgResult<()> {
    let in_range = match setting {
        Setting::PowerLimit { mw } => {
            let p = caps
                .power
                .as_ref()
                .ok_or_else(|| IsgError::unsupported("power policy range unavailable"))?;
            if caps
                .capabilities
                .get("power.write")
                .is_some_and(|s| s == "symbol_missing" || s == "read_only")
            {
                return Err(IsgError::unsupported("configured power setter unavailable"));
            }
            (p.min_mw..=p.max_mw).contains(mw)
        }
        Setting::TemperatureLimit { c } => {
            let [min, max] = caps
                .temperature_limit_c
                .ok_or_else(|| IsgError::unsupported("GPU target temperature unavailable"))?;
            (min..=max).contains(c)
        }
        Setting::ClockOffset {
            domain,
            pstate,
            mhz,
        } => {
            let o = offset(caps, *domain, *pstate)?;
            match o.write_support {
                WriteSupport::Denied => {
                    return Err(IsgError::new(
                        ErrorKind::Permission,
                        "clock offset write denied",
                    ))
                }
                WriteSupport::ReadOnly | WriteSupport::Unsupported => {
                    return Err(IsgError::unsupported("clock offset read-only"))
                }
                _ => {}
            }
            (o.min_mhz..=o.max_mhz).contains(mhz)
        }
        Setting::LockedClocks { range } => {
            let limits = caps.locked_clocks.as_ref().ok_or_else(|| {
                IsgError::unsupported("GPU clock lock or default reset unavailable")
            })?;
            range.as_ref().is_none_or(|r| {
                r.min_mhz <= r.max_mhz
                    && r.min_mhz >= limits.min_mhz
                    && r.max_mhz <= limits.max_mhz
                    && caps.locked_clock_step_mhz.is_none_or(|q| {
                        q > 0
                            && (r.min_mhz - limits.min_mhz) % q == 0
                            && (r.max_mhz - limits.min_mhz) % q == 0
                    })
            })
        }
        Setting::Fan { index, percent } => {
            let fan = caps
                .fans
                .iter()
                .find(|f| f.index == *index)
                .ok_or_else(|| IsgError::unsupported("fan index unavailable"))?;
            if !fan.restore_auto || (percent.is_some() && !fan.manual) {
                return Err(IsgError::unsupported(
                    "fan cannot enter requested policy and return to automatic control",
                ));
            }
            percent.is_none_or(|v| (fan.min_percent..=fan.max_percent).contains(&v))
        }
    };
    if in_range {
        Ok(())
    } else {
        Err(IsgError::invalid(format!(
            "setting outside device range or clock grid: {setting:?}"
        )))
    }
}

fn ordered_scopes(caps: &DeviceCaps, settings: &[Setting]) -> IsgResult<Vec<Setting>> {
    if settings.is_empty() || settings.len() > 256 {
        return Err(IsgError::invalid("expected 1–256 settings"));
    }
    let mut seen = BTreeSet::new();
    let mut old = BTreeSet::new();
    let mut scoped = BTreeSet::new();
    let mut result: Vec<_> = settings
        .iter()
        .map(|s| caps.resolve_clock_setting(s))
        .collect::<IsgResult<_>>()?;
    for s in &result {
        if !seen.insert(s.field()) {
            return Err(IsgError::invalid("duplicate setting"));
        }
        if let Setting::ClockOffset { domain, pstate, .. } = s {
            if *pstate == LEGACY_GLOBAL_PSTATE {
                old.insert(*domain);
            } else {
                scoped.insert(*domain);
            }
        }
    }
    if !old.is_disjoint(&scoped) {
        return Err(IsgError::invalid(
            "overlapping global and P-state clock scopes",
        ));
    }
    result.sort_by_key(Setting::field);
    Ok(result)
}

pub fn prepare_settings(caps: &DeviceCaps, settings: &[Setting]) -> IsgResult<Vec<Setting>> {
    let ordered = ordered_scopes(caps, settings)?;
    for s in &ordered {
        validate_setting(caps, s)?;
    }
    Ok(ordered)
}

pub fn matches_readback(caps: &DeviceCaps, requested: &Setting, actual: &Setting) -> bool {
    if requested.field() != actual.field() {
        return false;
    }
    let (difference, quantum) = match (requested, actual) {
        (Setting::PowerLimit { mw }, Setting::PowerLimit { mw: got }) => {
            let Some(p) = &caps.power else { return false };
            if !(p.min_mw..=p.max_mw).contains(got) {
                return false;
            }
            (mw.abs_diff(*got), p.step_mw)
        }
        (
            Setting::ClockOffset {
                domain,
                pstate,
                mhz,
            },
            Setting::ClockOffset { mhz: got, .. },
        ) => {
            let Ok(o) = offset(caps, *domain, *pstate) else {
                return false;
            };
            if !(o.min_mhz..=o.max_mhz).contains(got) {
                return false;
            }
            (mhz.abs_diff(*got), o.step_mhz)
        }
        _ => return requested == actual,
    };
    u64::from(difference) * 2 <= u64::from(quantum.unwrap_or(0))
}

fn prepare(
    gpu: &mut dyn GpuBackend,
    params: &ApplyParams,
    caps: DeviceCaps,
) -> IsgResult<PreparedTransaction> {
    if params.transaction.is_empty() || params.transaction.len() > 128 {
        return Err(IsgError::invalid(
            "expected a transaction id of 1–128 bytes",
        ));
    }
    let mut report = ApplyReport {
        transaction: params.transaction.clone(),
        bdf: params.device.clone(),
        outcome: ApplyOutcome::Applied,
        steps: vec![],
        restored: 0,
        required: 0,
        pending_confirmation: false,
    };
    for requested in ordered_scopes(&caps, &params.settings)? {
        let field = requested.field();
        let prior = gpu.read(&params.device, &field);
        let validation = validate_setting(&caps, &requested).and_then(|()| {
            if field == Field::LockedClocks && !caps.locked_clock_readback {
                return Err(IsgError::unsupported(
                    "exact locked-clock policy readback unavailable",
                ));
            }
            let value = prior.as_ref().map_err(Clone::clone)?;
            if value.field() != field {
                return Err(IsgError::new(ErrorKind::Readback, "wrong baseline field"));
            }
            validate_setting(&caps, value)
        });
        let mut detail = String::from("unattempted");
        if let Err(e) = validation {
            report.outcome = ApplyOutcome::Rejected;
            detail = format!("not_restorable: {e}");
            if let Err(read_error) = &prior {
                if *read_error != e {
                    detail.push_str(&format!(" | baseline_read_error={read_error}"));
                }
            }
        }
        let before = prior.ok().filter(|s| s.field() == field);
        report.steps.push(StepReport {
            requested,
            readback: before.clone(),
            before,
            attempted: false,
            restored: false,
            detail,
        });
    }
    Ok(PreparedTransaction {
        identity: caps.identity.clone(),
        report,
        caps,
    })
}

pub fn prepare_transaction(
    gpu: &mut dyn GpuBackend,
    params: &ApplyParams,
) -> IsgResult<PreparedTransaction> {
    let caps = find_device(gpu.devices()?, &params.device)?;
    prepare(gpu, params, caps)
}

fn uncertain(e: &IsgError) -> bool {
    matches!(
        e.kind,
        ErrorKind::Timeout
            | ErrorKind::Io
            | ErrorKind::Unavailable
            | ErrorKind::DeviceLost
            | ErrorKind::Internal
            | ErrorKind::Readback
    )
}

fn read_field(gpu: &mut dyn GpuBackend, bdf: &PciBdf, field: &Field) -> IsgResult<Setting> {
    let value = gpu.read(bdf, field)?;
    if value.field() == *field {
        Ok(value)
    } else {
        Err(IsgError::new(
            ErrorKind::Readback,
            "read returned a different field",
        ))
    }
}

struct WriteResult {
    issued: bool,
    error: Option<IsgError>,
    actual: IsgResult<Setting>,
    verified: bool,
}

fn checked_write(
    gpu: &mut dyn GpuBackend,
    bdf: &PciBdf,
    caps: &DeviceCaps,
    requested: &Setting,
) -> WriteResult {
    let binding = if bdf == &caps.identity.bdf {
        gpu.verify_identity(&caps.identity)
    } else {
        Err(IsgError::new(
            ErrorKind::Conflict,
            "capabilities belong to another PCI address",
        ))
    };
    if let Err(e) = binding.and_then(|()| validate_setting(caps, requested)) {
        return WriteResult {
            issued: false,
            error: Some(e.clone()),
            actual: Err(e),
            verified: false,
        };
    }
    let error = gpu.write(bdf, requested).err();
    let field = requested.field();
    let mut actual = gpu
        .verify_identity(&caps.identity)
        .and_then(|()| read_field(gpu, bdf, &field));
    if actual.is_err() && error.as_ref().is_none_or(uncertain) {
        // A dropped acknowledgement can follow a committed write. Never send the setter again.
        actual = gpu
            .verify_identity(&caps.identity)
            .and_then(|()| read_field(gpu, bdf, &field));
    }
    let verified = error.as_ref().is_none_or(uncertain)
        && actual
            .as_ref()
            .is_ok_and(|v| matches_readback(caps, requested, v));
    WriteResult {
        issued: true,
        error,
        actual,
        verified,
    }
}

/// Retain the setter response independently from verification for the persistent trial journal.
pub fn write_evidence(
    gpu: &mut dyn GpuBackend,
    bdf: &PciBdf,
    caps: &DeviceCaps,
    requested: &Setting,
) -> (Option<IsgError>, IsgResult<Setting>, bool) {
    let r = checked_write(gpu, bdf, caps, requested);
    (r.error, r.actual, r.verified)
}

pub fn write_verified(
    gpu: &mut dyn GpuBackend,
    bdf: &PciBdf,
    caps: &DeviceCaps,
    requested: &Setting,
) -> (Option<IsgError>, Option<Setting>, bool) {
    let (setter_error, actual, verified) = write_evidence(gpu, bdf, caps, requested);
    (
        setter_error.or_else(|| actual.as_ref().err().cloned()),
        actual.ok(),
        verified,
    )
}

pub fn commit_prepared(
    gpu: &mut dyn GpuBackend,
    prepared: PreparedTransaction,
    journal: &mut dyn TransactionJournal,
) -> IsgResult<ApplyReport> {
    if prepared.report.outcome == ApplyOutcome::Rejected {
        return Ok(prepared.report);
    }
    gpu.set_context(&prepared.report.transaction);
    let result = commit_verified(gpu, prepared, journal);
    gpu.set_context("");
    result
}

fn commit_verified(
    gpu: &mut dyn GpuBackend,
    prepared: PreparedTransaction,
    journal: &mut dyn TransactionJournal,
) -> IsgResult<ApplyReport> {
    let PreparedTransaction {
        identity,
        mut report,
        caps,
    } = prepared;
    gpu.verify_identity(&identity)?;
    let mut owned = Vec::new();
    let mut unknown = false;
    let mut failed = false;
    let mut conflict = false;
    for (index, step) in report.steps.iter_mut().enumerate() {
        let before = step
            .before
            .as_ref()
            .ok_or_else(|| IsgError::new(ErrorKind::Internal, "missing verified baseline"))?;
        let current = gpu
            .verify_identity(&identity)
            .and_then(|()| read_field(gpu, &report.bdf, &before.field()));
        if current.as_ref().ok() != Some(before) {
            step.readback = current.as_ref().ok().cloned();
            step.detail = format!("conflict: baseline changed before write: {current:?}");
            failed = true;
            break;
        }
        if before == &step.requested {
            step.detail = "already_set".into();
            continue;
        }
        let gate = gpu
            .verify_identity(&identity)
            .and_then(|()| journal.before_write(index, &step.requested, before));
        if let Err(e) = gate {
            step.detail = format!("precondition: {e}");
            failed = true;
            break;
        }
        let result = checked_write(gpu, &report.bdf, &caps, &step.requested);
        step.attempted = result.issued;
        if !result.issued {
            step.detail = format!("precondition: {:?}", result.error);
            failed = true;
            break;
        }
        step.readback = result.actual.as_ref().ok().cloned();
        let plausible_change = step
            .readback
            .as_ref()
            .is_some_and(|v| v != before && validate_setting(&caps, v).is_ok());
        if plausible_change && (result.error.is_none() || result.verified) {
            owned.push(index);
        }
        if result.verified {
            step.detail = result.error.map_or_else(
                || "verified".into(),
                |e| format!("verified_after_uncertain_ack: {e}"),
            );
            continue;
        }
        failed = true;
        if let Some(e) = &result.error {
            if !uncertain(e) {
                step.detail = format!("rejected: {e}");
                if step.readback.as_ref().is_some_and(|value| value != before) {
                    conflict = true;
                    step.detail
                        .push_str(" | conflict: value changed despite definite refusal");
                }
                break;
            }
        }
        if result.actual.is_err()
            || result.error.is_some()
            || (step.readback.as_ref() != Some(before) && !plausible_change)
        {
            unknown = true;
            step.detail = format!(
                "result_unknown: ack={:?}, read={:?}",
                result.error, result.actual
            );
        } else {
            step.detail = format!("outside_tolerance: observed {:?}", step.readback);
        }
        break;
    }
    if !failed {
        return Ok(report);
    }
    report.required = owned.len();
    let mut claim = None;
    for index in owned.into_iter().rev() {
        let step = &mut report.steps[index];
        let before = step.before.as_ref().expect("owned field has baseline");
        let current = gpu
            .verify_identity(&identity)
            .and_then(|()| read_field(gpu, &report.bdf, &before.field()));
        let was_owned = current.as_ref().ok() == step.readback.as_ref() && current.is_ok();
        step.detail
            .push_str(&format!(" | forward_readback={:?}", step.readback));
        step.readback = current.as_ref().ok().cloned();
        if step.readback.as_ref() == Some(before) {
            step.restored = true;
            report.restored += 1;
            step.detail.push_str(" | already_restored");
        } else if !was_owned {
            step.detail
                .push_str(&format!(" | conflict: current={current:?}"));
        } else if let Err(e) = journal.allow_restore(before).and_then(|()| {
            guard_power_restore(
                gpu,
                &report.bdf,
                before,
                current.as_ref().expect("ownership already verified"),
            )
        }) {
            step.detail.push_str(&format!(" | conflict: {e}"));
        } else if !matches!(
            claim.get_or_insert_with(|| journal.claim_rollback()),
            Ok(true)
        ) {
            step.detail
                .push_str(&format!(" | recovery_unclaimed: {claim:?}"));
        } else {
            let result = checked_write(gpu, &report.bdf, &caps, before);
            step.readback = result.actual.ok();
            if step.readback.as_ref() == Some(before) {
                step.restored = true;
                report.restored += 1;
                step.detail.push_str(" | restored");
            } else {
                step.detail.push_str(&format!(
                    " | restore_rejected: ack={:?}, observed={:?}",
                    result.error, step.readback
                ));
            }
        }
    }
    report.outcome = if unknown {
        ApplyOutcome::Unknown
    } else if conflict || report.restored < report.required {
        ApplyOutcome::Partial
    } else {
        ApplyOutcome::Restored
    };
    Ok(report)
}

/// An independently enforced cap below the configured cap indicates an additional constraint.
/// A coordinator also checks its persisted emergency ceiling, including the equality case.
pub fn guard_power_restore(
    gpu: &mut dyn GpuBackend,
    bdf: &PciBdf,
    before: &Setting,
    current: &Setting,
) -> IsgResult<()> {
    if let (Setting::PowerLimit { mw: previous }, Setting::PowerLimit { mw: owned }) =
        (before, current)
    {
        if previous > owned
            && gpu
                .enforced_power_limit(bdf)?
                .is_some_and(|limit| limit < *owned)
        {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "a tighter device power constraint prevents raising the configured limit",
            ));
        }
    }
    Ok(())
}

pub fn apply_transaction(gpu: &mut dyn GpuBackend, params: &ApplyParams) -> IsgResult<ApplyReport> {
    let caps = find_device(gpu.devices()?, &params.device)?;
    let key = (params.device.clone(), params.transaction.clone());
    if let Some(cache) = gpu.transaction_cache() {
        if let Some(receipt) = cache.entries.get(&key) {
            if same_binding(&receipt.identity, &caps.identity)
                && receipt.settings == params.settings
                && receipt.timeout_s == params.timeout_s
            {
                return Ok(receipt.report.clone());
            }
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "transaction id already used for a different request or binding",
            ));
        }
        if cache.entries.len() >= 4096 {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "backend transaction receipts full; re-open the control session",
            ));
        }
    }
    let identity = caps.identity.clone();
    let prepared = prepare(gpu, params, caps)?;
    let report = commit_prepared(gpu, prepared, &mut ())?;
    if let Some(cache) = gpu.transaction_cache() {
        cache.entries.insert(
            key,
            Receipt {
                identity,
                settings: params.settings.clone(),
                timeout_s: params.timeout_s,
                report: report.clone(),
            },
        );
    }
    Ok(report)
}
