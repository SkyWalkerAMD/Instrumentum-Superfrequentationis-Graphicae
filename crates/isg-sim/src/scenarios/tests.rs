use super::*;
use crate::machine::{Actor, Machine};
use isg_fan_engine::{
    confirm_fan_write, fan_release_action, prepare_fan_write, FanController, FanRelease,
};
use isg_nvml_hal::{apply_transaction, write_verified, GpuBackend, LEGACY_GLOBAL_PSTATE};
use isg_protocol::*;
use isg_safeguard_engine::{
    watchdog_action, AlarmState, Safeguard, WatchdogAction, WatchdogEvent, WithdrawReason,
    WriteResult,
};
use isg_telemetry_bus::TelemetryBus;

// Exercise the same equipment operations as the socket server, without Linux filesystem setup.
impl GpuBackend for Machine {
    fn devices(&mut self) -> IsgResult<Vec<DeviceCaps>> {
        self.caps()
    }
    fn read(&mut self, device: &PciBdf, field: &Field) -> IsgResult<Setting> {
        self.access(device, field, None, &Actor::default())?
            .ok_or_else(|| IsgError::new(ErrorKind::Readback, "missing equipment read"))
    }
    fn write(&mut self, device: &PciBdf, setting: &Setting) -> IsgResult<()> {
        self.access(device, &setting.field(), Some(setting), &Actor::default())
            .map(drop)
    }
    fn readings(&mut self, device: &PciBdf, epoch: u64, _now_ns: u64) -> IsgResult<Vec<Reading>> {
        Machine::readings(self, device, epoch)
    }
}

fn equipment(driver: u32, index: usize) -> (Machine, PciBdf) {
    let mut machine = Machine::new("modern-pair", driver).unwrap();
    let device = machine.devices[index].identity.bdf.clone();
    machine
        .inject(&device, &SimFault::Advance { ms: 7000 }, &Actor::default())
        .unwrap();
    (machine, device)
}

fn replay(
    machine: &mut Machine,
    device: &PciBdf,
    scenario: SimScenario,
    mut poll: impl FnMut(&mut Machine, &SimFault),
) {
    let start_ns = machine.now_ns;
    for fault in scenario_steps(scenario, device) {
        let fault = scenario_step_at(fault, start_ns).unwrap();
        machine.inject(device, &fault, &Actor::default()).unwrap();
        poll(machine, &fault);
    }
}

fn publish(machine: &mut Machine, device: &PciBdf, bus: &mut TelemetryBus) -> TelemetryFrame {
    for reading in machine.readings(device, bus.epoch()).unwrap() {
        bus.ingest(reading, machine.now_ns).unwrap();
    }
    bus.snapshot(machine.now_ns)
}

fn channel<'a>(frame: &'a TelemetryFrame, channel: &str, metric: &str) -> &'a Sample {
    frame
        .samples
        .iter()
        .find(|s| s.key.channel_id == channel && s.key.metric == metric)
        .unwrap()
}

fn fan(percent: Option<u8>) -> Setting {
    Setting::Fan { index: 0, percent }
}

#[test]
fn thermal_wave_holds_duty_inside_and_at_the_hysteresis_boundary() {
    let (mut machine, device) = equipment(570, 0);
    let mut bus = TelemetryBus::new(1);
    let fan_caps = machine.caps().unwrap()[0].fans[0].clone();
    let mut controller = FanController::new(scenario_fan_policy(), fan_caps).unwrap();
    let start = machine.now_ns;
    let mut poll = |m: &mut Machine| {
        let frame = publish(m, &device, &mut bus);
        let core = channel(&frame, "gpu", "gpu_temperature");
        if let Some(temp) = bus
            .fresh_for_control(&core.key, m.now_ns)
            .and_then(|s| s.value)
        {
            if let Some(setting) = controller.tick(temp, m.now_ns, false).unwrap() {
                m.write(&device, &setting).unwrap();
            }
        }
    };
    poll(&mut machine);
    let mut observations = vec![];
    replay(
        &mut machine,
        &device,
        SimScenario::ThermalCycle,
        |m, fault| {
            poll(m);
            if let SimFault::Temperature { c } = fault {
                let duty = m.read(&device, &Field::Fan { index: 0 }).unwrap();
                observations.push(((m.now_ns - start) / NS_PER_MS, *c, duty));
            }
        },
    );
    let expected = [
        (250, 40, 40),
        (500, 60, 60),
        (750, 74, 74),
        (1000, 72, 74),
        (1250, 70, 74),
        (1500, 69, 69),
        (1750, 56, 56),
        (2000, 40, 40),
    ]
    .map(|(ms, c, duty)| (ms, c, fan(Some(duty))));
    assert_eq!(observations, expected);
    let writes: Vec<_> = machine
        .operations
        .iter()
        .filter(|op| op.direction == "write")
        .map(|op| (op.at_ns - start) / NS_PER_MS)
        .collect();
    assert_eq!(writes, [0, 250, 500, 750, 1500, 1750, 2000]);
}

