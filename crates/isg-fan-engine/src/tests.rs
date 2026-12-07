use super::*;
use isg_protocol::{DeviceIdentity, FanPoint};

fn policy() -> FanPolicy {
    FanPolicy {
        nodes: vec![
            FanPoint {
                temp_c: 40.0,
                percent: 30.0,
            },
            FanPoint {
                temp_c: 80.0,
                percent: 90.0,
            },
        ],
        mode: FanMode::Linear,
        hysteresis_c: 3.0,
        interval_ms: 100,
        force_refresh: false,
        zero_auto: false,
    }
}

fn caps(index: u32) -> FanCaps {
    FanCaps {
        index,
        min_percent: 20,
        max_percent: 100,
        manual: true,
        restore_auto: true,
    }
}

fn fan(percent: Option<u8>) -> Setting {
    Setting::Fan { index: 1, percent }
}

fn identity() -> DeviceIdentity {
    DeviceIdentity {
        uuid: "GPU-test".to_owned(),
        bdf: "0000:41:00.0".parse().unwrap(),
        name: "Example".to_owned(),
        generation: 2,
    }
}

#[test]
fn exact_period_consumes_queued_force_once_and_missed_ticks_coalesce() {
    let mut controller = FanController::new(policy(), caps(1)).unwrap();
    let period = 100 * NS_PER_MS;
    assert_eq!(
        controller.tick(60.0, 0, false).unwrap(),
        Some(fan(Some(60)))
    );
    assert_eq!(controller.tick(59.0, period - 1, true).unwrap(), None);
    assert_eq!(controller.request_cache(), (Some(60), 60.0));
    assert_eq!(
        controller.tick(59.0, period, false).unwrap(),
        Some(fan(Some(58)))
    );
    assert_eq!(controller.tick(58.0, 2 * period, false).unwrap(), None);
    assert_eq!(controller.request_cache(), (Some(58), 59.0));
    assert_eq!(
        controller.tick(80.0, u64::MAX, false).unwrap(),
        Some(fan(Some(90)))
    );
    assert_eq!(controller.tick(40.0, u64::MAX, false).unwrap(), None);
    assert_eq!(
        controller.tick(40.0, period, true).unwrap_err().kind,
        ErrorKind::Stale
    );
}

#[test]
fn invalid_sample_preserves_previous_tick_and_latches() {
    let mut controller = FanController::new(policy(), caps(1)).unwrap();
    assert!(controller.tick(f64::NAN, 42, true).is_err());
    assert_eq!(controller.request_cache(), (None, 0.0));
    assert_eq!(
        controller.tick(60.0, 42, false).unwrap(),
        Some(fan(Some(60)))
    );
    assert!(controller
        .tick(f64::INFINITY, 100 * NS_PER_MS + 42, false)
        .is_err());
    assert_eq!(
        controller.tick(80.0, 100 * NS_PER_MS + 42, false).unwrap(),
        Some(fan(Some(90)))
    );
}

#[test]
fn validates_nodes_limits_capabilities_and_timing() {
    let mut p = policy();
    p.nodes.resize(8, *p.nodes.last().unwrap());
    p.interval_ms = 60_000;
    p.hysteresis_c = 15.0;
    assert!(FanController::new(p.clone(), caps(1)).is_ok());
    p.nodes.push(*p.nodes.last().unwrap());
    assert!(FanController::new(p, caps(1)).is_err());
    for interval in [0, 99, 60_001, u64::MAX] {
        assert!(FanController::new(
            FanPolicy {
                interval_ms: interval,
                ..policy()
            },
            caps(1)
        )
        .is_err());
    }
    for threshold in [f64::NAN, f64::INFINITY, -0.1, 15.01] {
        assert!(FanController::new(
            FanPolicy {
                hysteresis_c: threshold,
                ..policy()
            },
            caps(1)
        )
        .is_err());
    }
    for value in [f64::NAN, -0.5, 101.0, f64::INFINITY, 29.0] {
        let mut p = policy();
        p.nodes[1].percent = value;
        assert!(FanController::new(p, caps(1)).is_err());
    }
    let mut p = policy();
    p.nodes[0].temp_c = f64::NEG_INFINITY;
    assert!(FanController::new(p, caps(1)).is_err());
    assert!(FanController::new(
        policy(),
        FanCaps {
            max_percent: 10,
            ..caps(1)
        }
    )
    .is_err());
    assert!(FanController::new(
        policy(),
        FanCaps {
            manual: false,
            ..caps(1)
        }
    )
    .is_err());
    assert!(FanController::new(
        policy(),
        FanCaps {
            restore_auto: false,
            ..caps(1)
        }
    )
    .is_err());
}

