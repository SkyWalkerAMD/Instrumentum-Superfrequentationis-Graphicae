pub(crate) mod journal;

use crate::service::{conflict, Service};
use isg_nvml_hal::write_verified;
use isg_protocol::*;
use isg_scanner_engine::{ScanBackend, ScanJob};
use isg_sim::SimScanBackend;
use serde_json::Value;

pub(crate) struct Task {
    engine: ScanJob,
    backend: SimScanBackend<'static>,
    epoch: u64,
}

pub(crate) struct Report {
    identity: DeviceIdentity,
    epoch: u64,
    progress: ScanProgress,
}

fn idle(device: PciBdf) -> ScanProgress {
    ScanProgress {
        device,
        job_id: None,
        phase: ScanPhase::Idle,
        limits: ScanLimits::default(),
        anchor: None,
        voltage_mv: None,
        frequency_mhz: None,
        quantum_mhz: None,
        anchors: Vec::new(),
        confidence_pct: None,
        restored: false,
        reason: None,
        curve: None,
    }
}

impl Service {
    pub(crate) fn scan_capabilities(&self, caps: &mut [DeviceCaps]) {
        for cap in caps {
            cap.capabilities.insert(
                "isg.scanner".into(),
                if self.scanner.is_some() {
                    "simulated"
                } else {
                    "unsupported"
                }
                .into(),
            );
        }
    }

    fn publish_scan(&mut self, identity: DeviceIdentity, epoch: u64, progress: ScanProgress) {
        if self
            .scan_reports
            .get(&identity.bdf)
            .is_some_and(|r| r.progress == progress && r.epoch == epoch)
        {
            return;
        }
        if let Ok(at_mono_ns) = self.now() {
            self.recording.publish(RecordingLine {
                version: 1,
                at_mono_ns,
                event: RecordingEvent::Scanner {
                    progress: Box::new(progress.clone()),
                },
            });
        }
        self.scan_reports.insert(
            identity.bdf.clone(),
            Report {
                identity,
                epoch,
                progress,
            },
        );
    }

    pub(crate) fn scan_status(&mut self, device: &PciBdf) -> IsgResult<ScanProgress> {
        if let Some(row) = self.scan_reports.get(device) {
            let mut progress = row.progress.clone();
            let identity = row.identity.clone();
            if progress.phase == ScanPhase::Completed
                && (row.epoch != self.bus.epoch()
                    || self.paused()
                    || self.bound_now().is_err()
                    || self
                        .gpu()
                        .and_then(|gpu| gpu.verify_identity(&identity))
                        .is_err())
            {
                progress.phase = ScanPhase::Aborted;
                progress.reason = Some("device_binding_changed".into());
                progress.restored = false;
                progress.curve = None;
                progress.confidence_pct = None;
            }
            return Ok(progress);
        }
        if let Some(row) = self.scan_journals.get(device) {
            let mut p = idle(device.clone());
            p.job_id = Some(row.job_id);
            p.limits = row.limits;
            p.phase = ScanPhase::RestoreFailed;
            p.reason = Some("recovery_pending".into());
            return Ok(p);
        }
        self.cap(device)?;
        let mut p = idle(device.clone());
        if self.scanner.is_none() {
            p.reason = Some("unsupported".into());
        }
        Ok(p)
    }

    fn scanner_conflicts(&mut self, cap: &DeviceCaps) -> IsgResult<()> {
        let bdf = &cap.identity.bdf;
        if self.bootguard_status(bdf.clone())?.inhibited {
            return Err(conflict("startup, trial or maintenance inhibits scanning"));
        }
        if self.store.protection_ceiling(bdf)?.is_some() {
            return Err(conflict("Safeguard+ has reserved the power limit"));
        }
        if self
            .store
            .optional_caps()?
            .iter()
            .any(|o| &o.identity.bdf == bdf)
        {
            return Err(conflict("an unconfirmed clock-cap owner is present"));
        }
        for fan in &cap.fans {
            let target = Setting::Fan {
                index: fan.index,
                percent: None,
            };
            let actual = self.gpu()?.read(bdf, &target.field())?;
            if actual != target {
                self.check_fan(cap, &target, &actual)?;
            }
        }
        if let Some(enforced) = self.gpu()?.enforced_power_limit(bdf)? {
            if matches!(self.gpu()?.read(bdf,&Field::PowerLimit)?, Setting::PowerLimit{mw} if enforced < mw)
            {
                return Err(conflict("an external power ceiling is active"));
            }
        }
        Ok(())
    }

