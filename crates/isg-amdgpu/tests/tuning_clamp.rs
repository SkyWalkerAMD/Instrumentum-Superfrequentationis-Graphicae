use isg_amdgpu::{clamp_tuning, validate_tuning, SimAmd};
use isg_protocol::{
    parse_json, AmdFanAnchor, AmdRange, AmdTuning, AmdTuningCaps, AmdTuningRead, AmdTuningWrite,
    ErrorKind, Request, SampleStatus, V04Command,
};

fn range(min: i32, max: i32, step: Option<u32>, step_origin: Option<i32>) -> Option<AmdRange> {
    Some(AmdRange {
        min,
        max,
        step,
        step_origin,
    })
}

fn capabilities() -> AmdTuningCaps {
    AmdTuningCaps {
        core_min_mhz: range(100, 2000, None, None),
        core_max_mhz: range(300, 3000, None, None),
        voltage_offset_mv: range(-150, 50, None, None),
        fan_temperature_c: range(0, 110, None, None),
        fan_duty_percent: range(0, 100, None, None),
    }
}

fn curve(anchors: [(i32, u8); 5]) -> [AmdFanAnchor; 5] {
    anchors.map(|(temperature_c, duty_percent)| AmdFanAnchor {
        temperature_c,
        duty_percent,
    })
}

fn candidate() -> AmdTuning {
    AmdTuning {
        core_min_mhz: 543,
        core_max_mhz: 2410,
        voltage_offset_mv: -33,
        fan_curve: curve([(31, 6), (42, 21), (59, 45), (73, 78), (91, 98)]),
    }
}

fn decoded_write(request: &Request) -> AmdTuningWrite {
    let V04Command::AmdTuningWrite(write) = V04Command::decode(request).unwrap().unwrap() else {
        panic!("expected an AMD tuning write");
    };
    write
}

#[test]
fn omitted_clamp_is_strict_and_opt_in_returns_the_exact_applied_state_and_samples() {
    let mut device = SimAmd::new(51);
    let read = AmdTuningRead {
        binding: device.binding().clone(),
        require_sim: true,
    };
    let initial = device.read(&read).unwrap();
    let mut params = parse_json(
        br#"{
        "binding":{"vendor":"amd"}, "require_sim":true,
        "tuning":{"core_min_mhz":543,"core_max_mhz":4294967295,"voltage_offset_mv":-143,
            "fan_curve":[
                {"temperature_c":-100,"duty_percent":0}, {"temperature_c":48,"duty_percent":13},
                {"temperature_c":67,"duty_percent":54}, {"temperature_c":82,"duty_percent":77},
                {"temperature_c":160,"duty_percent":99}
            ]}
    }"#,
        16,
    )
    .unwrap();
    params["binding"]["bdf"] = read.binding.bdf.to_string().into();
    params["binding"]["uuid"] = read.binding.uuid.clone().into();
    params["binding"]["generation"] = read.binding.generation.into();
    let mut request = Request {
        jsonrpc: "2.0".into(),
        id: 1,
        method: "amd.tuning.write".into(),
        params,
    };
    let strict = decoded_write(&request);
    assert!(!strict.clamp);
    assert_eq!(device.write(&strict).unwrap_err().kind, ErrorKind::Invalid);
    assert_eq!(device.read(&read).unwrap(), initial);

    request.params["tuning"]["fan_curve"][4]["duty_percent"] = 235.into();
    assert!(V04Command::decode(&request).unwrap().is_err());
    request.params["clamp"] = true.into();
    let clamped = decoded_write(&request);
    assert!(clamped.clamp);
    let state = device.write(&clamped).unwrap();
    let expected = AmdTuning {
        core_min_mhz: 550,
        core_max_mhz: 3000,
        voltage_offset_mv: -145,
        fan_curve: curve([(20, 0), (48, 13), (67, 54), (82, 77), (100, 100)]),
    };
    assert!(state.simulated);
    assert_eq!(state.binding, read.binding);
    assert_eq!(state.capabilities, initial.capabilities);
    assert_eq!(state.tuning, expected);
    assert_eq!(device.read(&read).unwrap(), state);
    let batch = device.observe(23, 9000);
    batch.validate().unwrap();
    assert_eq!(batch.binding, read.binding);
    let assert_sample = |channel: &str, metric: &str, unit: &str, expected: f64| {
        let reading = batch
            .readings
            .iter()
            .find(|r| r.key.channel_id == channel && r.key.metric == metric)
            .unwrap();
        assert_eq!(reading.key.unit, unit);
        assert_eq!(reading.status, SampleStatus::Ok);
        assert_eq!(reading.value, Some(expected), "{metric} on {channel}");
        assert_eq!(reading.collected_at_mono_ns, Some(9000));
    };
    assert_sample("tuning", "configured_core_min_clock", "MHz", 550.0);
    assert_sample("tuning", "configured_core_max_clock", "MHz", 3000.0);
    assert_sample("tuning", "configured_voltage_offset", "mV", -145.0);
    for (index, point) in expected.fan_curve.iter().enumerate() {
        let channel = format!("fan_curve/{index}");
        assert_sample(
            &channel,
            "configured_fan_temperature",
            "C",
            f64::from(point.temperature_c),
        );
        assert_sample(
            &channel,
            "configured_fan_duty",
            "%",
            f64::from(point.duty_percent),
        );
    }
}

