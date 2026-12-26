use crate::service::{conflict, encode, FanControl, GuardControl, Service};
use isg_fan_engine::{
    confirm_fan_write, fan_release_action, prepare_fan_write, FanController, FanRelease,
};
use isg_nvml_hal::{prepare_settings, validate_setting, write_verified};
use isg_protocol::*;
use isg_safeguard_engine::Safeguard;
use serde_json::{json, Value};

impl Service {
    fn owner(&self, bdf: &PciBdf, index: u32) -> IsgResult<Option<FanOwner>> {
        Ok(self
            .store
            .owned_fans()?
            .into_iter()
            .find(|o| &o.identity.bdf == bdf && o.index == index))
    }

    pub(crate) fn check_fan(
        &self,
        cap: &DeviceCaps,
        target: &Setting,
        current: &Setting,
    ) -> IsgResult<()> {
        let Setting::Fan { index, percent } = target else {
            return Ok(());
        };
        validate_setting(cap, target)?;
        let owner = self.owner(&cap.identity.bdf, *index)?;
        match percent {
            Some(p) => {
                prepare_fan_write(
                    &cap.identity,
                    *index,
                    *p,
                    &self.session,
                    current,
                    owner.as_ref(),
                )?;
            }
            None => match owner {
                Some(o)
                    if fan_release_action(&o, &cap.identity, current)? == FanRelease::External =>
                {
                    return Err(conflict("fan target belongs to an external controller"))
                }
                None if current != target => {
                    return Err(conflict("manual fan has no ISG ownership"))
                }
                _ => (),
            },
        }
        Ok(())
    }

    pub(crate) fn record_fan_target(
        &self,
        cap: &DeviceCaps,
        target: &Setting,
        current: &Setting,
    ) -> IsgResult<()> {
        self.check_fan(cap, target, current)?;
        if let Setting::Fan {
            index,
            percent: Some(p),
        } = target
        {
            let owner = self.owner(&cap.identity.bdf, *index)?;
            let next = prepare_fan_write(
                &cap.identity,
                *index,
                *p,
                &self.session,
                current,
                owner.as_ref(),
            )?;
            self.store.own_fan(&next)?;
        }
        Ok(())
    }

    pub(crate) fn recheck_fan_before_write(
        &mut self,
        cap: &DeviceCaps,
        before: &Setting,
    ) -> IsgResult<()> {
        let Setting::Fan { index, .. } = before else {
            return Ok(());
        };
        let bdf = &cap.identity.bdf;
        if self.gpu()?.read(bdf, &before.field())? != *before {
            if let Some(owner) = self.owner(bdf, *index)? {
                self.store.release_owned_fan(&owner)?;
            }
            return Err(conflict("fan mode or target changed before dispatch"));
        }
        Ok(())
    }

