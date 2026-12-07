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
                        // A read known to have disagreed with the requested policy is not ownership evidence.
                        matches_readback(cap, &step.requested, actual) && current == *actual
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
