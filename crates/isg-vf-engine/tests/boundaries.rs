use isg_protocol::{
    ClockDomain, ClockRange, DeviceCaps, DeviceIdentity, DragMode, ErrorKind, OffsetApi,
    OffsetCaps, Setting, VfCurve, VfEdit, VfLock, VfPoint, WriteSupport, AUTO_CLOCK_PSTATE,
};
use isg_vf_engine::{
    approximate, decode_lock, decode_rows, edit, edit_in_view, encode_lock, encode_rows,
    export_json, fit_fixed_cap, import_json, lookup, LookupMode, MeasuredLock, MeasuredPoint,
};

fn curve(bases: &[f64], offsets: &[f64]) -> VfCurve {
    assert_eq!(bases.len(), offsets.len());
    VfCurve {
        points: bases
            .iter()
            .zip(offsets)
            .enumerate()
            .map(|(i, (&base_mhz, &offset_mhz))| VfPoint {
                mv: 800.0 + i as f64,
                base_mhz,
                offset_mhz,
            })
            .collect(),
        ..Default::default()
    }
}

fn device() -> DeviceCaps {
    DeviceCaps {
        identity: DeviceIdentity {
            bdf: "0000:01:00.0".parse().unwrap(),
            uuid: "test".into(),
            name: "test".into(),
            generation: 1,
        },
        driver: "test".into(),
        offsets: vec![OffsetCaps {
            domain: ClockDomain::Graphics,
            pstate: 0,
            api: OffsetApi::ClockOffsets,
            min_mhz: -180,
            max_mhz: 240,
            current_mhz: 0,
            step_mhz: Some(5),
            write_support: WriteSupport::Verified,
        }],
        power: None,
        locked_clocks: Some(ClockRange {
            min_mhz: 900,
            max_mhz: 2400,
        }),
        fans: Vec::new(),
        temperature_limit_c: None,
        locked_clock_step_mhz: Some(5),
        locked_clock_readback: false,
        capabilities: Default::default(),
    }
}

#[test]
fn native_json_round_trip_preserves_precision_order_and_lock() {
    let mut draft = curve(
        &[1800.1234567890123, 1842.25],
        &[-0.0078125, 0.12345678901234566],
    );
    draft.points[1].mv = draft.points[0].mv;
    draft.lock = VfLock::Node { index: 1 };
    assert_eq!(import_json(&export_json(&draft).unwrap()).unwrap(), draft);
    for bytes in [
        &br#"{"points":[],"points":[]}"#[..],
        br#"{"points":[],"noise":1}"#,
        br#"{"points":[],"lock":{"kind":"node","index":0}}"#,
    ] {
        assert!(import_json(bytes).is_err());
    }
    draft.points[0].mv += 1.0;
    assert!(export_json(&draft).is_err());
}

#[test]
fn panned_ctrl_drag_and_equal_voltage_extent() {
    let mut draft = curve(&[1000.0; 5], &[1.0, 10.0, 20.0, 30.0, 40.0]);
    let tilt = VfEdit::Drag {
        index: 2,
        target_mhz: 1040.0,
        selection_mv: None,
        bounds_mhz: [500.0, 2000.0],
        mode: DragMode::Tilt,
    };
    edit_in_view(&mut draft, &tilt, Some([801.0, 803.0])).unwrap();
    assert_eq!(
        draft
            .points
            .iter()
            .map(|p| p.offset_mhz)
            .collect::<Vec<_>>(),
        [1.0, 10.0, 40.0, 70.0, 40.0]
    );
    draft.points[2].mv = 801.0;
    edit_in_view(&mut draft, &tilt, Some([801.0, 801.0])).unwrap();
    assert_eq!(draft.points[1].offset_mhz, 40.0);
    assert_eq!(draft.points[2].offset_mhz, 40.0);
}

#[test]
fn keyboard_uses_truncated_frequency_and_strict_tens() {
    for (frequency, up, tens, want) in [
        (1843.75, true, false, 1844.0),
        (1843.75, false, false, 1842.0),
        (1843.75, true, true, 1850.0),
        (1843.75, false, true, 1840.0),
        (1850.75, false, true, 1840.0),
        (1850.75, true, true, 1860.0),
    ] {
        let mut draft = curve(&[frequency], &[0.0]);
        edit(
            &mut draft,
            &VfEdit::Nudge {
                index: 0,
                up,
                tens,
                selection_mv: None,
                bounds_mhz: [0.0, 2000.0],
            },
        )
        .unwrap();
        assert_eq!(draft.points[0].base_mhz + draft.points[0].offset_mhz, want);
    }
}

