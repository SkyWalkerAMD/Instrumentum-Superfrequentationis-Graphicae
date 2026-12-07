use super::*;
use isg_protocol::{
    DeviceIdentity, Reading, SampleStatus, StreamKey, TimeBasis, Trial, TrialPhase,
};

fn policy(source: AlarmSource) -> SafeguardPolicy {
    SafeguardPolicy {
        connector: "c0".into(),
        source,
        pin_limit_ma: 11_000,
        spread_limit_ma: 4_000,
        hold_ms: 0,
        recovery_ms: 0,
        ttl_ms: 200,
        average_four: false,
    }
}

fn power() -> PowerCaps {
    PowerCaps {
        min_mw: 120_000,
        default_mw: 240_000,
        max_mw: 300_000,
        step_mw: Some(1000),
    }
}

fn report(at_ms: u64, flag: bool) -> PsuFrame {
    PsuFrame {
        connector: "c0".into(),
        pins_ma: [Some(6_000); 6],
        currents_at_ns: Some(at_ms * NS_PER_MS),
        currents_stale: false,
        firmware_alarm: Some(flag),
        alarm_at_ns: Some(at_ms * NS_PER_MS),
        alarm_stale: false,
    }
}

fn check(guard: &mut Safeguard, frame: &PsuFrame, now_ms: u64) -> Option<u32> {
    guard
        .observe(frame, now_ms * NS_PER_MS, &power(), 240_000)
        .unwrap()
}

#[test]
fn all_six_pins_must_come_from_the_bound_connector() {
    let mut guard = Safeguard::new(policy(AlarmSource::Software)).unwrap();
    let mut frame = report(0, true);
    frame.pins_ma = [Some(11_000); 6];
    assert_eq!(check(&mut guard, &frame, 0), None);
    frame.currents_at_ns = Some(NS_PER_MS);
    frame.pins_ma = [6_000, 10_000, 8_000, 8_000, 8_000, 8_000].map(Some);
    assert_eq!(check(&mut guard, &frame, 1), None);
    frame.pins_ma[0] = Some(5_999);
    frame.currents_at_ns = Some(2 * NS_PER_MS);
    frame.connector = "c1".into();
    assert_eq!(check(&mut guard, &frame, 2), None);
    frame.connector = "c0".into();
    frame.pins_ma[5] = None;
    assert_eq!(check(&mut guard, &frame, 2), None);
    assert_eq!(guard.status().state, AlarmState::Unknown);
    frame.currents_at_ns = Some(3 * NS_PER_MS);
    frame.pins_ma[5] = Some(8_000);
    assert_eq!(check(&mut guard, &frame, 3), Some(180_000));
}

#[test]
fn sustained_fresh_alarm_fires_at_deadline_once_and_leaves_a_readback() {
    let mut config = policy(AlarmSource::Firmware);
    config.hold_ms = 5_000;
    let mut guard = Safeguard::new(config).unwrap();
    for t in (0..5000).step_by(100) {
        assert_eq!(check(&mut guard, &report(t, true), t), None);
    }
    assert_eq!(check(&mut guard, &report(4999, true), 4999), None);
    assert_eq!(check(&mut guard, &report(5000, true), 5000), Some(180_000));
    guard.complete_write(180_000, Ok(180_000)).unwrap();
    assert_eq!(
        guard.status().last_attempt.unwrap().result,
        WriteResult::Verified {
            readback_mw: 180_000
        }
    );
    assert_eq!(check(&mut guard, &report(5001, true), 5001), None);
    assert_eq!(check(&mut guard, &report(5002, false), 5002), None);
    assert_eq!(guard.status().state, AlarmState::Normal);
    assert_eq!(guard.protected_limit_mw(), Some(180_000));
    guard.disconnect();
    assert_eq!(guard.protected_limit_mw(), Some(180_000));
}

#[test]
fn collection_gap_and_known_failure_each_break_continuity() {
    let mut config = policy(AlarmSource::Firmware);
    config.hold_ms = 250;
    config.ttl_ms = 100;
    let mut guard = Safeguard::new(config).unwrap();
    for t in [0, 75, 150, 250, 325] {
        assert_eq!(check(&mut guard, &report(t, true), t), None);
    }
    assert_eq!(guard.status().alarm_since_ns, Some(250 * NS_PER_MS));
    let mut failed = report(325, true);
    failed.alarm_stale = true;
    assert_eq!(check(&mut guard, &failed, 330), None);
    assert_eq!(guard.status().state, AlarmState::Unknown);
    assert_eq!(check(&mut guard, &report(325, true), 340), None);
    assert_eq!(guard.status().state, AlarmState::Unknown);
    for t in [350, 400, 450, 500, 550, 599] {
        assert_eq!(check(&mut guard, &report(t, true), t), None);
    }
    assert_eq!(check(&mut guard, &report(600, true), 600), Some(180_000));
    guard.disconnect();
    assert_eq!(check(&mut guard, &report(600, true), 601), None);
    assert_eq!(guard.status().state, AlarmState::Unknown);
    assert_eq!(check(&mut guard, &report(602, true), 602), None);
    assert_eq!(guard.status().alarm_since_ns, Some(602 * NS_PER_MS));
}

