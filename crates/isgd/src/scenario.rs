use crate::service::{conflict, GuardControl, Service};
use isg_fan_engine::{fan_release_action, FanRelease};
use isg_protocol::*;
use isg_safeguard_engine::Safeguard;
use isg_sim::{
    scenario_fan_policy, scenario_guard_policy, scenario_step_at, scenario_steps,
    SCENARIO_WATCHDOG_TIMEOUT_S,
};

pub(crate) struct ScenarioRun {
    params: ScenarioParams,
    identity: DeviceIdentity,
    start_ns: u64,
    steps: std::vec::IntoIter<SimFault>,
    applied: u32,
    trial: Option<Trial>,
    prior_guard: Option<GuardControl>,
}

impl ScenarioRun {
    pub(crate) fn start(service: &mut Service, params: ScenarioParams) -> IsgResult<Self> {
        if !service.opts.sim {
            return Err(IsgError::unsupported(
                "sim-scenario requires a simulated device service",
            ));
        }
        let device = &params.device;
        let cap = service.writable(device)?;
        // The equipment clock is shared by every simulated card.
        if !service.store.trials()?.is_empty() || !service.scan_journals.is_empty() {
            return Err(conflict(
                "finish the outstanding trial before advancing the simulation clock",
            ));
        }
        let steps = scenario_steps(params.scenario, device);
        for fault in &steps {
            if let SimFault::PsuBinding {
                connector,
                device: Some(_),
            } = fault
            {
                for peer in service
                    .caps
                    .clone()
                    .into_iter()
                    .filter(|c| c.identity.bdf != *device)
                {
                    let at = service.now()?;
                    if service
                        .gpu()?
                        .psu_for(&peer.identity.bdf, connector, at)?
                        .is_some()
                    {
                        return Err(conflict(format!(
                            "connector {connector} is bound to another GPU ({})",
                            peer.identity.bdf
                        )));
                    }
                }
            }
        }
        let start_ns = service.now()?;
        let mut trial = None;
        let mut prior_guard = None;
        match params.scenario {
            SimScenario::ThermalCycle => {
                service.configure_fan(device.clone(), 0, scenario_fan_policy(), false)?;
            }
            SimScenario::PinImbalance => {
                let Setting::PowerLimit { mw } = service.gpu()?.read(device, &Field::PowerLimit)?
                else {
                    return Err(IsgError::new(
                        ErrorKind::Readback,
                        "configured power unavailable",
                    ));
                };
                if !(200_000..=350_000).contains(&mw)
                    || service
                        .store
                        .protection_ceiling(device)?
                        .is_some_and(|mw| mw < 200_000)
                {
                    return Err(conflict("the existing power limit is incompatible with the simulated connector fixture"));
                }
                let policy = scenario_guard_policy(device);
                let key = (device.clone(), policy.connector.clone());
                let old = service.guards.insert(
                    key,
                    GuardControl {
                        engine: Safeguard::new(policy.clone())?,
                        policy: policy.clone(),
                        last_action: None,
                    },
                );
                prior_guard = old.filter(|g| g.policy != policy);
            }
            SimScenario::WatchdogTimeout => {
                let target = watchdog_setting(service, &cap)?;
                let transaction = format!(
                    "scenario-watchdog-{:x}",
                    crate::os::instance_id().map_err(crate::os::os_error)?
                );
                let report = service.apply(
                    ApplyParams {
                        device: device.clone(),
                        transaction: transaction.clone(),
                        settings: vec![target],
                        timeout_s: SCENARIO_WATCHDOG_TIMEOUT_S,
                    },
                    None,
                    None,
                    false,
                )?;
                if report.outcome != ApplyOutcome::Applied || !report.pending_confirmation {
                    return Err(conflict(format!(
                        "watchdog trial could not be applied ({:?})",
                        report.outcome
                    )));
                }
                trial = Some(
                    service
                        .trial_for(device)?
                        .filter(|t| t.transaction == transaction)
                        .ok_or_else(|| {
                            conflict("the applied watchdog trial is missing from the journal")
                        })?,
                );
            }
            SimScenario::ExternalFan => {
                let actual = service.gpu()?.read(device, &Field::Fan { index: 0 })?;
                let mut available = matches!(
                    actual,
                    Setting::Fan {
                        index: 0,
                        percent: None
                    }
                );
                if let Some(owner) = service
                    .store
                    .owned_fans()?
                    .into_iter()
                    .find(|f| f.identity.bdf == *device && f.index == 0)
                {
                    match fan_release_action(&owner, &cap.identity, &actual)? {
                        FanRelease::Restore(_) => available = true,
                        FanRelease::External | FanRelease::AlreadyAuto => {
                            service.store.release_owned_fan(&owner)?
                        }
                    }
                }
                if available {
                    service.dispatch(Command::Fan(FanRequest::Manual {
                        device: device.clone(),
                        index: 0,
                        percent: 45,
                    }))?;
                }
            }
            SimScenario::StaleTelemetry | SimScenario::DriverMix => {}
        }
        Ok(Self {
            steps: steps.into_iter(),
            start_ns,
            identity: cap.identity,
            params,
            applied: 0,
            trial,
            prior_guard,
        })
    }