    pub(crate) fn scan_start(&mut self, p: ScanStartParams) -> IsgResult<ScanProgress> {
        let cap = self.writable(&p.device)?;
        let scanner = self.scanner.as_ref().ok_or_else(|| {
            IsgError::unsupported(
                "verified per-node writes, readback and an independent load are required",
            )
        })?;
        let mut backend = scanner.for_device(&cap.identity);
        self.scanner_conflicts(&cap)?;
        self.bound_now()?;
        let job_id = crate::os::instance_id().map_err(crate::os::os_error)?;
        let mut limits = backend.device_limits()?;
        if let Some(temp_c) = self.opts.trial_temperature_c {
            limits.max_temp_mc = limits.max_temp_mc.min((temp_c * 1000.0) as u32);
        }
        let engine = ScanJob::start(p.device.clone(), job_id, p.limits, limits, &mut backend)?;
        let progress = engine.progress().clone();
        let guarded_recovery_mw = if self.guards.keys().any(|(device, _)| device == &p.device) {
            Some(self.guard_recovery_ceiling(&cap)?)
        } else {
            None
        };
        let recovery = journal::Recovery {
            identity: cap.identity.clone(),
            boot: self.boot.clone(),
            job_id,
            baseline: engine.baseline().clone(),
            limits: progress.limits,
            guarded_recovery_mw,
            protection_ceiling_mw: None,
            protection_fault: false,
            orphaned: false,
        };
        journal::save(&self.opts.state_dir, &recovery)?;
        let epoch = self.bus.epoch();
        self.scan_journals.insert(p.device.clone(), recovery);
        self.scan_tasks.insert(
            p.device,
            Task {
                engine,
                backend,
                epoch,
            },
        );
        self.publish_scan(cap.identity, epoch, progress.clone());
        self.scan_activity.send_replace(true);
        Ok(progress)
    }

    pub(crate) fn scan_cancel(&mut self, p: ScanJobParams) -> IsgResult<ScanProgress> {
        let prior = self.scan_status(&p.device)?;
        if prior.job_id != Some(p.job_id) {
            return Err(conflict("scan job ID does not match this device"));
        }
        if prior.phase == ScanPhase::Cancelled {
            return Ok(prior);
        }
        let task = self
            .scan_tasks
            .get_mut(&p.device)
            .ok_or_else(|| conflict("scan has already finished"))?;
        let progress = task.engine.cancel().clone();
        let epoch = task.epoch;
        let id = self.scan_journals[&p.device].identity.clone();
        self.publish_scan(id, epoch, progress.clone());
        Ok(progress)
    }

    pub(crate) fn abort_scan(&mut self, device: &PciBdf, reason: &'static str) {
        if let Some(task) = self.scan_tasks.get_mut(device) {
            let progress = task.engine.abort(reason).clone();
            let epoch = task.epoch;
            let id = self.scan_journals[device].identity.clone();
            self.publish_scan(id, epoch, progress);
        }
    }

    fn guard_recovery_ceiling(&mut self, cap: &DeviceCaps) -> IsgResult<u32> {
        let power = cap
            .power
            .as_ref()
            .ok_or_else(|| IsgError::unsupported("no configured power limit"))?;
        let Setting::PowerLimit { mw } = self.gpu()?.read(&cap.identity.bdf, &Field::PowerLimit)?
        else {
            return Err(IsgError::new(
                ErrorKind::Readback,
                "missing configured power limit",
            ));
        };
        isg_safeguard_engine::emergency_limit(power, mw)?
            .ok_or_else(|| conflict("no verifiable Safeguard+ ceiling for scan recovery"))
    }

    pub(crate) fn arm_scan_guard(&mut self, cap: &DeviceCaps) -> IsgResult<()> {
        let device = &cap.identity.bdf;
        if self
            .scan_journals
            .get(device)
            .is_some_and(|row| row.guarded_recovery_mw.is_none())
        {
            let ceiling = self.guard_recovery_ceiling(cap)?;
            let row = self.scan_journals.get_mut(device).unwrap();
            row.guarded_recovery_mw = Some(ceiling);
            if let Err(e) = journal::persist(&self.opts.state_dir, row) {
                row.guarded_recovery_mw = None;
                return Err(e);
            }
        }
        Ok(())
    }

    pub(crate) fn protection_fault(&mut self, device: &PciBdf, error: IsgError) {
        if let Some(row) = self.scan_journals.get_mut(device) {
            row.protection_fault = true;
        }
        self.note(device, error);
    }