#[test]
fn four_slot_filter_counts_distinct_reports() {
    let mut config = policy(AlarmSource::Firmware);
    config.average_four = true;
    let mut guard = Safeguard::new(config).unwrap();
    assert_eq!(check(&mut guard, &report(0, false), 0), None);
    for t in 1..=3 {
        assert_eq!(check(&mut guard, &report(1, true), t), None);
    }
    for t in [4, 5] {
        assert_eq!(check(&mut guard, &report(t, true), t), None);
    }
    assert_eq!(check(&mut guard, &report(6, true), 6), Some(180_000));
}

#[test]
fn display_ages_each_source_without_a_new_observation() {
    let mut guard = Safeguard::new(policy(AlarmSource::Firmware)).unwrap();
    let mut frame = report(100, true);
    frame.alarm_at_ns = Some(0);
    assert_eq!(check(&mut guard, &frame, 100), Some(180_000));
    let view = guard.status_at(200 * NS_PER_MS);
    assert!(view.alarm_stale);
    assert!(!view.currents_stale);
    assert_eq!(view.state, AlarmState::Unknown);
    assert_eq!(view.alarm_at_ns, Some(0));
    assert_eq!(view.currents_at_ns, Some(100 * NS_PER_MS));
    assert_eq!(view.protected_limit_mw, Some(180_000));
}

#[test]
fn rejection_and_mismatch_consume_an_attempt_until_rearmed() {
    let mut config = policy(AlarmSource::Firmware);
    config.recovery_ms = 100;
    let mut guard = Safeguard::new(config).unwrap();
    assert_eq!(check(&mut guard, &report(0, true), 0), Some(180_000));
    let rejection = IsgError::new(ErrorKind::Permission, "driver denied power write");
    assert_eq!(
        guard.complete_write(180_000, Err(rejection.clone())),
        Err(rejection.clone())
    );
    assert_eq!(
        guard.status().last_attempt.unwrap().result,
        WriteResult::Failed {
            error: rejection,
            readback_mw: None
        }
    );
    assert_eq!(check(&mut guard, &report(10, false), 10), None);
    assert_eq!(guard.status().state, AlarmState::Recovering);
    assert_eq!(check(&mut guard, &report(40, true), 40), None);
    for t in [50, 149, 150] {
        assert_eq!(check(&mut guard, &report(t, false), t), None);
    }
    assert_eq!(guard.status().state, AlarmState::Normal);
    assert_eq!(check(&mut guard, &report(151, true), 151), Some(180_000));
    assert_eq!(
        guard.complete_write(180_000, Ok(240_000)).unwrap_err().kind,
        ErrorKind::Readback
    );
    assert!(matches!(
        guard.status().last_attempt.unwrap().result,
        WriteResult::Failed {
            readback_mw: Some(240_000),
            ..
        }
    ));
    assert_eq!(check(&mut guard, &report(152, true), 152), None);
    assert_eq!(
        guard.complete_write(180_000, Ok(180_000)).unwrap_err().kind,
        ErrorKind::Conflict
    );
}

#[test]
fn either_requires_both_sources_to_clear_and_only_one_fresh_positive_to_trigger() {
    let mut guard = Safeguard::new(policy(AlarmSource::Either)).unwrap();
    let mut frame = report(0, true);
    frame.currents_stale = true;
    assert_eq!(check(&mut guard, &frame, 0), Some(180_000));
    frame = report(1, false);
    frame.currents_stale = true;
    assert_eq!(check(&mut guard, &frame, 1), None);
    assert_eq!(guard.status().state, AlarmState::Unknown);
    frame = report(2, false);
    assert_eq!(check(&mut guard, &frame, 2), None);
    assert_eq!(guard.status().state, AlarmState::Normal);
    frame = report(3, false);
    frame.alarm_stale = true;
    frame.pins_ma = [Some(12_000); 6];
    assert_eq!(check(&mut guard, &frame, 3), Some(180_000));
}