#[test]
fn signed_grid_uses_the_declared_external_origin_and_breaks_ties_toward_the_lower_value() {
    let mut caps = capabilities();
    caps.voltage_offset_mv = range(-98, 2, Some(10), Some(19));
    for (raw, expected) in [
        (i32::MIN, -91),
        (-98, -91),
        (-91, -91),
        (-87, -91),
        (-86, -91),
        (-85, -81),
        (-76, -81),
        (-5, -1),
        (2, -1),
        (i32::MAX, -1),
    ] {
        let input = AmdTuning {
            voltage_offset_mv: raw,
            ..candidate()
        };
        let normalized = clamp_tuning(&caps, &input).unwrap();
        assert_eq!(
            normalized,
            AmdTuning {
                voltage_offset_mv: expected,
                ..input
            },
            "offset={raw}"
        );
        validate_tuning(&caps, &normalized).unwrap();
        assert_eq!(clamp_tuning(&caps, &normalized).unwrap(), normalized);
    }
}

#[test]
fn signed_voltage_projection_matches_exhaustive_legal_point_selection() {
    let mut caps = capabilities();
    let mut input = candidate();
    for (min, max) in [(-9, 7), (-3, 3), (3, 11)] {
        for origin in [-13, -3, 0, 4, 13] {
            for step in [2, 3, 4, 5] {
                let legal: Vec<i32> = (min..=max)
                    .filter(|point| (point - origin) % step == 0)
                    .collect();
                caps.voltage_offset_mv = range(min, max, Some(step as u32), Some(origin));
                for raw in -15..=15 {
                    let expected = *legal
                        .iter()
                        .min_by_key(|&&point| ((point - raw).abs(), point))
                        .unwrap();
                    input.voltage_offset_mv = raw;
                    let actual = clamp_tuning(&caps, &input).unwrap().voltage_offset_mv;
                    assert_eq!(
                        actual, expected,
                        "range={min}..={max}, origin={origin}, step={step}, raw={raw}"
                    );
                }
            }
        }
    }
}

#[test]
fn integer_extremes_and_unsigned_fields_snap_only_to_representable_legal_points() {
    let mut caps = capabilities();
    caps.voltage_offset_mv = range(i32::MIN, i32::MAX, Some(u32::MAX - 1), Some(i32::MIN));
    caps.core_max_mhz = range(i32::MIN, i32::MAX, None, None);
    caps.fan_duty_percent = range(-35, 255, Some(7), Some(0));
    for (raw, expected) in [
        (i32::MIN, i32::MIN),
        (-1, i32::MIN),
        (0, i32::MAX - 1),
        (i32::MAX, i32::MAX - 1),
    ] {
        let mut input = AmdTuning {
            core_max_mhz: u32::MAX,
            voltage_offset_mv: raw,
            ..candidate()
        };
        input.fan_curve[4].duty_percent = u8::MAX;
        let normalized = clamp_tuning(&caps, &input).unwrap();
        assert_eq!(normalized.core_max_mhz, i32::MAX as u32);
        assert_eq!(normalized.voltage_offset_mv, expected);
        assert_eq!(normalized.fan_curve[4].duty_percent, 98);
        validate_tuning(&caps, &normalized).unwrap();
    }
}

#[test]
fn continuous_limits_preserve_off_grid_values_and_non_decreasing_duty_plateaus() {
    let caps = AmdTuningCaps {
        core_min_mhz: range(301, 972, None, None),
        core_max_mhz: range(1101, 2999, None, None),
        voltage_offset_mv: range(-99, 33, None, None),
        fan_temperature_c: range(20, 99, None, None),
        fan_duty_percent: range(2, 215, None, None),
    };
    let input = AmdTuning {
        core_min_mhz: 643,
        core_max_mhz: u32::MAX,
        voltage_offset_mv: -199,
        fan_curve: curve([(0, 1), (38, 33), (54, 33), (74, 77), (150, 250)]),
    };
    let normalized = clamp_tuning(&caps, &input).unwrap();
    assert_eq!(
        normalized,
        AmdTuning {
            core_min_mhz: 643,
            core_max_mhz: 2999,
            voltage_offset_mv: -99,
            fan_curve: curve([(20, 2), (38, 33), (54, 33), (74, 77), (99, 100)]),
        }
    );
    validate_tuning(&caps, &normalized).unwrap();
}

