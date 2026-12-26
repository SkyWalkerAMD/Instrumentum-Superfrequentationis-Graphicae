use crate::service::{conflict, same_card, GuardControl, Service};
use isg_config::ClockCapOwner;
use isg_nvml_hal::write_verified;
use isg_protocol::*;
use isg_safeguard_engine::{watchdog_action, Safeguard, WatchdogAction, WatchdogEvent};
use serde_json::{json, Value};

impl Service {
    pub(crate) fn load_policies(&mut self) -> IsgResult<()> {
        self.guards.clear();
        let cards: Vec<_> = self.caps.iter().map(|c| c.identity.bdf.clone()).collect();
        for bdf in cards {
            self.load_card_policies(&bdf)?;
        }
        Ok(())
    }

    fn load_card_policies(&mut self, bdf: &PciBdf) -> IsgResult<()> {
        if self.blocked.contains_key(bdf) {
            return Ok(());
        }
        for policy in self.store.safeguard_policies(bdf)? {
            let engine = Safeguard::new(policy.clone())?;
            self.guards.insert(
                (bdf.clone(), policy.connector.clone()),
                GuardControl {
                    policy,
                    engine,
                    last_action: None,
                },
            );
        }
        Ok(())
    }

    fn replay_startup(&mut self, cap: &DeviceCaps) -> IsgResult<()> {
        let bdf = &cap.identity.bdf;
        if self.store.maintenance(bdf)? || self.trial_for(bdf)?.is_some() {
            return Ok(());
        }
        let Some(name) = self.store.startup(bdf)? else {
            return Ok(());
        };
        if !self.store.confirmed_profile(bdf, &name)? {
            return Err(conflict("startup profile is disabled or not confirmed"));
        }
        let p = self.store.get_profile(bdf, &name)?;
        if p.uuid != cap.identity.uuid {
            return Err(conflict(
                "startup profile belongs to another physical device",
            ));
        }
        let transaction = format!(
            "startup-{:x}",
            crate::os::instance_id().map_err(crate::os::os_error)?
        );
        let r = self.apply(
            ApplyParams {
                device: bdf.clone(),
                settings: p.settings,
                transaction,
                timeout_s: trial_seconds(),
            },
            Some(name),
            None,
            true,
        )?;
        if r.outcome != ApplyOutcome::Applied {
            return Err(conflict(
                "startup trial did not apply; see transaction diagnostics",
            ));
        }
        Ok(())
    }

    pub(crate) fn activate(&mut self) -> IsgResult<()> {
        self.load_policies()?;
        self.cleanup()?;
        for c in self.caps.clone() {
            if let Err(e) = self.replay_startup(&c) {
                self.note(&c.identity.bdf, e);
            }
        }
        self.poll()
    }

    pub(crate) fn cleanup(&mut self) -> IsgResult<bool> {
        // Restore persisted safety ownership while the unprivileged workers stop.
        self.gpu04.stress.request_stop_all();
        let scan_complete = self.cleanup_scans()?;
        let mut complete = self.reconcile()? && scan_complete;
        for owner in self.store.optional_caps()? {
            if self
                .trial_for(&owner.identity.bdf)?
                .is_some_and(|t| t.transaction == owner.transaction)
            {
                continue;
            }
            if let Err(e) = self.release_clock(&owner) {
                self.note(&owner.identity.bdf, e);
                complete = false;
            }
        }
        self.gpu04.stress.stop_all()?;
        Ok(complete)
    }