    // Keep the observed decision in memory before attempting either independent
    // durable write. Neither storage channel is a prerequisite for a power cut.
    pub(crate) fn latch_protection(&mut self, cap: &DeviceCaps, requested: u32) -> u32 {
        let device = &cap.identity.bdf;
        let stored = self.store.protection_ceiling(device);
        let mut ceiling = match &stored {
            Ok(Some(limit)) => requested.min(*limit),
            Ok(None) => requested,
            Err(e) => {
                self.protection_fault(device, e.clone());
                cap.power
                    .as_ref()
                    .map_or(requested, |p| requested.min(p.min_mw))
            }
        };
        if let Some(row) = self.scan_journals.get_mut(device) {
            if let Some(reserved) = row.protection_ceiling_mw {
                ceiling = ceiling.min(reserved);
            }
            if row.protection_ceiling_mw != Some(ceiling) || row.protection_fault {
                row.protection_ceiling_mw = Some(ceiling);
                if let Err(e) = journal::persist(&self.opts.state_dir, row) {
                    self.protection_fault(device, e);
                }
            }
        }
        if stored.ok().flatten() != Some(ceiling) {
            if let Err(e) = self.store.tighten_protection(&cap.identity, ceiling) {
                self.protection_fault(device, e);
            }
        }
        ceiling
    }

    pub(crate) fn step_scans(&mut self) {
        let devices: Vec<_> = self.scan_tasks.keys().cloned().collect();
        for device in devices {
            self.step_scan(&device);
        }
    }

    fn step_scan(&mut self, device: &PciBdf) {
        if self
            .scan_tasks
            .get(device)
            .is_some_and(|task| task.engine.progress().reason.is_none())
        {
            if let Err(e) = self.refresh_scan_safeguard(device) {
                self.abort_scan(device, "safeguard_unavailable");
                self.note(device, e);
            }
        }
        let Some(mut task) = self.scan_tasks.remove(device) else {
            return;
        };
        let journal = &self.scan_journals[device];
        let identity = journal.identity.clone();
        // A new virtual boot may reuse a generation number. Never restore onto
        // a different clock domain, even when the PCI slot is unchanged.
        let bound = self.boot == journal.boot
            && self.bus.epoch() == task.epoch
            && self.cap(device).is_ok_and(|c| c.identity == identity)
            && self.bound_now().is_ok();
        let mut progress;
        if bound {
            let pending_result = task.engine.progress().reason.is_none();
            if self.paused() && pending_result {
                task.engine.abort("sleep");
            }
            if task.engine.progress().reason.is_none() {
                let limits = task.engine.progress().limits;
                match task.backend.device_limits() {
                    Ok(current)
                        if current.max_temp_mc < limits.max_temp_mc
                            || current.max_power_mw < limits.max_power_mw
                            || current.max_voltage_mv < limits.max_voltage_mv =>
                    {
                        task.engine.abort("device_limits_changed");
                    }
                    Err(_) => {
                        task.engine.abort("device_limits_unavailable");
                    }
                    _ => {}
                }
            }
            progress = task.engine.step(&mut task.backend).clone();
        } else {
            progress = task.engine.progress().clone();
            progress.phase = ScanPhase::RestoreFailed;
            progress.restored = false;
            progress.reason = Some("device_binding_lost".into());
            progress.confidence_pct = None;
            progress.curve = None;
        }
        let epoch = task.epoch;
        if bound && !task.engine.is_terminal() {
            self.scan_tasks.insert(device.clone(), task);
        } else if progress.restored {
            match self.finish_scan_journal(device) {
                Ok(()) => {
                    self.scan_journals.remove(device);
                }
                Err(e) => {
                    self.note(device, e);
                    progress.phase = ScanPhase::RestoreFailed;
                    progress.reason = Some("recovery_pending".into());
                    progress.restored = false;
                    progress.confidence_pct = None;
                    progress.curve = None;
                }
            }
        }
        self.publish_scan(identity, epoch, progress);
        if self.scan_tasks.is_empty() {
            self.scan_activity.send_replace(false);
        }
    }

    fn finish_scan_journal(&mut self, device: &PciBdf) -> IsgResult<()> {
        let row = &self.scan_journals[device];
        let stored = self.store.protection_ceiling(device)?;
        if row.protection_fault
            || row
                .protection_ceiling_mw
                .is_some_and(|limit| stored.is_none_or(|saved| saved > limit))
        {
            return Err(conflict(
                "Safeguard+ recovery awaits durable protection and verified readback",
            ));
        }
        if let Some(limit) = stored {
            let Setting::PowerLimit { mw } = self.gpu()?.read(device, &Field::PowerLimit)? else {
                return Err(IsgError::new(
                    ErrorKind::Readback,
                    "configured power limit missing",
                ));
            };
            if mw > limit {
                return Err(IsgError::new(
                    ErrorKind::Readback,
                    "Safeguard+ ceiling has no matching power readback",
                ));
            }
            if mw < limit {
                let identity = self.scan_journals[device].identity.clone();
                self.store.tighten_protection(&identity, mw)?;
            }
        }
        journal::finish(&self.opts.state_dir, device)
    }