    pub(crate) fn verify_fan_result(
        &self,
        cap: &DeviceCaps,
        target: &Setting,
        read: &Setting,
    ) -> IsgResult<()> {
        if let Setting::Fan { index, percent } = target {
            if let Some(owner) = self.owner(&cap.identity.bdf, *index)? {
                if percent.is_some() {
                    self.store
                        .own_fan(&confirm_fan_write(&owner, &cap.identity, read)?)?;
                } else if read == target {
                    self.store.release_owned_fan(&owner)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn record_fan_rollback(
        &self,
        cap: &DeviceCaps,
        target: &Setting,
        current: &Setting,
        tx: &str,
    ) -> IsgResult<()> {
        if let Setting::Fan {
            index,
            percent: Some(restored),
        } = target
        {
            if let Some(previous) = self.owner(&cap.identity.bdf, *index)? {
                if previous.session != self.session
                    || previous.identity.generation != cap.identity.generation
                {
                    if !matches!(
                        fan_release_action(&previous, &cap.identity, current)?,
                        FanRelease::Restore(_)
                    ) {
                        return Err(conflict(
                            "manual fan baseline no longer belongs to the recorded session",
                        ));
                    }
                    let Setting::Fan {
                        percent: Some(owned),
                        ..
                    } = current
                    else {
                        return Err(conflict("unexpected fan mode during rollback"));
                    };
                    let replacement = FanOwner {
                        identity: cap.identity.clone(),
                        index: *index,
                        expected_percent: *restored,
                        previous_percent: Some(*owned),
                        session: self.session.clone(),
                    };
                    return self
                        .store
                        .adopt_fan_for_rollback(&previous, &replacement, tx);
                }
            }
        }
        self.record_fan_target(cap, target, current)
    }

    pub(crate) fn settle_fan_baseline(
        &self,
        cap: &DeviceCaps,
        baseline: &Setting,
        tx: &str,
    ) -> IsgResult<()> {
        let Setting::Fan { index, .. } = baseline else {
            return Ok(());
        };
        let Some(owner) = self.owner(&cap.identity.bdf, *index)? else {
            return Ok(());
        };
        match fan_release_action(&owner, &cap.identity, baseline)? {
            FanRelease::Restore(_) => {
                self.store
                    .settle_fan_baseline(&owner, &cap.identity, tx, baseline)
            }
            FanRelease::External | FanRelease::AlreadyAuto => self.store.release_owned_fan(&owner),
        }
    }

    pub(crate) fn release_fan(&mut self, bdf: &PciBdf, index: u32) -> IsgResult<()> {
        self.release_fan_checked(bdf, index, None, &mut false)
    }

    fn fresh_fan_input(&self, source: Option<&StreamKey>) -> IsgResult<()> {
        if let Some(key) = source {
            if self.paused() || self.bus.fresh_for_control(key, self.now()?).is_none() {
                return Err(IsgError::new(
                    ErrorKind::Stale,
                    "fan temperature expired before dispatch",
                ));
            }
        }
        Ok(())
    }

    fn release_fan_checked(
        &mut self,
        bdf: &PciBdf,
        index: u32,
        source: Option<&StreamKey>,
        dispatched: &mut bool,
    ) -> IsgResult<()> {
        let cap = self.device_write_access(bdf)?;
        let target = Setting::Fan {
            index,
            percent: None,
        };
        validate_setting(&cap, &target)?;
        let current = self.gpu()?.read(bdf, &target.field())?;
        let Some(owner) = self.owner(bdf, index)? else {
            return if current == target {
                Ok(())
            } else {
                Err(conflict("fan is under external manual control"))
            };
        };
        match fan_release_action(&owner, &cap.identity, &current)? {
            FanRelease::AlreadyAuto => self.store.release_owned_fan(&owner),
            FanRelease::External => {
                self.store.release_owned_fan(&owner)?;
                self.note(
                    bdf,
                    conflict("observed fan target differs from the ownership record; current policy preserved"),
                );
                Ok(())
            }
            FanRelease::Restore(s) => {
                self.fresh_fan_input(source)?;
                if !self.store.claim_fan_release(&owner)? {
                    return Err(conflict(
                        "fan release was already attempted; verification only",
                    ));
                }
                self.gpu()?.set_context("fan-release");
                let latest = self.gpu()?.read(bdf, &s.field())?;
                if latest != current {
                    if matches!(
                        fan_release_action(&owner, &cap.identity, &latest)?,
                        FanRelease::External | FanRelease::AlreadyAuto
                    ) {
                        return self.store.release_owned_fan(&owner);
                    }
                    return Err(conflict("fan changed before release"));
                }
                self.fresh_fan_input(source)?;
                *dispatched = true;
                let (err, observed, ok) = write_verified(self.gpu()?, bdf, &cap, &s);
                if ok && observed.as_ref() == Some(&s) {
                    self.store.release_owned_fan(&owner)
                } else {
                    Err(err.unwrap_or_else(|| {
                        IsgError::new(ErrorKind::Readback, "automatic fan policy was not verified")
                    }))
                }
            }
        }
    }

    pub(crate) fn fan_write(
        &mut self,
        cap: &DeviceCaps,
        target: &Setting,
        source: Option<&StreamKey>,
        dispatched: &mut bool,
    ) -> IsgResult<()> {
        let bdf = &cap.identity.bdf;
        self.fan_write_access(bdf, source)?;
        let Setting::Fan { index, percent } = target else {
            return Err(IsgError::invalid("expected a fan setting"));
        };
        let before = self.gpu()?.read(bdf, &target.field())?;
        self.fresh_fan_input(source)?;
        if percent.is_none() {
            self.check_fan(cap, target, &before)?;
            return self.release_fan_checked(bdf, *index, source, dispatched);
        }
        self.record_fan_target(cap, target, &before)?;
        self.fan_write_access(bdf, source)?;
        self.recheck_fan_before_write(cap, &before)?;
        if self.paused() {
            return Err(conflict("sleep preparation interrupted fan control"));
        }
        self.fresh_fan_input(source)?;
        self.gpu()?.set_context("fan-control");
        *dispatched = true;
        let (err, read, ok) = write_verified(self.gpu()?, bdf, cap, target);
        if ok {
            self.verify_fan_result(
                cap,
                target,
                &read.ok_or_else(|| IsgError::new(ErrorKind::Readback, "fan readback missing"))?,
            )
        } else {
            if let Some(read) = read {
                if let Some(owner) = self.owner(bdf, *index)? {
                    if matches!(
                        fan_release_action(&owner, &cap.identity, &read)?,
                        FanRelease::AlreadyAuto | FanRelease::External
                    ) {
                        self.store.release_owned_fan(&owner)?;
                    }
                }
            }
            Err(err.unwrap_or_else(|| {
                IsgError::new(ErrorKind::Readback, "manual fan target was not verified")
            }))
        }
    }

    fn fan_write_access(&mut self, bdf: &PciBdf, source: Option<&StreamKey>) -> IsgResult<()> {
        // An existing temperature-driven controller keeps cooling an active
        // scan. Manual requests and unresolved recovery remain interlocked.
        if source.is_some() && self.scan_tasks.contains_key(bdf) {
            self.safety_writable(bdf)?;
        } else {
            self.writable(bdf)?;
        }
        Ok(())
    }

    fn independent_control(&self, bdf: &PciBdf, index: u32) -> IsgResult<()> {
        if self.trial_for(bdf)?.is_some_and(|t| {
            t.requested
                .iter()
                .any(|s| s.field() == (Field::Fan { index }))
        }) {
            return Err(conflict("trial has reserved this fan channel"));
        }
        Ok(())
    }

    fn fan_command(&mut self, req: FanRequest) -> IsgResult<Value> {
        match req {
            FanRequest::Status { device } => {
                let status = self.status(Some(&device))?;
                let owners: Vec<_> = self
                    .store
                    .owned_fans()?
                    .into_iter()
                    .filter(|o| o.identity.bdf == device)
                    .collect();
                let active: Vec<_> = self
                    .fans
                    .iter()
                    .filter(|((b, _), _)| b == &device)
                    .map(|((_, i), v)| json!({"index":i,"policy":v.policy}))
                    .collect();
                Ok(
                    json!({"device":device,"settings":status["devices"][0]["settings"].as_array().into_iter().flatten().filter(|s|s["kind"]=="fan").collect::<Vec<_>>(),
                    "owners":owners,"active":active,"saved":self.store.fan_policies(&device)?}),
                )
            }
            FanRequest::Manual {
                device,
                index,
                percent,
            } => {
                self.independent_control(&device, index)?;
                let cap = self.writable(&device)?;
                self.fan_write(
                    &cap,
                    &Setting::Fan {
                        index,
                        percent: Some(percent),
                    },
                    None,
                    &mut false,
                )?;
                self.fans.remove(&(device.clone(), index));
                Ok(json!({"device":device,"index":index,"percent":percent,"verified":true}))
            }
            FanRequest::Auto { device, index } => {
                self.writable(&device)?;
                self.independent_control(&device, index)?;
                self.fans.remove(&(device.clone(), index));
                self.release_fan(&device, index)?;
                let actual = self.gpu()?.read(&device, &Field::Fan { index })?;
                Ok(
                    json!({"device":device,"index":index,"released":true,"automatic_verified":actual==(Setting::Fan{index,percent:None}),"actual":actual}),
                )
            }
            FanRequest::Configure {
                device,
                index,
                policy,
            } => self.configure_fan(device, index, policy, true),
        }
    }

    pub(crate) fn configure_fan(
        &mut self,
        device: PciBdf,
        index: u32,
        policy: FanPolicy,
        persist: bool,
    ) -> IsgResult<Value> {
        self.independent_control(&device, index)?;
        let cap = self.writable(&device)?;
        let fan = cap
            .fans
            .iter()
            .find(|f| f.index == index)
            .cloned()
            .ok_or_else(|| IsgError::unsupported("fan index unavailable"))?;
        let controller = FanController::new(policy.clone(), fan)?;
        let before = self.gpu()?.read(&device, &Field::Fan { index })?;
        let owner = self.owner(&device, index)?;
        if let Setting::Fan {
            percent: Some(p), ..
        } = before
        {
            prepare_fan_write(
                &cap.identity,
                index,
                p,
                &self.session,
                &before,
                owner.as_ref(),
            )?;
        }
        if persist {
            self.store.save_fan_policy(&cap.identity, index, &policy)?;
        }
        self.fans
            .insert((device.clone(), index), FanControl { policy, controller });
        self.poll()?;
        Ok(
            json!({"device":device,"index":index,"active":self.fans.contains_key(&(device.clone(),index))}),
        )
    }

    fn guard_command(&mut self, req: SafeguardRequest) -> IsgResult<Value> {
        match req {
            SafeguardRequest::Status { device } => {
                self.cap(&device)?;
                let now = self.now()?;
                let connectors:Vec<_>=self.guards.iter().filter(|((b,_),_)|b==&device)
                    .map(|((_,c),g)|json!({"connector":c,"policy":g.policy,"state":g.engine.status_at(now),"last_action":g.last_action})).collect();
                Ok(
                    json!({"device":device,"connectors":connectors,"protection_ceiling_mw":self.store.protection_ceiling(&device)?}),
                )
            }
            SafeguardRequest::Configure { device, policy } => {
                let cap = self.safety_writable(&device)?;
                if cap.power.is_none() {
                    return Err(IsgError::unsupported("no configured power limit"));
                }
                let engine = Safeguard::new(policy.clone())?;
                self.arm_scan_guard(&cap)?;
                self.store.set_safeguard_policy(&cap.identity, &policy)?;
                self.guards.insert(
                    (device.clone(), policy.connector.clone()),
                    GuardControl {
                        policy,
                        engine,
                        last_action: None,
                    },
                );
                self.poll()?;
                self.guard_command(SafeguardRequest::Status { device })
            }
        }
    }

    fn profile_command(&mut self, req: ProfileRequest) -> IsgResult<Value> {
        match req {
            ProfileRequest::List { device } => encode(self.store.list_profiles(&device)?),
            ProfileRequest::Show { device, name } => {
                encode(self.store.get_profile(&device, &name)?)
            }
            ProfileRequest::Save { mut profile } => {
                let cap = self.writable(&profile.bdf)?;
                if cap.identity.uuid != profile.uuid {
                    return Err(conflict("profile UUID differs from current GPU"));
                }
                profile.settings = profile
                    .settings
                    .iter()
                    .map(|s| cap.resolve_clock_setting(s))
                    .collect::<IsgResult<_>>()?;
                prepare_settings(&cap, &profile.settings)?;
                self.store.put_profile(&profile)?;
                encode(profile)
            }
            ProfileRequest::Apply {
                device,
                name,
                transaction,
            } => {
                let cap = self.writable(&device)?;
                let profile = self.store.get_profile(&device, &name)?;
                if profile.uuid != cap.identity.uuid {
                    return Err(conflict("profile UUID differs from current GPU"));
                }
                encode(self.apply(
                    ApplyParams {
                        device,
                        transaction,
                        settings: profile.settings,
                        timeout_s: trial_seconds(),
                    },
                    Some(name),
                    None,
                    false,
                )?)
            }
            ProfileRequest::SetStartup { device, name } => {
                self.writable(&device)?;
                if let Some(n) = &name {
                    self.store.get_profile(&device, n)?;
                }
                self.store.set_startup(&device, name.as_deref())?;
                Ok(json!({"device":device,"startup":name}))
            }
            ProfileRequest::Maintenance { device, enabled } => {
                // Maintenance can be asserted for a missing or conflicted card.
                if enabled {
                    let _ = self.amd_bindings();
                    self.finish_scan(&device, "maintenance");
                }
                if !enabled {
                    let is_nvml_card = self.blocked.contains_key(&device)
                        || self.caps.iter().any(|c| c.identity.bdf == device);
                    if is_nvml_card {
                        let c = self.cap(&device)?;
                        self.gpu()?.verify_identity(&c.identity)?;
                    } else {
                        let amd_binding = self
                            .amd_bindings()
                            .ok()
                            .and_then(|bindings| bindings.into_iter().find(|b| b.bdf == device));
                        if let Some(binding) = amd_binding {
                            self.check_gpu_binding(&binding, false)?;
                        } else {
                            let is_known_amd =
                                self.gpu04.targets_sim_amd(&device) || self.gpu04.saw_amd(&device);
                            let has_nvml_state = self.gpu04.saw_nv(&device)
                                || self.scan_journals.contains_key(&device)
                                || self.trial_for(&device)?.is_some()
                                || !self.store.list_profiles(&device)?.is_empty()
                                || !self.store.fan_policies(&device)?.is_empty()
                                || !self.store.safeguard_policies(&device)?.is_empty()
                                || self.store.protection_ceiling(&device)?.is_some()
                                || self
                                    .store
                                    .owned_fans()?
                                    .iter()
                                    .any(|owner| owner.identity.bdf == device)
                                || self
                                    .store
                                    .optional_caps()?
                                    .iter()
                                    .any(|owner| owner.identity.bdf == device);
                            if !(is_known_amd
                                && !has_nvml_state
                                && self.store.maintenance(&device)?)
                            {
                                let c = self.cap(&device)?;
                                self.gpu()?.verify_identity(&c.identity)?;
                            }
                        }
                    }
                }
                self.store.set_maintenance(&device, enabled)?;
                if enabled {
                    self.fans.retain(|(b, _), _| b != &device);
                    if let Some(t) = self.trial_for(&device)? {
                        self.store.mark_reverting(&device, &t.transaction)?;
                    }
                } else {
                    if !self.scan_tasks.contains_key(&device) {
                        self.recover_scan(&device)?;
                    }
                    if let Some(t) = self.trial_for(&device)? {
                        self.recover(&t, "maintenance released")?;
                    }
                }
                Ok(json!({"device":device,"maintenance":enabled}))
            }
        }
    }

    fn reset(&mut self, bdf: PciBdf) -> IsgResult<Value> {
        let cap = self.writable(&bdf)?;
        if let Some(t) = self.trial_for(&bdf)? {
            return encode(self.recover(&t, "operator reset")?);
        }
        let mut settings = Vec::new();
        if let Some(p) = cap.power.as_ref() {
            let ceiling = self.store.protection_ceiling(&bdf)?.unwrap_or(u32::MAX);
            settings.push(Setting::PowerLimit {
                mw: p.default_mw.min(ceiling),
            });
        }
        if let Some(c) = cap
            .capabilities
            .get("temperature_default_c")
            .and_then(|v| v.parse().ok())
        {
            settings.push(Setting::TemperatureLimit { c });
        }
        for o in &cap.offsets {
            if matches!(
                o.write_support,
                WriteSupport::Verified | WriteSupport::Untested
            ) && (o.api != OffsetApi::LegacyVfOffset
                || !cap
                    .offsets
                    .iter()
                    .any(|q| q.domain == o.domain && q.api == OffsetApi::ClockOffsets))
            {
                settings.push(Setting::ClockOffset {
                    domain: o.domain,
                    pstate: o.pstate,
                    mhz: 0,
                });
            }
        }
        if cap.locked_clock_readback && cap.locked_clocks.is_some() {
            settings.push(Setting::LockedClocks { range: None });
        }
        for owner in self
            .store
            .owned_fans()?
            .into_iter()
            .filter(|o| o.identity.bdf == bdf)
        {
            self.fans.remove(&(bdf.clone(), owner.index));
            settings.push(Setting::Fan {
                index: owner.index,
                percent: None,
            });
        }
        if settings.is_empty() {
            return Err(IsgError::unsupported(
                "no verifiable device defaults are available",
            ));
        }
        let transaction = format!(
            "reset-{:x}",
            crate::os::instance_id().map_err(crate::os::os_error)?
        );
        let mut result = encode(self.apply(
            ApplyParams {
                device: bdf,
                settings,
                transaction,
                timeout_s: trial_seconds(),
            },
            None,
            None,
            false,
        )?)?;
        if cap.temperature_limit_c.is_some()
            && !cap.capabilities.contains_key("temperature_default_c")
        {
            result["limitations"] = json!(["firmware temperature target default unavailable"]);
        }
        Ok(result)
    }

    pub(crate) fn apply_vf_plan(
        &mut self,
        device: PciBdf,
        transaction: String,
        plan: VfPlan,
        optional: Option<ClockRange>,
    ) -> IsgResult<Value> {
        let report = self.apply(
            ApplyParams {
                device: device.clone(),
                transaction: transaction.clone(),
                settings: plan.settings.clone(),
                timeout_s: trial_seconds(),
            },
            None,
            optional.clone(),
            false,
        )?;
        let mut value = encode(report)?;
        value["plan"] = encode(plan)?;
        if let Some(clock) = optional {
            let step = self
                .store
                .progress(&device, &transaction)?
                .into_iter()
                .find(|s| s.requested.field() == Field::LockedClocks);
            value["optional_clock_cap"] = json!({"requested":clock,"accepted":step.as_ref().and_then(|s|s.accepted),"configured_readback":step.and_then(|s|s.readback),"recovery":"driver_default"});
        }
        Ok(value)
    }

    pub(crate) fn dispatch(&mut self, cmd: Command) -> IsgResult<Value> {
        match cmd {
            Command::ProbeCaps(q) => {
                let mut devices = if self.paused() {
                    self.selected(q.device.as_ref())?
                } else {
                    self.gpu()?.devices()?
                };
                self.scan_capabilities(&mut devices);
                if let Some(bdf) = q.device {
                    devices.retain(|c| c.identity.bdf == bdf);
                    if devices.is_empty() {
                        return Err(IsgError::new(
                            ErrorKind::DeviceLost,
                            format!("GPU {bdf} unavailable"),
                        ));
                    }
                }
                encode(ProbeResult {
                    mode: self.mode().into(),
                    devices,
                })
            }
            Command::Status(q) => self.status(q.device.as_ref()),
            Command::Watch(w) => {
                if w.interval_ms == 0 {
                    return Err(IsgError::invalid("watch interval must be positive"));
                }
                self.selected(w.device.as_ref())?;
                Ok(json!({"subscribed":true,"interval_ms":w.interval_ms.max(100)}))
            }
            Command::Apply(p) => encode(self.apply(p, None, None, false)?),
            Command::Confirm(p) => self.confirm(p),
            Command::Reset(p) => self.reset(p.device),
            Command::Fan(r) => self.fan_command(r),
            Command::Safeguard(r) => self.guard_command(r),
            Command::Profile(r) => self.profile_command(r),
            Command::Vf(VfRequest::Edit { mut curve, edit }) => {
                isg_vf_engine::edit(&mut curve, &edit)?;
                encode(curve)
            }
            Command::Vf(VfRequest::Plan {
                device,
                curve,
                pstate,
            }) => encode(isg_vf_engine::approximate(
                &curve,
                &self.cap(&device)?,
                pstate,
            )?),
            Command::Vf(VfRequest::Apply {
                device,
                curve,
                pstate,
                transaction,
                accept_driver_ack_and_default_reset,
            }) => {
                let cap = self.writable(&device)?;
                let plan = isg_vf_engine::approximate(&curve, &cap, pstate)?;
                let optional = if accept_driver_ack_and_default_reset && !cap.locked_clock_readback
                {
                    plan.cap.clone()
                } else {
                    None
                };
                self.apply_vf_plan(device, transaction, plan, optional)
            }
            Command::SimInject(p) => self.inject(p),
        }
    }
}
