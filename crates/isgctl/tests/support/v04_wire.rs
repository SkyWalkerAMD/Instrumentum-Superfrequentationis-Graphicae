use super::{frame, ok, single, subsequent_request, success, SocketFixture, BDF};
use isg_protocol::MAX_FRAME;
use serde_json::{json, Value};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::process::Output;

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
