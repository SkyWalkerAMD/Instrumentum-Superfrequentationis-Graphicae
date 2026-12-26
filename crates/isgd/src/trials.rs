use crate::service::{conflict, same_card, Service};
use isg_nvml_hal::{
    matches_readback, prepare_transaction, validate_setting, write_evidence, GpuBackend,
};
use isg_protocol::*;

fn empty_report(trial: &Trial) -> ApplyReport {
    ApplyReport {
        transaction: trial.transaction.clone(),
        bdf: trial.identity.bdf.clone(),
        outcome: ApplyOutcome::Unknown,
        restored: 0,
        required: 0,
        pending_confirmation: false,
        steps: trial
            .requested
            .iter()
            .map(|s| StepReport {
                requested: s.clone(),
                before: trial
                    .before
                    .iter()
                    .find(|b| b.field() == s.field())
                    .cloned(),
                readback: None,
                attempted: false,
                restored: false,
                detail: "unattempted".into(),
            })
            .collect(),
    }
}

pub(crate) fn accepted(err: Option<&IsgError>) -> Option<bool> {
    match err.map(|e| e.kind) {
        None => Some(true),
        Some(
            ErrorKind::Invalid
            | ErrorKind::Permission
            | ErrorKind::Unsupported
            | ErrorKind::Conflict,
        ) => Some(false),
        _ => None,
    }
}

struct WriteEvidence {
    accepted: Option<bool>,
    readback: Option<Setting>,
    verified: bool,
    error: Option<IsgError>,
}

impl WriteEvidence {
    fn configured(
        gpu: &mut dyn GpuBackend,
        bdf: &PciBdf,
        cap: &DeviceCaps,
        target: &Setting,
    ) -> Self {
        let (driver, read, verified) = write_evidence(gpu, bdf, cap, target);
        let accepted = accepted(driver.as_ref());
        let error = driver.or_else(|| read.as_ref().err().cloned());
        Self {
            accepted,
            readback: read.ok(),
            verified,
            error,
        }
    }
    fn acknowledgement(result: IsgResult<()>, allow_ack: bool) -> Self {
        let error = result.err();
        Self {
            accepted: accepted(error.as_ref()),
            readback: None,
            verified: allow_ack && error.is_none(),
            error,
        }
    }
}

