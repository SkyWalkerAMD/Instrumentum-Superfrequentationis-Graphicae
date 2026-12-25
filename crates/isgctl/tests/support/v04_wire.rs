use super::{frame, offline, ok, single, subsequent_request, success, SocketFixture, BDF};
use isg_protocol::MAX_FRAME;
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};

const RUN_ID: u64 = u64::MAX;
const RUN_ARG: &str = "18446744073709551615";
const GENERATION: u64 = u64::MAX - 1;
const SECOND_BDF: &str = "0000:40:00.0";
const LEGACY_LIMIT: &str = "result exceeds frame limit; select a device";
const GPU_LIMIT: &str =
    "GPU response exceeds frame limit. Use gpu.inventory and query gpu.observations by device.";
const START: &[&str] = &[
    "--sim",
    "stress",
    "start",
    "--device",
    BDF,
    "--workload",
    "interconnect",
    "--expected-min-work",
    "32",
    "--timeout-ms",
    "700",
    "--seed",
    "4294967295",
    "--json",
];

fn lookup(operation: &str, require_sim: bool) -> Vec<&str> {
    let mut args = vec![
        "stress", operation, "--device", BDF, "--run-id", RUN_ARG, "--json",
    ];
    if require_sim {
        args.push("--sim");
    }
    args
}

fn binding() -> Value {
    json!({"bdf": BDF, "uuid": "GPU-wire", "generation": GENERATION, "vendor": "nvidia"})
}

fn query(device: Option<&str>, require_sim: bool) -> Value {
    gpu_query(1, "gpu.observations", device, require_sim)
}

fn gpu_query(id: u64, method: &str, device: Option<&str>, require_sim: bool) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "method":method,
        "params":{"device":device, "require_sim":require_sim}})
}

fn inventory(simulated: bool) -> Value {
    json!({"simulated":simulated, "devices":[
        {"binding":binding(), "provider":"fixture", "readings":[]}
    ]})
}

fn plan() -> Value {
    json!({"binding":binding(), "workload":"interconnect", "expected_min_work":32,
        "timeout_ms":700, "seed":u32::MAX, "require_sim":true})
}

fn job(require_sim: bool) -> Value {
    json!({"binding":binding(), "run_id":RUN_ID, "require_sim":require_sim})
}

fn status(reason: Option<&str>, work: u64, passed: bool) -> Value {
    json!({"run_id":RUN_ID, "binding":binding(), "simulated":true, "workload":"interconnect",
        "expected_min_work":32, "completed_work":work, "data_errors":0,
        "termination_reason":reason, "vram_gib_s":null, "interconnect_gb_s":null,
        "backend":"simulator", "measurement":null, "passed":passed})
}

fn hardware_status(reason: Option<&str>, work: u64, passed: bool) -> Value {
    json!({"run_id":RUN_ID, "binding":binding(), "simulated":false, "workload":"interconnect",
        "expected_min_work":32, "completed_work":work, "data_errors":0,
        "termination_reason":reason, "vram_gib_s":null, "interconnect_gb_s":null,
        "backend":"vulkan_hardware", "measurement":null, "passed":passed})
}

fn whoami_reply(sim_mode: bool) -> Value {
    json!({"can_write":true, "effective_role":"administrator", "sim_mode":sim_mode})
}

struct TempBindingFile {
    path: PathBuf,
}

impl TempBindingFile {
    fn new(value: &Value) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "isgctl-v04-wire-binding-{}-{}.json",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        Self { path }
    }

    fn at_arg(&self) -> String {
        format!("@{}", self.path.display())
    }
}

impl Drop for TempBindingFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn stress(
    fixture: &SocketFixture,
    args: &[&str],
    method: &str,
    params: Value,
    reply: &Value,
) -> Output {
    fixture.run(args, |first, stream| {
        assert_eq!(
            first,
            query(Some(BDF), params["require_sim"].as_bool().unwrap())
        );
        ok(stream, inventory(true));
        let second = subsequent_request(stream);
        assert_eq!(
            second,
            json!({"jsonrpc":"2.0", "id":2, "method":method, "params":params})
        );
        frame(stream, &json!({"jsonrpc":"2.0", "id":2, "result":reply}));
    })
}

fn protocol_error(output: &Output, case: &str) {
    assert!(!output.status.success(), "{case}: {output:?}");
    assert_eq!(single(output)["source"], "protocol", "{case}: {output:?}");
}