#[test]
fn insertion_preserves_locked_node_and_failed_edits_are_atomic() {
    let mut draft = curve(&[1000.0, 2000.0], &[5.0, -10.0]);
    draft.lock = VfLock::Node { index: 1 };
    edit(
        &mut draft,
        &VfEdit::Add {
            point: VfPoint {
                mv: 799.0,
                base_mhz: 999.0,
                offset_mhz: 5.0,
            },
        },
    )
    .unwrap();
    assert_eq!(draft.lock, VfLock::Node { index: 2 });
    let saved = draft.clone();
    for invalid in [
        VfEdit::Text {
            index: 0,
            selection_mv: None,
            value_mhz: 2,
            absolute: true,
            bounds_mhz: [2.0, 1.0],
        },
        VfEdit::Flatten {
            selection_mv: [800.0, f64::NAN],
            target_mhz: 1000.0,
        },
        VfEdit::ToggleLock { index: Some(99) },
    ] {
        assert!(edit(&mut draft, &invalid).is_err());
        assert_eq!(draft, saved);
    }
    let mut overflowing = curve(&[0.0, f64::MAX], &[0.0, 0.0]);
    let saved = overflowing.clone();
    assert!(edit(
        &mut overflowing,
        &VfEdit::Drag {
            index: 0,
            target_mhz: f64::MAX,
            selection_mv: None,
            bounds_mhz: [0.0, f64::MAX],
            mode: DragMode::All,
        }
    )
    .is_err());
    assert_eq!(overflowing, saved);
    edit(&mut draft, &VfEdit::Reset).unwrap();
    assert_eq!(draft.lock, VfLock::None);
    assert!(draft.points.iter().all(|p| p.offset_mhz == 0.0));
}

#[test]
fn measured_conversion_refuses_invalid_dimensions_and_signed_overflow() {
    let row = MeasuredPoint {
        voltage_uv: 800000,
        clock_khz: 1_800_750,
        offset_khz: -1250,
    };
    assert!(decode_rows(&[row], 0.0).is_err());
    assert!(decode_rows(&[row; 257], 1.0).is_err());
    assert!(encode_rows(&[(800000, 0)], &[(800.0, 2_147_483.648)], 1.0).is_err());
    assert!(lookup(&curve(&[1.0], &[0.0]), f64::NAN, LookupMode::Linear).is_err());
}

#[test]
fn lock_conversion_realigns_nodes_and_prioritizes_device_row_readback() {
    let mut draft = curve(&[1500.0, 1600.0], &[0.0, 1.25]);
    draft.lock = VfLock::Node { index: 1 };
    let voltages = [799_600, 801_125, 801_999];
    assert_eq!(
        encode_lock(&draft, &voltages).unwrap(),
        Some(MeasuredLock::DeviceRow { index: 1 })
    );
    assert_eq!(encode_lock(&draft, &[800_900]).unwrap(), None);
    draft.lock = VfLock::Frequency { mhz: 1555 };
    assert_eq!(
        encode_lock(&draft, &voltages).unwrap(),
        Some(MeasuredLock::Clock { khz: 1_555_000 })
    );
    assert_eq!(
        decode_lock(&draft, Some(0), Some(1_555_999)).unwrap(),
        VfLock::Node { index: 0 }
    );
    assert_eq!(
        decode_lock(&draft, Some(2), Some(1_555_999)).unwrap(),
        VfLock::Frequency { mhz: 1555 }
    );
    assert_eq!(decode_lock(&draft, None, None).unwrap(), VfLock::None);
}

#[test]
fn plan_reports_predicted_points_settings_and_readback_limit() {
    let draft = curve(&[1200.0, 1230.0, 1260.0, 1290.0], &[10.0, 10.0, 5.0, -25.0]);
    let plan = approximate(&draft, &device(), 0).unwrap();
    assert_eq!(plan.offset_mhz, 10);
    assert_eq!(plan.predicted_mhz, [1210.0, 1240.0, 1265.0, 1265.0]);
    assert_eq!(plan.error_mhz, [0.0; 4]);
    assert_eq!(plan.rms_error_mhz, 0.0);
    assert_eq!(
        plan.settings,
        [
            Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: 10
            },
            Setting::LockedClocks {
                range: Some(ClockRange {
                    min_mhz: 900,
                    max_mhz: 1265
                })
            },
        ]
    );
    assert!(plan.approximate);
    assert!(plan
        .limitations
        .iter()
        .any(|s| s.contains("policy readback")));
}