#[test]
fn either_expires_using_the_source_that_still_reports_an_alarm() {
    let mut config = policy(AlarmSource::Either);
    config.hold_ms = 200;
    let mut guard = Safeguard::new(config).unwrap();
    let mut frame = report(10, false);
    frame.pins_ma = [Some(12_000); 6];
    assert_eq!(check(&mut guard, &frame, 10), None);
    frame.firmware_alarm = Some(true);
    frame.alarm_at_ns = Some(100 * NS_PER_MS);
    assert_eq!(check(&mut guard, &frame, 100), None);
    frame.firmware_alarm = Some(false);
    frame.alarm_at_ns = Some(150 * NS_PER_MS);
    assert_eq!(check(&mut guard, &frame, 150), None);
    // Firmware has cleared. The pin report from 10 ms expired at 210 ms.
    for t in [250, 350, 449] {
        frame.currents_at_ns = Some(t * NS_PER_MS);
        assert_eq!(check(&mut guard, &frame, t), None);
        assert_eq!(guard.status().alarm_since_ns, Some(250 * NS_PER_MS));
    }
    frame.currents_at_ns = Some(450 * NS_PER_MS);
    assert_eq!(check(&mut guard, &frame, 450), Some(180_000));
}

#[test]
fn either_uses_collection_order_when_both_sources_change_in_one_frame() {
    let mut config = policy(AlarmSource::Either);
    config.hold_ms = 250;
    let mut cleared = Safeguard::new(config.clone()).unwrap();
    let mut overlapped = Safeguard::new(config).unwrap();
    for guard in [&mut cleared, &mut overlapped] {
        assert_eq!(check(guard, &report(0, true), 0), None);
    }
    let mut frame = report(250, false);
    frame.alarm_at_ns = Some(100 * NS_PER_MS);
    frame.currents_at_ns = Some(150 * NS_PER_MS);
    frame.pins_ma = [Some(12_000); 6];
    // First history was normal from the firmware clear at 100 ms to the pin
    // alarm at 150 ms. The second history has overlapping positive coverage.
    assert_eq!(check(&mut cleared, &frame, 250), None);
    assert_eq!(cleared.status().alarm_since_ns, Some(250 * NS_PER_MS));
    frame.firmware_alarm = Some(true);
    frame.alarm_at_ns = Some(250 * NS_PER_MS);
    assert_eq!(check(&mut overlapped, &frame, 250), Some(180_000));
}

#[test]
fn emergency_floor_respects_hardware_grid_limits_and_current_setting() {
    let mut caps = PowerCaps {
        min_mw: 101,
        default_mw: 251,
        max_mw: 350,
        step_mw: Some(10),
    };
    assert_eq!(emergency_limit(&caps, 250).unwrap(), Some(181));
    assert_eq!(emergency_limit(&caps, 185).unwrap(), Some(185));
    assert_eq!(
        emergency_limit(&caps, 99).unwrap_err().kind,
        ErrorKind::Readback
    );
    caps.step_mw = None;
    assert_eq!(emergency_limit(&caps, 250).unwrap(), Some(188));
    caps.max_mw = 188;
    assert_eq!(emergency_limit(&caps, 185).unwrap(), None);
    caps.min_mw = 185;
    caps.default_mw = 200;
    assert_eq!(emergency_limit(&caps, 188).unwrap(), Some(185));
    caps.max_mw = u32::MAX;
    caps.default_mw = u32::MAX;
    assert_eq!(
        emergency_limit(&caps, u32::MAX).unwrap(),
        Some(3_221_225_471)
    );
    caps.step_mw = Some(0);
    assert!(emergency_limit(&caps, u32::MAX).is_err());
    let mut guard = Safeguard::new(policy(AlarmSource::Firmware)).unwrap();
    assert_eq!(
        guard
            .observe(&report(0, true), 0, &power(), 144_000)
            .unwrap(),
        None
    );
    assert_eq!(guard.protected_limit_mw(), Some(144_000));
    assert!(guard.status().last_attempt.is_none());
}

#[test]
fn policy_rejects_unusable_time_domain_and_empty_binding() {
    let mut config = policy(AlarmSource::Software);
    config.ttl_ms = 0;
    assert!(Safeguard::new(config.clone()).is_err());
    config.ttl_ms = 1;
    config.hold_ms = u64::MAX;
    assert!(Safeguard::new(config.clone()).is_err());
    config.hold_ms = 0;
    config.connector = " ".into();
    assert!(Safeguard::new(config).is_err());
    assert!(fresh(u64::MAX - 1, u64::MAX, 2));
    assert!(!fresh(10, 9, 3));
}

fn trial() -> Trial {
    Trial {
        identity: DeviceIdentity {
            bdf: "0000:21:00.0".parse().unwrap(),
            uuid: "GPU-A".into(),
            name: "synthetic".into(),
            generation: 1,
        },
        transaction: "try-1".into(),
        boot_id: "boot-1".into(),
        deadline_ns: 1000,
        before: vec![],
        requested: vec![],
        phase: TrialPhase::Pending,
        profile: None,
        optional_clock_cap: None,
    }
}

