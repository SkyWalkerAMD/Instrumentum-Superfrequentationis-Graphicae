use isg_amdgpu::{AmdObserver, SimAmd, SimAmdFault};
use isg_protocol::{
    parse_json, AmdFanAnchor, AmdRange, AmdSimScenario, AmdTuning, AmdTuningCaps, AmdTuningRead,
    AmdTuningWrite, Command, ErrorKind, GpuBinding, GpuObservation, GpuVendor, Reading, Request,
    SampleStatus, SimFault,
};

fn read_req(device: &SimAmd) -> AmdTuningRead {
    AmdTuningRead {
        binding: device.binding().clone(),
        require_sim: true,
    }
}

fn write_req(device: &SimAmd, tuning: AmdTuning, clamp: bool) -> AmdTuningWrite {
    AmdTuningWrite {
        binding: device.binding().clone(),
        require_sim: true,
        tuning,
        clamp,
    }
}

fn sample<'a>(obs: &'a GpuObservation, channel: &str, metric: &str) -> &'a Reading {
    obs.readings
        .iter()
        .find(|r| r.key.channel_id == channel && r.key.metric == metric)
        .unwrap_or_else(|| panic!("missing reading {channel}/{metric}"))
}

fn decode_sim_inject(raw: &[u8]) -> SimFault {
    let params = parse_json(raw, 16).expect("valid JSON params");
    let req = Request {
        jsonrpc: "2.0".into(),
        id: 1,
        method: "sim-inject".into(),
        params,
    };
    let Command::SimInject(parsed) = Command::decode(req).expect("decode sim-inject") else {
        panic!("expected SimInject command");
    };
    assert_eq!(parsed.device.as_str(), "0000:7e:00.0");
    parsed.fault
}