#[test]
fn gpu_observations_preserve_mixed_status_units_and_source_timestamps() {
    let fixture = SocketFixture::new();
    let mut reply = inventory(false);
    reply["devices"][0]["readings"] = json!([
        {"key":{"provider":"fixture.sensor", "device_id":BDF, "channel_id":"fan0",
            "metric":"speed", "unit":"rpm"}, "bus_epoch":7, "provider_epoch":"sensor-3",
            "sample_seq":9, "value":0.0, "collected_at_mono_ns":1234, "time_basis":"direct_read",
            "status":"ok", "ttl_ns":200},
        {"key":{"provider":"fixture.pci", "device_id":BDF, "channel_id":"link",
            "metric":"throughput", "unit":"GB/s"}, "bus_epoch":7, "provider_epoch":"pci-2",
            "sample_seq":null, "value":null, "collected_at_mono_ns":null,
            "time_basis":"unknown", "status":"unavailable", "ttl_ns":900}
    ]);
    let output = fixture.run(&["--json", "telemetry", "gpu"], |request, stream| {
        assert_eq!(request, query(None, false));
        ok(stream, reply.clone());
    });
    success(&output);
    assert_eq!(single(&output), reply);
}

fn card(bdf: &str, channel_count: u32) -> Value {
    let readings: Vec<_> = (0..channel_count).map(|i| json!({
        "key":{"provider":"fixture.compute", "device_id":bdf, "channel_id":format!("compute-unit-{i}"),
            "metric":"utilization", "unit":"%"}, "bus_epoch":7, "provider_epoch":"compute-3",
        "sample_seq":9, "value":f64::from(i % 101), "collected_at_mono_ns":1234, "time_basis":"direct_read",
        "status":"ok", "ttl_ns":2_000_000_000_u64
    })).collect();
    json!({"binding":{"bdf":bdf, "uuid":format!("GPU-{bdf}"), "generation":GENERATION, "vendor":"nvidia"},
        "provider":"fixture", "readings":readings})
}

fn answer_next(stream: &mut UnixStream, expected: Value, result: Value) {
    assert_eq!(subsequent_request(stream), expected);
    let response = json!({"jsonrpc":"2.0", "id":expected["id"], "result":result});
    assert!(serde_json::to_vec(&response).unwrap().len() <= MAX_FRAME);
    frame(stream, &response);
}

fn enumerate(
    fixture: &SocketFixture,
    require_sim: bool,
    error: &Value,
    cards: &[Value; 2],
    last: &Value,
) -> Output {
    let mut args = vec!["telemetry", "gpu", "--json"];
    if require_sim {
        args.push("--sim");
    }
    fixture.run(&args, |first, stream| {
        assert_eq!(first, query(None, require_sim));
        frame(stream, &json!({"jsonrpc":"2.0", "id":1, "error":error}));
        let listed: Vec<_> = cards
            .iter()
            .rev()
            .map(|gpu| {
                json!({
                    "binding":gpu["binding"], "provider":gpu["provider"], "readings":[]
                })
            })
            .collect();
        answer_next(
            stream,
            gpu_query(2, "gpu.inventory", None, require_sim),
            json!({"simulated":true, "devices":listed}),
        );
        answer_next(
            stream,
            gpu_query(3, "gpu.observations", Some(BDF), require_sim),
            json!({"simulated":true, "devices":[cards[0]]}),
        );
        answer_next(
            stream,
            gpu_query(4, "gpu.observations", Some(SECOND_BDF), require_sim),
            last.clone(),
        );
    })
}

#[test]
fn oversized_telemetry_reads_each_card_in_bdf_order_on_the_same_socket() {
    let fixture = SocketFixture::new();
    let cards = [card(BDF, 128), card(SECOND_BDF, 128)];
    let expected = json!({"simulated":true, "devices":cards});
    let combined = json!({"jsonrpc":"2.0", "id":1, "result":expected});
    assert!(serde_json::to_vec(&combined).unwrap().len() > MAX_FRAME);
    let last = json!({"simulated":true, "devices":[cards[1]]});
    for (require_sim, error) in [
        (false, json!({"code":-32603, "message":LEGACY_LIMIT})),
        (true, json!({"code":-32603, "message":GPU_LIMIT})),
        (
            true,
            json!({"code":-32603, "message":"select a GPU",
            "data":{"kind":"gpu_observations_frame_limit"}}),
        ),
    ] {
        let output = enumerate(&fixture, require_sim, &error, &cards, &last);
        success(&output);
        assert_eq!(single(&output), expected);
    }
}

