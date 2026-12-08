use super::*;
use crate::{machine::Actor, Program};
use isg_protocol::{ScanPhase, SimFault};
use isg_scanner_engine::ScanJob;

fn fixture() -> (Machine, DeviceIdentity) {
    let m = Machine::new("modern-pair", 570).unwrap();
    let id = m.devices[0].identity.clone();
    (m, id)
}

fn backend<'a>(machine: &'a mut Machine, id: &'a DeviceIdentity) -> SimScanBackend<'a> {
    SimScanBackend::new(move |op| machine.scan(id, op))
}

fn complete(machine: &mut Machine, id: &DeviceIdentity) -> isg_protocol::ScanProgress {
    let mut chip = backend(machine, id);
    let mut job = ScanJob::start(
        id.bdf.clone(),
        1,
        ScanLimits::default(),
        chip.device_limits().unwrap(),
        &mut chip,
    )
    .unwrap();
    for _ in 0..2000 {
        if job.is_terminal() {
            return job.progress().clone();
        }
        job.step(&mut chip);
    }
    panic!("synthetic scan failed to terminate");
}

#[test]
fn independently_measured_bins_and_loads_produce_four_anchors_and_restore_a_nonuniform_baseline() {
    let (mut m, id) = fixture();
    let offsets: Vec<_> = (0..256).map(|index| index % 13 - 6).collect();
    m.devices[0]
        .seed_scan_curve(&offsets, &VfLock::Node { index: 41 })
        .unwrap();
    let initial = backend(&mut m, &id).baseline().unwrap();
    assert_eq!(initial.curve.points.len(), 256);
    let progress = complete(&mut m, &id);
    assert_eq!(progress.phase, ScanPhase::Completed, "{progress:?}");
    assert_eq!(progress.quantum_mhz, Some(10));
    assert_eq!(
        progress
            .anchors
            .iter()
            .map(|a| (usize::from(a.index), a.offset_mhz))
            .collect::<Vec<_>>(),
        [(2, 90), (76, 70), (150, 60), (225, 30)]
    );
    assert_eq!(progress.confidence_pct, Some(90));
    assert!(progress.restored);
    assert_eq!(backend(&mut m, &id).baseline().unwrap(), initial);
    let state = m.devices[0].scanner.as_ref().unwrap();
    let stress: Vec<_> = state
        .load_history
        .iter()
        .filter(|r| r.whole_curve)
        .collect();
    assert_eq!(stress.len(), 10);
    assert!(stress
        .iter()
        .all(|r| r.nodes_tested == 256 && r.status == RoundStatus::Stable));
    assert!(state
        .load_history
        .iter()
        .any(|sample| sample.status == RoundStatus::ComputationError));
    assert!(state.load_history.iter().all(|r| r.budget_ms == 5000
        && r.actual_frequency_mhz
            .is_some_and(|mhz| mhz != r.curve_frequency_mhz)));
    assert_eq!(state.restore_writes, 2);
    assert_eq!(state.restore_readbacks, 2);
    assert_eq!(state.load_elapsed_ms * 1_000_000, m.now_ns);
}

#[test]
fn changing_the_physical_quantizer_changes_the_solution_and_a_weak_interior_row_fails_stress() {
    let (mut m, id) = fixture();
    m.devices[0]
        .scan_configure(&ScanModel {
            quantum_mhz: 7,
            anchor_headroom_mhz: [105, 84, 98, 70],
            weak_nodes: vec![WeakNode {
                index: 35,
                headroom_mhz: 0,
            }],
            ..Default::default()
        })
        .unwrap();
    let done = complete(&mut m, &id);
    assert_eq!(done.quantum_mhz, Some(7));
    assert_eq!(
        done.anchors
            .iter()
            .map(|a| a.offset_mhz)
            .collect::<Vec<_>>(),
        [77, 56, 70, 42]
    );
    assert_eq!(done.confidence_pct, Some(0));
    let state = m.devices[0].scanner.as_ref().unwrap();
    assert!(state
        .load_history
        .iter()
        .filter(|s| s.whole_curve)
        .all(|s| s.first_error_node == Some(35) && s.nodes_tested == 256));
}

#[test]
fn thermal_power_voltage_xid_telemetry_loss_and_disconnect_have_separate_evidence() {
    for (effect, reason) in [
        (LoadFaultEffect::ThermalThrottle, "throttled"),
        (LoadFaultEffect::PowerThrottle, "throttled"),
        (LoadFaultEffect::VoltageLimit, "voltage_limit"),
        (LoadFaultEffect::Xid, "driver_reset"),
        (LoadFaultEffect::StaleTelemetry, "stale_input"),
        (LoadFaultEffect::Disconnect, "restore_rejected"),
    ] {
        let (mut m, id) = fixture();
        m.devices[0]
            .scan_configure(&ScanModel {
                faults: vec![ScanLoadFault { round: 1, effect }],
                ..Default::default()
            })
            .unwrap();
        let progress = complete(&mut m, &id);
        assert_eq!(
            progress.reason.as_deref(),
            Some(reason),
            "{effect:?}: {progress:?}"
        );
        assert!(progress.curve.is_none());
        let disconnected = effect == LoadFaultEffect::Disconnect;
        assert_eq!(progress.restored, !disconnected);
        assert_eq!(
            progress.phase,
            if disconnected {
                ScanPhase::RestoreFailed
            } else {
                ScanPhase::Aborted
            }
        );
        let sample = m.devices[0]
            .scanner
            .as_ref()
            .unwrap()
            .load_history
            .back()
            .unwrap();
        assert_eq!(sample.actual_frequency_mhz.is_none(), disconnected);
        assert_eq!(
            sample.thermal_throttle,
            effect == LoadFaultEffect::ThermalThrottle
        );
        assert_eq!(
            sample.power_throttle,
            effect == LoadFaultEffect::PowerThrottle
        );
        if effect == LoadFaultEffect::Xid {
            assert!(m.sensors["gpu-a"]
                .iter()
                .any(|s| s.metric == "xid" && s.value == Some(31.0)));
        }
    }
}

