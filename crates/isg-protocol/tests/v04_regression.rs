use isg_protocol::v04::{
    BandwidthSample, BandwidthTimeBasis, GpuObservations, GpuQuery, StressStatus,
    TerminationReason, V04Command, MAX_EXPECTED_WORK, MAX_STRESS_TIMEOUT_MS,
};
use isg_protocol::{
    AcceptanceMode, AcceptanceProfile, AcceptanceReport, AcceptanceStep, ClockDomain, ClockRange,
    DeviceCaps, DeviceIdentity, ErrorKind, FanCaps, OffsetApi, OffsetCaps, PowerCaps,
    RecordingEvent, RecordingLine, Request, SampleStatus, Setting, StepOutcome, TimeBasis,
    V03Command, WriteSupport,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn fixtures() -> &'static Value {
    static WIRE: OnceLock<Value> = OnceLock::new();
    WIRE.get_or_init(|| serde_json::from_str(include_str!("fixtures/v04_wire.json")).unwrap())
}

fn request(case: &str) -> Request {
    serde_json::from_value(fixtures()["requests"][case].clone()).unwrap()
}

fn result(case: &str) -> &Value {
    &fixtures()["responses"][case]["result"]
}

fn changed(value: &Value, path: &str, replacement: Value) -> Value {
    let mut changed = value.clone();
    *changed.pointer_mut(path).expect(path) = replacement;
    changed
}

fn reject_param(case: &str, path: &str, replacement: Value) {
    let mut req = request(case);
    req.params = changed(&req.params, path, replacement);
    let error = V04Command::decode(&req).unwrap().unwrap_err();
    assert_eq!(error.code, -32602, "{case} {path}");
}

#[test]
fn rpc_ids_method_names_and_access_are_exact() {
    let wire = &fixtures()["requests"]["status"];
    for id in [json!(null), json!(-1), json!(1.5), json!("1")] {
        assert!(serde_json::from_value::<Request>(changed(wire, "/id", id)).is_err());
    }
    for (path, bad) in [("/id", json!(0)), ("/jsonrpc", json!("1.0"))] {
        let req = serde_json::from_value(changed(wire, path, bad)).unwrap();
        assert_eq!(V04Command::decode(&req).unwrap().unwrap_err().code, -32600);
    }
    let mut req = request("status");
    req.id = u64::MAX;
    for (method, writes) in [("stress.status", false), ("stress.cancel", true)] {
        req.method = method.into();
        assert_eq!(
            V04Command::decode(&req).unwrap().unwrap().requires_write(),
            writes
        );
    }
    for method in ["stress.Status", "stress.cancelled", "stress-status"] {
        req.method = method.into();
        assert!(V04Command::decode(&req).is_none(), "{method}");
    }
}

#[test]
fn public_rpcs_require_named_objects_and_declared_keys_at_each_level() {
    let tuning = &fixtures()["requests"]["amd_write"]["params"]["tuning"];
    for (case, path, positional) in [
        ("observe_physical", "", json!([null, false])),
        (
            "status",
            "/binding",
            json!(["0000:7e:00.0", null, 1, "amd"]),
        ),
        ("vf_write", "/points/0", json!([0, -15])),
        (
            "amd_write",
            "/tuning",
            json!([500, 2000, -25, tuning["fan_curve"]]),
        ),
        ("amd_write", "/tuning/fan_curve/0", json!([30, 0])),
    ] {
        reject_param(case, path, positional);
    }
    for (case, path) in [
        ("observe_physical", ""),
        ("start", "/binding"),
        ("vf_write", "/points/0"),
        ("amd_write", "/tuning"),
        ("amd_write", "/tuning/fan_curve/0"),
    ] {
        let mut req = request(case);
        req.params.pointer_mut(path).unwrap()["extra"] = json!(true);
        assert_eq!(
            V04Command::decode(&req).unwrap().unwrap_err().code,
            -32602,
            "{case} {path}"
        );
    }
}