#[test]
fn telemetry_drops_partial_results_if_a_listed_gpu_changes_or_disappears() {
    let fixture = SocketFixture::new();
    let cards = [card(BDF, 1), card(SECOND_BDF, 1)];
    let error = json!({"code":-32603, "message":LEGACY_LIMIT});
    for (path, changed) in [
        ("/devices/0/binding/generation", json!(GENERATION - 1)),
        ("/devices/0/binding/uuid", Value::Null),
        ("/devices/0/binding/vendor", json!("amd")),
        ("/simulated", json!(false)),
        ("/devices", json!([])),
    ] {
        let mut last = json!({"simulated":true, "devices":[cards[1]]});
        *last.pointer_mut(path).unwrap() = changed;
        let output = enumerate(&fixture, false, &error, &cards, &last);
        protocol_error(&output, path);
        assert!(single(&output).get("devices").is_none(), "{path}");
    }
}

#[test]
fn telemetry_validates_the_identity_only_inventory_before_requesting_any_card() {
    let fixture = SocketFixture::new();
    let invalid_inventory = json!({"simulated":true, "devices":[card(BDF, 1)]});
    let output = fixture.run(&["telemetry", "gpu", "--sim", "--json"], |first, stream| {
        assert_eq!(first, query(None, true));
        frame(
            stream,
            &json!({"jsonrpc":"2.0", "id":1,
            "error":{"code":-32603, "message":GPU_LIMIT}}),
        );
        answer_next(
            stream,
            gpu_query(2, "gpu.inventory", None, true),
            invalid_inventory,
        );
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    protocol_error(&output, "inventory with readings");
}

#[test]
fn telemetry_propagates_unrelated_or_device_scoped_errors_without_retrying() {
    let fixture = SocketFixture::new();
    for (device, error) in [
        (
            None,
            json!({"code":-32603, "message":"provider unavailable"}),
        ),
        (None, json!({"code":-32001, "message":GPU_LIMIT})),
        (Some(BDF), json!({"code":-32603, "message":GPU_LIMIT})),
    ] {
        let mut args = vec!["telemetry", "gpu", "--json"];
        if let Some(bdf) = device {
            args.extend(["--device", bdf]);
        }
        let output = fixture.run(&args, |first, stream| {
            assert_eq!(first, query(device, false));
            frame(stream, &json!({"jsonrpc":"2.0", "id":1, "error":error}));
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        assert!(!output.status.success());
        assert_eq!(single(&output), json!({"error":error, "source":"daemon"}));
    }
}

#[test]
fn stress_operations_round_trip_full_width_identity_and_derived_outcomes() {
    let fixture = SocketFixture::new();
    let pending = status(None, 0, false);
    let result = stress(&fixture, START, "stress.start", plan(), &pending);
    success(&result);
    assert_eq!(single(&result), pending);

    for (operation, method, require_sim, expected) in [
        (
            "status",
            "stress.status",
            false,
            status(Some("completed"), 32, true),
        ),
        (
            "status",
            "stress.status",
            true,
            status(Some("insufficient_work"), 31, false),
        ),
        (
            "cancel",
            "stress.cancel",
            true,
            status(Some("cancelled"), 11, false),
        ),
    ] {
        let result = stress(
            &fixture,
            &lookup(operation, require_sim),
            method,
            job(require_sim),
            &expected,
        );
        success(&result);
        assert_eq!(single(&result), expected);
    }
}

#[test]
fn simulator_guard_stops_before_a_stress_request_reaches_the_socket() {
    let fixture = SocketFixture::new();
    for args in [
        START.to_vec(),
        lookup("cancel", true),
        lookup("status", true),
    ] {
        let result = fixture.run(&args, |request, stream| {
            assert_eq!(request, query(Some(BDF), true));
            ok(stream, inventory(false));
            assert_eq!(stream.read(&mut [0]).unwrap(), 0, "{args:?}");
        });
        protocol_error(&result, "simulator guard");
    }
}

#[test]
fn stress_start_rejects_another_workload_or_minimum() {
    let fixture = SocketFixture::new();
    for (field, wrong) in [
        ("workload", json!("vram")),
        ("expected_min_work", json!(31)),
    ] {
        let mut reply = status(None, 0, false);
        reply[field] = wrong;
        protocol_error(
            &stress(&fixture, START, "stress.start", plan(), &reply),
            field,
        );
    }
}

#[test]
fn stress_lookup_rejects_another_binding_run_mode_or_inconsistent_verdict() {
    let fixture = SocketFixture::new();
    for (path, wrong) in [
        ("/binding/bdf", json!("0000:22:00.0")),
        ("/binding/uuid", json!("GPU-other")),
        ("/binding/vendor", json!("amd")),
        ("/binding/generation", json!(GENERATION - 1)),
        ("/run_id", json!(RUN_ID - 1)),
        ("/simulated", json!(false)),
        ("/passed", json!(true)),
    ] {
        let mut reply = status(Some("cancelled"), 32, false);
        // A changed mode must also have a matching backend to be a valid, unrelated reply.
        if path == "/simulated" {
            reply["backend"] = json!("vulkan_hardware");
        }
        *reply.pointer_mut(path).unwrap() = wrong;
        protocol_error(
            &stress(
                &fixture,
                &lookup("status", false),
                "stress.status",
                job(false),
                &reply,
            ),
            path,
        );
    }
}

#[test]
fn saved_binding_bypasses_live_observations_for_inline_file_and_stdin_inputs() {
    let fixture = SocketFixture::new();
    let raw_binding = binding();
    let saved_hw_job = hardware_status(None, 0, false);
    let saved_sim_job = status(None, 0, false);
    let binding_file = TempBindingFile::new(&raw_binding);
    let hw_job_file = TempBindingFile::new(&saved_hw_job);
    let sim_job_file = TempBindingFile::new(&saved_sim_job);

    let raw_inline = serde_json::to_string(&raw_binding).unwrap();
    let hw_inline = serde_json::to_string(&saved_hw_job).unwrap();
    let binding_at = binding_file.at_arg();
    let hw_job_at = hw_job_file.at_arg();
    let sim_job_at = sim_job_file.at_arg();

    let hw_lost = hardware_status(Some("device_lost"), 17, false);
    let sim_cancelled = status(Some("cancelled"), 11, false);

    for (operation, method, require_sim, sim_mode, source, expected) in [
        (
            "status",
            "stress.status",
            false,
            false,
            raw_inline.as_str(),
            &hw_lost,
        ),
        (
            "status",
            "stress.status",
            false,
            false,
            hw_job_at.as_str(),
            &hw_lost,
        ),
        (
            "cancel",
            "stress.cancel",
            false,
            false,
            hw_inline.as_str(),
            &hw_lost,
        ),
        (
            "cancel",
            "stress.cancel",
            true,
            true,
            binding_at.as_str(),
            &sim_cancelled,
        ),
        (
            "status",
            "stress.status",
            true,
            true,
            sim_job_at.as_str(),
            &sim_cancelled,
        ),
    ] {
        let mut args = lookup(operation, require_sim);
        args.extend(["--binding", source]);
        let output = fixture.run(&args, |first, stream| {
            assert_eq!(
                first,
                json!({"jsonrpc":"2.0", "id":1, "method":"whoami", "params":{}})
            );
            ok(stream, whoami_reply(sim_mode));
            let second = subsequent_request(stream);
            assert_eq!(
                second,
                json!({"jsonrpc":"2.0", "id":2, "method":method, "params":job(require_sim)})
            );
            frame(stream, &json!({"jsonrpc":"2.0", "id":2, "result":expected}));
        });
        success(&output);
        assert_eq!(single(&output), *expected);
    }

    let mut stdin_args = lookup("status", false);
    stdin_args.extend(["--binding", "-"]);
    let stdin_output = fixture.run_stdin(
        &stdin_args,
        serde_json::to_string(&saved_hw_job).unwrap().as_bytes(),
        |first, stream| {
            assert_eq!(
                first,
                json!({"jsonrpc":"2.0", "id":1, "method":"whoami", "params":{}})
            );
            ok(stream, whoami_reply(false));
            let second = subsequent_request(stream);
            assert_eq!(
                second,
                json!({"jsonrpc":"2.0", "id":2, "method":"stress.status", "params":job(false)})
            );
            frame(stream, &json!({"jsonrpc":"2.0", "id":2, "result":&hw_lost}));
        },
    );
    success(&stdin_output);
    assert_eq!(single(&stdin_output), hw_lost);
}

#[test]
fn saved_binding_rejects_local_mismatches_before_connecting() {
    let fixture = SocketFixture::new();
    let mut wrong_bdf = binding();
    wrong_bdf["bdf"] = json!(SECOND_BDF);
    let mut zero_generation = binding();
    zero_generation["generation"] = json!(0);
    let mut unknown_field = binding();
    unknown_field["unexpected"] = json!(true);
    let mut wrong_run_id = status(None, 0, false);
    wrong_run_id["run_id"] = json!(RUN_ID - 1);
    let mut wrong_status_bdf = status(None, 0, false);
    wrong_status_bdf["binding"]["bdf"] = json!(SECOND_BDF);
    let hw_job = hardware_status(None, 0, false);
    let mut bad_passed = status(None, 0, false);
    bad_passed["passed"] = json!(true);

    let wrong_run_file = TempBindingFile::new(&wrong_run_id);
    let wrong_run_at = wrong_run_file.at_arg();
    let missing_at = format!("@{}", fixture.dir.join("missing.json").display());

    let cases = [
        ("status", false, serde_json::to_string(&wrong_bdf).unwrap()),
        (
            "cancel",
            false,
            serde_json::to_string(&zero_generation).unwrap(),
        ),
        (
            "status",
            false,
            serde_json::to_string(&unknown_field).unwrap(),
        ),
        ("status", true, wrong_run_at),
        (
            "cancel",
            true,
            serde_json::to_string(&wrong_status_bdf).unwrap(),
        ),
        ("status", true, serde_json::to_string(&hw_job).unwrap()),
        ("status", true, serde_json::to_string(&bad_passed).unwrap()),
        ("status", false, missing_at),
    ];

    for (operation, require_sim, source) in &cases {
        let mut args = lookup(operation, *require_sim);
        args.extend(["--binding", source.as_str()]);
        let output = offline(&fixture, &args);
        assert!(!output.status.success(), "{operation} {source}: {output:?}");
        assert_eq!(
            single(&output)["source"],
            "input",
            "{operation} {source}: {output:?}"
        );
    }
}

#[test]
fn saved_binding_checks_whoami_mode_and_reply_identity_before_accepting() {
    let fixture = SocketFixture::new();
    let sim_job_file = TempBindingFile::new(&status(None, 0, false));
    let sim_job_at = sim_job_file.at_arg();
    let raw_binding = serde_json::to_string(&binding()).unwrap();

    // --sim against a hardware daemon must fail on whoami before sending stress.status/cancel.
    for (operation, source) in [
        ("status", sim_job_at.as_str()),
        ("cancel", raw_binding.as_str()),
    ] {
        let mut args = lookup(operation, true);
        args.extend(["--binding", source]);
        let output = fixture.run(&args, |first, stream| {
            assert_eq!(
                first,
                json!({"jsonrpc":"2.0", "id":1, "method":"whoami", "params":{}})
            );
            ok(stream, whoami_reply(false));
            assert_eq!(stream.read(&mut [0]).unwrap(), 0, "{operation}");
        });
        protocol_error(&output, operation);
    }

    // Even when whoami succeeds, a mismatched StressStatus reply is still rejected.
    let wrong_mode = status(Some("cancelled"), 12, false);
    let mut wrong_run = hardware_status(Some("cancelled"), 12, false);
    wrong_run["run_id"] = json!(RUN_ID - 1);
    let mut wrong_binding = hardware_status(Some("cancelled"), 12, false);
    wrong_binding["binding"]["generation"] = json!(GENERATION - 1);
    for (case, bad_reply) in [
        ("whoami mode mismatch on reply", wrong_mode),
        ("wrong run_id on saved-binding reply", wrong_run),
        ("wrong binding on saved-binding reply", wrong_binding),
    ] {
        let mut args = lookup("status", false);
        args.extend(["--binding", raw_binding.as_str()]);
        let output = fixture.run(&args, |first, stream| {
            assert_eq!(
                first,
                json!({"jsonrpc":"2.0", "id":1, "method":"whoami", "params":{}})
            );
            ok(stream, whoami_reply(false));
            let second = subsequent_request(stream);
            assert_eq!(second["method"], "stress.status");
            frame(
                stream,
                &json!({"jsonrpc":"2.0", "id":2, "result":bad_reply}),
            );
        });
        protocol_error(&output, case);
    }
}

#[test]
fn stress_resolve_falls_back_to_inventory_only_on_non_fatal_sensor_or_frame_errors() {
    let fixture = SocketFixture::new();
    let expected = status(Some("completed"), 32, true);
    for error in [
        json!({"code":-32603, "message":GPU_LIMIT, "data":{"kind":"gpu_observations_frame_limit"}}),
        json!({"code":-32013, "message":"hwmon sensor read failed"}),
        json!({"code":-32001, "message":"sensor provider unavailable"}),
        json!({"code":-32011, "message":"sensor read timed out"}),
    ] {
        let output = fixture.run(&lookup("status", true), |first, stream| {
            assert_eq!(first, query(Some(BDF), true));
            frame(stream, &json!({"jsonrpc":"2.0", "id":1, "error":error}));
            answer_next(
                stream,
                gpu_query(2, "gpu.inventory", Some(BDF), true),
                inventory(true),
            );
            answer_next(
                stream,
                json!({"jsonrpc":"2.0", "id":3, "method":"stress.status", "params":job(true)}),
                expected.clone(),
            );
        });
        success(&output);
        assert_eq!(single(&output), expected);
    }

    // Inventory fallback must never accept another BDF, readings, or a hardware mode under --sim.
    for (label, bad_inventory) in [
        (
            "another BDF",
            json!({"simulated":true, "devices":[
                {"binding":{"bdf":SECOND_BDF, "uuid":"GPU-other", "generation":GENERATION, "vendor":"nvidia"},
                    "provider":"fixture", "readings":[]}
            ]}),
        ),
        (
            "inventory with readings",
            json!({"simulated":true, "devices":[card(BDF, 1)]}),
        ),
        ("wrong simulator mode", inventory(false)),
    ] {
        let output = fixture.run(&lookup("status", true), |first, stream| {
            assert_eq!(first, query(Some(BDF), true));
            frame(
                stream,
                &json!({"jsonrpc":"2.0", "id":1, "error":{"code":-32013, "message":"sensor io"}}),
            );
            answer_next(
                stream,
                gpu_query(2, "gpu.inventory", Some(BDF), true),
                bad_inventory,
            );
            assert_eq!(stream.read(&mut [0]).unwrap(), 0, "{label}");
        });
        protocol_error(&output, label);
    }
}

#[test]
fn stress_lookup_fails_closed_on_device_lost_and_fatal_errors_without_inventory_fallback() {
    let fixture = SocketFixture::new();
    let lost = json!({
        "code": -32005,
        "message": format!("GPU {BDF} is absent"),
        "data": {"kind": "device_lost"}
    });

    for operation in ["status", "cancel"] {
        let output = fixture.run(&lookup(operation, false), |first, stream| {
            assert_eq!(first, query(Some(BDF), false));
            frame(stream, &json!({"jsonrpc":"2.0", "id":1, "error":lost}));
            assert_eq!(stream.read(&mut [0]).unwrap(), 0, "{operation} -32005");
        });
        assert!(!output.status.success());
        let body = single(&output);
        assert_eq!(body["source"], "daemon");
        assert_eq!(body["error"]["code"], -32005);
        assert_eq!(body["error"]["data"], json!({"kind": "device_lost"}));
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--binding @job.json"),
            "{operation}: {body}"
        );
    }

    // Empty observation list also fails closed with the --binding hint and no inventory retry.
    let empty_output = fixture.run(&lookup("status", false), |first, stream| {
        assert_eq!(first, query(Some(BDF), false));
        ok(stream, json!({"simulated":false, "devices":[]}));
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    assert!(!empty_output.status.success());
    let empty_body = single(&empty_output);
    assert_eq!(empty_body["source"], "input");
    assert!(
        empty_body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--binding @job.json"),
        "{empty_body}"
    );

    // Permission (-32003) and MethodNotFound (-32601) never fall back and never append a binding hint.
    for error in [
        json!({"code":-32003, "message":"this request requires a simulated daemon"}),
        json!({"code":-32601, "message":"unknown method"}),
    ] {
        let output = fixture.run(&lookup("status", true), |first, stream| {
            assert_eq!(first, query(Some(BDF), true));
            frame(stream, &json!({"jsonrpc":"2.0", "id":1, "error":error}));
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        assert!(!output.status.success());
        assert_eq!(single(&output), json!({"error":error, "source":"daemon"}));
    }

    // stress start on -32005 fails closed without inventory fallback and without a --binding hint.
    let start_lost = fixture.run(START, |first, stream| {
        assert_eq!(first, query(Some(BDF), true));
        frame(stream, &json!({"jsonrpc":"2.0", "id":1, "error":lost}));
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    assert!(!start_lost.status.success());
    assert_eq!(
        single(&start_lost),
        json!({"error":lost, "source":"daemon"})
    );
}