    pub(crate) fn finish_scans(&mut self, reason: &'static str) {
        let devices: Vec<_> = self.scan_tasks.keys().cloned().collect();
        for device in devices {
            self.finish_scan(&device, reason);
        }
    }

    pub(crate) fn finish_scan(&mut self, device: &PciBdf, reason: &'static str) {
        self.abort_scan(device, reason);
        // The recovery phase dispatches the bounded restore and performs a
        // separate verified read. It cannot dispatch another probe or load.
        while self.scan_tasks.contains_key(device) {
            self.step_scan(device);
        }
    }

    pub(crate) fn cleanup_scans(&mut self) -> IsgResult<bool> {
        self.finish_scans("service_interrupted");
        let devices: Vec<_> = self.scan_journals.keys().cloned().collect();
        for bdf in devices {
            // An unsuccessful live restore stays interlocked for independent recovery.
            if self.scan_reports.contains_key(&bdf) {
                continue;
            }
            let _ = self.recover_scan(&bdf);
        }
        Ok(self.scan_journals.is_empty())
    }

    pub(crate) fn recover_scan(&mut self, device: &PciBdf) -> IsgResult<()> {
        let Some(row) = self.scan_journals.get(device) else {
            return Ok(());
        };
        if self.scan_tasks.contains_key(device) {
            return Err(conflict("scanner still owns the device"));
        }
        let bdf = device.clone();
        let id = row.identity.clone();
        let mut p = idle(bdf.clone());
        p.job_id = Some(row.job_id);
        p.limits = row.limits;
        let baseline = row.baseline.clone();
        let boot = row.boot.clone();
        let decision = row.protection_ceiling_mw;
        let fallback = row.orphaned.then_some(row.guarded_recovery_mw).flatten();
        let orphaned = row.orphaned;
        let mut reason = "interrupted_recovered";
        let result = (|| {
            if self.boot != boot || self.cap(&bdf)?.identity != id || self.bound_now().is_err() {
                return Err(conflict(
                    "scan recovery is awaiting its original device and boot",
                ));
            }
            let cap = self.cap(&bdf)?;
            self.gpu()?.verify_identity(&id)?;
            let stored = self.store.protection_ceiling(&bdf);
            if let Err(e) = &stored {
                self.protection_fault(&bdf, e.clone());
            }
            let recorded = decision
                .into_iter()
                .chain(stored.as_ref().ok().copied().flatten())
                .min();
            // Legacy scan files predate the independent ceiling fields. Their
            // same-identity guard policy still supplies a conservative bound.
            let protected = match recorded.or(fallback) {
                None if orphaned && self.guards.keys().any(|(gpu, _)| gpu == &bdf) => {
                    Some(self.guard_recovery_ceiling(&cap)?)
                }
                value => value,
            };
            if let Some(limit) = protected {
                self.restore_scan_power(&cap, limit)?;
                reason = if recorded.is_none() {
                    "interrupted_guard_policy_recovered"
                } else {
                    "interrupted_clamp_recovered"
                };
            }
            let _ = stored?;
            let mut backend = self
                .scanner
                .as_ref()
                .ok_or_else(|| IsgError::unsupported("scan recovery adapter unavailable"))?
                .for_device(&id);
            if backend.baseline()? != baseline {
                if self.store.maintenance(&bdf)? {
                    return Err(conflict(
                        "scan recovery is waiting for read-only maintenance to end",
                    ));
                }
                backend.restore(&baseline)?;
                if backend.baseline()? != baseline {
                    return Err(IsgError::new(
                        ErrorKind::Readback,
                        "scan baseline recovery mismatch",
                    ));
                }
            }
            Ok(())
        })();
        let result = result.and_then(|()| self.finish_scan_journal(&bdf));
        match &result {
            Ok(()) => {
                self.scan_journals.remove(&bdf);
                p.phase = ScanPhase::Aborted;
                p.restored = true;
                p.reason = Some(reason.into());
            }
            Err(e) => {
                self.note(&bdf, e.clone());
                p.phase = ScanPhase::RestoreFailed;
                p.reason = Some("recovery_pending".into());
            }
        }
        self.publish_scan(id, self.bus.epoch(), p);
        result
    }