#[test]
fn fit_respects_quantization_unknown_precision_and_explicit_lock() {
    let draft = curve(&[1800.0, 1845.0], &[-7.5, -7.5]);
    let mut caps = device();
    let plan = approximate(&draft, &caps, 0).unwrap();
    assert_eq!(plan.offset_mhz, -5);
    assert!(plan.cap.is_none());
    assert_eq!(plan.rms_error_mhz, 2.5);
    caps.offsets[0].step_mhz = None;
    caps.offsets[0].write_support = WriteSupport::Untested;
    caps.locked_clock_step_mhz = None;
    let mut locked = draft.clone();
    locked.lock = VfLock::Frequency { mhz: 1823 };
    let plan = approximate(&locked, &caps, 0).unwrap();
    assert_eq!(plan.cap.unwrap().max_mhz, 1823);
    assert!(plan
        .limitations
        .iter()
        .any(|s| s.contains("Offset step unknown")));
    assert!(plan
        .limitations
        .iter()
        .any(|s| s.contains("Locked-clock step unknown")));
    assert!(plan
        .limitations
        .iter()
        .any(|s| s.contains("write has not been verified")));
    locked.lock = VfLock::Node { index: 1 };
    caps.locked_clock_step_mhz = Some(15);
    assert_eq!(
        approximate(&locked, &caps, 0).unwrap().cap.unwrap().max_mhz,
        1830
    );
    caps.locked_clocks = None;
    let plan = approximate(&locked, &caps, 0).unwrap();
    assert!(plan.cap.is_none());
    assert!(plan.limitations.iter().any(|s| s.contains("Voltage-node")));
}

#[test]
fn only_the_matching_graphics_scope_can_produce_a_setting() {
    let draft = curve(&[1200.0], &[15.0]);
    let mut caps = device();
    caps.offsets[0].api = OffsetApi::LegacyVfOffset;
    caps.offsets[0].pstate = u32::MAX;
    assert_eq!(
        approximate(&draft, &caps, 0).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    let legacy = approximate(&draft, &caps, u32::MAX).unwrap();
    assert_eq!(legacy.offset_api, OffsetApi::LegacyVfOffset);
    assert_eq!(legacy.pstate, u32::MAX);
    caps.offsets[0].write_support = WriteSupport::Denied;
    assert_eq!(
        approximate(&draft, &caps, u32::MAX).unwrap_err().kind,
        ErrorKind::Permission
    );
    caps.offsets[0].domain = ClockDomain::Memory;
    assert_eq!(
        approximate(&draft, &caps, u32::MAX).unwrap_err().kind,
        ErrorKind::Unsupported
    );
}

#[test]
fn automatic_offset_plans_use_the_reported_scope_and_its_own_levels() {
    let draft = curve(&[1200.0], &[15.0]);
    let mut caps = device();
    caps.locked_clocks = None;
    let legacy = OffsetCaps {
        api: OffsetApi::LegacyVfOffset,
        pstate: u32::MAX,
        step_mhz: Some(25),
        ..caps.offsets[0].clone()
    };
    caps.offsets.insert(0, legacy);
    caps.capabilities
        .insert("nvml.clock_offsets.getter".into(), "available".into());
    let modern = approximate(&draft, &caps, AUTO_CLOCK_PSTATE).unwrap();
    assert_eq!(
        (modern.offset_api, modern.pstate, modern.offset_mhz),
        (OffsetApi::ClockOffsets, 0, 15)
    );
    assert_eq!(
        modern.settings,
        [Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: 0,
            mhz: 15
        }]
    );
    assert!(modern.approximate);

    caps.offsets
        .retain(|cap| cap.api == OffsetApi::LegacyVfOffset);
    caps.capabilities
        .insert("nvml.clock_offsets.getter".into(), "symbol_missing".into());
    let old = approximate(&draft, &caps, AUTO_CLOCK_PSTATE).unwrap();
    assert_eq!(
        (old.offset_api, old.pstate, old.offset_mhz),
        (OffsetApi::LegacyVfOffset, u32::MAX, 25)
    );
    assert_eq!(
        old.settings,
        [Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: u32::MAX,
            mhz: 25
        }]
    );
    assert!(old
        .limitations
        .iter()
        .any(|s| s.contains("whole graphics domain")));
    assert_eq!(
        approximate(&draft, &caps, 0).unwrap_err().kind,
        ErrorKind::Unsupported
    );
}