#[test]
fn stress_requests_enforce_work_deadline_and_identity_bounds() {
    for (work, timeout) in [(1, 1), (MAX_EXPECTED_WORK, MAX_STRESS_TIMEOUT_MS)] {
        let mut req = request("start");
        req.params["expected_min_work"] = json!(work);
        req.params["timeout_ms"] = json!(timeout);
        req.params["binding"]["uuid"] = json!("a".repeat(256));
        req.params["binding"]["generation"] = json!(u64::MAX);
        V04Command::decode(&req).unwrap().unwrap();
    }
    for (path, bad) in [
        ("/expected_min_work", json!(0)),
        ("/expected_min_work", json!(MAX_EXPECTED_WORK + 1)),
        ("/timeout_ms", json!(0)),
        ("/timeout_ms", json!(MAX_STRESS_TIMEOUT_MS + 1)),
        ("/binding/generation", json!(0)),
        ("/binding/uuid", json!("")),
        ("/binding/uuid", json!(" gpu")),
        ("/binding/uuid", json!("a".repeat(257))),
        ("/require_sim", json!("true")),
    ] {
        reject_param("start", path, bad);
    }
    for case in ["status", "cancel"] {
        reject_param(case, "/run_id", json!(0));
    }
}

#[test]
fn observations_reject_cross_device_readings_duplicate_bdf_and_wrong_mode() {
    let physical: GpuObservations =
        serde_json::from_value(result("observe_physical").clone()).unwrap();
    physical.validate().unwrap();
    let mut wrong = physical.clone();
    wrong.devices[0].readings[0].key.device_id = physical.devices[1].binding.bdf.to_string();
    assert!(wrong.validate().is_err());
    let mut duplicate = physical.devices[0].clone();
    duplicate.binding.generation += 1;
    duplicate.validate().unwrap();
    let mut inventory = physical.clone();
    inventory.devices.push(duplicate);
    assert!(inventory.validate().is_err());
    let mut query = GpuQuery {
        device: None,
        require_sim: true,
    };
    assert!(query.validate_response(&physical).is_err());
    query.require_sim = false;
    query.device = Some(physical.devices[0].binding.bdf.clone());
    assert!(query.validate_response(&physical).is_err());
}

#[test]
fn reported_pass_is_mandatory_and_must_match_the_derived_outcome() {
    for (case, false_claim) in [("started", true), ("vram_completed", false)] {
        let mut missing = result(case).clone();
        missing.as_object_mut().unwrap().remove("passed");
        assert!(
            serde_json::from_value::<StressStatus>(missing).is_err(),
            "{case}"
        );
        let claim = changed(result(case), "/passed", json!(false_claim));
        assert!(
            serde_json::from_value::<StressStatus>(claim).is_err(),
            "{case}"
        );
    }
    let mut status: StressStatus = serde_json::from_value(result("progress").clone()).unwrap();
    status.termination_reason = Some(TerminationReason::Completed);
    assert!(!status.passed());
    status.completed_work = status.expected_min_work;
    assert!(status.passed());
    status.data_errors = 1;
    assert!(!status.passed());
}

#[test]
fn failure_terminals_preserve_verified_counts_even_when_the_minimum_was_met() {
    for (reason, completed, errors) in [
        ("cancelled", 12, 0),
        ("timed_out", 32, 0),
        ("gpu_hang", 8, 0),
        ("device_lost", 4, 0),
        ("driver_reset", 4, 0),
        ("out_of_memory", 0, 0),
        ("data_mismatch", 32, 1),
        ("worker_exit", 32, 0),
        ("protocol_error", 8, 0),
        ("unsupported", 0, 0),
        ("insufficient_work", 12, 0),
    ] {
        let mut wire = result("cancelled").clone();
        wire["completed_work"] = json!(completed);
        wire["termination_reason"] = json!(reason);
        wire["data_errors"] = json!(errors);
        let status: StressStatus = serde_json::from_value(wire.clone()).unwrap();
        assert!(!status.passed(), "{reason} {completed}");
        assert_eq!(serde_json::to_value(status).unwrap(), wire);
    }
}