    fn release_clock(&mut self, owner: &ClockCapOwner) -> IsgResult<()> {
        let bdf = &owner.identity.bdf;
        let cap = self.device_write_access(bdf)?;
        if !same_card(&cap.identity, &owner.identity) {
            return Err(conflict("clock cap belongs to another GPU"));
        }
        let read = self.gpu()?.read(bdf, &Field::LockedClocks).ok();
        let default = Setting::LockedClocks { range: None };
        if read.as_ref() == Some(&default) {
            return self
                .store
                .finish_clock_reset(owner, owner.reset_accepted, read.as_ref());
        }
        if let Some(ref actual) = read {
            if actual
                != &(Setting::LockedClocks {
                    range: Some(owner.range.clone()),
                })
            {
                return Err(conflict(
                    "external clock policy changed; ownership retained for inspection",
                ));
            }
        } else if cap.locked_clock_readback
            || (!self.opts.sim && !self.opts.exclusive_device.contains(bdf))
        {
            return Err(conflict(
                "clock policy cannot be attributed to this controller",
            ));
        }
        if !self.store.claim_clock_reset(owner)? {
            return Err(conflict(
                "default clock reset already claimed; awaiting verification",
            ));
        }
        self.gpu()?.verify_identity(&cap.identity)?;
        self.gpu()?
            .set_context(&format!("{}:clock-release", owner.transaction));
        let err = self.gpu()?.write(bdf, &default).err();
        let observed = self.gpu()?.read(bdf, &Field::LockedClocks).ok();
        self.store.finish_clock_reset(
            owner,
            if err.is_none() { Some(true) } else { None },
            observed.as_ref(),
        )?;
        if observed.as_ref() == Some(&default) {
            return Ok(());
        }
        Err(err.unwrap_or_else(|| {
            IsgError::new(
                ErrorKind::Readback,
                "default clock reset accepted; exact policy remains unverified",
            )
        }))
    }

    fn collect_psu(&mut self, bdf: &PciBdf, now: u64) -> IsgResult<()> {
        let mut names: std::collections::BTreeSet<_> = self
            .guards
            .keys()
            .chain(self.psu_frames.keys())
            .filter(|(gpu, _)| gpu == bdf)
            .map(|(_, name)| name.clone())
            .collect();
        for r in self.prior_readings.get(bdf).into_iter().flatten() {
            if r.key.metric == "firmware_alarm" && r.key.unit == "bool" {
                names.insert(r.key.channel_id.clone());
            }
        }
        let mut first = None;
        if names.is_empty() {
            first = self.gpu()?.psu(bdf, now)?;
            if let Some(frame) = &first {
                names.insert(frame.connector.clone());
            }
        }
        for name in names {
            let key = (bdf.clone(), name.clone());
            let result = match first.take() {
                Some(frame) => Ok(Some(frame)),
                None => self.gpu()?.psu_for(bdf, &name, now),
            };
            let before = self
                .psu_frames
                .get(&key)
                .and_then(|f| (!f.alarm_stale).then_some(f.firmware_alarm).flatten());
            match result {
                Ok(Some(frame)) if frame.connector == name => {
                    let alarm = (!frame.alarm_stale)
                        .then_some(frame.firmware_alarm)
                        .flatten();
                    self.psu_frames.insert(key, frame);
                    if alarm != before && (alarm == Some(true) || before == Some(true)) {
                        let message = match alarm {
                            Some(true) => "Firmware alarm asserted.",
                            Some(false) => "Firmware alarm cleared.",
                            None => "Firmware alarm reading became unavailable.",
                        };
                        self.guard_event(bdf, &name, now, None, message.into());
                    }
                }
                Err(e) => {
                    if let Some(guard) = self.guards.get_mut(&key) {
                        guard.engine.disconnect();
                    }
                    if let Some(old) = self.psu_frames.get_mut(&key) {
                        let fresh = !old.currents_stale || !old.alarm_stale;
                        old.currents_stale = true;
                        old.alarm_stale = true;
                        if fresh {
                            self.guard_event(
                                bdf,
                                &name,
                                now,
                                None,
                                format!("Connector read failed: {e}"),
                            );
                        }
                    }
                    self.note(bdf, e);
                }
                Ok(_) => {
                    if self.psu_frames.remove(&key).is_some() {
                        self.guard_event(bdf, &name, now, None, "Connector binding lost.".into());
                    }
                }
            }
        }
        Ok(())
    }

    fn invalidate_psu(&mut self, bdf: &PciBdf) {
        for ((device, _), f) in &mut self.psu_frames {
            if device == bdf {
                f.currents_stale = true;
                f.alarm_stale = true;
            }
        }
        for ((device, _), g) in &mut self.guards {
            if device == bdf {
                g.engine.disconnect();
            }
        }
    }