impl Service {
    fn ceiling_allows(&self, bdf: &PciBdf, setting: &Setting) -> IsgResult<()> {
        if let Setting::PowerLimit { mw } = setting {
            if self
                .store
                .protection_ceiling(bdf)?
                .is_some_and(|cap| *mw > cap)
            {
                return Err(conflict(
                    "requested power exceeds the retained protection ceiling",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn trial_for(&self, bdf: &PciBdf) -> IsgResult<Option<Trial>> {
        Ok(self
            .store
            .trials()?
            .into_iter()
            .find(|t| &t.identity.bdf == bdf))
    }

    pub(crate) fn apply(
        &mut self,
        mut p: ApplyParams,
        profile: Option<String>,
        optional: Option<ClockRange>,
        startup: bool,
    ) -> IsgResult<ApplyReport> {
        if p.timeout_s == 0 {
            return Err(IsgError::invalid("trial timeout must be positive"));
        }
        let bdf = &p.device;
        let cap = self.writable(bdf)?;
        p.settings = p
            .settings
            .iter()
            .map(|s| cap.resolve_clock_setting(s))
            .collect::<IsgResult<_>>()?;
        if let Some(trial) = self.store.transaction(bdf, &p.transaction)? {
            let mut settings = p.settings.clone();
            settings.sort_by_key(Setting::field);
            if trial.requested != settings
                || trial.profile != profile
                || trial.optional_clock_cap != optional
                || trial.identity != cap.identity
                || trial.boot_id != self.boot
                || self
                    .store
                    .transaction_timeout_s(bdf, &p.transaction)?
                    .is_some_and(|s| s != p.timeout_s)
            {
                return Err(conflict("transaction id belongs to a different request"));
            }
            if self.store.transaction_result(bdf, &p.transaction)?
                == Some(isg_config::TrialResult::Pending)
                && self.now()? >= trial.deadline_ns
            {
                return self.recover(&trial, "trial expired before retry");
            }
            if let Some(stored) = self.store.report(bdf, &p.transaction)? {
                return Ok(stored);
            }
            return Err(conflict("transaction journal has an unfinished result"));
        }
        if self.trial_for(bdf)?.is_some() {
            return Err(conflict("another trial is outstanding on this card"));
        }
        for s in &p.settings {
            self.ceiling_allows(bdf, s)?;
        }
        let mut strict = p.clone();
        let optional_setting = optional.as_ref().map(|r| Setting::LockedClocks {
            range: Some(r.clone()),
        });
        if let Some(lock) = &optional_setting {
            validate_setting(&cap, lock)?;
            if !self.opts.sim && !self.opts.exclusive_device.contains(bdf) {
                return Err(conflict(
                    "acknowledgement-only clock caps require an exclusively managed device",
                ));
            }
            if strict
                .settings
                .iter()
                .filter(|s| s.field() == Field::LockedClocks)
                .count()
                != 1
                || !strict.settings.contains(lock)
            {
                return Err(IsgError::invalid("invalid optional clock cap"));
            }
            strict.settings.retain(|s| s.field() != Field::LockedClocks);
        }
        let prepared = prepare_transaction(self.gpu()?, &strict)?;
        if prepared.identity != cap.identity {
            return Err(conflict("GPU changed during preflight"));
        }
        let mut report = prepared.report;
        if report.outcome == ApplyOutcome::Rejected {
            return Ok(report);
        }
        if let Some(s) = optional_setting {
            report.steps.push(StepReport {
                requested: s,
                before: None,
                readback: None,
                restored: false,
                attempted: false,
                detail: "driver acknowledgement and default reset selected".into(),
            });
        }
        // An external manual fan invalidates the entire request before any field is written.
        for step in &report.steps {
            if matches!(step.requested, Setting::Fan { .. }) {
                self.check_fan(&cap, &step.requested, step.before.as_ref().unwrap())?;
            }
        }
        if startup
            && report.steps.iter().all(|s| {
                s.before
                    .as_ref()
                    .is_some_and(|b| matches_readback(&cap, &s.requested, b))
            })
        {
            return Err(conflict(
                "startup candidate has no different verified recovery target",
            ));
        }
        let now = self.now()?;
        let mut requested: Vec<_> = report.steps.iter().map(|s| s.requested.clone()).collect();
        requested.sort_by_key(Setting::field);
        let trial = Trial {
            identity: cap.identity.clone(),
            transaction: p.transaction.clone(),
            boot_id: self.boot.clone(),
            deadline_ns: now
                .checked_add(u64::from(p.timeout_s) * 1_000_000_000)
                .ok_or_else(|| IsgError::invalid("deadline overflow"))?,
            before: report
                .steps
                .iter()
                .filter_map(|s| s.before.clone())
                .collect(),
            requested,
            phase: TrialPhase::Pending,
            profile,
            optional_clock_cap: optional,
        };
        if startup {
            self.store
                .begin_startup_trial_with_timeout(&trial, p.timeout_s)?;
        } else {
            self.store.begin_trial_with_timeout(&trial, p.timeout_s)?;
        }
        self.gpu()?.set_context(&p.transaction);
        let mut failure = None;
        for step in &mut report.steps {
            let result = self.apply_step(&cap, &trial, step);
            if let Err(e) = result {
                step.detail = e.to_string();
                failure = Some(e);
                break;
            }
        }
        if let Some(e) = failure {
            self.note(bdf, e);
            report.outcome = ApplyOutcome::Unknown;
            self.store.save_report(&report)?;
            return self.recover(&trial, "required trial step failed");
        }
        report.pending_confirmation = true;
        self.store.save_report(&report)?;
        Ok(report)
    }

    fn apply_step(
        &mut self,
        cap: &DeviceCaps,
        trial: &Trial,
        step: &mut StepReport,
    ) -> IsgResult<()> {
        let bdf = &cap.identity.bdf;
        let s = &step.requested;
        self.writable(bdf)?;
        self.ceiling_allows(bdf, s)?;
        if self.now()? >= trial.deadline_ns {
            return Err(IsgError::new(ErrorKind::Timeout, "trial deadline reached"));
        }
        let field = s.field();
        if let Some(baseline) = &step.before {
            // A second controller might have changed this field since preflight.
            let current = self.gpu()?.read(bdf, &field)?;
            if &current != baseline {
                return Err(conflict("setting changed since preflight"));
            }
            if matches_readback(cap, s, &current) {
                step.readback = Some(current);
                step.detail = "already at requested setting".into();
                return Ok(());
            }
        }
        self.store.record_attempt(bdf, &trial.transaction, s)?;
        let before_dispatch = (|| -> IsgResult<()> {
            self.writable(bdf)?;
            if let Some(before) = &step.before {
                let current = self.gpu()?.read(bdf, &field)?;
                if &current != before {
                    return Err(conflict("setting changed before hardware write"));
                }
                self.record_fan_target(cap, s, &current)?;
                self.recheck_fan_before_write(cap, &current)?;
            }
            if self.now()? >= trial.deadline_ns {
                return Err(IsgError::new(
                    ErrorKind::Timeout,
                    "trial deadline reached before write",
                ));
            }
            if self.paused() {
                return Err(conflict(
                    "sleep preparation interrupted the trial before write",
                ));
            }
            Ok(())
        })();
        if let Err(e) = before_dispatch {
            self.store
                .record_step_result(bdf, &trial.transaction, &field, Some(false), None)?;
            return Err(e);
        }
        step.attempted = true;
        let evidence = if field == Field::LockedClocks && trial.optional_clock_cap.is_some() {
            let result = self
                .gpu()?
                .verify_identity(&cap.identity)
                .and_then(|_| self.gpu()?.write(bdf, s));
            WriteEvidence::acknowledgement(result, true)
        } else {
            WriteEvidence::configured(self.gpu()?, bdf, cap, s)
        };
        self.store.record_step_result(
            bdf,
            &trial.transaction,
            &field,
            evidence.accepted,
            evidence.readback.as_ref(),
        )?;
        step.readback = evidence.readback;
        if !evidence.verified {
            return Err(evidence.error.unwrap_or_else(|| {
                IsgError::new(
                    ErrorKind::Readback,
                    "configured setting differs from request",
                )
            }));
        }
        if let Some(read) = &step.readback {
            self.verify_fan_result(cap, s, read)?;
        }
        step.detail = if step.readback.is_none() {
            "driver accepted clock cap; exact configured policy unavailable".into()
        } else if let Some(e) = evidence.error {
            format!("verified after uncertain acknowledgement: {e}")
        } else {
            "configured setting verified".into()
        };
        Ok(())
    }

    pub(crate) fn confirm(&mut self, p: ConfirmParams) -> IsgResult<serde_json::Value> {
        let cap = self.writable(&p.device)?;
        let trial = self
            .store
            .transaction(&p.device, &p.transaction)?
            .ok_or_else(|| conflict("no such trial"))?;
        if !same_card(&cap.identity, &trial.identity) {
            return Err(conflict("physical card changed"));
        }
        let now = self.now()?;
        if now >= trial.deadline_ns
            && self.store.transaction_result(&p.device, &p.transaction)?
                != Some(isg_config::TrialResult::Confirmed)
        {
            if self
                .trial_for(&p.device)?
                .is_some_and(|active| active.transaction == p.transaction)
            {
                self.recover(&trial, "confirmation deadline reached")?;
            }
            return Err(IsgError::new(ErrorKind::Timeout, "trial deadline reached"));
        }
        if self
            .trial_for(&p.device)?
            .as_ref()
            .is_none_or(|t| t.transaction != p.transaction)
        {
            self.store
                .confirm(&cap.identity, &p.transaction, &self.boot, now, false)?;
            return Ok(serde_json::json!({"transaction":p.transaction,"confirmed":true}));
        }
        if trial.phase != TrialPhase::Pending
            || trial.boot_id != self.boot
            || trial.identity.generation != cap.identity.generation
            || now >= trial.deadline_ns
        {
            self.recover(&trial, "trial expired or identity changed")?;
            return Err(IsgError::new(
                if now >= trial.deadline_ns {
                    ErrorKind::Timeout
                } else {
                    ErrorKind::Conflict
                },
                "trial can no longer be confirmed",
            ));
        }
        self.poll()?;
        if self.trial_for(&p.device)?.is_none_or(|active| {
            active.transaction != p.transaction || active.phase != TrialPhase::Pending
        }) {
            return Err(conflict("watchdog withdrew the trial before confirmation"));
        }
        let progress = self.store.progress(&p.device, &p.transaction)?;
        let check = (|| -> IsgResult<()> {
            for s in &trial.requested {
                if trial.optional_clock_cap.is_some() && s.field() == Field::LockedClocks {
                    if !progress
                        .iter()
                        .any(|p| p.requested == *s && p.accepted == Some(true))
                    {
                        return Err(IsgError::new(
                            ErrorKind::Readback,
                            "missing clock-cap acknowledgement",
                        ));
                    }
                    continue;
                }
                let actual = self.gpu()?.read(&p.device, &s.field())?;
                // If a write was quantized, confirmation must still match that accepted setting.
                let accepted_value = progress
                    .iter()
                    .find(|p| p.requested == *s)
                    .and_then(|p| p.readback.as_ref());
                if !matches_readback(&cap, s, &actual)
                    || accepted_value.is_some_and(|v| v != &actual)
                {
                    return Err(IsgError::new(
                        ErrorKind::Readback,
                        "fresh configuration does not match trial",
                    ));
                }
            }
            self.gpu()?.verify_identity(&cap.identity)?;
            let at = self.now()?;
            self.store
                .confirm(&cap.identity, &p.transaction, &self.boot, at, true)
        })();
        if let Err(e) = check {
            self.recover(&trial, "confirmation failed")?;
            return Err(e);
        }
        if let Some(mut r) = self.store.report(&p.device, &p.transaction)? {
            r.pending_confirmation = false;
            self.store.save_report(&r)?;
        }
        Ok(serde_json::json!({"transaction":p.transaction,"confirmed":true}))
    }

    /// Recovery only claims fields that reached the durable before-setter barrier.
    /// A claimed automatic rollback may verify again but never sends a second setter.
    pub(crate) fn recover(&mut self, trial: &Trial, reason: &str) -> IsgResult<ApplyReport> {
        let bdf = &trial.identity.bdf;
        let tx = &trial.transaction;
        self.store.mark_reverting(bdf, tx)?;
        let mut report = self
            .store
            .report(bdf, tx)?
            .unwrap_or_else(|| empty_report(trial));
        report.pending_confirmation = false;
        report.restored = 0;
        report.required = 0;
        let progress = self.store.progress(bdf, tx)?;
        let cap = self.device_write_access(bdf).and_then(|cap| {
            if same_card(&cap.identity, &trial.identity) {
                Ok(cap)
            } else {
                Err(conflict("physical identity changed; recovery withheld"))
            }
        });
        let mut jobs = Vec::new();
        let mut unknown = false;
        for (idx, step) in report.steps.iter_mut().enumerate().rev() {
            let field = step.requested.field();
            let Some(p) = progress
                .iter()
                .find(|p| p.requested.field() == field && p.attempted)
            else {
                continue;
            };
            step.restored = false;
            if p.accepted == Some(false) {
                if step.detail.is_empty() || step.detail == "unattempted" {
                    step.detail = "setter rejected or cancelled before any owned change".into();
                }
                continue;
            }
            step.attempted = true;
            report.required += 1;
            let cap = match &cap {
                Ok(c) => c,
                Err(e) => {
                    step.detail = e.to_string();
                    unknown = true;
                    continue;
                }
            };
            let optional = trial.optional_clock_cap.is_some() && field == Field::LockedClocks;
            let baseline = if optional {
                Setting::LockedClocks { range: None }
            } else if let Some(before) = &step.before {
                before.clone()
            } else {
                step.detail = "missing recovery target".into();
                unknown = true;
                continue;
            };
            let read = self.gpu()?.read(bdf, &field);
            match read {
                Ok(current) if current == baseline => {
                    step.restored = true;
                    step.readback = Some(current.clone());
                    step.detail = "baseline verified".into();
                    self.store
                        .record_restore_result(bdf, tx, &field, None, Some(&current))?;
                    self.settle_fan_baseline(cap, &current, tx)?;
                    report.restored += 1;
                }
                Ok(current) => {
                    step.readback = Some(current.clone());
                    let ours = if optional {
                        matches_readback(cap, &step.requested, &current)
                    } else if let Some(actual) = &p.readback {
                        current == *actual
                            && (matches_readback(cap, &step.requested, actual)
                                || (p.accepted == Some(true)
                                    && trial.boot_id == self.boot
                                    && isg_nvml_hal::plausible_quantized_change(
                                        cap,
                                        &baseline,
                                        &step.requested,
                                        actual,
                                    )))
                    } else {
                        matches_readback(cap, &step.requested, &current)
                    };
                    if !ours {
                        step.detail =
                            "current value cannot be attributed to this transaction".into();
                        continue;
                    }
                    if let Err(e) = self.ceiling_allows(bdf, &baseline) {
                        step.detail = e.to_string();
                        continue;
                    }
                    if let Err(e) =
                        isg_nvml_hal::guard_power_restore(self.gpu()?, bdf, &baseline, &current)
                    {
                        step.detail = e.to_string();
                        continue;
                    }
                    jobs.push((idx, baseline, optional, Some(current)));
                }
                Err(_)
                    if optional
                        && !cap.locked_clock_readback
                        && (self.opts.sim || self.opts.exclusive_device.contains(bdf)) =>
                {
                    jobs.push((idx, baseline, true, None));
                }
                Err(e) => {
                    step.readback = None;
                    step.detail = e.to_string();
                    unknown = true;
                }
            }
        }
        if !jobs.is_empty() && self.store.claim_recovery(bdf, tx)? {
            let cap = cap.as_ref().map_err(Clone::clone)?;
            self.gpu()?.set_context(&format!("{tx}:recovery"));
            for (idx, target, optional, expected) in jobs {
                let step = &mut report.steps[idx];
                let restore = (|| -> IsgResult<WriteEvidence> {
                    self.device_write_access(bdf)?;
                    self.ceiling_allows(bdf, &target)?;
                    if let Some(ours) = &expected {
                        let current = self.gpu()?.read(bdf, &target.field())?;
                        if &current != ours {
                            return Err(conflict("external change before rollback"));
                        }
                        isg_nvml_hal::guard_power_restore(self.gpu()?, bdf, &target, &current)?;
                        self.record_fan_rollback(cap, &target, &current, tx)?;
                    }
                    if optional && !cap.locked_clock_readback {
                        return Ok(WriteEvidence::acknowledgement(
                            self.gpu()?.write(bdf, &target),
                            false,
                        ));
                    }
                    Ok(WriteEvidence::configured(self.gpu()?, bdf, cap, &target))
                })();
                let evidence = restore.unwrap_or_else(|e| WriteEvidence {
                    accepted: None,
                    readback: None,
                    verified: false,
                    error: Some(e),
                });
                self.store.record_restore_result(
                    bdf,
                    tx,
                    &target.field(),
                    evidence.accepted,
                    evidence.readback.as_ref(),
                )?;
                step.readback = evidence.readback;
                step.restored = evidence.verified && step.readback.as_ref() == Some(&target);
                if step.restored {
                    self.verify_fan_result(cap, &target, &target)?;
                    report.restored += 1;
                    step.detail =
                        format!("journaled baseline restored and read back after {reason}");
                    if let Some(actual) = progress
                        .iter()
                        .find(|p| p.requested.field() == target.field())
                        .and_then(|p| p.readback.as_ref())
                    {
                        if actual != &step.requested {
                            step.detail
                                .push_str(&format!(" | forward_readback={actual:?}"));
                        }
                    }
                } else if optional && evidence.error.is_none() {
                    unknown = true;
                    step.detail =
                        "default clock reset acknowledged; exact configured policy unavailable"
                            .into();
                } else {
                    if step.readback.is_none() {
                        unknown = true;
                    }
                    step.detail = evidence
                        .error
                        .map_or_else(|| "rollback readback mismatch".into(), |e| e.to_string());
                }
            }
        } else {
            for (idx, _, _, _) in jobs {
                let field = report.steps[idx].requested.field();
                let reset_ack = progress
                    .iter()
                    .find(|p| p.requested.field() == field)
                    .is_some_and(|p| p.restore_accepted == Some(true));
                report.steps[idx].detail = if reset_ack {
                    "default reset previously acknowledged; awaiting verification"
                } else {
                    "automatic recovery already claimed; verification only"
                }
                .into();
                unknown = true;
            }
        }
        let done = report.restored == report.required;
        report.outcome = if done {
            ApplyOutcome::Restored
        } else if unknown {
            ApplyOutcome::Unknown
        } else {
            ApplyOutcome::Partial
        };
        self.store.save_report(&report)?;
        self.store.finish_recovery(bdf, tx, done)?;
        Ok(report)
    }

    pub(crate) fn reconcile(&mut self) -> IsgResult<bool> {
        let mut complete = true;
        for trial in self.store.trials()? {
            match self.recover(&trial, "service recovery") {
                Ok(report) if report.outcome == ApplyOutcome::Restored => (),
                Ok(_) => complete = false,
                Err(e) => {
                    self.note(&trial.identity.bdf, e);
                    complete = false;
                }
            }
        }
        for owner in self.store.owned_fans()? {
            // A pending trial owns its own automatic compensation budget.
            if self.trial_for(&owner.identity.bdf)?.is_some_and(|t| {
                t.requested
                    .iter()
                    .any(|s| s.field() == (Field::Fan { index: owner.index }))
            }) {
                complete = false;
                continue;
            }
            if let Err(e) = self.release_fan(&owner.identity.bdf, owner.index) {
                self.note(&owner.identity.bdf, e);
                complete = false;
            }
        }
        Ok(complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Options;
    use clap::Parser;
    use isg_config::ConfigStore;
    use isg_nvml_hal::RealGpu;
    use std::{
        collections::BTreeMap,
        env, fs,
        path::Path,
        process::Command,
        sync::{Arc, Mutex},
    };

    const MOCK_BDF: &str = "0000:21:00.0";

    #[derive(Clone, Debug)]
    struct ExternalTrigger {
        field: Field,
        after_reads: usize,
        value: Setting,
        armed: bool,
        reads: usize,
    }

    #[derive(Debug)]
    struct MockState {
        caps: DeviceCaps,
        values: BTreeMap<Field, Setting>,
        power_step_mw: Option<u32>,
        clock_step_mhz: Option<i32>,
        quantize_floor: bool,
        enforced_power_mw: Option<u32>,
        next_write_error: Option<IsgError>,
        next_write_override: BTreeMap<Field, Setting>,
        external: Option<ExternalTrigger>,
        writes: Vec<(String, Setting)>,
        context: String,
    }

    impl MockState {
        fn new() -> Self {
            let bdf: PciBdf = MOCK_BDF.parse().unwrap();
            let caps = DeviceCaps {
                identity: DeviceIdentity {
                    bdf,
                    uuid: "GPU-quant-mock".into(),
                    name: "Quantizing Mock GPU".into(),
                    generation: 1,
                },
                driver: "570.86.16".into(),
                offsets: vec![OffsetCaps {
                    domain: ClockDomain::Graphics,
                    pstate: 0,
                    api: OffsetApi::ClockOffsets,
                    min_mhz: -200,
                    max_mhz: 200,
                    current_mhz: 0,
                    step_mhz: None,
                    write_support: WriteSupport::Untested,
                }],
                power: Some(PowerCaps {
                    min_mw: 100_000,
                    max_mw: 300_000,
                    default_mw: 240_000,
                    step_mw: None,
                }),
                locked_clocks: Some(ClockRange {
                    min_mhz: 900,
                    max_mhz: 2400,
                }),
                fans: vec![FanCaps {
                    index: 0,
                    min_percent: 20,
                    max_percent: 100,
                    manual: true,
                    restore_auto: true,
                }],
                temperature_limit_c: Some([65, 90]),
                locked_clock_step_mhz: None,
                locked_clock_readback: false,
                capabilities: BTreeMap::new(),
            };
            let mut values = BTreeMap::new();
            values.insert(Field::PowerLimit, Setting::PowerLimit { mw: 240_000 });
            values.insert(
                Field::ClockOffset {
                    domain: ClockDomain::Graphics,
                    pstate: 0,
                },
                Setting::ClockOffset {
                    domain: ClockDomain::Graphics,
                    pstate: 0,
                    mhz: 0,
                },
            );
            values.insert(Field::TemperatureLimit, Setting::TemperatureLimit { c: 83 });
            values.insert(
                Field::Fan { index: 0 },
                Setting::Fan {
                    index: 0,
                    percent: None,
                },
            );
            Self {
                caps,
                values,
                power_step_mw: Some(1_000),
                clock_step_mhz: Some(15),
                quantize_floor: true,
                enforced_power_mw: Some(240_000),
                next_write_error: None,
                next_write_override: BTreeMap::new(),
                external: None,
                writes: Vec::new(),
                context: String::new(),
            }
        }

        fn quantize(&self, setting: &Setting) -> Setting {
            match *setting {
                Setting::PowerLimit { mw } => {
                    let Some(step) = self.power_step_mw.filter(|&s| s > 0) else {
                        return Setting::PowerLimit { mw };
                    };
                    let p = self.caps.power.as_ref().unwrap();
                    let clamped = mw.clamp(p.min_mw, p.max_mw);
                    let off = u64::from(clamped - p.min_mw);
                    let step = u64::from(step);
                    let rounded = if self.quantize_floor {
                        (off / step) * step
                    } else {
                        ((off + step / 2) / step) * step
                    };
                    let span = u64::from(p.max_mw - p.min_mw);
                    Setting::PowerLimit {
                        mw: p.min_mw + rounded.min(span) as u32,
                    }
                }
                Setting::ClockOffset {
                    domain,
                    pstate,
                    mhz,
                } => {
                    let Some(step) = self.clock_step_mhz.filter(|&s| s > 0) else {
                        return Setting::ClockOffset {
                            domain,
                            pstate,
                            mhz,
                        };
                    };
                    let clamped = mhz.clamp(-200, 200);
                    let q = if self.quantize_floor {
                        clamped.div_euclid(step) * step
                    } else {
                        let half = step / 2;
                        if clamped >= 0 {
                            (clamped + half) / step * step
                        } else {
                            (clamped - half) / step * step
                        }
                    };
                    Setting::ClockOffset {
                        domain,
                        pstate,
                        mhz: q.clamp(-200, 200),
                    }
                }
                _ => setting.clone(),
            }
        }
    }

    struct QuantizingMockGpu {
        state: Arc<Mutex<MockState>>,
    }

    impl QuantizingMockGpu {
        fn new() -> (Self, Arc<Mutex<MockState>>) {
            let state = Arc::new(Mutex::new(MockState::new()));
            (
                Self {
                    state: Arc::clone(&state),
                },
                state,
            )
        }
    }

    impl GpuBackend for QuantizingMockGpu {
        fn devices(&mut self) -> IsgResult<Vec<DeviceCaps>> {
            Ok(vec![self.state.lock().unwrap().caps.clone()])
        }

        fn read(&mut self, bdf: &PciBdf, field: &Field) -> IsgResult<Setting> {
            let mut s = self.state.lock().unwrap();
            if bdf != &s.caps.identity.bdf {
                return Err(IsgError::new(ErrorKind::DeviceLost, "unknown mock BDF"));
            }
            let injected = if let Some(ext) = s.external.as_mut() {
                if ext.armed && &ext.field == field {
                    if ext.reads >= ext.after_reads {
                        ext.armed = false;
                        ext.reads = 0;
                        Some(ext.value.clone())
                    } else {
                        ext.reads += 1;
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(value) = injected {
                s.values.insert(field.clone(), value);
            }
            s.values
                .get(field)
                .cloned()
                .ok_or_else(|| IsgError::unsupported("field unavailable"))
        }

        fn write(&mut self, bdf: &PciBdf, setting: &Setting) -> IsgResult<()> {
            let mut s = self.state.lock().unwrap();
            if bdf != &s.caps.identity.bdf {
                return Err(IsgError::new(ErrorKind::DeviceLost, "unknown mock BDF"));
            }
            let ctx = s.context.clone();
            s.writes.push((ctx, setting.clone()));
            let field = setting.field();
            let stored = s
                .next_write_override
                .remove(&field)
                .unwrap_or_else(|| s.quantize(setting));
            s.values.insert(field.clone(), stored);
            if let Some(ext) = s.external.as_mut() {
                if ext.field == field {
                    ext.armed = true;
                    ext.reads = 0;
                }
            }
            if let Some(err) = s.next_write_error.take() {
                return Err(err);
            }
            Ok(())
        }

        fn readings(
            &mut self,
            _bdf: &PciBdf,
            _epoch: u64,
            _now_ns: u64,
        ) -> IsgResult<Vec<Reading>> {
            Ok(Vec::new())
        }

        fn enforced_power_limit(&mut self, bdf: &PciBdf) -> IsgResult<Option<u32>> {
            let s = self.state.lock().unwrap();
            if bdf != &s.caps.identity.bdf {
                return Err(IsgError::new(ErrorKind::DeviceLost, "unknown mock BDF"));
            }
            Ok(s.enforced_power_mw)
        }

        fn set_context(&mut self, transaction: &str) {
            self.state.lock().unwrap().context = transaction.into();
        }
    }

    fn mock_bdf() -> PciBdf {
        MOCK_BDF.parse().unwrap()
    }

    fn gfx_offset(mhz: i32) -> Setting {
        Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: 0,
            mhz,
        }
    }

    fn test_opts(state_dir: &Path) -> Options {
        Options::try_parse_from(["isgd", "--state-dir", state_dir.to_str().unwrap()]).unwrap()
    }

    fn open_mock_service(state_dir: &Path, state: Arc<Mutex<MockState>>, boot: &str) -> Service {
        let store = ConfigStore::open(state_dir).unwrap();
        let backend = Box::new(QuantizingMockGpu { state });
        Service::with_test_backend(test_opts(state_dir), store, backend, Some(boot.into())).unwrap()
    }

    fn make_service() -> (tempfile::TempDir, Service, Arc<Mutex<MockState>>) {
        let dir = tempfile::tempdir().unwrap();
        let (gpu, state) = QuantizingMockGpu::new();
        let store = ConfigStore::open(dir.path()).unwrap();
        let service = Service::with_test_backend(
            test_opts(dir.path()),
            store,
            Box::new(gpu),
            Some("boot-1".into()),
        )
        .unwrap();
        (dir, service, state)
    }

    // T1: Quantized power, quantized clock (floor & nearest), and multi-step reverse rollback.
    #[test]
    fn quantized_write_rolls_back_to_baseline_when_step_none() {
        let (_dir, mut svc, state) = make_service();
        let bdf = mock_bdf();

        // (a) Power limit: 240_000 -> req 239_500 -> floor 1000 mW -> 239_000 -> rollback to 240_000
        let report = svc
            .apply(
                ApplyParams {
                    device: bdf.clone(),
                    transaction: "t1-power".into(),
                    timeout_s: 30,
                    settings: vec![Setting::PowerLimit { mw: 239_500 }],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Restored);
        assert_eq!((report.restored, report.required), (1, 1));
        assert!(!report.pending_confirmation);
        assert!(report.steps[0].restored);
        assert_eq!(
            report.steps[0].readback,
            Some(Setting::PowerLimit { mw: 240_000 })
        );
        assert!(
            report.steps[0]
                .detail
                .contains("forward_readback=PowerLimit { mw: 239000 }"),
            "detail={}",
            report.steps[0].detail
        );
        assert_eq!(
            state.lock().unwrap().values[&Field::PowerLimit],
            Setting::PowerLimit { mw: 240_000 }
        );
        assert!(svc.store.trials().unwrap().is_empty());

        // (b-1) Clock offset floor: 0 -> req -1 -> quant -15 -> rollback to 0
        let report = svc
            .apply(
                ApplyParams {
                    device: bdf.clone(),
                    transaction: "t1-clock-floor".into(),
                    timeout_s: 30,
                    settings: vec![gfx_offset(-1)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Restored);
        assert_eq!((report.restored, report.required), (1, 1));
        assert!(
            report.steps[0]
                .detail
                .contains("forward_readback=ClockOffset { domain: Graphics, pstate: 0, mhz: -15 }"),
            "detail={}",
            report.steps[0].detail
        );
        assert_eq!(
            state.lock().unwrap().values[&gfx_offset(0).field()],
            gfx_offset(0)
        );
        assert!(svc.store.trials().unwrap().is_empty());

        // (b-2) Clock offset nearest: 0 -> req -10 -> quant -15 -> rollback to 0
        state.lock().unwrap().quantize_floor = false;
        let report = svc
            .apply(
                ApplyParams {
                    device: bdf.clone(),
                    transaction: "t1-clock-nearest".into(),
                    timeout_s: 30,
                    settings: vec![gfx_offset(-10)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Restored);
        assert_eq!((report.restored, report.required), (1, 1));
        assert!(report.steps[0]
            .detail
            .contains("forward_readback=ClockOffset { domain: Graphics, pstate: 0, mhz: -15 }"));
        assert_eq!(
            state.lock().unwrap().values[&gfx_offset(0).field()],
            gfx_offset(0)
        );
        assert!(svc.store.trials().unwrap().is_empty());

        // (c) Multi-step: [Power exact 235_000, Clock quantized -1 -> -15] reverses in strict reverse order
        {
            let mut s = state.lock().unwrap();
            s.quantize_floor = true;
            s.writes.clear();
        }
        let report = svc
            .apply(
                ApplyParams {
                    device: bdf,
                    transaction: "t1-multi".into(),
                    timeout_s: 30,
                    settings: vec![Setting::PowerLimit { mw: 235_000 }, gfx_offset(-1)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Restored);
        assert_eq!((report.restored, report.required), (2, 2));
        let power_step = report
            .steps
            .iter()
            .find(|s| s.requested.field() == Field::PowerLimit)
            .unwrap();
        let clock_step = report
            .steps
            .iter()
            .find(|s| s.requested.field() == gfx_offset(0).field())
            .unwrap();
        assert!(!power_step.detail.contains("forward_readback="));
        assert!(clock_step
            .detail
            .contains("forward_readback=ClockOffset { domain: Graphics, pstate: 0, mhz: -15 }"));
        let s = state.lock().unwrap();
        assert_eq!(
            s.values[&Field::PowerLimit],
            Setting::PowerLimit { mw: 240_000 }
        );
        assert_eq!(s.values[&gfx_offset(0).field()], gfx_offset(0));
        let recovery_writes: Vec<_> = s
            .writes
            .iter()
            .filter(|(ctx, _)| ctx == "t1-multi:recovery")
            .map(|(_, setting)| setting.clone())
            .collect();
        assert_eq!(
            recovery_writes,
            vec![gfx_offset(0), Setting::PowerLimit { mw: 240_000 }]
        );
        assert!(svc.store.trials().unwrap().is_empty());
    }

    // T2: Quantize-to-baseline no-op and subsequent external modification.
    #[test]
    fn quantized_noop_to_baseline_and_subsequent_external_write() {
        let (_dir, mut svc, state) = make_service();
        let bdf = mock_bdf();
        state.lock().unwrap().quantize_floor = false;

        // (a) 0 -> req -1 -> nearest 0 == baseline: Restored with zero extra restore writes.
        let report = svc
            .apply(
                ApplyParams {
                    device: bdf.clone(),
                    transaction: "t2-noop".into(),
                    timeout_s: 30,
                    settings: vec![gfx_offset(-1)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Restored);
        assert_eq!((report.restored, report.required), (1, 1));
        assert_eq!(report.steps[0].detail, "baseline verified");
        assert_eq!(state.lock().unwrap().writes.len(), 1);
        assert!(svc.store.trials().unwrap().is_empty());

        // (b) 0 -> req -1 -> nearest 0, then external changes hardware to -30 before recover().
        {
            let mut s = state.lock().unwrap();
            s.writes.clear();
            s.external = Some(ExternalTrigger {
                field: gfx_offset(0).field(),
                after_reads: 1,
                value: gfx_offset(-30),
                armed: false,
                reads: 0,
            });
        }
        let report = svc
            .apply(
                ApplyParams {
                    device: bdf,
                    transaction: "t2-noop-ext".into(),
                    timeout_s: 30,
                    settings: vec![gfx_offset(-1)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Partial);
        assert_eq!((report.restored, report.required), (0, 1));
        let s = state.lock().unwrap();
        assert_eq!(s.writes.len(), 1);
        assert_eq!(s.values[&gfx_offset(0).field()], gfx_offset(-30));
    }

    // T3: External modification after quantized write (both before recover and before second re-read).
    #[test]
    fn external_modification_after_quantized_write_aborts_rollback() {
        // (a) External change before recover() initial ownership read (after_reads = 1).
        {
            let (_dir, mut svc, state) = make_service();
            {
                let mut s = state.lock().unwrap();
                s.quantize_floor = false;
                s.external = Some(ExternalTrigger {
                    field: gfx_offset(0).field(),
                    after_reads: 1,
                    value: gfx_offset(-30),
                    armed: false,
                    reads: 0,
                });
            }
            let report = svc
                .apply(
                    ApplyParams {
                        device: mock_bdf(),
                        transaction: "t3a-ext".into(),
                        timeout_s: 30,
                        settings: vec![gfx_offset(-10)],
                    },
                    None,
                    None,
                    false,
                )
                .unwrap();
            assert_eq!(report.outcome, ApplyOutcome::Partial);
            assert_eq!((report.restored, report.required), (0, 1));
            assert_eq!(
                report.steps[0].detail,
                "current value cannot be attributed to this transaction"
            );
            let s = state.lock().unwrap();
            assert_eq!(s.writes.len(), 1);
            assert_eq!(s.values[&gfx_offset(0).field()], gfx_offset(-30));
        }

        // (b) External change between recover() ownership read and second pre-write re-read (after_reads = 2).
        {
            let (_dir, mut svc, state) = make_service();
            {
                let mut s = state.lock().unwrap();
                s.quantize_floor = false;
                s.external = Some(ExternalTrigger {
                    field: gfx_offset(0).field(),
                    after_reads: 2,
                    value: gfx_offset(-30),
                    armed: false,
                    reads: 0,
                });
            }
            let report = svc
                .apply(
                    ApplyParams {
                        device: mock_bdf(),
                        transaction: "t3b-ext".into(),
                        timeout_s: 30,
                        settings: vec![gfx_offset(-10)],
                    },
                    None,
                    None,
                    false,
                )
                .unwrap();
            assert_eq!(report.outcome, ApplyOutcome::Unknown);
            assert_eq!((report.restored, report.required), (0, 1));
            assert!(
                report.steps[0]
                    .detail
                    .contains("external change before rollback"),
                "detail={}",
                report.steps[0].detail
            );
            let s = state.lock().unwrap();
            assert_eq!(s.writes.len(), 1);
            assert_eq!(s.values[&gfx_offset(0).field()], gfx_offset(-30));
        }
    }

    // T4: Uncertain ACK (Timeout => p.accepted == None) with unmatched readback refuses ownership.
    #[test]
    fn uncertain_ack_with_unmatched_readback_refuses_ownership() {
        let (_dir, mut svc, state) = make_service();
        {
            let mut s = state.lock().unwrap();
            s.quantize_floor = false;
            s.next_write_error = Some(IsgError::new(ErrorKind::Timeout, "driver ack lost"));
        }
        let report = svc
            .apply(
                ApplyParams {
                    device: mock_bdf(),
                    transaction: "t4-timeout".into(),
                    timeout_s: 30,
                    settings: vec![gfx_offset(-10)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Partial);
        assert_eq!((report.restored, report.required), (0, 1));
        assert_eq!(
            report.steps[0].detail,
            "current value cannot be attributed to this transaction"
        );
        let s = state.lock().unwrap();
        assert_eq!(s.writes.len(), 1);
        assert_eq!(s.values[&gfx_offset(0).field()], gfx_offset(-15));
    }

    // T5: Out-of-bounds readback (-999 MHz) refuses quantized ownership attribution.
    #[test]
    fn out_of_bounds_quantized_readback_refuses_ownership() {
        let (_dir, mut svc, state) = make_service();
        state
            .lock()
            .unwrap()
            .next_write_override
            .insert(gfx_offset(0).field(), gfx_offset(-999));
        let report = svc
            .apply(
                ApplyParams {
                    device: mock_bdf(),
                    transaction: "t5-oob".into(),
                    timeout_s: 30,
                    settings: vec![gfx_offset(-10)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Partial);
        assert_eq!((report.restored, report.required), (0, 1));
        assert_eq!(
            report.steps[0].detail,
            "current value cannot be attributed to this transaction"
        );
        let s = state.lock().unwrap();
        assert_eq!(s.writes.len(), 1);
        assert_eq!(s.values[&gfx_offset(0).field()], gfx_offset(-999));
    }

    // T6: Cross-boot quantized readback (boot-1 -> boot-2) refuses attribution.
    #[test]
    fn cross_boot_quantized_readback_refuses_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let (_, state) = QuantizingMockGpu::new();
        let bdf = mock_bdf();
        let trial = {
            let svc = open_mock_service(dir.path(), Arc::clone(&state), "boot-1");
            let cap = svc.cap(&bdf).unwrap();
            let trial = Trial {
                identity: cap.identity,
                transaction: "t6-cross-boot".into(),
                boot_id: "boot-1".into(),
                deadline_ns: svc.now().unwrap() + 30_000_000_000,
                before: vec![gfx_offset(0)],
                requested: vec![gfx_offset(-10)],
                phase: TrialPhase::Pending,
                profile: None,
                optional_clock_cap: None,
            };
            svc.store.begin_trial_with_timeout(&trial, 30).unwrap();
            svc.store
                .record_attempt(&bdf, &trial.transaction, &gfx_offset(-10))
                .unwrap();
            svc.store
                .record_step_result(
                    &bdf,
                    &trial.transaction,
                    &gfx_offset(0).field(),
                    Some(true),
                    Some(&gfx_offset(-15)),
                )
                .unwrap();
            state
                .lock()
                .unwrap()
                .values
                .insert(gfx_offset(0).field(), gfx_offset(-15));
            trial
        };

        let mut svc2 = open_mock_service(dir.path(), Arc::clone(&state), "boot-2");
        let report = svc2.recover(&trial, "post-reboot recovery").unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Partial);
        assert_eq!((report.restored, report.required), (0, 1));
        assert_eq!(
            report.steps[0].detail,
            "current value cannot be attributed to this transaction"
        );
        let s = state.lock().unwrap();
        assert!(s.writes.is_empty());
        assert_eq!(s.values[&gfx_offset(0).field()], gfx_offset(-15));
    }

    // T7: Enforced power limit and tightened protection ceiling block quantized restore.
    #[test]
    fn power_ceiling_and_enforced_limit_block_quantized_restore() {
        // (a) Tighter enforced power limit (220_000 < 235_000 < 240_000).
        {
            let (_dir, mut svc, state) = make_service();
            {
                let mut s = state.lock().unwrap();
                s.power_step_mw = Some(5_000);
                s.quantize_floor = true;
                s.enforced_power_mw = Some(220_000);
            }
            let report = svc
                .apply(
                    ApplyParams {
                        device: mock_bdf(),
                        transaction: "t7a-enforced".into(),
                        timeout_s: 30,
                        settings: vec![Setting::PowerLimit { mw: 239_000 }],
                    },
                    None,
                    None,
                    false,
                )
                .unwrap();
            assert_eq!(report.outcome, ApplyOutcome::Partial);
            assert_eq!((report.restored, report.required), (0, 1));
            assert!(
                report.steps[0]
                    .detail
                    .contains("tighter device power constraint"),
                "detail={}",
                report.steps[0].detail
            );
            let s = state.lock().unwrap();
            assert_eq!(s.writes.len(), 1);
            assert_eq!(
                s.values[&Field::PowerLimit],
                Setting::PowerLimit { mw: 235_000 }
            );
        }

        // (b) Post-trial tightened protection ceiling (230_000 < 240_000).
        {
            let (_dir, mut svc, state) = make_service();
            let bdf = mock_bdf();
            let cap = svc.cap(&bdf).unwrap();
            let trial = Trial {
                identity: cap.identity.clone(),
                transaction: "t7b-ceiling".into(),
                boot_id: svc.boot.clone(),
                deadline_ns: svc.now().unwrap() + 30_000_000_000,
                before: vec![Setting::PowerLimit { mw: 240_000 }],
                requested: vec![Setting::PowerLimit { mw: 239_000 }],
                phase: TrialPhase::Pending,
                profile: None,
                optional_clock_cap: None,
            };
            svc.store.begin_trial_with_timeout(&trial, 30).unwrap();
            svc.store
                .record_attempt(
                    &bdf,
                    &trial.transaction,
                    &Setting::PowerLimit { mw: 239_000 },
                )
                .unwrap();
            svc.store
                .record_step_result(
                    &bdf,
                    &trial.transaction,
                    &Field::PowerLimit,
                    Some(true),
                    Some(&Setting::PowerLimit { mw: 235_000 }),
                )
                .unwrap();
            state
                .lock()
                .unwrap()
                .values
                .insert(Field::PowerLimit, Setting::PowerLimit { mw: 235_000 });
            svc.store
                .tighten_protection(&cap.identity, 230_000)
                .unwrap();

            let report = svc.recover(&trial, "ceiling tightened").unwrap();
            assert_eq!(report.outcome, ApplyOutcome::Partial);
            assert_eq!((report.restored, report.required), (0, 1));
            assert!(
                report.steps[0]
                    .detail
                    .contains("retained protection ceiling"),
                "detail={}",
                report.steps[0].detail
            );
            let s = state.lock().unwrap();
            assert!(s.writes.is_empty());
            assert_eq!(
                s.values[&Field::PowerLimit],
                Setting::PowerLimit { mw: 235_000 }
            );
        }
    }

    // T8: Setting::Fan readback mismatch is explicitly excluded from quantized attribution.
    #[test]
    fn fan_mismatch_excluded_from_quantized_attribution() {
        let (_dir, mut svc, state) = make_service();
        let bdf = mock_bdf();
        let cap = svc.cap(&bdf).unwrap();
        let baseline = Setting::Fan {
            index: 0,
            percent: None,
        };
        let requested = Setting::Fan {
            index: 0,
            percent: Some(60),
        };
        let actual = Setting::Fan {
            index: 0,
            percent: Some(58),
        };
        assert!(!isg_nvml_hal::plausible_quantized_change(
            &cap, &baseline, &requested, &actual
        ));
        state
            .lock()
            .unwrap()
            .next_write_override
            .insert(Field::Fan { index: 0 }, actual.clone());

        let report = svc
            .apply(
                ApplyParams {
                    device: bdf,
                    transaction: "t8-fan".into(),
                    timeout_s: 30,
                    settings: vec![requested],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Partial);
        assert_eq!((report.restored, report.required), (0, 1));
        assert_eq!(
            report.steps[0].detail,
            "current value cannot be attributed to this transaction"
        );
        let s = state.lock().unwrap();
        assert_eq!(s.writes.len(), 1);
        assert_eq!(s.values[&Field::Fan { index: 0 }], actual);
    }

    // T9: Same-boot service restart reconcile() recovers a persisted quantized write.
    #[test]
    fn reconcile_after_restart_recovers_quantized_write_same_boot() {
        let dir = tempfile::tempdir().unwrap();
        let (_, state) = QuantizingMockGpu::new();
        let bdf = mock_bdf();
        {
            let svc = open_mock_service(dir.path(), Arc::clone(&state), "boot-same");
            let cap = svc.cap(&bdf).unwrap();
            let trial = Trial {
                identity: cap.identity,
                transaction: "t9-restart".into(),
                boot_id: "boot-same".into(),
                deadline_ns: svc.now().unwrap() + 30_000_000_000,
                before: vec![gfx_offset(0)],
                requested: vec![gfx_offset(-10)],
                phase: TrialPhase::Pending,
                profile: None,
                optional_clock_cap: None,
            };
            svc.store.begin_trial_with_timeout(&trial, 30).unwrap();
            svc.store
                .record_attempt(&bdf, &trial.transaction, &gfx_offset(-10))
                .unwrap();
            svc.store
                .record_step_result(
                    &bdf,
                    &trial.transaction,
                    &gfx_offset(0).field(),
                    Some(true),
                    Some(&gfx_offset(-15)),
                )
                .unwrap();
            state
                .lock()
                .unwrap()
                .values
                .insert(gfx_offset(0).field(), gfx_offset(-15));
        }

        let mut svc2 = open_mock_service(dir.path(), Arc::clone(&state), "boot-same");
        assert!(svc2.reconcile().unwrap());
        assert!(svc2.store.trials().unwrap().is_empty());
        assert_eq!(
            state.lock().unwrap().values[&gfx_offset(0).field()],
            gfx_offset(0)
        );
        let saved = svc2.store.report(&bdf, "t9-restart").unwrap().unwrap();
        assert_eq!(saved.outcome, ApplyOutcome::Restored);
        assert!(saved.steps[0]
            .detail
            .contains("forward_readback=ClockOffset { domain: Graphics, pstate: 0, mhz: -15 }"));
    }

    fn run_real_nvml_child(branch: u32) {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::open(dir.path()).unwrap();
        let gpu = RealGpu::open().unwrap();
        let mut svc = Service::with_test_backend(
            test_opts(dir.path()),
            store,
            Box::new(gpu),
            Some("boot-real-fixture".into()),
        )
        .unwrap();
        let cap = svc.caps[0].clone();
        let bdf = cap.identity.bdf.clone();
        assert_eq!(cap.power.as_ref().unwrap().step_mw, None);
        assert!(cap.offsets.iter().all(|o| o.step_mhz.is_none()));
        let pstate = if branch == 535 {
            isg_nvml_hal::LEGACY_GLOBAL_PSTATE
        } else {
            0
        };
        let gfx = |mhz| Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate,
            mhz,
        };
        // Drain the synthetic NVML fixture's one-shot startup XID 31 event before trials.
        svc.poll().unwrap();

        // Non-aligned 5 W floor power write rolls back cleanly to 240_000 mW.
        let r_power = svc
            .apply(
                ApplyParams {
                    device: bdf.clone(),
                    transaction: "real-quant-power".into(),
                    timeout_s: 30,
                    settings: vec![Setting::PowerLimit { mw: 239_000 }],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(r_power.outcome, ApplyOutcome::Restored);
        assert_eq!((r_power.restored, r_power.required), (1, 1));
        assert!(r_power.steps[0]
            .detail
            .contains("forward_readback=PowerLimit { mw: 235000 }"));
        assert_eq!(
            svc.gpu().unwrap().read(&bdf, &Field::PowerLimit).unwrap(),
            Setting::PowerLimit { mw: 240_000 }
        );
        assert!(svc.store.trials().unwrap().is_empty());

        // Non-aligned 15 MHz floor clock write rolls back cleanly to 0 MHz.
        let r_clock = svc
            .apply(
                ApplyParams {
                    device: bdf.clone(),
                    transaction: "real-quant-clock".into(),
                    timeout_s: 30,
                    settings: vec![gfx(-1)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(r_clock.outcome, ApplyOutcome::Restored);
        assert_eq!((r_clock.restored, r_clock.required), (1, 1));
        let expected_readback = format!("forward_readback={:?}", gfx(-15));
        assert!(
            r_clock.steps[0].detail.contains(&expected_readback),
            "branch {branch}: expected {expected_readback} in {}",
            r_clock.steps[0].detail
        );
        assert_eq!(
            svc.gpu().unwrap().read(&bdf, &gfx(0).field()).unwrap(),
            gfx(0)
        );
        assert!(svc.store.trials().unwrap().is_empty());

        // Aligned power + clock write applies and confirms cleanly.
        let r_aligned = svc
            .apply(
                ApplyParams {
                    device: bdf.clone(),
                    transaction: "real-aligned".into(),
                    timeout_s: 30,
                    settings: vec![Setting::PowerLimit { mw: 235_000 }, gfx(-15)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(r_aligned.outcome, ApplyOutcome::Applied);
        assert!(r_aligned.pending_confirmation);
        svc.confirm(ConfirmParams {
            device: bdf.clone(),
            transaction: "real-aligned".into(),
        })
        .unwrap();

        let r_reset = svc
            .apply(
                ApplyParams {
                    device: bdf.clone(),
                    transaction: "real-reset".into(),
                    timeout_s: 30,
                    settings: vec![Setting::PowerLimit { mw: 240_000 }, gfx(0)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(r_reset.outcome, ApplyOutcome::Applied);
        svc.confirm(ConfirmParams {
            device: bdf.clone(),
            transaction: "real-reset".into(),
        })
        .unwrap();

        // External modification after quantized write aborts rollback and preserves external value.
        env::set_var("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ", "-30");
        env::set_var("ISG_FIXTURE_EXTERNAL_AFTER_READS", "1");
        let r_ext = svc
            .apply(
                ApplyParams {
                    device: bdf.clone(),
                    transaction: "real-ext-clock".into(),
                    timeout_s: 30,
                    settings: vec![gfx(-1)],
                },
                None,
                None,
                false,
            )
            .unwrap();
        assert_eq!(r_ext.outcome, ApplyOutcome::Partial);
        assert_eq!((r_ext.restored, r_ext.required), (0, 1));
        assert_eq!(
            svc.gpu().unwrap().read(&bdf, &gfx(0).field()).unwrap(),
            gfx(-30)
        );
        env::remove_var("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ");
        env::remove_var("ISG_FIXTURE_EXTERNAL_AFTER_READS");
    }

    #[test]
    fn real_gpu_quantized_nvml_fixture_rolls_back_via_service() {
        if let Ok(branch) = env::var("ISG_TRIALS_REAL_NVML_CHILD") {
            run_real_nvml_child(branch.parse().unwrap());
            return;
        }
        let sources = tempfile::tempdir().unwrap();
        let source = sources.path().join("public_nvml.c");
        fs::write(
            &source,
            include_bytes!("../../isg-nvml-hal/tests/fixtures/public_nvml.c"),
        )
        .unwrap();
        for branch in [535_u32, 570, 620] {
            let dir = tempfile::tempdir().unwrap();
            let so = dir.path().join("libnvidia-ml.so.1");
            let compile = Command::new("cc")
                .args([
                    "-std=c11",
                    "-shared",
                    "-fPIC",
                    "-O0",
                    "-Wall",
                    "-Wextra",
                    "-DHIDE_MODERN_SETTER=0",
                ])
                .arg(format!("-DBRANCH={branch}"))
                .arg(&source)
                .arg("-o")
                .arg(&so)
                .output()
                .unwrap();
            assert!(
                compile.status.success(),
                "branch {branch}: {}",
                String::from_utf8_lossy(&compile.stderr)
            );
            assert!(
                compile.stderr.is_empty(),
                "branch {branch} unexpected C compiler warnings: {}",
                String::from_utf8_lossy(&compile.stderr)
            );

            let mut cmd = Command::new(env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "trials::tests::real_gpu_quantized_nvml_fixture_rolls_back_via_service",
                "--nocapture",
            ])
            .env("LD_LIBRARY_PATH", dir.path())
            .env("ISG_TRIALS_REAL_NVML_CHILD", branch.to_string())
            .env("ISG_FIXTURE_CLOCK_STEP_MHZ", "15")
            .env("ISG_FIXTURE_POWER_STEP_MW", "5000")
            .env("ISG_FIXTURE_QUANTIZE_MODE", "floor")
            .env("ISG_FIXTURE_ENFORCED_POWER_MW", "240000");
            for key in [
                "ISG_FIXTURE_REPLACED",
                "ISG_FIXTURE_LOST",
                "ISG_FIXTURE_P0_GET_DENIED",
                "ISG_FIXTURE_P0_SET_DENIED",
                "ISG_FIXTURE_READ_ONLY",
                "ISG_FIXTURE_EXTERNAL_POWER_MW",
                "ISG_FIXTURE_EXTERNAL_CLOCK_MHZ",
                "ISG_FIXTURE_EXTERNAL_AFTER_READS",
                "ISG_MOCK_GPU_COUNT",
                "ISG_MOCK_DISABLE_BY_UUID",
            ] {
                cmd.env_remove(key);
            }
            let child = cmd.output().unwrap();
            assert!(
                child.status.success(),
                "real NVML fixture child failed on branch {branch}: {} {}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
        }
    }
}