#[test]
fn status_rates_must_match_workload_compared_bytes_time_and_backend() {
    for (case, path, wrong) in [
        ("vram_completed", "/measurement/bytes", json!(1048577)),
        ("vram_completed", "/measurement/elapsed_ns", json!(0)),
        (
            "vram_completed",
            "/measurement/time_basis",
            json!("host_round_trip"),
        ),
        ("vram_completed", "/vram_gib_s", json!(1.048576)),
        ("vram_completed", "/interconnect_gb_s", json!(0.0)),
        ("vram_completed", "/backend", Value::Null),
        (
            "interconnect_completed",
            "/measurement/time_basis",
            json!("device_timestamp"),
        ),
        (
            "interconnect_completed",
            "/interconnect_gb_s",
            json!(0.9765625),
        ),
        ("interconnect_completed", "/simulated", json!(true)),
        ("started", "/backend", json!("vulkan_hardware")),
    ] {
        let wire = changed(result(case), path, wrong);
        assert!(
            serde_json::from_value::<StressStatus>(wire).is_err(),
            "{case} {path}"
        );
    }
}

#[test]
fn equivalent_decimal_rates_agree_at_the_binary64_tolerance_boundary() {
    let mut wire = result("interconnect_completed").clone();
    wire["measurement"]["elapsed_ns"] = wire["measurement"]["bytes"].clone();
    wire["interconnect_gb_s"] = json!("rate_here");
    let template = wire.to_string();
    for (literal, accepted) in [
        ("0.99999999999999911", true),
        ("0.999999999999999112", true),
        ("0.999999999999999", false),
        ("1.0000000000000009", true),
        ("1.0000000000000011", false),
    ] {
        let input = template.replace("\"rate_here\"", literal);
        let status = serde_json::from_str::<StressStatus>(&input);
        assert_eq!(status.is_ok(), accepted, "{literal}");
        if let Ok(status) = status {
            assert_eq!(status.interconnect_gb_s, Some(literal.parse().unwrap()));
        }
    }
}

#[test]
fn vf_accepts_one_through_256_distinct_in_range_indices() {
    let points: Vec<_> = (0..256)
        .map(|index| json!({"index": index, "offset_mhz": -5}))
        .collect();
    for count in [1, 256] {
        let mut req = request("vf_write");
        req.params["points"] = json!(&points[..count]);
        V04Command::decode(&req).unwrap().unwrap();
    }
    reject_param("vf_write", "/points", json!([]));
    let mut too_many = points.clone();
    too_many.push(json!({"index": 256, "offset_mhz": 0}));
    reject_param("vf_write", "/points", json!(too_many));
    let mut duplicate = points;
    duplicate[255]["index"] = json!(0);
    reject_param("vf_write", "/points", json!(duplicate));
    reject_param("vf_write", "/points/0/index", json!(256));
    for case in ["vf_read", "vf_write"] {
        reject_param(case, "/binding/vendor", json!("amd"));
    }
}

#[test]
fn amd_tuning_requires_five_ordered_temperature_and_duty_anchors() {
    let mut req = request("amd_write");
    let curve = &mut req.params["tuning"]["fan_curve"];
    curve[1]["duty_percent"] = curve[0]["duty_percent"].clone();
    let anchors = curve.as_array().unwrap().clone();
    V04Command::decode(&req).unwrap().unwrap();
    reject_param("amd_write", "/tuning/fan_curve", json!(&anchors[..4]));
    let mut six = anchors;
    six.push(json!({"temperature_c": 95, "duty_percent": 100}));
    reject_param("amd_write", "/tuning/fan_curve", json!(six));
    for (path, bad) in [
        ("/tuning/fan_curve/1/temperature_c", 30),
        ("/tuning/fan_curve/2/temperature_c", 40),
        ("/tuning/fan_curve/2/duty_percent", 10),
        ("/tuning/fan_curve/4/duty_percent", 101),
        ("/tuning/core_min_mhz", 2001),
    ] {
        reject_param("amd_write", path, json!(bad));
    }
    for case in ["amd_read", "amd_write"] {
        reject_param(case, "/binding/vendor", json!("nvidia"));
    }
}