#[test]
fn protocol_wire_formats_decode_and_deny_unknown_fields() {
    assert_eq!(
        decode_sim_inject(br#"{"device":"0000:7e:00.0","fault":{"kind":"amd_tuning_fault"}}"#),
        SimFault::AmdTuningFault {
            read: None,
            write: None,
        }
    );
    assert_eq!(
        decode_sim_inject(
            br#"{"device":"0000:7e:00.0","fault":{"kind":"amd_tuning_fault","read":"unsupported"}}"#
        ),
        SimFault::AmdTuningFault {
            read: Some(ErrorKind::Unsupported),
            write: None,
        }
    );
    assert_eq!(
        decode_sim_inject(
            br#"{"device":"0000:7e:00.0","fault":{"kind":"amd_tuning_fault","read":null,"write":"permission"}}"#
        ),
        SimFault::AmdTuningFault {
            read: None,
            write: Some(ErrorKind::Permission),
        }
    );
    assert_eq!(
        decode_sim_inject(
            br#"{"device":"0000:7e:00.0","fault":{"kind":"amd_tuning_caps","capabilities":{"core_min_mhz":{"min":300,"max":2000,"step":50,"step_origin":300},"core_max_mhz":{"min":500,"max":2200,"step":null,"step_origin":null},"voltage_offset_mv":null,"fan_temperature_c":{"min":20,"max":100,"step":1,"step_origin":20},"fan_duty_percent":{"min":0,"max":100,"step":1,"step_origin":0}}}}"#
        ),
        SimFault::AmdTuningCaps {
            capabilities: AmdTuningCaps {
                core_min_mhz: Some(AmdRange {
                    min: 300,
                    max: 2000,
                    step: Some(50),
                    step_origin: Some(300),
                }),
                core_max_mhz: Some(AmdRange {
                    min: 500,
                    max: 2200,
                    step: None,
                    step_origin: None,
                }),
                voltage_offset_mv: None,
                fan_temperature_c: Some(AmdRange {
                    min: 20,
                    max: 100,
                    step: Some(1),
                    step_origin: Some(20),
                }),
                fan_duty_percent: Some(AmdRange {
                    min: 0,
                    max: 100,
                    step: Some(1),
                    step_origin: Some(0),
                }),
            },
        }
    );
    for (wire, scenario) in [
        ("overdrive_clamp", AmdSimScenario::OverdriveClamp),
        ("read_unsupported", AmdSimScenario::ReadUnsupported),
        ("write_unsupported", AmdSimScenario::WriteUnsupported),
        ("device_loss", AmdSimScenario::DeviceLoss),
        ("generation_change", AmdSimScenario::GenerationChange),
        ("reset", AmdSimScenario::Reset),
    ] {
        let raw = format!(
            r#"{{"device":"0000:7e:00.0","fault":{{"kind":"amd_scenario","scenario":"{wire}"}}}}"#
        );
        assert_eq!(
            decode_sim_inject(raw.as_bytes()),
            SimFault::AmdScenario { scenario }
        );
    }

    for invalid in [
        br#"{"device":"0000:7e:00.0","fault":{"kind":"amd_tuning_fault","extra":1}}"#.as_slice(),
        br#"{"device":"0000:7e:00.0","fault":{"kind":"amd_scenario","scenario":"unknown"}}"#
            .as_slice(),
        br#"{"device":"0000:7e:00.0","fault":{"kind":"amd_scenario","scenario":"reset","extra":true}}"#
            .as_slice(),
        br#"{"device":"0000:7e:00.0","fault":{"kind":"amd_tuning_caps","capabilities":{"unknown":null}}}"#
            .as_slice(),
    ] {
        let params = parse_json(invalid, 16).unwrap();
        let req = Request {
            jsonrpc: "2.0".into(),
            id: 2,
            method: "sim-inject".into(),
            params,
        };
        assert!(Command::decode(req).is_err());
    }
}

#[test]
fn lose_device_reconnect_and_generation_change_preserve_tuning_and_invalidate_old_bindings() {
    let mut device = SimAmd::new(10);
    assert!(device.is_online());
    let initial_read = read_req(&device);
    let mut custom = device.read(&initial_read).unwrap().tuning;
    custom.core_min_mhz = 700;
    custom.core_max_mhz = 2500;
    custom.voltage_offset_mv = -30;
    device
        .write(&write_req(&device, custom.clone(), false))
        .unwrap();

    let first_obs = device.observe(1, 100);
    assert_eq!(
        sample(&first_obs, "idle", "gpu_utilization").sample_seq,
        Some(1)
    );
    let second_obs = device.observe(1, 200);
    assert_eq!(
        sample(&second_obs, "idle", "gpu_utilization").sample_seq,
        Some(2)
    );

    device.inject(SimAmdFault::LoseDevice, 0).unwrap();
    assert!(!device.is_online());
    assert_eq!(
        device.read(&initial_read).unwrap_err().kind,
        ErrorKind::DeviceLost
    );
    assert_eq!(
        device
            .write(&write_req(&device, custom.clone(), false))
            .unwrap_err()
            .kind,
        ErrorKind::DeviceLost
    );

    // Non-monotonic generation is rejected atomically without bringing device back online.
    for bad_gen in [0, 9, 10] {
        assert_eq!(
            device
                .inject(SimAmdFault::Reconnect, bad_gen)
                .unwrap_err()
                .kind,
            ErrorKind::Invalid
        );
        assert!(!device.is_online());
        assert_eq!(device.binding().generation, 10);
    }

    device.inject(SimAmdFault::Reconnect, 11).unwrap();
    assert!(device.is_online());
    assert_eq!(device.binding().generation, 11);
    assert_eq!(
        device.read(&initial_read).unwrap_err().kind,
        ErrorKind::Stale
    );
    let reconnected = device.read(&read_req(&device)).unwrap();
    assert_eq!(reconnected.tuning, custom);
    let obs_after_reconnect = device.observe(1, 300);
    obs_after_reconnect.validate().unwrap();
    assert_eq!(
        sample(&obs_after_reconnect, "idle", "gpu_utilization").sample_seq,
        Some(1)
    );
    assert_eq!(
        sample(&obs_after_reconnect, "idle", "gpu_utilization").provider_epoch,
        "11"
    );

    let gen11_read = read_req(&device);
    assert_eq!(
        device
            .inject(SimAmdFault::GenerationChange, 11)
            .unwrap_err()
            .kind,
        ErrorKind::Invalid
    );
    device.inject(SimAmdFault::GenerationChange, 12).unwrap();
    assert!(device.is_online());
    assert_eq!(device.binding().generation, 12);
    assert_eq!(device.read(&gen11_read).unwrap_err().kind, ErrorKind::Stale);
    assert_eq!(device.read(&read_req(&device)).unwrap().tuning, custom);
    let obs_after_gen = device.observe(1, 400);
    assert_eq!(
        sample(&obs_after_gen, "idle", "gpu_utilization").sample_seq,
        Some(1)
    );
}

#[test]
fn replace_device_validates_uuid_atomically_and_restores_defaults() {
    let mut device = SimAmd::new(5);
    let baseline = device.read(&read_req(&device)).unwrap();
    let mut modified = baseline.tuning.clone();
    modified.voltage_offset_mv = -45;
    device.write(&write_req(&device, modified, false)).unwrap();
    device
        .inject(SimAmdFault::Temperature { c: 77 }, 0)
        .unwrap();
    device
        .inject(
            SimAmdFault::AmdTuningFault {
                read: Some(ErrorKind::Permission),
                write: Some(ErrorKind::Unsupported),
            },
            0,
        )
        .unwrap();
    device
        .inject(
            SimAmdFault::Stale {
                metric: "all".into(),
            },
            0,
        )
        .unwrap();
    device.inject(SimAmdFault::LoseDevice, 0).unwrap();

    let too_long = "A".repeat(257);
    for (uuid, next_gen) in [
        ("", 6),
        (" SIM-NEW", 6),
        ("SIM-NEW ", 6),
        ("SIM\nNEW", 6),
        ("SIM\0NEW", 6),
        (too_long.as_str(), 6),
        ("SIM-AMD-REPLACED", 5),
        ("SIM-AMD-REPLACED", 0),
    ] {
        assert_eq!(
            device
                .inject(SimAmdFault::ReplaceDevice { uuid: uuid.into() }, next_gen)
                .unwrap_err()
                .kind,
            ErrorKind::Invalid
        );
        assert!(!device.is_online());
        assert_eq!(device.binding().uuid.as_deref(), Some("SIM-AMD-7E00"));
        assert_eq!(device.binding().generation, 5);
    }

    let old_read = read_req(&device);
    device
        .inject(
            SimAmdFault::ReplaceDevice {
                uuid: "SIM-AMD-REPLACED".into(),
            },
            6,
        )
        .unwrap();
    assert!(device.is_online());
    assert_eq!(device.binding().uuid.as_deref(), Some("SIM-AMD-REPLACED"));
    assert_eq!(device.binding().generation, 6);
    device.binding().validate().unwrap();
    assert_eq!(device.read(&old_read).unwrap_err().kind, ErrorKind::Stale);

    let replaced = device.read(&read_req(&device)).unwrap();
    assert_eq!(replaced.capabilities, baseline.capabilities);
    assert_eq!(replaced.tuning, baseline.tuning);
    let obs = device.observe(2, 500);
    obs.validate().unwrap();
    assert_eq!(sample(&obs, "edge", "gpu_temperature").value, Some(38.0));
    assert_eq!(sample(&obs, "idle", "gpu_utilization").value, Some(0.0));
    assert_eq!(
        sample(&obs, "tuning", "configured_core_max_clock").status,
        SampleStatus::Ok
    );
}

#[test]
fn tuning_faults_enforce_allowed_kinds_atomic_writes_and_overdrive_observe_statuses() {
    let mut device = SimAmd::new(3);
    let read = read_req(&device);
    let baseline = device.read(&read).unwrap();

    for forbidden in [ErrorKind::Invalid, ErrorKind::Internal, ErrorKind::Stale] {
        assert_eq!(
            device
                .inject(
                    SimAmdFault::AmdTuningFault {
                        read: Some(forbidden),
                        write: Some(ErrorKind::Unsupported),
                    },
                    0,
                )
                .unwrap_err()
                .kind,
            ErrorKind::Invalid
        );
        assert_eq!(
            device
                .inject(
                    SimAmdFault::AmdTuningFault {
                        read: Some(ErrorKind::Unsupported),
                        write: Some(forbidden),
                    },
                    0,
                )
                .unwrap_err()
                .kind,
            ErrorKind::Invalid
        );
        // Atomic rejection: previous state stays completely fault-free.
        assert_eq!(device.read(&read).unwrap(), baseline);
    }

    let allowed = [
        (ErrorKind::Unsupported, SampleStatus::Unsupported),
        (ErrorKind::Permission, SampleStatus::PermissionDenied),
        (ErrorKind::Unavailable, SampleStatus::Unavailable),
        (ErrorKind::DeviceLost, SampleStatus::Unavailable),
        (ErrorKind::Conflict, SampleStatus::Unavailable),
        (ErrorKind::Timeout, SampleStatus::Timeout),
        (ErrorKind::Readback, SampleStatus::Unavailable),
        (ErrorKind::Io, SampleStatus::Unavailable),
    ];

    let mut candidate = baseline.tuning.clone();
    candidate.core_max_mhz = 2600;
    for (kind, expected_status) in allowed {
        device
            .inject(
                SimAmdFault::AmdTuningFault {
                    read: Some(kind),
                    write: None,
                },
                0,
            )
            .unwrap();
        assert_eq!(device.read(&read).unwrap_err().kind, kind);
        let obs = device.observe(4, 900);
        obs.validate().unwrap();
        assert_eq!(
            sample(&obs, "idle", "gpu_utilization").status,
            SampleStatus::Ok
        );
        assert_eq!(sample(&obs, "idle", "gpu_utilization").value, Some(0.0));
        assert_eq!(
            sample(&obs, "edge", "gpu_temperature").status,
            SampleStatus::Ok
        );
        assert_eq!(sample(&obs, "edge", "gpu_temperature").value, Some(38.0));

        for (channel, metric) in [
            ("tuning", "configured_core_min_clock"),
            ("tuning", "configured_core_max_clock"),
            ("tuning", "configured_voltage_offset"),
            ("fan_curve/0", "configured_fan_temperature"),
            ("fan_curve/0", "configured_fan_duty"),
            ("fan_curve/4", "configured_fan_temperature"),
            ("fan_curve/4", "configured_fan_duty"),
        ] {
            let reading = sample(&obs, channel, metric);
            assert_eq!(
                reading.status, expected_status,
                "{kind:?} -> {channel}/{metric}"
            );
            assert_eq!(reading.value, None);
            assert_eq!(reading.sample_seq, None);
            assert_eq!(reading.collected_at_mono_ns, None);
        }

        device
            .inject(
                SimAmdFault::AmdTuningFault {
                    read: None,
                    write: Some(kind),
                },
                0,
            )
            .unwrap();
        assert_eq!(device.read(&read).unwrap(), baseline);
        assert_eq!(
            device
                .write(&write_req(&device, candidate.clone(), false))
                .unwrap_err()
                .kind,
            kind
        );
        assert_eq!(
            device
                .write(&write_req(&device, candidate.clone(), true))
                .unwrap_err()
                .kind,
            kind
        );
        // Atomic write fault: stored tuning did not mutate.
        assert_eq!(device.read(&read).unwrap(), baseline);
    }

    device
        .inject(
            SimAmdFault::AmdTuningFault {
                read: None,
                write: None,
            },
            0,
        )
        .unwrap();
    let updated = device
        .write(&write_req(&device, candidate.clone(), false))
        .unwrap();
    assert_eq!(updated.tuning, candidate);
}

#[test]
fn amd_tuning_caps_and_overdrive_clamp_handle_snapping_missing_and_malformed_bounds() {
    let mut device = SimAmd::new(7);
    let read = read_req(&device);

    device
        .apply_scenario(AmdSimScenario::OverdriveClamp, 0)
        .unwrap();
    let clamped_state = device.read(&read).unwrap();
    assert_eq!(clamped_state.tuning.core_max_mhz, 2200);
    assert_eq!(
        clamped_state.capabilities.core_max_mhz,
        Some(AmdRange {
            min: 500,
            max: 2200,
            step: Some(50),
            step_origin: Some(500),
        })
    );
    assert_eq!(
        clamped_state.capabilities.voltage_offset_mv,
        Some(AmdRange {
            min: -100,
            max: 0,
            step: Some(10),
            step_origin: Some(0),
        })
    );

    let mut off_grid = clamped_state.tuning.clone();
    off_grid.core_max_mhz = 2125;
    off_grid.voltage_offset_mv = -15;
    assert_eq!(
        device
            .write(&write_req(&device, off_grid.clone(), false))
            .unwrap_err()
            .kind,
        ErrorKind::Invalid
    );
    assert_eq!(device.read(&read).unwrap(), clamped_state);

    let applied = device.write(&write_req(&device, off_grid, true)).unwrap();
    assert_eq!(applied.tuning.core_max_mhz, 2100);
    assert_eq!(applied.tuning.voltage_offset_mv, -20);

    // Missing capability range causes read and write to fail with Unsupported.
    let mut missing = clamped_state.capabilities.clone();
    missing.voltage_offset_mv = None;
    device
        .inject(
            SimAmdFault::AmdTuningCaps {
                capabilities: missing,
            },
            0,
        )
        .unwrap();
    assert_eq!(device.read(&read).unwrap_err().kind, ErrorKind::Unsupported);
    assert_eq!(
        device
            .write(&write_req(&device, applied.tuning.clone(), false))
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        device
            .write(&write_req(&device, applied.tuning.clone(), true))
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );

    // Malformed capability bounds cause read and write to fail with Readback.
    let mut malformed = clamped_state.capabilities.clone();
    malformed.core_max_mhz = Some(AmdRange {
        min: 2500,
        max: 500,
        step: Some(25),
        step_origin: Some(500),
    });
    device
        .inject(
            SimAmdFault::AmdTuningCaps {
                capabilities: malformed,
            },
            0,
        )
        .unwrap();
    assert_eq!(device.read(&read).unwrap_err().kind, ErrorKind::Readback);
    assert_eq!(
        device
            .write(&write_req(&device, applied.tuning, true))
            .unwrap_err()
            .kind,
        ErrorKind::Readback
    );

    // Custom non-default step followed by ClearFaults snaps tuning back onto default caps.
    let mut step10 = clamped_state.capabilities;
    step10.core_max_mhz = Some(AmdRange {
        min: 500,
        max: 2500,
        step: Some(10),
        step_origin: Some(500),
    });
    device
        .inject(
            SimAmdFault::AmdTuningCaps {
                capabilities: step10,
            },
            0,
        )
        .unwrap();
    let mut tuning10 = device.read(&read).unwrap().tuning;
    tuning10.core_max_mhz = 2110;
    device.write(&write_req(&device, tuning10, false)).unwrap();
    device.inject(SimAmdFault::ClearFaults, 0).unwrap();
    let restored = device.read(&read).unwrap();
    assert_eq!(restored.tuning.core_max_mhz, 2100);
}

#[test]
fn apply_caps_falls_back_to_snapped_defaults_when_tightened_bounds_break_prior_ordering() {
    let mut device = SimAmd::new(17);
    let read = read_req(&device);
    let baseline = device.read(&read).unwrap();

    // (a) Custom wider fan-temp caps (10..=100 C) with anchors at 10/15/20/50/80 C, then ClearFaults
    // restores default 20..=100 C caps where clamping the old anchors collapses 10/15/20 -> 20/20/20.
    let mut wider_fan = baseline.capabilities.clone();
    wider_fan.fan_temperature_c = Some(AmdRange {
        min: 10,
        max: 100,
        step: Some(1),
        step_origin: Some(10),
    });
    device
        .inject(
            SimAmdFault::AmdTuningCaps {
                capabilities: wider_fan,
            },
            0,
        )
        .unwrap();
    let mut low_fan_tuning = baseline.tuning.clone();
    low_fan_tuning.fan_curve =
        [(10, 0), (15, 10), (20, 25), (50, 60), (80, 90)].map(|(temperature_c, duty_percent)| {
            AmdFanAnchor {
                temperature_c,
                duty_percent,
            }
        });
    let applied_low_fan = device
        .write(&write_req(&device, low_fan_tuning.clone(), false))
        .unwrap();
    assert_eq!(applied_low_fan.tuning, low_fan_tuning);

    device.inject(SimAmdFault::ClearFaults, 0).unwrap();
    let after_clear = device.read(&read).unwrap();
    assert_eq!(after_clear.capabilities, baseline.capabilities);
    assert_eq!(after_clear.tuning, baseline.tuning);
    device.observe(1, 100).validate().unwrap();

    // (b) Tightened valid caps where core_max_mhz.max (1500) < current core_min_mhz (2000) fall
    // back to clamping default_tuning() so readback succeeds with valid snapped values.
    let mut high_min_tuning = baseline.tuning.clone();
    high_min_tuning.core_min_mhz = 2000;
    high_min_tuning.core_max_mhz = 2400;
    device
        .write(&write_req(&device, high_min_tuning, false))
        .unwrap();

    let mut tightened_max = baseline.capabilities.clone();
    tightened_max.core_max_mhz = Some(AmdRange {
        min: 500,
        max: 1500,
        step: Some(25),
        step_origin: Some(500),
    });
    device
        .inject(
            SimAmdFault::AmdTuningCaps {
                capabilities: tightened_max.clone(),
            },
            0,
        )
        .unwrap();
    let snapped = device.read(&read).unwrap();
    assert_eq!(snapped.capabilities, tightened_max);
    assert_eq!(snapped.tuning.core_min_mhz, 500);
    assert_eq!(snapped.tuning.core_max_mhz, 1500);
    assert_eq!(snapped.tuning.voltage_offset_mv, 0);
    assert_eq!(snapped.tuning.fan_curve, baseline.tuning.fan_curve);

    let mut over_max = snapped.tuning.clone();
    over_max.core_max_mhz = 1600;
    assert_eq!(
        device
            .write(&write_req(&device, over_max.clone(), false))
            .unwrap_err()
            .kind,
        ErrorKind::Invalid
    );
    assert_eq!(
        device
            .write(&write_req(&device, over_max, true))
            .unwrap()
            .tuning
            .core_max_mhz,
        1500
    );
}

#[test]
fn temperature_stale_and_clear_faults_never_fabricate_zero_and_preserve_online_state() {
    let mut device = SimAmd::new(14);
    for bad_temp in [-101, 251] {
        assert_eq!(
            device
                .inject(SimAmdFault::Temperature { c: bad_temp }, 0)
                .unwrap_err()
                .kind,
            ErrorKind::Invalid
        );
    }
    device
        .inject(SimAmdFault::Temperature { c: -100 }, 0)
        .unwrap();
    assert_eq!(
        sample(&device.observe(1, 10), "edge", "gpu_temperature").value,
        Some(-100.0)
    );
    device
        .inject(SimAmdFault::Temperature { c: 250 }, 0)
        .unwrap();
    assert_eq!(
        sample(&device.observe(1, 20), "edge", "gpu_temperature").value,
        Some(250.0)
    );
    device
        .inject(SimAmdFault::Temperature { c: 84 }, 0)
        .unwrap();
    assert_eq!(
        sample(&device.observe(1, 30), "edge", "gpu_temperature").value,
        Some(84.0)
    );

    for bad_metric in ["", "fan_speed", "graphics_clock", "unknown"] {
        assert_eq!(
            device
                .inject(
                    SimAmdFault::Stale {
                        metric: bad_metric.into(),
                    },
                    0,
                )
                .unwrap_err()
                .kind,
            ErrorKind::Invalid
        );
    }

    // Alias "temperature" marks gpu_temperature stale without touching gpu_utilization.
    device
        .inject(
            SimAmdFault::Stale {
                metric: "temperature".into(),
            },
            0,
        )
        .unwrap();
    let obs = device.observe(1, 40);
    obs.validate().unwrap();
    let temp = sample(&obs, "edge", "gpu_temperature");
    assert_eq!(
        (
            temp.status,
            temp.value,
            temp.sample_seq,
            temp.collected_at_mono_ns
        ),
        (SampleStatus::Timeout, None, None, None)
    );
    assert_eq!(sample(&obs, "idle", "gpu_utilization").value, Some(0.0));

    // "gpu_utilization" marks utilization Timeout with None (never fabricates 0.0).
    device
        .inject(
            SimAmdFault::Stale {
                metric: "gpu_utilization".into(),
            },
            0,
        )
        .unwrap();
    let obs = device.observe(1, 50);
    obs.validate().unwrap();
    let util = sample(&obs, "idle", "gpu_utilization");
    assert_eq!(
        (
            util.status,
            util.value,
            util.sample_seq,
            util.collected_at_mono_ns
        ),
        (SampleStatus::Timeout, None, None, None)
    );
    // Unsupported sensors stay Unsupported.
    assert_eq!(
        sample(&obs, "clock_sensor", "graphics_clock").status,
        SampleStatus::Unsupported
    );
    assert_eq!(
        sample(&obs, "tachometer", "fan_speed").status,
        SampleStatus::Unsupported
    );

    // ClearFaults restores default caps/temp and clears stale/read/write faults, keeping online & generation.
    device.inject(SimAmdFault::LoseDevice, 0).unwrap();
    device.inject(SimAmdFault::ClearFaults, 0).unwrap();
    assert!(!device.is_online());
    assert_eq!(device.binding().generation, 14);
    let obs = device.observe(1, 60);
    assert_eq!(sample(&obs, "edge", "gpu_temperature").value, Some(38.0));
    assert_eq!(sample(&obs, "idle", "gpu_utilization").value, Some(0.0));

    // Stale "all" marks both temperature and utilization as Timeout with None.
    device.inject(SimAmdFault::Reconnect, 15).unwrap();
    device
        .inject(
            SimAmdFault::Stale {
                metric: "all".into(),
            },
            0,
        )
        .unwrap();
    let obs = device.observe(1, 70);
    obs.validate().unwrap();
    assert_eq!(
        sample(&obs, "edge", "gpu_temperature").status,
        SampleStatus::Timeout
    );
    assert_eq!(sample(&obs, "edge", "gpu_temperature").value, None);
    assert_eq!(
        sample(&obs, "idle", "gpu_utilization").status,
        SampleStatus::Timeout
    );
    assert_eq!(sample(&obs, "idle", "gpu_utilization").value, None);
}

#[test]
fn full_scenario_sequence_and_reset_semantics() {
    let mut device = SimAmd::new(20);
    let default_state = device.read(&read_req(&device)).unwrap();

    // 1. OverdriveClamp
    device
        .inject(SimAmdFault::Scenario(AmdSimScenario::OverdriveClamp), 0)
        .unwrap();
    assert_eq!(
        device.read(&read_req(&device)).unwrap().tuning.core_max_mhz,
        2200
    );

    // 2. ReadUnsupported
    device
        .apply_scenario(AmdSimScenario::ReadUnsupported, 0)
        .unwrap();
    assert_eq!(
        device.read(&read_req(&device)).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    let obs = device.observe(1, 10);
    obs.validate().unwrap();
    assert_eq!(
        sample(&obs, "tuning", "configured_core_max_clock").status,
        SampleStatus::Unsupported
    );
    assert_eq!(
        sample(&obs, "edge", "gpu_temperature").status,
        SampleStatus::Ok
    );

    // 3. WriteUnsupported (clears read_fault so read succeeds while write fails with Unsupported)
    device
        .apply_scenario(AmdSimScenario::WriteUnsupported, 0)
        .unwrap();
    let readable = device.read(&read_req(&device)).unwrap();
    assert_eq!(
        device
            .write(&write_req(&device, readable.tuning.clone(), false))
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );

    // 4. DeviceLoss
    device
        .apply_scenario(AmdSimScenario::DeviceLoss, 0)
        .unwrap();
    assert!(!device.is_online());
    assert_eq!(
        device.read(&read_req(&device)).unwrap_err().kind,
        ErrorKind::DeviceLost
    );

    // 5. GenerationChange brings device online with a strictly newer generation.
    let stale_read = read_req(&device);
    device
        .apply_scenario(AmdSimScenario::GenerationChange, 21)
        .unwrap();
    assert!(device.is_online());
    assert_eq!(device.binding().generation, 21);
    assert_eq!(device.read(&stale_read).unwrap_err().kind, ErrorKind::Stale);
    assert_eq!(
        device.read(&read_req(&device)).unwrap().tuning,
        readable.tuning
    );

    // 6. Reset while online keeps generation and restores full default state.
    device
        .inject(SimAmdFault::Temperature { c: 91 }, 0)
        .unwrap();
    device
        .inject(
            SimAmdFault::ReplaceDevice {
                uuid: "SIM-AMD-ALT".into(),
            },
            22,
        )
        .unwrap();
    let alt_read = read_req(&device);
    device.apply_scenario(AmdSimScenario::Reset, 22).unwrap();
    assert!(device.is_online());
    assert_eq!(device.binding().generation, 22);
    assert_eq!(device.binding().uuid.as_deref(), Some("SIM-AMD-7E00"));
    assert_eq!(device.read(&alt_read).unwrap_err().kind, ErrorKind::Stale);
    let reset_online = device.read(&read_req(&device)).unwrap();
    assert_eq!(reset_online.capabilities, default_state.capabilities);
    assert_eq!(reset_online.tuning, default_state.tuning);

    // 7. Reset while offline requires strictly greater generation and bumps generation.
    device
        .apply_scenario(AmdSimScenario::DeviceLoss, 0)
        .unwrap();
    assert_eq!(
        device
            .apply_scenario(AmdSimScenario::Reset, 22)
            .unwrap_err()
            .kind,
        ErrorKind::Invalid
    );
    assert!(!device.is_online());
    device.apply_scenario(AmdSimScenario::Reset, 23).unwrap();
    assert!(device.is_online());
    assert_eq!(device.binding().generation, 23);
    assert_eq!(
        device.read(&read_req(&device)).unwrap().tuning,
        default_state.tuning
    );
    // Custom fan curve write succeeds cleanly again after reset.
    let mut after_reset = default_state.tuning;
    after_reset.fan_curve[0] = AmdFanAnchor {
        temperature_c: 30,
        duty_percent: 10,
    };
    assert_eq!(
        device
            .write(&write_req(&device, after_reset.clone(), false))
            .unwrap()
            .tuning,
        after_reset
    );
}

#[test]
fn physical_amd_observer_remains_strictly_read_only_and_isolated_from_sim_faults() {
    // Compile-time API check: AmdObserver only exposes read-only observation/enumeration/read_tuning.
    let mut observer = AmdObserver::with_root("/nonexistent-isg-sysfs-root");
    assert!(observer.enumerate().unwrap().is_empty());

    let fake_binding = GpuBinding {
        bdf: "0000:03:00.0".parse().unwrap(),
        uuid: None,
        generation: 1,
        vendor: GpuVendor::Amd,
    };
    let sim_only_read = AmdTuningRead {
        binding: fake_binding.clone(),
        require_sim: true,
    };
    let read_err = observer.read_tuning(&sim_only_read).unwrap_err();
    assert!(
        matches!(
            read_err.kind,
            ErrorKind::Permission | ErrorKind::Unsupported
        ),
        "unexpected error for require_sim on physical AmdObserver: {read_err:?}"
    );
    assert!(observer.verify_binding(&fake_binding).is_err());
    assert!(observer.observe(&fake_binding, 1, 1).is_err());

    // Source-level isolation guard: physical Linux modules must never import simulation types or open sysfs for writing.
    let physical_sources = [
        ("sysfs.rs", include_str!("../src/sysfs.rs")),
        ("overdrive.rs", include_str!("../src/overdrive.rs")),
        ("sensors.rs", include_str!("../src/sensors.rs")),
    ];
    let forbidden_tokens = [
        "SimAmdFault",
        "SimAmd",
        "AmdSimScenario",
        "AmdTuningWrite",
        ".write(true)",
        "O_WRONLY",
        "O_RDWR",
        "fs::write",
    ];
    for (name, source) in physical_sources {
        for token in forbidden_tokens {
            assert!(
                !source.contains(token),
                "physical AMD module {name} must not contain {token}"
            );
        }
    }
}

#[test]
fn sim_amd_observe_mirrors_physical_telemetry_and_supports_arbitrary_stale_metrics() {
    let mut device = SimAmd::new(42);
    let obs = device.observe(3, 1_000_000);
    obs.validate().unwrap();
    assert_eq!(obs.readings.len(), 43);

    // Verify all newly mirrored physical amdgpu-sysfs + overdrive observation channels.
    for (channel, metric, unit, expected) in [
        ("idle", "gpu_utilization", "%", 0.0),
        ("memory", "memory_utilization", "%", 0.0),
        ("memory", "vram_used", "bytes", 536_870_912.0),
        ("memory", "vram_total", "bytes", 17_179_869_184.0),
        ("edge", "gpu_temperature", "C", 38.0),
        ("junction", "hotspot_temperature", "C", 46.0),
        ("mem", "memory_temperature", "C", 42.0),
        ("power", "power_instant", "W", 28.5),
        ("power", "power_average", "W", 28.0),
        ("power", "power_limit", "W", 300.0),
        ("power", "power_limit_min", "W", 220.0),
        ("power", "power_limit_max", "W", 345.0),
        ("power", "power_limit_default", "W", 300.0),
        ("pcie", "pcie_current_link_speed", "GT/s", 16.0),
        ("pcie", "pcie_current_link_width", "lanes", 16.0),
        ("pcie", "pcie_max_link_speed", "GT/s", 16.0),
        ("pcie", "pcie_max_link_width", "lanes", 16.0),
        ("fan", "fan_pwm_setting", "PWM", 0.0),
        ("voltage", "voltage_input", "mV", 785.0),
        ("tuning", "core_clock_range_min", "MHz", 300.0),
        ("tuning", "core_clock_range_max", "MHz", 3000.0),
        ("tuning", "voltage_offset_range_min", "mV", -150.0),
        ("tuning", "voltage_offset_range_max", "mV", 50.0),
        ("tuning", "fan_temperature_range_min", "C", 20.0),
        ("tuning", "fan_temperature_range_max", "C", 100.0),
        ("tuning", "fan_duty_range_min", "%", 0.0),
        ("tuning", "fan_duty_range_max", "%", 100.0),
        ("fan_curve", "fan_curve_point_count", "points", 5.0),
    ] {
        let r = sample(&obs, channel, metric);
        assert_eq!(r.key.unit, unit, "{channel}/{metric}");
        assert_eq!(r.status, SampleStatus::Ok, "{channel}/{metric}");
        assert_eq!(r.value, Some(expected), "{channel}/{metric}");
    }
    // Preserved Unsupported channels per docs/V04-AMD.md.
    assert_eq!(
        sample(&obs, "clock_sensor", "graphics_clock").status,
        SampleStatus::Unsupported
    );
    assert_eq!(
        sample(&obs, "tachometer", "fan_speed").status,
        SampleStatus::Unsupported
    );

    // Temperature injection updates edge, hotspot, and memory temperatures coherently.
    device
        .inject(SimAmdFault::Temperature { c: 70 }, 0)
        .unwrap();
    let warm = device.observe(3, 1_100_000);
    assert_eq!(sample(&warm, "edge", "gpu_temperature").value, Some(70.0));
    assert_eq!(
        sample(&warm, "junction", "hotspot_temperature").value,
        Some(78.0)
    );
    assert_eq!(sample(&warm, "mem", "memory_temperature").value, Some(74.0));

    // Individual stale injection works for ANY live emitted metric without affecting siblings.
    for (channel, metric) in [
        ("junction", "hotspot_temperature"),
        ("memory", "vram_used"),
        ("power", "power_average"),
        ("pcie", "pcie_current_link_speed"),
        ("voltage", "voltage_input"),
        ("tuning", "core_clock_range_max"),
        ("fan_curve", "fan_curve_point_count"),
        ("fan_curve/2", "configured_fan_duty"),
    ] {
        device.inject(SimAmdFault::ClearFaults, 0).unwrap();
        device
            .inject(
                SimAmdFault::Stale {
                    metric: metric.into(),
                },
                0,
            )
            .unwrap();
        let stale = device.observe(3, 1_200_000);
        stale.validate().unwrap();
        let target = sample(&stale, channel, metric);
        assert_eq!(target.status, SampleStatus::Timeout, "{metric}");
        assert_eq!(target.value, None, "{metric}");
        assert_eq!(target.sample_seq, None, "{metric}");
        assert_eq!(target.collected_at_mono_ns, None, "{metric}");
        assert_eq!(
            sample(&stale, "edge", "gpu_temperature").status,
            SampleStatus::Ok
        );
    }

    // "all" marks every live channel Timeout while keeping graphics_clock and fan_speed Unsupported.
    device.inject(SimAmdFault::ClearFaults, 0).unwrap();
    device
        .inject(
            SimAmdFault::Stale {
                metric: "all".into(),
            },
            0,
        )
        .unwrap();
    let all_stale = device.observe(3, 1_300_000);
    all_stale.validate().unwrap();
    for r in &all_stale.readings {
        if matches!(r.key.metric.as_str(), "graphics_clock" | "fan_speed") {
            assert_eq!(r.status, SampleStatus::Unsupported, "{}", r.key.metric);
        } else {
            assert_eq!(r.status, SampleStatus::Timeout, "{}", r.key.metric);
            assert_eq!(r.value, None, "{}", r.key.metric);
        }
    }

    // Missing and malformed capabilities propagate Unsupported / Unavailable onto *_range_* readings.
    device.inject(SimAmdFault::ClearFaults, 0).unwrap();
    let mut caps = device.read(&read_req(&device)).unwrap().capabilities;
    caps.voltage_offset_mv = None;
    caps.core_max_mhz = Some(AmdRange {
        min: 2500,
        max: 500,
        step: Some(25),
        step_origin: Some(500),
    });
    device
        .inject(SimAmdFault::AmdTuningCaps { capabilities: caps }, 0)
        .unwrap();
    let cap_obs = device.observe(3, 1_400_000);
    cap_obs.validate().unwrap();
    assert_eq!(
        sample(&cap_obs, "tuning", "voltage_offset_range_min").status,
        SampleStatus::Unsupported
    );
    assert_eq!(
        sample(&cap_obs, "tuning", "core_clock_range_max").status,
        SampleStatus::Unavailable
    );
}