    /// Each step uses the normal inject, poll, ownership and recovery paths.
    /// The coordinator publishes after each tick and can serve other clients in between.
    pub(crate) fn advance(&mut self, service: &mut Service) -> IsgResult<Option<ScenarioResult>> {
        let device = &self.params.device;
        if service.writable(device)?.identity != self.identity {
            return Err(conflict("scenario device identity changed"));
        }
        if let Some(step) = self.steps.next() {
            let fault = scenario_step_at(step, self.start_ns)?;
            service.inject(InjectParams {
                device: device.clone(),
                fault,
            })?;
            self.applied += 1;
        }
        if !self.steps.as_slice().is_empty() {
            if let Some(t) = &self.trial {
                if service.trial_for(device)?.is_none_or(|active| {
                    active.transaction != t.transaction || active.phase != TrialPhase::Pending
                }) {
                    return Err(conflict(
                        "watchdog trial was withdrawn before the scenario deadline",
                    ));
                }
            }
            return Ok(None);
        }
        match self.params.scenario {
            SimScenario::WatchdogTimeout => {
                let trial = self
                    .trial
                    .as_ref()
                    .ok_or_else(|| conflict("watchdog trial missing"))?;
                let report = service.store.report(device, &trial.transaction)?;
                if service.now()? < trial.deadline_ns
                    || service
                        .store
                        .transaction_result(device, &trial.transaction)?
                        != Some(isg_config::TrialResult::Reverted)
                    || report.is_none_or(|r| {
                        r.outcome != ApplyOutcome::Restored || r.pending_confirmation
                    })
                {
                    return Err(conflict("watchdog timeout has no verified rollback"));
                }
                for before in &trial.before {
                    if service.gpu()?.read(device, &before.field())? != *before {
                        return Err(IsgError::new(
                            ErrorKind::Readback,
                            "watchdog rollback differs from its baseline",
                        ));
                    }
                }
            }
            SimScenario::ExternalFan => {
                if service
                    .store
                    .owned_fans()?
                    .iter()
                    .any(|f| f.identity == self.identity && f.index == 0)
                {
                    service.dispatch(Command::Fan(FanRequest::Auto {
                        device: device.clone(),
                        index: 0,
                    }))?;
                }
                if service.gpu()?.read(device, &Field::Fan { index: 0 })?
                    != (Setting::Fan {
                        index: 0,
                        percent: Some(77),
                    })
                {
                    return Err(IsgError::new(
                        ErrorKind::Readback,
                        "external fan target was not preserved",
                    ));
                }
            }
            SimScenario::PinImbalance => {
                let ceiling = service.store.protection_ceiling(device)?;
                let actual = service.gpu()?.read(device, &Field::PowerLimit)?;
                if ceiling != Some(200_000) || actual != (Setting::PowerLimit { mw: 200_000 }) {
                    return Err(IsgError::new(
                        ErrorKind::Readback,
                        format!("emergency ceiling {ceiling:?} mW and configured readback {actual:?} do not match the fixture"),
                    ));
                }
            }
            _ => {}
        }
        Ok(Some(ScenarioResult {
            device: device.clone(),
            scenario: self.params.scenario,
            applied_steps: self.applied,
        }))
    }

    pub(crate) fn finish(self, service: &mut Service, failed: bool) -> IsgResult<()> {
        let device = &self.params.device;
        if let Some(old) = self.prior_guard {
            if service
                .cap(device)
                .is_ok_and(|cap| cap.identity == self.identity)
            {
                service
                    .guards
                    .insert((device.clone(), old.policy.connector.clone()), old);
            }
        }
        if failed {
            if let Some(t) = self.trial {
                if service
                    .trial_for(device)?
                    .is_some_and(|active| active.transaction == t.transaction)
                {
                    let report = service.recover(&t, "scenario interrupted")?;
                    if report.outcome != ApplyOutcome::Restored {
                        return Err(conflict(format!(
                            "interrupted scenario recovery is {:?}",
                            report.outcome
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

fn watchdog_setting(service: &mut Service, cap: &DeviceCaps) -> IsgResult<Setting> {
    let device = &cap.identity.bdf;
    for offset in &cap.offsets {
        if offset.domain != ClockDomain::Graphics
            || !matches!(
                offset.write_support,
                WriteSupport::Verified | WriteSupport::Untested
            )
        {
            continue;
        }
        let step = i64::from(offset.step_mhz.unwrap_or(1));
        if step == 0 {
            continue;
        }
        let min = -(-i64::from(offset.min_mhz)).div_euclid(step) * step;
        let max = i64::from(offset.max_mhz).div_euclid(step) * step;
        if min > max {
            continue;
        }
        let field = Field::ClockOffset {
            domain: offset.domain,
            pstate: offset.pstate,
        };
        let Ok(Setting::ClockOffset { mhz, .. }) = service.gpu()?.read(device, &field) else {
            continue;
        };
        if let Some(target) = [max, min]
            .into_iter()
            .find(|target| *target != i64::from(mhz))
        {
            return Ok(Setting::ClockOffset {
                domain: offset.domain,
                pstate: offset.pstate,
                mhz: target as i32,
            });
        }
    }
    if let Some([min, max]) = cap.temperature_limit_c {
        if let Ok(Setting::TemperatureLimit { c }) =
            service.gpu()?.read(device, &Field::TemperatureLimit)
        {
            if let Some(target) = [min, max].into_iter().find(|target| *target != c) {
                return Ok(Setting::TemperatureLimit { c: target });
            }
        }
    }
    Err(IsgError::unsupported(
        "no distinct reversible setting is available for the watchdog trial",
    ))
}