#[test]
fn six_pin_spread_trips_at_the_hold_deadline_and_writes_the_device_minimum() {
    for index in [0, 1] {
        let (mut machine, device) = equipment(620, index);
        let other = machine.devices[1 - index].clone();
        let policy = scenario_guard_policy(&device);
        let connector = policy.connector.clone();
        let mut guard = Safeguard::new(policy).unwrap();
        let start = machine.now_ns;
        let mut decisions = vec![];
        let mut writes = vec![];
        replay(&mut machine, &device, SimScenario::PinImbalance, |m, _| {
            let Some(frame) = m.psu(&device, Some(&connector)).unwrap() else {
                return;
            };
            let caps = m.caps().unwrap()[index].clone();
            let bounds = caps.power.as_ref().unwrap();
            let Setting::PowerLimit { mw: current } = m.read(&device, &Field::PowerLimit).unwrap()
            else {
                unreachable!()
            };
            if let Some(limit) = guard.observe(&frame, m.now_ns, bounds, current).unwrap() {
                assert_eq!(bounds.default_mw * 3 / 4, 180_000);
                assert_eq!(bounds.min_mw, 200_000);
                let (err, actual, verified) =
                    write_verified(m, &device, &caps, &Setting::PowerLimit { mw: limit });
                assert!(verified && err.is_none());
                let Some(Setting::PowerLimit { mw }) = actual else {
                    panic!("missing power readback")
                };
                guard.complete_write(limit, Ok(mw)).unwrap();
                writes.push(((m.now_ns - start) / NS_PER_MS, mw));
            }
            decisions.push(((m.now_ns - start) / NS_PER_MS, guard.status().state));
        });
        assert!(decisions.contains(&(1, AlarmState::Normal)));
        assert!(decisions.contains(&(51, AlarmState::Holding)));
        assert!(decisions.contains(&(150, AlarmState::Holding)));
        assert_eq!(decisions.last(), Some(&(151, AlarmState::Triggered)));
        assert_eq!(writes, [(151, 200_000)]);
        assert_eq!(
            guard.status().last_attempt.unwrap().result,
            WriteResult::Verified {
                readback_mw: 200_000
            }
        );
        assert_eq!(
            machine.read(&device, &Field::PowerLimit).unwrap(),
            Setting::PowerLimit { mw: 200_000 }
        );
        assert_eq!(
            machine
                .read(&other.identity.bdf, &Field::PowerLimit)
                .unwrap(),
            Setting::PowerLimit {
                mw: other.power_mw()
            }
        );
        let frame = machine.psu(&device, Some(&connector)).unwrap().unwrap();
        assert_eq!(frame.pins_ma, IMBALANCED_MA.map(Some));
        assert_eq!(frame.firmware_alarm, Some(false));
        assert_eq!(frame.currents_at_ns, Some(start + 151 * NS_PER_MS));
        assert!(!frame.currents_stale && !frame.alarm_stale);
        assert!(machine
            .psu(&other.identity.bdf, Some(&connector))
            .unwrap()
            .is_none());
        if index == 1 {
            assert!(machine
                .psu(&other.identity.bdf, Some("c0"))
                .unwrap()
                .is_some());
        }
    }
}