    pub(crate) fn refresh_scan_safeguard(&mut self, bdf: &PciBdf) -> IsgResult<()> {
        if self.paused() || !self.guards.keys().any(|(card, _)| card == bdf) {
            return Ok(());
        }
        // A simulated load may advance the equipment clock before the next
        // periodic poll. Evaluate the connector before dispatching another probe.
        let now = self.bound_now()?;
        if self.guards.iter().any(|((card, _), guard)| {
            card == bdf && guard.engine.status().evaluated_at_ns != Some(now)
        }) {
            let cap = self.cap(bdf)?;
            self.collect_psu(bdf, now)?;
            self.protection(&cap)?;
        }
        Ok(())
    }

    fn protection(&mut self, cap: &DeviceCaps) -> IsgResult<()> {
        let bdf = &cap.identity.bdf;
        let Some(bounds) = &cap.power else {
            return Ok(());
        };
        let keys: Vec<_> = self
            .guards
            .keys()
            .filter(|(b, _)| b == bdf)
            .cloned()
            .collect();
        for key in keys {
            let Some(frame) = self.psu_frames.get(&key).cloned() else {
                self.guards.get_mut(&key).unwrap().engine.disconnect();
                continue;
            };
            let current = match self.gpu()?.read(bdf, &Field::PowerLimit)? {
                Setting::PowerLimit { mw } => mw,
                _ => {
                    return Err(IsgError::new(
                        ErrorKind::Readback,
                        "configured power field missing",
                    ))
                }
            };
            let evaluated = self.now()?;
            let guard = self.guards.get_mut(&key).unwrap();
            let before = guard.engine.status().state;
            let target = guard.engine.observe(&frame, evaluated, bounds, current)?;
            let after = guard.engine.status_at(evaluated).state;
            let protected = guard.engine.protected_limit_mw();
            let ceiling = protected.map(|limit| {
                self.abort_scan(bdf, "safeguard");
                self.latch_protection(cap, limit.min(current))
            });
            if after != before {
                let verified = ceiling.filter(|limit| target.is_none() && current <= *limit);
                self.guard_event(bdf, &key.1, evaluated, verified, format!("Protection state changed from {before:?} to {after:?}. Configured power was {current} mW."));
            }
            if let Some(request) = target {
                let mw = request.min(ceiling.unwrap_or(request));
                let action = (|| -> IsgResult<u32> {
                    self.safety_writable(bdf)?;
                    // Preserve a stricter limit that appeared during this observation.
                    match self.gpu()?.read(bdf, &Field::PowerLimit)? {
                        Setting::PowerLimit { mw: seen } if seen <= mw => {
                            self.latch_protection(cap, seen);
                            return Ok(seen);
                        }
                        Setting::PowerLimit { .. } => (),
                        _ => return Err(IsgError::new(ErrorKind::Readback, "wrong power setting")),
                    }
                    let prepare_now = self.now()?;
                    if self.paused()
                        || self.guards[&key].engine.status_at(prepare_now).state
                            == isg_safeguard_engine::AlarmState::Unknown
                    {
                        return Err(IsgError::new(
                            ErrorKind::Stale,
                            "PSU protection observation no longer valid at dispatch",
                        ));
                    }
                    self.gpu()?.set_context("safeguard");
                    let (err, read, verified) =
                        write_verified(self.gpu()?, bdf, cap, &Setting::PowerLimit { mw });
                    if let Some(Setting::PowerLimit { mw }) = read {
                        if verified {
                            return Ok(mw);
                        }
                        if err.is_none() {
                            return Ok(mw);
                        }
                    }
                    Err(err.unwrap_or_else(|| {
                        IsgError::new(ErrorKind::Readback, "emergency cap readback failed")
                    }))
                })();
                let measured = action.as_ref().ok().copied();
                if let Some(lower) = measured.filter(|seen| *seen < mw) {
                    self.latch_protection(cap, lower);
                }
                let action = action.and_then(|seen| {
                    if seen <= mw {
                        Ok(seen)
                    } else {
                        Err(IsgError::new(
                            ErrorKind::Readback,
                            "emergency power readback exceeds the protected limit",
                        ))
                    }
                });
                if let Err(e) = &action {
                    self.protection_fault(bdf, e.clone());
                }
                let record = json!({"requested_mw":mw,"configured_mw":measured,"error":action.as_ref().err()});
                let observed = match &action {
                    Ok(readback) => format!("configured readback {readback} mW"),
                    Err(error) => format!("verification failed: {error}"),
                };
                let at = self.now().unwrap_or(evaluated);
                self.guard_event(bdf, &key.1, at, action.as_ref().ok().copied(), format!("Emergency power limit: previous {current} mW, requested {mw} mW, {observed}."));
                let guard = self.guards.get_mut(&key).unwrap();
                guard.last_action = Some(record);
                if let Err(e) = guard.engine.complete_write(request, action) {
                    self.note(bdf, e);
                }
            }
        }
        Ok(())
    }