#[test]
fn simulation_rejects_bad_input_order_and_collapsed_anchors_before_committing_any_field() {
    let mut device = SimAmd::new(19);
    let read = AmdTuningRead {
        binding: device.binding().clone(),
        require_sim: true,
    };
    let initial = device.read(&read).unwrap();
    let mut base = initial.tuning.clone();
    base.core_max_mhz = 2700;
    base.voltage_offset_mv = -31;
    let mut inverted = base.clone();
    (inverted.core_min_mhz, inverted.core_max_mhz) = (4020, 4000);
    let mut duplicate = base.clone();
    duplicate.fan_curve[4].temperature_c = duplicate.fan_curve[3].temperature_c;
    let mut descending = base.clone();
    descending.fan_curve.swap(2, 3);
    let mut reversed_duty = base.clone();
    reversed_duty.fan_curve[3].duty_percent = 248;
    reversed_duty.fan_curve[4].duty_percent = 230;
    let mut collapsed = base;
    collapsed.fan_curve[0].temperature_c = -5;
    collapsed.fan_curve[1].temperature_c = 0;
    for tuning in [inverted, duplicate, descending, reversed_duty, collapsed] {
        let request = AmdTuningWrite {
            binding: read.binding.clone(),
            require_sim: true,
            tuning,
            clamp: true,
        };
        assert_eq!(device.write(&request).unwrap_err().kind, ErrorKind::Invalid);
        assert_eq!(device.read(&read).unwrap(), initial);
    }
}

#[test]
fn independent_core_grids_cannot_silently_cross_an_initially_ordered_pair() {
    let mut caps = capabilities();
    caps.core_min_mhz = range(110, 320, Some(100), Some(0));
    caps.core_max_mhz = range(90, 250, Some(100), Some(50));
    let crossed = AmdTuning {
        core_min_mhz: 192,
        core_max_mhz: 193,
        ..candidate()
    };
    assert_eq!(
        clamp_tuning(&caps, &crossed).unwrap_err().kind,
        ErrorKind::Invalid
    );
    let valid = AmdTuning {
        core_max_mhz: 245,
        ..crossed
    };
    let normalized = clamp_tuning(&caps, &valid).unwrap();
    assert_eq!(
        (normalized.core_min_mhz, normalized.core_max_mhz),
        (200, 250)
    );
}

#[test]
fn missing_ranges_incomplete_grid_metadata_and_empty_typed_domains_are_never_guessed() {
    let input = candidate();
    let caps = capabilities();
    for incomplete in [
        AmdTuningCaps {
            core_min_mhz: None,
            ..caps.clone()
        },
        AmdTuningCaps {
            core_max_mhz: None,
            ..caps.clone()
        },
        AmdTuningCaps {
            voltage_offset_mv: None,
            ..caps.clone()
        },
        AmdTuningCaps {
            fan_temperature_c: None,
            ..caps.clone()
        },
        AmdTuningCaps {
            fan_duty_percent: None,
            ..caps.clone()
        },
    ] {
        assert_eq!(
            clamp_tuning(&incomplete, &input).unwrap_err().kind,
            ErrorKind::Unsupported
        );
    }
    for malformed in [
        range(3, -3, None, None),
        range(-5, 5, Some(0), Some(0)),
        range(-5, 5, Some(2), None),
        range(-5, 5, None, Some(0)),
        range(7, 8, Some(10), Some(0)),
    ] {
        let broken = AmdTuningCaps {
            voltage_offset_mv: malformed,
            ..caps.clone()
        };
        assert_eq!(
            clamp_tuning(&broken, &input).unwrap_err().kind,
            ErrorKind::Readback
        );
    }
    for empty in [
        AmdTuningCaps {
            core_min_mhz: range(-90, -1, None, None),
            ..caps.clone()
        },
        AmdTuningCaps {
            core_max_mhz: range(-8, 1, Some(8), Some(-3)),
            ..caps.clone()
        },
        AmdTuningCaps {
            fan_duty_percent: range(101, 255, None, None),
            ..caps.clone()
        },
        AmdTuningCaps {
            fan_duty_percent: range(95, 103, Some(10), Some(2)),
            ..caps
        },
    ] {
        assert_eq!(
            clamp_tuning(&empty, &input).unwrap_err().kind,
            ErrorKind::Readback
        );
    }
}