#[test]
fn provider_timeouts_keep_last_successful_currents_and_independent_live_alarm() {
    let (mut machine, device) = equipment(570, 1);
    let mut bus = TelemetryBus::new(7);
    for _ in 0..2 {
        let start = machine.now_ns;
        replay(
            &mut machine,
            &device,
            SimScenario::StaleTelemetry,
            |m, fault| {
                let frame = publish(m, &device, &mut bus);
                let core = channel(&frame, "gpu", "gpu_temperature");
                if matches!(fault, SimFault::Temperature { .. }) {
                    assert_eq!(core.value, Some(58.0));
                    assert!(bus.fresh_for_control(&core.key, m.now_ns).is_some());
                }
                if matches!(fault, SimFault::Stale { .. }) {
                    // This read failed only 50 ms after capture, still within the successful sample's TTL.
                    assert_eq!(core.last_status, SampleStatus::Timeout);
                    assert!(core.stale && bus.fresh_for_control(&core.key, m.now_ns).is_none());
                }
            },
        );
        let frame = publish(&mut machine, &device, &mut bus);
        let core = channel(&frame, "gpu", "gpu_temperature");
        assert_eq!(core.collected_at_mono_ns, Some(start + NS_PER_MS));
        assert_eq!(core.value, Some(58.0));
        assert!(core.stale);
        for (index, ma) in BALANCED_MA.iter().enumerate() {
            let pin = channel(&frame, &format!("c1.pin{}", index + 1), "current");
            assert_eq!(pin.key.provider, "sim.hid-psu");
            assert_eq!(pin.value, Some(f64::from(*ma) / 1000.0));
            assert_eq!(pin.last_status, SampleStatus::Timeout);
            assert_eq!(pin.collected_at_mono_ns, Some(start + NS_PER_MS));
            assert!(pin.stale && bus.fresh_for_control(&pin.key, machine.now_ns).is_none());
        }
        let alarm = channel(&frame, "c1", "firmware_alarm");
        assert_eq!(alarm.value, Some(0.0));
        assert_eq!(alarm.collected_at_mono_ns, Some(start + 51 * NS_PER_MS));
        assert!(!alarm.stale);
        let memory = channel(&frame, "memory", "memory_temperature");
        assert_eq!(
            (memory.value, memory.last_status),
            (None, SampleStatus::Unsupported)
        );
    }
}

#[test]
fn watchdog_withdraws_a_changed_offset_on_the_deadline_and_restores_its_prior_value() {
    let (mut machine, device) = equipment(570, 0);
    let cap = machine.caps().unwrap().remove(0);
    let offset = |mhz| Setting::ClockOffset {
        domain: ClockDomain::Graphics,
        pstate: 0,
        mhz,
    };
    machine.write(&device, &offset(35)).unwrap();
    let start = machine.now_ns;
    let requested = offset(240);
    let apply = ApplyParams {
        device: device.clone(),
        transaction: "watchdog-preset".into(),
        settings: vec![requested.clone()],
        timeout_s: SCENARIO_WATCHDOG_TIMEOUT_S,
    };
    let report = apply_transaction(&mut machine, &apply).unwrap();
    assert_eq!(report.outcome, ApplyOutcome::Applied);
    assert_eq!(report.steps[0].readback.as_ref(), Some(&requested));
    let baseline = report.steps[0].before.clone().unwrap();
    assert_eq!(baseline, offset(35));
    let trial = Trial {
        identity: cap.identity.clone(),
        transaction: apply.transaction,
        boot_id: machine.boot_id.clone(),
        deadline_ns: start + u64::from(apply.timeout_s) * 1_000_000_000,
        before: vec![baseline.clone()],
        requested: apply.settings,
        phase: TrialPhase::Pending,
        profile: None,
        optional_clock_cap: None,
    };
    let mut seen = vec![];
    replay(
        &mut machine,
        &device,
        SimScenario::WatchdogTimeout,
        |m, _| {
            let action = watchdog_action(&trial, m.now_ns, WatchdogEvent::Tick);
            if action == WatchdogAction::Withdraw(WithdrawReason::Deadline) {
                let (err, actual, verified) = write_verified(m, &device, &cap, &baseline);
                assert!(err.is_none() && verified);
                assert_eq!(actual, Some(baseline.clone()));
            }
            seen.push((
                (m.now_ns - start) / NS_PER_MS,
                action,
                m.read(&device, &requested.field()).unwrap(),
            ));
        },
    );
    assert_eq!(
        seen,
        [
            (999, WatchdogAction::Continue, requested),
            (
                1000,
                WatchdogAction::Withdraw(WithdrawReason::Deadline),
                baseline
            ),
        ]
    );
}