#[test]
fn amd_clamp_is_explicit_and_keeps_the_candidate_ordered() {
    let mut req = request("amd_write");
    let legacy_params = req.params.clone();
    req.params["clamp"] = json!(false);
    let V04Command::AmdTuningWrite(strict) = V04Command::decode(&req).unwrap().unwrap() else {
        panic!("expected AMD tuning write");
    };
    assert!(!strict.clamp);
    assert_eq!(serde_json::to_value(strict).unwrap(), legacy_params);

    // The opt-in hands the raw wire value to the device-specific simulator validator.
    req.params["tuning"]["fan_curve"][4]["duty_percent"] = json!(124);
    assert_eq!(V04Command::decode(&req).unwrap().unwrap_err().code, -32602);
    req.params["clamp"] = json!(true);
    let V04Command::AmdTuningWrite(adjust) = V04Command::decode(&req).unwrap().unwrap() else {
        panic!("expected explicit clamp");
    };
    assert_eq!(adjust.tuning.fan_curve[4].duty_percent, 124);
    assert_eq!(serde_json::to_value(&adjust).unwrap(), req.params);
    for (path, value) in [
        ("/tuning/core_min_mhz", 2001),
        ("/tuning/fan_curve/1/temperature_c", 30),
        ("/tuning/fan_curve/2/duty_percent", 10),
    ] {
        let mut unordered = req.clone();
        *unordered.params.pointer_mut(path).unwrap() = json!(value);
        assert_eq!(
            V04Command::decode(&unordered).unwrap().unwrap_err().code,
            -32602
        );
    }
    for value in [json!(1), json!("true"), json!(null)] {
        req.params["clamp"] = value;
        assert_eq!(V04Command::decode(&req).unwrap().unwrap_err().code, -32602);
    }
}

#[test]
fn legacy_record_read_and_v1_frame_reencode_in_the_original_schema() {
    let wire = json!({"jsonrpc":"2.0","id":7,"method":"record-read",
        "params":{"recording_id":9,"offset":0,"limit":32}});
    let request: Request = serde_json::from_value(wire.clone()).unwrap();
    assert!(V04Command::decode(&request).is_none());
    let legacy = V03Command::decode(&request).unwrap().unwrap();
    assert!(matches!(&legacy, V03Command::RecordRead(_)));
    assert!(!legacy.requires_write());
    assert_eq!(
        serde_json::to_value(legacy).unwrap(),
        json!({"method":"record-read","params":wire["params"]})
    );
    assert_eq!(serde_json::to_value(request).unwrap(), wire);

    let recorded = concat!(
        r#"{"version":1,"at_mono_ns":100,"kind":"frame","bus_epoch":1,"frame_seq":3,"#,
        r#""samples":[{"provider":"fixture","device_id":"0000:01:00.0","channel_id":"edge","#,
        r#""metric":"temperature","unit":"C","bus_epoch":1,"provider_epoch":"one","sample_seq":3,"#,
        r#""value":0.0,"collected_at_mono_ns":99,"time_basis":"direct_read","last_attempt_mono_ns":99,"#,
        r#""last_status":"ok","ttl_ns":1000000,"stale":false,"ttl_ms":1}]}"#,
        "\n"
    );
    let line: RecordingLine = serde_json::from_str(recorded).unwrap();
    assert_eq!(line.version, 1);
    assert!(matches!(&line.event, RecordingEvent::Frame { samples, .. } if samples.len() == 1));
    assert_eq!(
        serde_json::to_value(line).unwrap(),
        serde_json::from_str::<Value>(recorded).unwrap()
    );
}