#[test]
fn automatic_selection_keeps_modern_write_failures_and_missing_p0_visible() {
    let draft = curve(&[1200.0], &[15.0]);
    let mut caps = device();
    caps.capabilities
        .insert("nvml.clock_offsets.getter".into(), "available".into());
    caps.offsets.push(OffsetCaps {
        api: OffsetApi::LegacyVfOffset,
        pstate: u32::MAX,
        ..caps.offsets[0].clone()
    });
    for (support, error) in [
        (WriteSupport::ReadOnly, ErrorKind::Unsupported),
        (WriteSupport::Unsupported, ErrorKind::Unsupported),
        (WriteSupport::Denied, ErrorKind::Permission),
    ] {
        caps.offsets[0].write_support = support;
        assert_eq!(
            approximate(&draft, &caps, AUTO_CLOCK_PSTATE)
                .unwrap_err()
                .kind,
            error
        );
    }
    caps.offsets[0].write_support = WriteSupport::Untested;
    let untested = approximate(&draft, &caps, AUTO_CLOCK_PSTATE).unwrap();
    assert_eq!(untested.offset_api, OffsetApi::ClockOffsets);
    assert!(untested
        .limitations
        .iter()
        .any(|s| s.contains("not been verified")));
    caps.offsets
        .retain(|cap| cap.api == OffsetApi::LegacyVfOffset);
    assert!(approximate(&draft, &caps, AUTO_CLOCK_PSTATE).is_err());
    caps.capabilities.remove("nvml.clock_offsets.getter");
    assert!(approximate(&draft, &caps, AUTO_CLOCK_PSTATE).is_err());
}

#[test]
fn full_signed_range_and_non_aligned_endpoints_work_without_enumerating_mhz() {
    let draft = curve(&[1850.0; 256], &[-77.0; 256]);
    let mut caps = device();
    caps.offsets[0].min_mhz = i32::MIN;
    caps.offsets[0].max_mhz = i32::MAX;
    caps.offsets[0].step_mhz = Some(1);
    assert_eq!(approximate(&draft, &caps, 0).unwrap().offset_mhz, -77);
    caps.offsets[0].min_mhz = -8;
    caps.offsets[0].max_mhz = 7;
    caps.offsets[0].step_mhz = Some(5);
    caps.locked_clocks = None;
    assert_eq!(approximate(&draft, &caps, 0).unwrap().offset_mhz, -5);
    caps.offsets[0].min_mhz = 6;
    assert!(approximate(&draft, &caps, 0).is_err());
    caps.offsets[0].step_mhz = Some(0);
    assert!(approximate(&draft, &caps, 0).is_err());
}

#[test]
fn minimax_finds_the_first_exact_level_even_when_float_predictions_have_plateaus() {
    let base = 2.0_f64.powi(62);
    let draft = curve(&[base], &[8192.0]);
    let mut caps = device();
    caps.offsets[0].min_mhz = 0;
    caps.offsets[0].max_mhz = 65536;
    caps.offsets[0].step_mhz = Some(1);
    caps.locked_clocks = None;
    let fit = approximate(&draft, &caps, 0).unwrap();
    let first = (0..=65536)
        .find(|d| base + f64::from(*d) == base + 8192.0)
        .unwrap();
    assert_eq!(fit.max_abs_error_mhz, 0.0);
    assert_eq!(fit.offset_mhz, first);
}

#[test]
fn segmented_solver_agrees_with_brute_force_on_discontinuous_offset_lists() {
    let mut state: u32 = 71;
    let mut next = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        state >> 12
    };
    for _ in 0..400 {
        let bases: Vec<_> = (0..8)
            .map(|_| 975.0 + f64::from(next() % 160) / 4.0)
            .collect();
        let offsets: Vec<_> = (0..8)
            .map(|_| -27.0 + f64::from(next() % 200) / 4.0)
            .collect();
        let draft = curve(&bases, &offsets);
        let cap = 985.0 + f64::from(next() % 80) / 4.0;
        let mut levels: Vec<i32> = vec![-30, 30];
        levels.extend((-29..30).filter(|_| !next().is_multiple_of(4)));
        let optimum = levels
            .iter()
            .copied()
            .min_by_key(|&d| {
                // All test coordinates are exact quarter MHz. Compare independent
                // integer error scores to avoid sharing floating-point fit logic.
                let errors = draft.points.iter().map(|p| {
                    (4.0 * (p.base_mhz + f64::from(d)).min(cap)) as i64
                        - (4.0 * (p.base_mhz + p.offset_mhz)) as i64
                });
                let (worst, sum) = errors.fold((0, 0), |(m, s), e| (m.max(e.abs()), s + e * e));
                (worst, sum, d.unsigned_abs(), d)
            })
            .unwrap();
        let winner = fit_fixed_cap(&draft, &levels, cap).unwrap();
        assert_eq!(winner.offset_mhz, optimum);
    }
}