    fn restore_scan_power(&mut self, cap: &DeviceCaps, ceiling: u32) -> IsgResult<()> {
        let device = &cap.identity.bdf;
        let Setting::PowerLimit { mw: current } = self.gpu()?.read(device, &Field::PowerLimit)?
        else {
            return Err(IsgError::new(
                ErrorKind::Readback,
                "configured power limit missing",
            ));
        };
        // Recovery may be retried explicitly after a storage or readback fault.
        self.scan_journals.get_mut(device).unwrap().protection_fault = false;
        let limit = self.latch_protection(cap, ceiling.min(current));
        if current > limit {
            self.safety_writable(device)?;
            let Setting::PowerLimit { mw: now } = self.gpu()?.read(device, &Field::PowerLimit)?
            else {
                return Err(IsgError::new(
                    ErrorKind::Readback,
                    "configured power limit missing",
                ));
            };
            let attainable = cap
                .power
                .as_ref()
                .map_or(limit, |power| limit.max(power.min_mw));
            if now <= limit {
                self.latch_protection(cap, now);
            } else if now > attainable {
                self.gpu()?.set_context("safeguard-recovery");
                let (error, readback, _) = write_verified(
                    self.gpu()?,
                    device,
                    cap,
                    &Setting::PowerLimit { mw: attainable },
                );
                if let Some(e) = error {
                    return Err(e);
                }
                if !matches!(readback, Some(Setting::PowerLimit { mw }) if mw <= attainable) {
                    return Err(IsgError::new(
                        ErrorKind::Readback,
                        "unverified Safeguard+ recovery cap",
                    ));
                }
            }
            if now > limit && attainable > limit {
                return Err(conflict("the recorded power ceiling is below the current hardware minimum; recovery remains pending"));
            }
        }
        Ok(())
    }

    pub(crate) fn scan_apply(&mut self, p: ScanApplyParams) -> IsgResult<Value> {
        let cap = self.writable(&p.device)?;
        let row = self
            .scan_reports
            .get(&p.device)
            .ok_or_else(|| conflict("no scan result for this device"))?;
        if row.identity != cap.identity
            || row.epoch != self.bus.epoch()
            || row.progress.job_id != Some(p.job_id)
            || row.progress.phase != ScanPhase::Completed
            || !row.progress.restored
        {
            return Err(conflict(
                "scan result does not match a restored job on the current device",
            ));
        }
        let curve = row
            .progress
            .curve
            .clone()
            .ok_or_else(|| conflict("scan has no verified candidate"))?;
        let new_trial = self.store.transaction(&p.device, &p.transaction)?.is_none();
        if new_trial {
            self.scanner_conflicts(&cap)?;
        }
        let mut reversible = cap;
        let scanner = self
            .scanner
            .as_ref()
            .ok_or_else(|| IsgError::unsupported("scan backend unavailable"))?;
        let baseline = scanner.for_device(&reversible.identity).baseline()?;
        let pstate =
            reversible.resolve_offset_pstate(ClockDomain::Graphics, automatic_clock_pstate())?;
        if new_trial {
            // The ordinary V/F transaction can restore one graphics offset. A
            // pre-existing per-node table needs its own restoration mechanism.
            let field = Field::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate,
            };
            let current = self.gpu()?.read(&p.device, &field)?;
            if !matches!(current,Setting::ClockOffset{mhz,..} if baseline.curve.points.iter().all(|v| v.offset_mhz == f64::from(mhz)))
            {
                return Err(conflict(
                    "the existing per-node curve cannot be restored by a domain-offset trial",
                ));
            }
        }
        let clock_reversible = reversible.locked_clock_readback
            && match self.gpu()?.read(&p.device, &Field::LockedClocks) {
                Ok(Setting::LockedClocks { range: None }) => baseline.curve.lock == VfLock::None,
                Ok(Setting::LockedClocks { range: Some(range) }) => {
                    matches!(baseline.curve.lock,VfLock::Frequency{mhz} if u32::try_from(mhz) == Ok(range.max_mhz))
                }
                _ => false,
            };
        let omit_clock = !clock_reversible && reversible.locked_clocks.is_some();
        if omit_clock {
            reversible.locked_clocks = None;
        }
        let mut plan = isg_vf_engine::approximate(&curve, &reversible, pstate)?;
        if omit_clock {
            plan.limitations.push("The scanner trial uses the graphics offset alone because the configured clock policy has no exact restoration readback.".into());
        }
        self.apply_vf_plan(p.device, p.transaction, plan, None)
    }
}