#[test]
fn status_rejects_invalid_measurement_even_when_both_rate_fields_are_null() {
    for (case, wrong_basis) in [
        ("vram_completed", "host_round_trip"),
        ("interconnect_completed", "device_timestamp"),
    ] {
        // Invalid measurement with elapsed_ns = 0 must fail even when both rate fields are null.
        let mut zero_elapsed = result(case).clone();
        zero_elapsed["measurement"]["elapsed_ns"] = json!(0);
        zero_elapsed["vram_gib_s"] = Value::Null;
        zero_elapsed["interconnect_gb_s"] = Value::Null;
        assert!(
            serde_json::from_value::<StressStatus>(zero_elapsed).is_err(),
            "{case} elapsed_ns=0 with null rates"
        );

        // Mismatched time_basis must fail even when both rate fields are null.
        let mut bad_basis = result(case).clone();
        bad_basis["measurement"]["time_basis"] = json!(wrong_basis);
        bad_basis["vram_gib_s"] = Value::Null;
        bad_basis["interconnect_gb_s"] = Value::Null;
        assert!(
            serde_json::from_value::<StressStatus>(bad_basis).is_err(),
            "{case} mismatched time_basis with null rates"
        );

        // Valid measurement with both rate fields null must also fail.
        let mut omitted_rates = result(case).clone();
        omitted_rates["vram_gib_s"] = Value::Null;
        omitted_rates["interconnect_gb_s"] = Value::Null;
        assert!(
            serde_json::from_value::<StressStatus>(omitted_rates).is_err(),
            "{case} valid measurement with null rates"
        );

        // Zero compared work with zero-byte measurement must fail both with null and 0.0 rates.
        let mut zero_work_wire = result(case).clone();
        zero_work_wire["completed_work"] = json!(0);
        zero_work_wire["termination_reason"] = Value::Null;
        zero_work_wire["passed"] = json!(false);
        zero_work_wire["measurement"]["bytes"] = json!(0);
        zero_work_wire["vram_gib_s"] = Value::Null;
        zero_work_wire["interconnect_gb_s"] = Value::Null;
        assert!(
            serde_json::from_value::<StressStatus>(zero_work_wire.clone()).is_err(),
            "{case} zero work with null rates"
        );
        let rate_key = if case == "vram_completed" {
            "vram_gib_s"
        } else {
            "interconnect_gb_s"
        };
        zero_work_wire[rate_key] = json!(0.0);
        assert!(
            serde_json::from_value::<StressStatus>(zero_work_wire).is_err(),
            "{case} zero work with 0.0 rate"
        );

        // Direct StressStatus::validate checks to confirm validate() itself enforces Gap D2.
        let base: StressStatus = serde_json::from_value(result(case).clone()).unwrap();
        let mut zero_work = base.clone();
        zero_work.completed_work = 0;
        zero_work.termination_reason = None;
        zero_work.vram_gib_s = None;
        zero_work.interconnect_gb_s = None;
        zero_work.measurement = Some(BandwidthSample {
            bytes: 0,
            elapsed_ns: 1_000_000,
            time_basis: base.measurement.unwrap().time_basis,
        });
        let err = zero_work.validate().unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.contains("compared work"),
            "unexpected error for {case}: {}",
            err.message
        );

        let mut bad_direct = base.clone();
        bad_direct.vram_gib_s = None;
        bad_direct.interconnect_gb_s = None;
        bad_direct.measurement = Some(BandwidthSample {
            bytes: base.measurement.unwrap().bytes,
            elapsed_ns: 0,
            time_basis: base.measurement.unwrap().time_basis,
        });
        assert_eq!(bad_direct.validate().unwrap_err().kind, ErrorKind::Invalid);

        let mut wrong_basis_direct = base.clone();
        wrong_basis_direct.vram_gib_s = None;
        wrong_basis_direct.interconnect_gb_s = None;
        wrong_basis_direct.measurement = Some(BandwidthSample {
            bytes: base.measurement.unwrap().bytes,
            elapsed_ns: 1_000_000,
            time_basis: match base.measurement.unwrap().time_basis {
                BandwidthTimeBasis::DeviceTimestamp => BandwidthTimeBasis::HostRoundTrip,
                BandwidthTimeBasis::HostRoundTrip => BandwidthTimeBasis::DeviceTimestamp,
            },
        });
        assert_eq!(
            wrong_basis_direct.validate().unwrap_err().kind,
            ErrorKind::Invalid
        );

        // Positive control: termination_reason == None with valid measurement and matching rate
        // must remain accepted (in-flight cleanup window after final frame).
        let mut pending_cleanup = result(case).clone();
        pending_cleanup["termination_reason"] = Value::Null;
        pending_cleanup["passed"] = json!(false);
        let decoded: StressStatus = serde_json::from_value(pending_cleanup.clone()).unwrap();
        decoded.validate().unwrap();
        assert!(!decoded.passed());
        assert_eq!(serde_json::to_value(&decoded).unwrap(), pending_cleanup);
    }
}

