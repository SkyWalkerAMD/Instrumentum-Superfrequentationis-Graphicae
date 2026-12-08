use isg_protocol::v04::{
    GpuObservations, GpuQuery, StressStatus, TerminationReason, V04Command, MAX_EXPECTED_WORK,
    MAX_STRESS_TIMEOUT_MS,
};
use isg_protocol::{RecordingEvent, RecordingLine, Request, V03Command};
use serde_json::{json, Value};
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