#[test]
fn stable_insertion_and_wide_finite_temperatures() {
    let mut p = policy();
    p.nodes = vec![
        FanPoint {
            temp_c: 60.0,
            percent: 40.0,
        },
        FanPoint {
            temp_c: 40.0,
            percent: 20.0,
        },
        FanPoint {
            temp_c: 60.0,
            percent: 70.0,
        },
    ];
    let ch = FanController::new(p.clone(), caps(1)).unwrap();
    assert_eq!(ch.raw_percent(50.0).unwrap(), Some(30.0));
    assert_eq!(ch.raw_percent(60.0).unwrap(), Some(70.0));
    p.nodes = vec![
        FanPoint {
            temp_c: -f64::MAX,
            percent: 0.0,
        },
        FanPoint {
            temp_c: f64::MAX,
            percent: 100.0,
        },
    ];
    assert_eq!(
        FanController::new(p, caps(1))
            .unwrap()
            .raw_percent(0.0)
            .unwrap(),
        Some(50.0)
    );
}

#[test]
fn independent_group_uses_leader_limits_and_actual_hardware_indices() {
    let channels = vec![
        (
            false,
            FanController::new(
                policy(),
                FanCaps {
                    min_percent: 40,
                    ..caps(3)
                },
            )
            .unwrap(),
        ),
        (true, FanController::new(policy(), caps(7)).unwrap()),
    ];
    let mut group = FanGroup::new(FanControlMode::Independent, channels).unwrap();
    let writes = group.tick(40.0, 0, false).unwrap();
    assert_eq!(
        writes,
        [FanDispatch {
            indices: vec![7],
            percent: Some(40)
        }]
    );
    assert_eq!(
        group.request_caches().collect::<Vec<_>>(),
        [(None, 0.0), (Some(40), 40.0)]
    );
}

#[test]
fn crash_before_or_after_a_write_and_repeated_cleanup() {
    let gpu = identity();
    let auto = fan(None);
    let old = fan(Some(60));
    let new = fan(Some(70));
    let initial = prepare_fan_write(&gpu, 1, 60, "service", &auto, None).unwrap();
    assert_eq!(
        fan_release_action(&initial, &gpu, &auto).unwrap(),
        FanRelease::AlreadyAuto
    );
    let owned = confirm_fan_write(&initial, &gpu, &old).unwrap();
    let pending = prepare_fan_write(&gpu, 1, 70, "service", &old, Some(&owned)).unwrap();
    assert_eq!(pending.previous_percent, Some(60));
    for current in [&old, &new] {
        assert_eq!(
            fan_release_action(&pending, &gpu, current).unwrap(),
            FanRelease::Restore(auto.clone())
        );
    }
    let settled = confirm_fan_write(&pending, &gpu, &new).unwrap();
    assert_eq!(settled.previous_percent, None);
    assert_eq!(
        fan_release_action(&settled, &gpu, &old).unwrap(),
        FanRelease::External
    );
    assert_eq!(
        fan_release_action(&settled, &gpu, &new).unwrap(),
        FanRelease::Restore(auto.clone())
    );
    assert_eq!(
        fan_release_action(&settled, &gpu, &auto).unwrap(),
        FanRelease::AlreadyAuto
    );
    assert_eq!(
        confirm_fan_write(&pending, &gpu, &old).unwrap_err().kind,
        ErrorKind::Readback
    );
}

#[test]
fn respect_external_manual_and_fence_live_writes_after_rebind() {
    let gpu = identity();
    let auto = fan(None);
    let ours = fan(Some(60));
    let external = fan(Some(75));
    assert_eq!(
        prepare_fan_write(&gpu, 1, 75, "first", &external, None)
            .unwrap_err()
            .kind,
        ErrorKind::Conflict
    );
    let owner = prepare_fan_write(&gpu, 1, 60, "first", &auto, None).unwrap();
    for (session, observed) in [("second", &ours), ("first", &external), ("first", &auto)] {
        assert_eq!(
            prepare_fan_write(&gpu, 1, 70, session, observed, Some(&owner))
                .unwrap_err()
                .kind,
            ErrorKind::Conflict
        );
    }
    assert_eq!(
        fan_release_action(&owner, &gpu, &external).unwrap(),
        FanRelease::External
    );
    let rebound = DeviceIdentity {
        generation: 3,
        ..gpu.clone()
    };
    assert!(prepare_fan_write(&rebound, 1, 70, "first", &ours, Some(&owner)).is_err());
    assert!(confirm_fan_write(&owner, &rebound, &ours).is_err());
    assert_eq!(
        fan_release_action(&owner, &rebound, &ours).unwrap(),
        FanRelease::Restore(auto)
    );
    for other in [
        DeviceIdentity {
            bdf: "0000:42:00.0".parse().unwrap(),
            ..gpu.clone()
        },
        DeviceIdentity {
            uuid: "different-card".into(),
            ..gpu.clone()
        },
    ] {
        assert_eq!(
            fan_release_action(&owner, &other, &ours).unwrap_err().kind,
            ErrorKind::Conflict
        );
    }
    for wrong in [
        Setting::Fan {
            index: 0,
            percent: Some(60),
        },
        Setting::Fan {
            index: 1,
            percent: Some(201),
        },
        Setting::PowerLimit { mw: 200_000 },
    ] {
        assert_eq!(
            fan_release_action(&owner, &gpu, &wrong).unwrap_err().kind,
            ErrorKind::Readback
        );
    }
}
