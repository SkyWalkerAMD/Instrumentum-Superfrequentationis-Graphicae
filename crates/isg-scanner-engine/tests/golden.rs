#[path = "golden/device.rs"]
mod device;

use device::{Device, Inputs};
use isg_protocol::{ScanLimits, ScanPhase};
use isg_scanner_engine::{confidence_pct, ScanBaseline, ScanJob};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const VECTORS: &str = include_str!("../../../docs/discovery/deep/vectors/oc-scanner.json");

fn job_start(rig: &mut Device) -> isg_protocol::IsgResult<ScanJob> {
    ScanJob::start(
        "0000:01:00.0".parse().unwrap(),
        17,
        rig.inputs.requested,
        rig.inputs.device_limits,
        rig,
    )
}

fn run(input: Inputs) -> Value {
    let mut rig = Device::new(input);
    let mut job = match job_start(&mut rig) {
        Ok(job) => job,
        Err(error) => {
            assert_eq!(rig.writes, 0);
            return json!({"phase":"rejected","reason":error.message,"restored":false,"candidate":false,"writes":rig.writes});
        }
    };
    assert_eq!(rig.writes, 0);
    assert_eq!(job.baseline(), &rig.original);
    let persisted: ScanBaseline = serde_json::from_value(json!(job.baseline())).unwrap();
    assert_eq!(
        persisted, rig.original,
        "journal preserves original lock and every offset"
    );
    let mut interrupted = false;
    let mut steps = 0;
    while !job.is_terminal() {
        assert!(
            job.progress().curve.is_none(),
            "a trial curve escaped early"
        );
        if !interrupted && rig.interrupt_due() {
            let status = if rig.inputs.interrupt.starts_with("safeguard") {
                rig.cap_mw = 135_000;
                job.cancel();
                job.abort("safeguard_clamped")
            } else {
                job.cancel();
                job.cancel()
            };
            assert_eq!(status.phase, ScanPhase::Restoring);
            assert!(!status.restored);
            interrupted = true;
        }
        rig.phase = job.progress().phase;
        job.step(&mut rig);
        steps += 1;
        assert!(steps < 120_000, "scheduler did not reach a terminal state");
    }
    if !rig.inputs.interrupt.is_empty() {
        assert!(interrupted);
    }
    let terminal = job.progress().clone();
    let ops = rig.operations;
    job.cancel();
    job.abort("late_event");
    assert_eq!(job.step(&mut rig), &terminal);
    assert_eq!(ops, rig.operations, "a terminal job touched the device");
    assert_eq!(rig.final_restore_requests, 1);
    assert_eq!(rig.final_restore_reads, 1);
    if terminal.restored {
        assert_eq!(rig.physical, rig.original);
    }
    assert_eq!(
        terminal.curve.is_some(),
        terminal.phase == ScanPhase::Completed
    );
    let offsets = terminal.curve.as_ref().map(|curve| {
        curve
            .points
            .iter()
            .map(|p| p.offset_mhz as i32)
            .collect::<Vec<_>>()
    });
    json!({
        "phase":terminal.phase, "reason":terminal.reason, "restored":terminal.restored, "candidate":terminal.curve.is_some(),
        "quantum_mhz":terminal.quantum_mhz, "first_two_jumps_mhz":rig.jumps.iter().take(2).collect::<Vec<_>>(),
        "indices":terminal.anchors.iter().map(|a| a.index).collect::<Vec<_>>(),
        "anchor_offsets_mhz":terminal.anchors.iter().map(|a| a.offset_mhz).collect::<Vec<_>>(),
        "first_anchor_loads_mhz":rig.loads.first().cloned().unwrap_or_default(),
        "curve_offsets_mhz":offsets, "stress_rounds":rig.stress_rounds, "confidence_pct":terminal.confidence_pct,
        "quantum_requests":rig.quantum_requests, "writes":rig.writes,
        "final_restore_requests":rig.final_restore_requests, "final_restore_reads":rig.final_restore_reads, "cap_mw":rig.cap_mw
    })
}