#[test]
fn external_fan_stays_at_77_and_the_previous_controller_relinquishes_ownership() {
    let (mut machine, device) = equipment(570, 0);
    let identity = machine.devices[0].identity.clone();
    let start = machine.now_ns;
    let field = Field::Fan { index: 0 };
    let observed = machine.read(&device, &field).unwrap();
    let claim = prepare_fan_write(&identity, 0, 45, "isgd", &observed, None).unwrap();
    machine.write(&device, &fan(Some(45))).unwrap();
    let owner =
        confirm_fan_write(&claim, &identity, &machine.read(&device, &field).unwrap()).unwrap();
    let mut bus = TelemetryBus::new(1);
    replay(&mut machine, &device, SimScenario::ExternalFan, |m, _| {
        publish(m, &device, &mut bus);
    });
    let actual = machine.read(&device, &field).unwrap();
    assert_eq!(actual, fan(Some(77)));
    assert_eq!(
        fan_release_action(&owner, &identity, &actual).unwrap(),
        FanRelease::External
    );
    assert_eq!(
        prepare_fan_write(&identity, 0, 45, "isgd", &actual, Some(&owner))
            .unwrap_err()
            .kind,
        ErrorKind::Conflict
    );
    let external: Vec<_> = machine
        .operations
        .iter()
        .filter(|op| op.actor.role == "external")
        .collect();
    assert_eq!(external.len(), 1);
    assert!(external[0].accepted && external[0].changed);
    assert_eq!(external[0].at_ns, start + NS_PER_MS);
    let snapshot = bus.snapshot(machine.now_ns);
    for (metric, value) in [("manual", 1.0), ("target", 77.0)] {
        let reported = channel(&snapshot, "fan0", metric);
        assert_eq!(reported.value, Some(value));
        assert!(!reported.stale);
    }
    assert_eq!(
        machine.read(&device, &Field::Fan { index: 1 }).unwrap(),
        Setting::Fan {
            index: 1,
            percent: None
        }
    );
}

#[test]
fn mixed_export_table_changes_real_call_availability_on_modern_and_legacy_releases() {
    for driver in [535, 570, 590, 620] {
        let (mut machine, device) = equipment(driver, 0);
        let start = machine.now_ns;
        replay(&mut machine, &device, SimScenario::DriverMix, |m, fault| {
            if matches!(fault, SimFault::DropSymbol { name } if name == "nvmlDeviceGetClockOffsets")
            {
                let cap = &m.caps().unwrap()[0];
                assert_eq!(
                    cap.resolve_offset_pstate(ClockDomain::Graphics, AUTO_CLOCK_PSTATE)
                        .unwrap(),
                    LEGACY_GLOBAL_PSTATE
                );
            }
        });
        assert_eq!(machine.now_ns - start, 50 * NS_PER_MS);
        let cap = &machine.caps().unwrap()[0];
        assert_eq!(cap.driver, crate::device::driver_version(driver).unwrap());
        for (domain, pstate, api, support) in [
            (
                ClockDomain::Graphics,
                0,
                OffsetApi::ClockOffsets,
                WriteSupport::ReadOnly,
            ),
            (
                ClockDomain::Memory,
                0,
                OffsetApi::ClockOffsets,
                WriteSupport::ReadOnly,
            ),
            (
                ClockDomain::Graphics,
                LEGACY_GLOBAL_PSTATE,
                OffsetApi::LegacyVfOffset,
                WriteSupport::Untested,
            ),
            (
                ClockDomain::Memory,
                LEGACY_GLOBAL_PSTATE,
                OffsetApi::LegacyVfOffset,
                WriteSupport::ReadOnly,
            ),
        ] {
            let scope = cap
                .offsets
                .iter()
                .find(|scope| scope.domain == domain && scope.pstate == pstate)
                .unwrap();
            assert_eq!((scope.api, scope.write_support), (api, support));
            let setting = Setting::ClockOffset {
                domain,
                pstate,
                mhz: 50,
            };
            let before = machine.read(&device, &setting.field()).unwrap();
            let written = machine.write(&device, &setting);
            if support == WriteSupport::ReadOnly {
                assert_eq!(written.unwrap_err().kind, ErrorKind::Unsupported);
                assert!(!machine.operations.last().unwrap().called);
                assert_eq!(machine.read(&device, &setting.field()).unwrap(), before);
            } else {
                written.unwrap();
                assert_eq!(machine.read(&device, &setting.field()).unwrap(), setting);
            }
        }
    }
}

#[test]
fn timestamp_overflow_is_rejected_before_an_equipment_injection() {
    let fault = psu_sample("c0", 1, Some(BALANCED_MA));
    assert_eq!(
        scenario_step_at(fault, u64::MAX).unwrap_err().kind,
        ErrorKind::Invalid
    );
}