#[test]
fn old_equipment_without_scan_state_preserves_its_offsets_and_uses_a_fresh_voltage_sensor() {
    let (mut m, id) = fixture();
    m.devices[0]
        .put(Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: LEGACY,
            mhz: 45,
        })
        .unwrap();
    m.devices[0]
        .put(Setting::LockedClocks {
            range: Some(isg_protocol::ClockRange {
                min_mhz: 900,
                max_mhz: 1500,
            }),
        })
        .unwrap();
    let mut legacy = serde_json::to_value(m).unwrap();
    for device in legacy["devices"].as_array_mut().unwrap() {
        device.as_object_mut().unwrap().remove("scanner");
    }
    for (_, sources) in legacy["sensors"].as_object_mut().unwrap() {
        sources
            .as_array_mut()
            .unwrap()
            .retain(|source| source["metric"] != "voltage");
    }
    let mut restored: Machine = serde_json::from_value(legacy).unwrap();
    let mut chip = backend(&mut restored, &id);
    let initial = chip.baseline().unwrap();
    assert_eq!(initial.curve.lock, VfLock::Frequency { mhz: 1500 });
    assert!(initial.curve.points.iter().all(|p| p.offset_mhz == 45.0));
    assert_eq!(chip.observation().unwrap().voltage_mv, 750);
    let mut locked_stress = initial.curve.clone();
    locked_stress.lock = VfLock::Node { index: 10 };
    assert_eq!(
        chip.set_curve(&locked_stress).unwrap_err().kind,
        ErrorKind::Invalid
    );
    assert_eq!(chip.baseline().unwrap(), initial);
}

#[test]
fn a_cap_applied_during_scanning_survives_curve_restore_and_replacement_identity_is_fenced() {
    let (mut m, id) = fixture();
    let mut chip = backend(&mut m, &id);
    let initial = chip.baseline().unwrap();
    assert_eq!(chip.device_limits().unwrap().max_power_mw, 240_000);
    assert_eq!(chip.request_offset(13, 29).unwrap(), 20);
    assert_eq!(
        chip.load_round(13, 4999).unwrap_err().kind,
        ErrorKind::Invalid
    );
    drop(chip);
    m.access(
        &id.bdf,
        &Field::PowerLimit,
        Some(&Setting::PowerLimit { mw: 130_000 }),
        &Actor::default(),
    )
    .unwrap();
    let mut chip = backend(&mut m, &id);
    chip.restore(&initial).unwrap();
    assert_eq!(chip.baseline().unwrap(), initial);
    assert_eq!(chip.device_limits().unwrap().max_power_mw, 130_000);
    drop(chip);
    m.program(&id.bdf, &Program::GpuReset, &Actor::default())
        .unwrap();
    assert_eq!(
        backend(&mut m, &id).restore(&initial).unwrap_err().kind,
        ErrorKind::Conflict
    );
}

#[test]
fn readback_distinguishes_rejected_restore_wrong_rows_and_unreadable_accepted_write() {
    for (fault, reason) in [
        (RestoreFault::Reject, "restore_rejected"),
        (RestoreFault::Mismatch, "restore_mismatch"),
        (RestoreFault::ReadbackFailure, "restore_readback_failed"),
    ] {
        let (mut m, id) = fixture();
        m.devices[0]
            .scan_configure(&ScanModel {
                faults: vec![ScanLoadFault {
                    round: 1,
                    effect: LoadFaultEffect::Xid,
                }],
                restore_fault: Some(fault),
                restore_fault_after_round: 1,
                ..Default::default()
            })
            .unwrap();
        let progress = complete(&mut m, &id);
        assert_eq!(progress.phase, ScanPhase::RestoreFailed);
        assert_eq!(progress.reason.as_deref(), Some(reason));
        assert!(!progress.restored && progress.curve.is_none());
    }
}

#[test]
fn unavailable_and_stale_bound_sensors_prevent_observation_and_other_devices_keep_their_own_state()
{
    let (mut m, id) = fixture();
    let other = m.devices[1].identity.clone();
    for fault in [
        SimFault::Stale {
            metric: "temperature".into(),
        },
        SimFault::DropSymbol {
            name: "nvmlDeviceGetPowerUsage".into(),
        },
    ] {
        m.inject(&id.bdf, &fault, &Actor::default()).unwrap();
        assert!(backend(&mut m, &id).observation().is_err());
    }
    assert_eq!(
        backend(&mut m, &other).observation().unwrap_err().kind,
        ErrorKind::Unsupported
    );
    m.inject(
        &id.bdf,
        &SimFault::RestoreSymbol {
            name: "nvmlDeviceGetPowerUsage".into(),
        },
        &Actor::default(),
    )
    .unwrap();
    assert_eq!(
        backend(&mut m, &other).observation().unwrap().temp_mc,
        48_000
    );
    assert_eq!(
        backend(&mut m, &id).observation().unwrap_err().kind,
        ErrorKind::Stale
    );
}