#[test]
fn scanner_vectors_execute_through_the_public_scheduler() {
    let file: Value = serde_json::from_str(VECTORS).unwrap();
    assert_eq!(file["version"], 1);
    let mut ids = BTreeSet::new();
    let mut counts = BTreeMap::new();
    for case in file["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        assert!(ids.insert(id), "duplicate case {id}");
        let kind = case["kind"].as_str().unwrap();
        *counts.entry(kind).or_insert(0) += 1;
        match kind {
            "scan" => {
                let mut input = file["defaults"].as_object().unwrap().clone();
                input.extend(case.as_object().unwrap().clone());
                let actual = run(serde_json::from_value(Value::Object(input)).unwrap());
                let expected = case["expect"].as_object().unwrap();
                for field in ["phase", "restored", "candidate"] {
                    assert!(expected.contains_key(field), "{id} needs {field}");
                }
                for (field, value) in expected {
                    assert_eq!(actual.get(field), Some(value), "{id}: {field}");
                }
            }
            "stress" => {
                let passed = serde_json::from_value(case["passed"].clone()).unwrap();
                let rounds = serde_json::from_value(case["rounds"].clone()).unwrap();
                assert_eq!(
                    json!(confidence_pct(passed, rounds)),
                    case["confidence_pct"],
                    "{id}"
                );
            }
            kind => panic!("unrecognized case kind {kind}"),
        }
    }
    assert_eq!(json!(counts), file["case_counts"]);
    println!(
        "{} OC scanner golden cases passed through the Rust scheduler and confidence calculation",
        ids.len()
    );
}

fn valid_inputs() -> Inputs {
    let file: Value = serde_json::from_str(VECTORS).unwrap();
    serde_json::from_value(file["defaults"].clone()).unwrap()
}

#[test]
fn invalid_or_unrepresentable_snapshots_never_write() {
    let mut rig = Device::new(valid_inputs());
    let mut snapshots = vec![];
    for value in [f64::NAN, f64::INFINITY, -1.0, f64::from(u32::MAX) + 1.0] {
        let mut changed = rig.original.clone();
        changed.curve.points[0].mv = value;
        snapshots.push(changed);
    }
    let mut huge = rig.original.clone();
    huge.base_index = usize::MAX;
    snapshots.push(huge);
    let mut too_many = rig.original.clone();
    too_many.curve.points.resize(257, too_many.curve.points[0]);
    snapshots.push(too_many);
    let mut bad_clock = rig.original.clone();
    bad_clock.curve.points[0].base_mhz = f64::from(i32::MAX) + 12.0;
    snapshots.push(bad_clock);
    for changed in snapshots {
        rig.physical = changed;
        assert!(job_start(&mut rig).is_err());
        assert_eq!(rig.writes, 0);
    }
}

#[test]
fn progress_clock_is_quantized_curve_readback_and_preflight_is_read_only() {
    let mut rig = Device::new(valid_inputs());
    let mut job = job_start(&mut rig).unwrap();
    assert_eq!(rig.writes, 0);
    let default_limits = ScanLimits::default();
    assert_eq!(job.progress().limits, default_limits);
    for _ in 0..30 {
        rig.phase = job.progress().phase;
        job.step(&mut rig);
        if rig.quantum_requests == 11 {
            break;
        }
    }
    assert_eq!(rig.quantum_requests, 11);
    assert_eq!(job.progress().frequency_mhz, Some(1010));
    assert_eq!(job.progress().voltage_mv, Some(700));
    job.cancel();
    rig.phase = ScanPhase::Restoring;
    assert!(!job.step(&mut rig).restored);
    assert_eq!(job.step(&mut rig).phase, ScanPhase::Cancelled);
}

#[test]
fn a_measured_quantum_cannot_exceed_the_bounded_request_range() {
    let mut inputs = valid_inputs();
    inputs.readback_quantum_mhz = 5000;
    let report = run(inputs);
    assert_eq!(report["quantum_mhz"], 5000);
    assert_eq!(report["first_two_jumps_mhz"], json!([5000, 10000]));
    assert_eq!(report["reason"], "probe_limit");
    assert_eq!(report["restored"], true);
    assert_eq!(report["candidate"], false);
    assert_eq!(report["first_anchor_loads_mhz"], json!([]));
}