fn reading() -> Reading {
    Reading {
        key: StreamKey {
            provider: "sim.nvml".into(),
            device_id: "GPU-A".into(),
            channel_id: "gpu".into(),
            metric: "gpu_temperature".into(),
            unit: "C".into(),
        },
        bus_epoch: 2,
        provider_epoch: "provider-1".into(),
        sample_seq: Some(1),
        value: Some(87.0),
        collected_at_mono_ns: Some(100),
        time_basis: TimeBasis::DirectRead,
        status: SampleStatus::Ok,
        ttl_ns: 100,
    }
}

#[test]
fn watchdog_temperature_requires_fresh_named_gpu_input() {
    let trial = trial();
    let mut r = reading();
    let eval = |r: &Reading, identity: &DeviceIdentity, now| {
        watchdog_action(
            &trial,
            now,
            WatchdogEvent::CoreTemperature {
                identity,
                bus_epoch: 2,
                reading: r,
                limit_c: 88.0,
            },
        )
    };
    assert_eq!(eval(&r, &trial.identity, 100), WatchdogAction::Continue);
    r.value = Some(88.0);
    assert_eq!(
        eval(&r, &trial.identity, 199),
        WatchdogAction::Withdraw(WithdrawReason::CoreTemperature { c: 88.0 })
    );
    assert_eq!(
        eval(&r, &trial.identity, 200),
        WatchdogAction::InputUnavailable
    );
    assert_eq!(
        eval(&r, &trial.identity, 99),
        WatchdogAction::InputUnavailable
    );
    let mut new_gpu = trial.identity.clone();
    new_gpu.generation += 1;
    assert_eq!(eval(&r, &new_gpu, 100), WatchdogAction::InputUnavailable);
    r.bus_epoch = 1;
    assert_eq!(
        eval(&r, &trial.identity, 100),
        WatchdogAction::InputUnavailable
    );
    r.bus_epoch = 2;
    r.status = SampleStatus::Timeout;
    assert_eq!(
        eval(&r, &trial.identity, 100),
        WatchdogAction::InputUnavailable
    );
    r.status = SampleStatus::Ok;
    r.key.metric = "slowdown_temperature".into();
    assert_eq!(
        eval(&r, &trial.identity, 100),
        WatchdogAction::InputUnavailable
    );
    r.key.metric = "gpu_temperature".into();
    r.key.unit = "F".into();
    assert_eq!(
        eval(&r, &trial.identity, 100),
        WatchdogAction::InputUnavailable
    );
    r.key.unit = "C".into();
    r.value = None;
    assert_eq!(
        eval(&r, &trial.identity, 100),
        WatchdogAction::InputUnavailable
    );
}

#[test]
fn watchdog_dispatches_selected_xids_deadline_and_lifecycle_events() {
    let mut trial = trial();
    let mut r = reading();
    r.key.metric = "xid".into();
    r.key.unit = "code".into();
    let xid = |r: &Reading| {
        watchdog_action(
            &trial,
            100,
            WatchdogEvent::Xid {
                identity: &trial.identity,
                bus_epoch: 2,
                reading: r,
                abort_codes: &[79, 109],
            },
        )
    };
    r.value = Some(31.0);
    assert_eq!(xid(&r), WatchdogAction::Continue);
    r.value = Some(79.0);
    assert_eq!(
        xid(&r),
        WatchdogAction::Withdraw(WithdrawReason::Xid { code: 79 })
    );
    r.value = Some(79.5);
    assert_eq!(xid(&r), WatchdogAction::InputUnavailable);
    assert_eq!(
        watchdog_action(&trial, 999, WatchdogEvent::Tick),
        WatchdogAction::Continue
    );
    assert_eq!(
        watchdog_action(&trial, 1000, WatchdogEvent::Tick),
        WatchdogAction::Withdraw(WithdrawReason::Deadline)
    );
    for (event, reason) in [
        (
            WatchdogEvent::PrepareForSleep,
            WithdrawReason::PrepareForSleep,
        ),
        (WatchdogEvent::DeviceLost, WithdrawReason::DeviceLost),
        (WatchdogEvent::BlackScreen, WithdrawReason::BlackScreen),
    ] {
        assert_eq!(
            watchdog_action(&trial, 100, event),
            WatchdogAction::Withdraw(reason)
        );
    }
    trial.phase = TrialPhase::RecoveryClaimed;
    assert_eq!(
        watchdog_action(&trial, 1000, WatchdogEvent::Tick),
        WatchdogAction::Continue
    );
}