#[test]
fn observation_validate_preserves_last_reported_value_on_non_ok_status() {
    let mut observations: GpuObservations =
        serde_json::from_value(result("observe_physical").clone()).unwrap();
    let reading = &mut observations.devices[0].readings[0];
    reading.status = SampleStatus::Timeout;
    reading.value = Some(0.0);
    reading.collected_at_mono_ns = Some(4_000_000);
    reading.time_basis = TimeBasis::SourceSample;
    observations.devices[0].validate().unwrap();
    observations.validate().unwrap();

    let encoded = serde_json::to_value(&observations).unwrap();
    let decoded: GpuObservations = serde_json::from_value(encoded).unwrap();
    decoded.validate().unwrap();
    assert_eq!(decoded.devices[0].readings[0].status, SampleStatus::Timeout);
    assert_eq!(decoded.devices[0].readings[0].value, Some(0.0));
    assert_eq!(
        decoded.devices[0].readings[0].time_basis,
        TimeBasis::SourceSample
    );

    // Non-finite retained values must still be rejected.
    let mut non_finite = observations.clone();
    non_finite.devices[0].readings[0].value = Some(f64::NAN);
    assert!(non_finite.validate().is_err());

    // SampleStatus::Ok still requires a timed finite value.
    let mut missing_ok_value = observations;
    missing_ok_value.devices[0].readings[0].status = SampleStatus::Ok;
    missing_ok_value.devices[0].readings[0].value = None;
    assert!(missing_ok_value.validate().is_err());
}

#[test]
fn device_caps_matches_readback_strict_when_step_none_and_half_quantum_when_some() {
    let make_caps = |power_step: Option<u32>, offset_step: Option<u32>| DeviceCaps {
        identity: DeviceIdentity {
            bdf: "0000:21:00.0".parse().unwrap(),
            uuid: "GPU-fixture-21".into(),
            name: "Fixture GPU".into(),
            generation: 1,
        },
        driver: "570.00".into(),
        offsets: vec![
            OffsetCaps {
                domain: ClockDomain::Graphics,
                pstate: 0,
                api: OffsetApi::ClockOffsets,
                min_mhz: -200,
                max_mhz: 200,
                current_mhz: 0,
                step_mhz: offset_step,
                write_support: WriteSupport::Untested,
            },
            OffsetCaps {
                domain: ClockDomain::Memory,
                pstate: u32::MAX,
                api: OffsetApi::LegacyVfOffset,
                min_mhz: -400,
                max_mhz: 400,
                current_mhz: 0,
                step_mhz: offset_step,
                write_support: WriteSupport::Untested,
            },
        ],
        power: Some(PowerCaps {
            min_mw: 100_000,
            max_mw: 300_000,
            default_mw: 240_000,
            step_mw: power_step,
        }),
        locked_clocks: Some(ClockRange {
            min_mhz: 300,
            max_mhz: 2100,
        }),
        fans: vec![FanCaps {
            index: 0,
            min_percent: 30,
            max_percent: 100,
            manual: true,
            restore_auto: true,
        }],
        temperature_limit_c: Some([65, 90]),
        locked_clock_step_mhz: Some(15),
        locked_clock_readback: true,
        capabilities: BTreeMap::new(),
    };

    let strict = make_caps(None, None);
    let power_req = Setting::PowerLimit { mw: 239_000 };
    assert!(strict.matches_readback(&power_req, &power_req));
    assert!(!strict.matches_readback(&power_req, &Setting::PowerLimit { mw: 238_999 }));
    let clock_req = Setting::ClockOffset {
        domain: ClockDomain::Graphics,
        pstate: 0,
        mhz: -15,
    };
    assert!(strict.matches_readback(&clock_req, &clock_req));
    assert!(!strict.matches_readback(
        &clock_req,
        &Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: 0,
            mhz: -16,
        },
    ));

    let quantized = make_caps(Some(5_000), Some(15));
    assert!(quantized.matches_readback(&power_req, &Setting::PowerLimit { mw: 236_500 }));
    assert!(quantized.matches_readback(&power_req, &Setting::PowerLimit { mw: 241_500 }));
    assert!(!quantized.matches_readback(&power_req, &Setting::PowerLimit { mw: 236_499 }));
    assert!(!quantized.matches_readback(&power_req, &Setting::PowerLimit { mw: 241_501 }));
    assert!(!quantized.matches_readback(
        &Setting::PowerLimit { mw: 300_000 },
        &Setting::PowerLimit { mw: 301_000 },
    ));

    assert!(quantized.matches_readback(
        &clock_req,
        &Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: 0,
            mhz: -22,
        },
    ));
    assert!(!quantized.matches_readback(
        &clock_req,
        &Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: 0,
            mhz: -23,
        },
    ));

    let legacy_req = Setting::ClockOffset {
        domain: ClockDomain::Memory,
        pstate: u32::MAX,
        mhz: 15,
    };
    assert!(quantized.matches_readback(
        &legacy_req,
        &Setting::ClockOffset {
            domain: ClockDomain::Memory,
            pstate: u32::MAX,
            mhz: 8,
        },
    ));
    assert!(!quantized.matches_readback(
        &legacy_req,
        &Setting::ClockOffset {
            domain: ClockDomain::Memory,
            pstate: u32::MAX,
            mhz: 7,
        },
    ));

    assert!(quantized.matches_readback(
        &Setting::TemperatureLimit { c: 80 },
        &Setting::TemperatureLimit { c: 80 },
    ));
    assert!(!quantized.matches_readback(
        &Setting::TemperatureLimit { c: 80 },
        &Setting::TemperatureLimit { c: 81 },
    ));
    assert!(!quantized.matches_readback(&power_req, &clock_req));
}