    fn sample_device(
        &mut self,
        cap: &DeviceCaps,
        now: u64,
        trial: Option<&Trial>,
    ) -> IsgResult<()> {
        let bdf = &cap.identity.bdf;
        let epoch = self.bus.epoch();
        let readings = match self.gpu()?.readings(bdf, epoch, now) {
            Ok(items) => items,
            Err(e) => {
                self.invalidate_psu(bdf);
                let failed_at = self.now().unwrap_or(now);
                for mut r in self.prior_readings.get(bdf).cloned().unwrap_or_default() {
                    r.value = None;
                    r.status = SampleStatus::Unavailable;
                    r.sample_seq = None;
                    r.collected_at_mono_ns = None;
                    r.time_basis = TimeBasis::Unknown;
                    let _ = self.bus.ingest(r, failed_at);
                }
                if e.kind == ErrorKind::DeviceLost {
                    self.abort_scan(bdf, "device_lost");
                    if let Some(t) = trial {
                        self.recover(t, "device lost during sampling")?;
                    }
                }
                return Err(e);
            }
        };
        let now = self.now()?;
        let mut temp = None;
        let mut abort = None;
        let rejected = self.bind_sources(bdf, &readings)?;
        for r in &readings {
            if rejected.contains(&(r.key.provider.clone(), r.key.device_id.clone())) {
                continue;
            }
            if let Err(e) = self.bus.ingest(r.clone(), now) {
                self.note(bdf, e);
            }
        }
        for r in &readings {
            if r.bus_epoch != epoch
                || r.status != SampleStatus::Ok
                || r.time_basis == TimeBasis::Unknown
            {
                continue;
            }
            if rejected.contains(&(r.key.provider.clone(), r.key.device_id.clone())) {
                continue;
            }
            if !(r.key.device_id == cap.identity.uuid || r.key.device_id == bdf.as_str()) {
                continue;
            }
            if self.bus.fresh_for_control(&r.key, now).is_none_or(|s| {
                s.sample_seq != r.sample_seq
                    || s.provider_epoch != r.provider_epoch
                    || s.value != r.value
            }) {
                continue;
            }
            let event = match (
                r.key.metric.as_str(),
                r.key.unit.as_str(),
                r.key.channel_id.as_str(),
            ) {
                ("gpu_temperature", "C", "gpu") => {
                    temp = Some(r.key.clone());
                    self.opts
                        .trial_temperature_c
                        .or(self.opts.sim.then_some(88.0))
                        .or_else(|| {
                            let key = StreamKey {
                                metric: "slowdown_temperature".into(),
                                ..r.key.clone()
                            };
                            self.bus
                                .fresh_for_control(&key, now)
                                .and_then(|s| s.value)
                                .filter(|v| *v > 0.0)
                        })
                        .map(|limit_c| WatchdogEvent::CoreTemperature {
                            identity: &cap.identity,
                            bus_epoch: epoch,
                            reading: r,
                            limit_c,
                        })
                }
                ("xid", "code", "gpu") => {
                    if let Some(seq) = r.sample_seq {
                        let fresh = (r.provider_epoch.clone(), seq);
                        if self.last_xid.get(bdf) == Some(&fresh) {
                            continue;
                        }
                        self.last_xid.insert(bdf.clone(), fresh);
                    }
                    Some(WatchdogEvent::Xid {
                        identity: &cap.identity,
                        bus_epoch: epoch,
                        reading: r,
                        abort_codes: &self.opts.abort_xid,
                    })
                }
                _ => None,
            };
            if let (Some(t), Some(e)) = (trial, event) {
                if let WatchdogAction::Withdraw(reason) = watchdog_action(t, now, e) {
                    abort = Some(format!("{reason:?}"));
                }
            }
            if r.key.metric == "xid"
                && r.key.unit == "code"
                && r.key.channel_id == "gpu"
                && r.value
                    .is_some_and(|v| self.opts.abort_xid.iter().any(|id| v == f64::from(*id)))
            {
                self.abort_scan(bdf, "driver_reset");
            }
        }
        self.prior_readings.insert(bdf.clone(), readings);
        // The redirection of power must happen before withdrawing a candidate.
        if let Err(e) = self.collect_psu(bdf, now) {
            self.invalidate_psu(bdf);
            self.note(bdf, e);
        }
        if !self.store.maintenance(bdf)? {
            if let Err(e) = self.protection(cap) {
                self.note(bdf, e);
            }
        }
        if let (Some(t), Some(reason)) = (trial, abort) {
            self.recover(t, &reason)?;
        }
        if let Some(source) = temp
            .filter(|_| self.scan_tasks.contains_key(bdf) || !self.scan_journals.contains_key(bdf))
        {
            let keys: Vec<_> = self
                .fans
                .keys()
                .filter(|(b, _)| b == bdf)
                .cloned()
                .collect();
            for key in keys {
                let use_time = self.now()?;
                let Some(temp) = self
                    .bus
                    .fresh_for_control(&source, use_time)
                    .and_then(|sample| sample.value)
                else {
                    break;
                };
                if trial.is_some_and(|t| {
                    t.requested
                        .iter()
                        .any(|s| s.field() == (Field::Fan { index: key.1 }))
                }) {
                    continue;
                }
                let mut controller = self.fans[&key].controller.clone();
                let next = controller.tick(temp, use_time, false)?;
                if let Some(target) = next {
                    let mut dispatched = false;
                    let result = self.fan_write(cap, &target, Some(&source), &mut dispatched);
                    if dispatched || result.is_ok() {
                        self.fans.get_mut(&key).unwrap().controller = controller;
                    }
                    if let Err(e) = result {
                        if e.kind == ErrorKind::Conflict {
                            self.abort_scan(bdf, "external_fan_control");
                            self.fans.remove(&key);
                        }
                        self.note(bdf, e);
                    }
                } else {
                    self.fans.get_mut(&key).unwrap().controller = controller;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn poll(&mut self) -> IsgResult<()> {
        if self.paused() {
            return Ok(());
        }
        self.check_stress_bindings();
        if self.last_discovery.elapsed() >= std::time::Duration::from_secs(2) {
            self.last_discovery = std::time::Instant::now();
            self.discover_changes()?;
        }
        let now = self.now()?;
        let trials = self.store.trials()?;
        for cap in self.caps.clone() {
            if self.blocked.contains_key(&cap.identity.bdf) {
                continue;
            }
            let trial = trials
                .iter()
                .find(|t| t.identity.bdf == cap.identity.bdf && t.phase == TrialPhase::Pending);
            if let Err(e) = self.sample_device(&cap, now, trial) {
                self.abort_scan(&cap.identity.bdf, "telemetry_unavailable");
                self.note(&cap.identity.bdf, e);
            }
        }
        for t in self.store.trials()? {
            if t.phase != TrialPhase::Pending {
                continue;
            }
            let c = self.cap(&t.identity.bdf);
            let event = if c.is_ok_and(|c| c.identity == t.identity) {
                WatchdogEvent::Tick
            } else {
                WatchdogEvent::DeviceLost
            };
            if let WatchdogAction::Withdraw(reason) = watchdog_action(&t, now, event) {
                if let Err(e) = self.recover(&t, &format!("{reason:?}")) {
                    self.note(&t.identity.bdf, e);
                }
            }
        }
        Ok(())
    }

    fn discover_changes(&mut self) -> IsgResult<()> {
        let before: std::collections::BTreeMap<_, _> = self
            .caps
            .iter()
            .map(|c| (c.identity.bdf.clone(), c.identity.clone()))
            .collect();
        let new_boot = self.opts.sim
            && self.backend_connected()
            && self.gpu()?.virtual_boot_id().as_ref() != Some(&self.boot);
        if new_boot || !self.backend_connected() {
            self.connect()?;
        } else {
            self.enumerate()?;
        }
        let after: std::collections::BTreeMap<_, _> = self
            .caps
            .iter()
            .map(|c| (c.identity.bdf.clone(), c.identity.clone()))
            .collect();
        if before == after && !new_boot {
            return Ok(());
        }
        self.fans
            .retain(|(b, _), _| !new_boot && before.get(b) == after.get(b));
        if new_boot {
            self.new_epoch()?;
            self.load_policies()?;
        } else {
            let now = self.now()?;
            self.guards
                .retain(|(b, _), _| before.get(b) == after.get(b));
            self.psu_frames
                .retain(|(b, _), _| before.get(b) == after.get(b));
            self.guard_journals
                .retain(|b, _| before.get(b) == after.get(b));
            for b in before.keys().filter(|b| before.get(*b) != after.get(*b)) {
                self.last_xid.remove(b);
                if let Some(readings) = self.prior_readings.remove(b) {
                    for r in readings {
                        self.bus
                            .invalidate_device(&r.key.provider, &r.key.device_id, now);
                    }
                }
            }
            for b in after.keys().filter(|b| before.get(*b) != after.get(*b)) {
                self.load_card_policies(b)?;
            }
        }
        for t in self.store.trials()? {
            if new_boot
                || after.get(&t.identity.bdf) != Some(&t.identity)
                || t.phase != TrialPhase::Pending
            {
                let _ = self.recover(&t, "hardware binding changed")?;
            }
        }
        for owner in self.store.owned_fans()? {
            let b = &owner.identity.bdf;
            if (new_boot || before.get(b) != after.get(b))
                && after.contains_key(b)
                && self.trial_for(b)?.is_none()
            {
                if let Err(e) = self.release_fan(b, owner.index) {
                    self.note(b, e);
                }
            }
        }
        for c in self.caps.clone() {
            if new_boot || !before.contains_key(&c.identity.bdf) {
                if let Err(e) = self.replay_startup(&c) {
                    self.note(&c.identity.bdf, e);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn transition(&mut self, preparing: bool) -> IsgResult<()> {
        if self.sleeping == preparing {
            return Ok(());
        }
        self.suspend_gate
            .store(preparing, std::sync::atomic::Ordering::Release);
        let first = self.caps.first().map(|c| c.identity.bdf.clone());
        if preparing {
            self.finish_scans("sleep");
            self.sleeping = true;
            self.fans.clear();
            for guard in self.guards.values_mut() {
                guard.engine.disconnect();
            }
            let cleanup = self.cleanup();
            if self.opts.sim {
                if let Some(bdf) = first {
                    self.gpu()?
                        .inject(&bdf, &SimFault::Sleep { preparing: true })?;
                }
            }
            cleanup?;
        } else {
            if self.opts.sim {
                if let Some(bdf) = first {
                    self.gpu()?
                        .inject(&bdf, &SimFault::Sleep { preparing: false })?;
                }
            }
            self.sleeping = false;
            self.new_epoch()?;
            self.gpu()?.invalidate_bindings();
            self.connect()?;
            self.activate()?;
        }
        Ok(())
    }

    pub(crate) fn new_epoch(&mut self) -> IsgResult<()> {
        let epoch = crate::os::instance_id().map_err(crate::os::os_error)?;
        self.bus.reset_epoch(epoch);
        self.gpu04.new_epoch(epoch);
        self.psu_frames.clear();
        self.guard_journals.clear();
        self.last_xid.clear();
        self.prior_readings.clear();
        self.providers.clear();
        Ok(())
    }

    fn bind_sources(
        &mut self,
        bdf: &PciBdf,
        items: &[Reading],
    ) -> IsgResult<std::collections::BTreeSet<(String, String)>> {
        use std::collections::{BTreeMap, BTreeSet};
        let mut sessions: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for r in items.iter().filter(|r| r.bus_epoch == self.bus.epoch()) {
            sessions
                .entry((r.key.provider.clone(), r.key.device_id.clone()))
                .or_default()
                .insert(r.provider_epoch.clone());
        }
        let mut rejected = BTreeSet::new();
        for (key, epochs) in sessions {
            if epochs.len() != 1 {
                rejected.insert(key);
                continue;
            }
            let epoch = epochs.into_iter().next().unwrap();
            let (active, retired) = self.providers.entry(key.clone()).or_default();
            if retired.contains(&epoch) || epoch.is_empty() {
                rejected.insert(key);
                continue;
            }
            if active != &epoch {
                // These epochs are supplied by the authenticated synchronous backend;
                // the device adapter validates transport provenance before returning.
                self.bus.set_provider_epoch(&key.0, &key.1, &epoch)?;
                if !active.is_empty() {
                    retired.insert(active.clone());
                    for ((gpu, _), guard) in &mut self.guards {
                        if gpu == bdf {
                            guard.engine.disconnect();
                        }
                    }
                }
                *active = epoch;
            }
        }
        Ok(rejected)
    }

    pub(crate) fn reload(&mut self) -> IsgResult<()> {
        if self.sleeping {
            return Err(conflict("reload deferred during sleep preparation"));
        }
        self.finish_scans("reload");
        self.fans.clear();
        self.cleanup()?;
        self.new_epoch()?;
        self.connect()?;
        self.activate()
    }

    pub(crate) fn inject(&mut self, p: InjectParams) -> IsgResult<Value> {
        if !self.opts.sim {
            return Err(IsgError::unsupported("fault injection requires --sim"));
        }
        if self.gpu04.targets_sim_amd(&p.device) {
            if self.sleeping && !matches!(p.fault, SimFault::Sleep { .. }) {
                return Err(conflict("card is sleeping"));
            }
            self.inject_sim_amd(&p.fault)?;
            self.check_stress_bindings();
            let now_ns = self.recording_now_ns()?;
            return Ok(json!({"injected":true,"now_ns":now_ns,"bus_epoch":self.bus.epoch()}));
        }
        if let SimFault::Sleep { preparing } = p.fault {
            self.transition(preparing)?;
            return Ok(json!({"sleeping":self.sleeping,"bus_epoch":self.bus.epoch()}));
        }
        if self.sleeping && !matches!(p.fault, SimFault::Advance { .. }) {
            return Err(conflict("card is sleeping"));
        }
        // A simulated external writer takes ownership after restoration, just
        // as an administrative transition does. Its target must survive cleanup.
        if matches!(p.fault, SimFault::ExternalWrite { .. }) {
            self.finish_scan(&p.device, "external_control");
        }
        self.gpu()?.inject(&p.device, &p.fault)?;
        match p.fault {
            SimFault::Reconnect
            | SimFault::ReplaceDevice { .. }
            | SimFault::LoseDevice
            | SimFault::ReorderDevices => self.discover_changes()?,
            SimFault::DropSymbol { .. }
            | SimFault::RestoreSymbol { .. }
            | SimFault::LockReadback { .. }
            | SimFault::PowerBounds { .. }
            | SimFault::Quantum { .. } => self.enumerate()?,
            _ => (),
        }
        self.poll()?;
        Ok(json!({"injected":true,"now_ns":self.now()?,"bus_epoch":self.bus.epoch()}))
    }
}