#[test]
fn acceptance_report_omits_profile_when_none_and_round_trips_v04_profiles() {
    let steps = vec![AcceptanceStep {
        step: "connection".into(),
        outcome: StepOutcome::Passed,
        reason: "mode_verified".into(),
    }];

    let legacy = AcceptanceReport {
        version: 1,
        mode: AcceptanceMode::Sim,
        profile: None,
        reversible_trial_secs: 15,
        passed: true,
        steps: steps.clone(),
    };
    let legacy_wire = serde_json::to_value(&legacy).unwrap();
    let legacy_obj = legacy_wire.as_object().unwrap();
    assert!(!legacy_obj.contains_key("profile"));
    assert_eq!(
        legacy_wire,
        json!({
            "version": 1,
            "mode": "sim",
            "reversible_trial_secs": 15,
            "passed": true,
            "steps": [
                {"step": "connection", "outcome": "passed", "reason": "mode_verified"}
            ]
        })
    );
    let legacy_decoded: AcceptanceReport = serde_json::from_value(legacy_wire).unwrap();
    assert_eq!(legacy_decoded, legacy);
    assert_eq!(legacy_decoded.profile, None);

    for (profile, wire_name) in [
        (AcceptanceProfile::AmdV04, "amd_v04"),
        (AcceptanceProfile::V04Readonly, "v04_readonly"),
    ] {
        let report = AcceptanceReport {
            version: 1,
            mode: AcceptanceMode::Hardware,
            profile: Some(profile),
            reversible_trial_secs: 0,
            passed: true,
            steps: steps.clone(),
        };
        let encoded = serde_json::to_value(&report).unwrap();
        assert_eq!(encoded["profile"], json!(wire_name));
        let decoded: AcceptanceReport = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, report);
        assert_eq!(decoded.profile, Some(profile));
    }

    let mut invalid_profile = serde_json::to_value(&legacy).unwrap();
    invalid_profile["profile"] = json!("unknown_profile");
    assert!(serde_json::from_value::<AcceptanceReport>(invalid_profile).is_err());
}
