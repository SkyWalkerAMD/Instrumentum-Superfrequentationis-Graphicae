#![cfg(unix)]

use isg_protocol::{Command as WireCommand, Request, AUTO_CLOCK_PSTATE, MAX_FRAME};
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const BDF: &str = "0000:21:00.0";

// Cross-built test binaries can run beside an explicitly selected Linux executable.
fn isgctl() -> Command {
    Command::new(
        std::env::var_os("CARGO_BIN_EXE_isgctl")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_isgctl").into()),
    )
}

struct SocketFixture {
    dir: PathBuf,
    listener: UnixListener,
}

impl SocketFixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "isgctl-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let listener = UnixListener::bind(dir.join("control.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { dir, listener }
    }

    fn run(&self, args: &[&str], serve: impl FnOnce(Value, &mut UnixStream) + Send) -> Output {
        self.run_stdin(args, b"", serve)
    }

    fn run_stdin(
        &self,
        args: &[&str],
        input: &[u8],
        serve: impl FnOnce(Value, &mut UnixStream) + Send,
    ) -> Output {
        self.exchange(args, input, false, serve)
    }

    fn exchange(
        &self,
        args: &[&str],
        input: &[u8],
        close_stdout: bool,
        serve: impl FnOnce(Value, &mut UnixStream) + Send,
    ) -> Output {
        let mut child = isgctl()
            .args(args)
            .arg("--socket")
            .arg(self.dir.join("control.sock"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if close_stdout {
            drop(child.stdout.take());
        }
        child.stdin.take().unwrap().write_all(input).unwrap();
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(15);
                let mut stream = loop {
                    match self.listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) => panic!("accept failed or timed out: {e}"),
                    }
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut prefix = [0; 4];
                stream.read_exact(&mut prefix).unwrap();
                let length = u32::from_be_bytes(prefix) as usize;
                assert!((1..=MAX_FRAME).contains(&length));
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
                let value: Value = serde_json::from_slice(&body).unwrap();
                let request: Request = serde_json::from_value(value.clone()).unwrap();
                WireCommand::decode(request).unwrap();
                serve(value, &mut stream);
            });
            let output = child.wait_with_output().unwrap();
            server.join().unwrap();
            output
        })
    }
}

impl Drop for SocketFixture {
    fn drop(&mut self) {
        // This directory and its files were created by this fixture.
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn raw_frame(stream: &mut UnixStream, body: &[u8]) {
    stream
        .write_all(&(body.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(body).unwrap();
}
fn frame(stream: &mut UnixStream, body: &Value) {
    raw_frame(stream, &serde_json::to_vec(body).unwrap());
}
fn ok(stream: &mut UnixStream, result: Value) {
    frame(stream, &json!({"jsonrpc":"2.0","id":1,"result":result}));
}
fn notify(stream: &mut UnixStream, body: Value) {
    frame(
        stream,
        &json!({"jsonrpc":"2.0","method":"telemetry","params":body}),
    );
}
fn single(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{e}, output = {output:?}"))
}
fn success(output: &Output) {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}
fn identity() -> Value {
    json!({"uuid":"GPU-a","bdf":BDF,"generation":2,"name":"Synthetic GPU"})
}
fn sample_frame(seq: u64) -> Value {
    json!({
        "bus_epoch":2,"frame_seq":seq,"published_at_mono_ns":500,
        "samples":[{
            "provider":"sim.hid-psu","device_id":"PSU-a","channel_id":"c0.pin1",
            "metric":"current","unit":"A","value":6.25,"bus_epoch":2,"provider_epoch":"p1",
            "sample_seq":4,"collected_at_mono_ns":100,"time_basis":"source_sample",
            "last_attempt_mono_ns":400,"last_status":"timeout","ttl_ns":200,"stale":true
        }]
    })
}
fn caps() -> Value {
    json!({"mode":"sim","devices":[{
        "identity":identity(),"driver":"570","offsets":[],
        "power":{"min_mw":140000,"max_mw":270000,"default_mw":240000,"step_mw":1000},
        "locked_clocks":null,"fans":[],"temperature_limit_c":null,"locked_clock_step_mhz":null,
        "locked_clock_readback":false,"capabilities":{"policy":"driver acknowledgement only"}
    }]})
}
fn report(outcome: &str) -> Value {
    json!({"transaction":"t1","bdf":BDF,"outcome":outcome,"steps":[],"restored":0,
           "required":1,"pending_confirmation":outcome=="applied"})
}

#[test]
fn hardware_baseline_through_the_normal_executable() {
    let server = SocketFixture::new();
    let output = server.run(
        &["--json", "probe-caps", "--device", "00000000:21:00.0"],
        |req, s| {
            assert_eq!(req["method"], "probe-caps");
            assert_eq!(req["params"], json!({"device":BDF}));
            ok(s, caps());
        },
    );
    success(&output);
    assert_eq!(single(&output), caps());

    let output = server.run(&["probe-caps"], |req, s| {
        assert!(req["params"]["device"].is_null());
        ok(s, caps());
    });
    success(&output);
    let text = String::from_utf8(output.stdout).unwrap();
    for field in [
        "BDF",
        BDF,
        "GPU-a",
        "Synthetic GPU",
        "default_mw",
        "240000",
        "locked_clock_readback",
    ] {
        assert!(text.contains(field), "{text}");
    }

    let result = json!({"mode":"sim","sleeping":false,"devices":[{
        "identity":identity(),"settings":[{"kind":"power_limit","mw":240000}],
        "pending_transaction":null,"maintenance":false,"diagnostics":[]
    }],"telemetry":sample_frame(1)});
    let output = server.run(&["status", "--device", BDF, "--json"], |req, s| {
        assert_eq!(req["params"]["device"], BDF);
        ok(s, result.clone());
    });
    success(&output);
    assert_eq!(single(&output), result);
    let human = server.run(&["status", "--device", BDF], |_, s| ok(s, result));
    success(&human);
    let table = std::str::from_utf8(&human.stdout).unwrap();
    for label in [
        "240000 mW",
        "sim.hid-psu",
        "6.25",
        "unit",
        "timeout",
        "collected_at_mono_ns",
        "stale",
    ] {
        assert!(table.contains(label), "{table}");
    }
}

#[test]
fn watch_counts_valid_notifications_and_closes_a_live_subscription() {
    let server = SocketFixture::new();
    let output = server.run(
        &[
            "watch",
            "--device",
            BDF,
            "--count",
            "2",
            "--interval-ms",
            "100",
            "--json",
        ],
        |req, s| {
            assert_eq!(req["params"], json!({"device":BDF,"interval_ms":100}));
            ok(s, json!({"subscribed":true}));
            notify(s, sample_frame(17));
            notify(s, sample_frame(18));
            assert_eq!(s.read(&mut [0]).unwrap(), 0);
        },
    );
    success(&output);
    let rows: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows, [sample_frame(17), sample_frame(18)]);
    let zero = server.run(&["watch", "--count", "0", "--json"], |_, s| {
        ok(s, json!({"subscribed":true}));
        assert_eq!(s.read(&mut [0]).unwrap(), 0);
    });
    success(&zero);
    assert!(zero.stdout.is_empty());
    let cancelled = server.exchange(&["watch", "--json"], b"", true, |_, s| {
        ok(s, json!({"subscribed":true}));
        notify(s, sample_frame(1));
        assert_eq!(s.read(&mut [0]).unwrap(), 0);
    });
    success(&cancelled);
}

#[test]
fn refuses_mismatched_or_ambiguous_replies_and_preserves_rpc_errors() {
    let server = SocketFixture::new();
    for raw in [
        r#"{"jsonrpc":"1.0","id":1,"result":true}"#,
        r#"{"jsonrpc":"2.0","id":2,"result":true}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":true,"error":{"code":-32003,"message":"x"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"sample":1,"sample":2}}"#,
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32003,"message":"denied"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":"-32003","message":"denied"}}"#,
    ] {
        let output = server.run(&["fan", "status", "--device", BDF, "--json"], |_, s| {
            raw_frame(s, raw.as_bytes())
        });
        assert!(!output.status.success());
        assert_eq!(single(&output)["source"], "protocol", "{raw}");
    }
    let too_large = server.run(&["fan", "status", "--device", BDF, "--json"], |_, s| {
        s.write_all(&(MAX_FRAME as u32 + 1).to_be_bytes()).unwrap();
    });
    assert!(!too_large.status.success());
    assert_eq!(single(&too_large)["source"], "protocol");
    let error = json!({"code":-32003,"message":"peer denied","data":{"kind":"permission"}});
    let output = server.run(
        &["fan", "auto", "--index", "0", "--device", BDF, "--json"],
        |_, s| {
            frame(s, &json!({"jsonrpc":"2.0","id":1,"error":error}));
        },
    );
    assert!(!output.status.success());
    assert_eq!(single(&output)["error"], error);
}

#[test]
fn subscription_checks_ack_method_version_envelope_body_and_early_eof() {
    let server = SocketFixture::new();
    let args = ["watch", "--json", "--count", "2"];
    let bad_ack = server.run(&args, |_, s| ok(s, json!({"subscribed":false})));
    assert!(!bad_ack.status.success());
    assert!(bad_ack.stdout.is_empty());
    let error: Value = serde_json::from_slice(&bad_ack.stderr).unwrap();
    assert_eq!(error["source"], "protocol");
    for bad in [
        json!({"jsonrpc":"1.0","method":"telemetry","params":sample_frame(2)}),
        json!({"jsonrpc":"2.0","method":"other","params":sample_frame(2)}),
        json!({"jsonrpc":"2.0","id":1,"method":"telemetry","params":sample_frame(2)}),
        json!({"jsonrpc":"2.0","method":"telemetry","params":{"samples":[]}}),
    ] {
        let output = server.run(&args, |_, s| {
            ok(s, json!({"subscribed":true}));
            notify(s, sample_frame(1));
            frame(s, &bad);
        });
        assert!(!output.status.success());
        assert_eq!(single(&output), sample_frame(1));
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["source"], "protocol");
    }
    let closed = server.run(&args, |_, s| {
        ok(s, json!({"subscribed":true}));
        notify(s, sample_frame(1));
    });
    assert!(!closed.status.success());
    assert_eq!(single(&closed), sample_frame(1));
}

#[test]
fn typed_settings_preserve_domains_units_and_transaction_outcomes() {
    let fixture = SocketFixture::new();
    let args = [
        "apply",
        "--device",
        BDF,
        "--transaction",
        "t1",
        "--timeout-s",
        "12",
        "--power-mw",
        "200000",
        "--temperature-c",
        "81",
        "--graphics-offset-mhz",
        "-25",
        "--pstate",
        "0",
        "--clock-offset",
        "memory:2=150",
        "--locked-clocks",
        "600:1800",
        "--fan",
        "0=63",
        "--fan",
        "1=auto",
        "--json",
    ];
    let tried = fixture.run(&args, |req, s| {
        assert_eq!(req["method"], "apply");
        assert_eq!(
            req["params"],
            json!({"device":BDF,"timeout_s":12,"transaction":"t1","settings":[
                {"kind":"power_limit","mw":200000},{"kind":"temperature_limit","c":81},
                {"kind":"clock_offset","domain":"graphics","pstate":0,"mhz":-25},
                {"kind":"clock_offset","domain":"memory","pstate":2,"mhz":150},
                {"kind":"locked_clocks","range":{"min_mhz":600,"max_mhz":1800}},
                {"kind":"fan","index":0,"percent":63},{"kind":"fan","index":1,"percent":null}
            ]})
        );
        ok(s, report("applied"));
    });
    success(&tried);
    let failed = fixture.exchange(&args, b"", true, |_, s| ok(s, report("partial")));
    assert!(
        !failed.status.success(),
        "reader cancellation must preserve the failed write outcome"
    );
    let lost = fixture.run(&args, |_, _| {});
    assert!(!lost.status.success());
    let lost = single(&lost);
    assert_eq!(lost["source"], "transport");
    assert!(lost["error"]["message"]
        .as_str()
        .unwrap()
        .contains("transaction \"t1\" is unknown"));
    for outcome in ["rejected", "partial", "restored", "unknown"] {
        let reply = fixture.run(&args, |_, s| ok(s, report(outcome)));
        assert!(!reply.status.success(), "{outcome}");
        assert_eq!(single(&reply), report(outcome));
    }
    let human = fixture.run(&["apply","--device",BDF,"--transaction","t1","--locked-clocks","600:1800"], |_,s| {
        let mut result = report("unknown");
        result["steps"] = json!([{"requested":{"kind":"locked_clocks","range":{"min_mhz":600,"max_mhz":1800}},
            "before":{"kind":"locked_clocks","range":null},"readback":null,"attempted":true,"restored":false,
            "detail":"driver acknowledged"}]);
        ok(s, result);
    });
    assert!(!human.status.success());
    let table = std::str::from_utf8(&human.stdout).unwrap();
    for label in [
        "READBACK",
        "600–1800 MHz",
        "driver default",
        "unavailable",
        "driver acknowledged",
    ] {
        assert!(table.contains(label), "{table}");
    }
    let reset = fixture.run(&["reset", "--device", BDF, "--json"], |_, s| {
        ok(s, report("restored"))
    });
    success(&reset);
    let confirmed = fixture.run(
        &["confirm", "--device", BDF, "--transaction", "t1", "--json"],
        |req, s| {
            assert_eq!(req["params"]["transaction"], "t1");
            ok(s, json!({"transaction":"t1","confirmed":true}));
        },
    );
    success(&confirmed);
}

#[test]
fn fan_and_psu_policy_options_speak_the_same_wire_schema_as_json_inputs() {
    let f = SocketFixture::new();
    let fan = json!({"nodes":[{"temp_c":40.0,"percent":25.0},{"temp_c":80.0,"percent":75.0}],
                     "mode":"linear","hysteresis_c":1.5,"interval_ms":2000,"force_refresh":false,"zero_auto":true});
    let input_path = f.dir.join("fan.json");
    fs::write(&input_path, fan.to_string()).unwrap();
    let path = format!("@{}", input_path.display());
    for options in [
        vec!["--policy", path.as_str()],
        vec![
            "--node",
            "40=25",
            "--node",
            "80=75",
            "--mode",
            "linear",
            "--hysteresis-c",
            "1.5",
            "--interval-ms",
            "2000",
            "--zero-auto",
        ],
    ] {
        let mut args = vec![
            "fan",
            "configure",
            "--index",
            "0",
            "--device",
            BDF,
            "--json",
        ];
        args.extend(options);
        let output = f.run(&args, |req, s| {
            assert_eq!(
                req["params"],
                json!({"device":BDF,"op":"configure","index":0,"policy":fan})
            );
            ok(s, json!({"configured":true}));
        });
        success(&output);
    }
    let psu = json!({"connector":"c0","source":"either","pin_limit_ma":11000,"spread_limit_ma":4000,
                     "hold_ms":5000,"recovery_ms":1000,"ttl_ms":200,"average_four":true});
    let data = psu.to_string();
    for opts in [
        vec!["--policy", data.as_str()],
        vec![
            "--connector",
            "c0",
            "--source",
            "either",
            "--pin-limit-ma",
            "11000",
            "--spread-limit-ma",
            "4000",
            "--hold-ms",
            "5000",
            "--recovery-ms",
            "1000",
            "--ttl-ms",
            "200",
            "--average-four",
        ],
    ] {
        let mut args = vec!["safeguard", "configure", "--device", BDF];
        args.extend(opts);
        let output = f.run(&args, |req, s| {
            assert_eq!(
                req["params"],
                json!({"op":"configure","device":BDF,"policy":psu})
            );
            ok(s, psu.clone());
        });
        success(&output);
        assert!(std::str::from_utf8(&output.stdout)
            .unwrap()
            .contains("pin_limit_ma"));
    }
}

#[test]
fn vf_profile_and_sim_inputs_round_trip_without_losing_ack_limits() {
    let f = SocketFixture::new();
    let curve =
        json!({"points":[{"mv":800.5,"base_mhz":1500.0,"offset_mhz":12.5}],"lock":{"kind":"none"}});
    let curve_json = curve.to_string();
    let edited = f.run_stdin(
        &[
            "vf",
            "edit",
            "--curve",
            "-",
            "--edit",
            r#"{"op":"reset"}"#,
            "--json",
        ],
        curve_json.as_bytes(),
        |req, s| {
            assert_eq!(
                req["params"],
                json!({"op":"edit","curve":curve,"edit":{"op":"reset"}})
            );
            ok(s, curve.clone());
        },
    );
    success(&edited);
    assert_eq!(single(&edited), curve);
    let plan = json!({"settings":[],"offset_mhz":10,"cap":null,"max_abs_error_mhz":2.5,
        "rms_error_mhz":2.5,"point_count":1,"approximate":true,"offset_api":"clock_offsets","pstate":0,
        "predicted_mhz":[1510.0],"error_mhz":[-2.5],"sum_squared_error_mhz2":6.25,
        "limitations":["driver acknowledgement only"]});
    let planned = f.run(
        &["vf", "plan", "--curve", &curve_json, "--device", BDF],
        |req, s| {
            assert_eq!(req["params"]["op"], "plan");
            assert_eq!(req["params"]["pstate"], AUTO_CLOCK_PSTATE);
            ok(s, plan);
        },
    );
    success(&planned);
    let table = std::str::from_utf8(&planned.stdout).unwrap();
    for word in [
        "approximate",
        "max_abs_error_mhz",
        "sum_squared_error_mhz2",
        "driver acknowledgement only",
        "PREDICTED MHz",
        "-2.5",
    ] {
        assert!(table.contains(word), "{table}");
    }
    let mut ack = report("applied");
    ack["optional_clock_cap"] = json!({"accepted":true,"configured_readback":null});
    let trial = f.run(
        &[
            "vf",
            "apply",
            "--curve",
            &curve_json,
            "--device",
            BDF,
            "--transaction",
            "t1",
            "--accept-driver-ack-and-default-reset",
            "--json",
        ],
        |req, s| {
            assert_eq!(req["params"]["accept_driver_ack_and_default_reset"], true);
            assert_eq!(req["params"]["pstate"], AUTO_CLOCK_PSTATE);
            ok(s, ack.clone());
        },
    );
    success(&trial);
    assert_eq!(single(&trial), ack);
    let profile = json!({"version":1,"name":"quiet","bdf":BDF,"uuid":"GPU-a","settings":[{"kind":"power_limit","mw":200000}]});
    let file = f.dir.join("profile.json");
    fs::write(&file, profile.to_string()).unwrap();
    let save = f.run(
        &[
            "profile",
            "save",
            "--profile",
            file.to_str().unwrap(),
            "--json",
        ],
        |req, s| {
            assert_eq!(req["params"]["profile"], profile);
            ok(s, json!({"saved":true}));
        },
    );
    success(&save);
    let applied = f.run(
        &[
            "profile",
            "apply",
            "--name",
            "quiet",
            "--device",
            BDF,
            "--transaction",
            "t1",
            "--json",
        ],
        |req, s| {
            assert_eq!(
                req["params"],
                json!({"op":"apply","device":BDF,"name":"quiet","transaction":"t1"})
            );
            ok(s, report("unknown"));
        },
    );
    assert!(!applied.status.success());
    assert_eq!(single(&applied), report("unknown"));
    let injection = f.run(
        &[
            "sim-inject",
            "--device",
            BDF,
            "--fault",
            r#"{"kind":"advance","ms":31000}"#,
            "--json",
        ],
        |req, s| {
            assert_eq!(req["params"]["fault"], json!({"kind":"advance","ms":31000}));
            ok(s, json!({"advanced_ms":31000}));
        },
    );
    success(&injection);
}

#[test]
fn clock_scope_shortcuts_preserve_explicit_states_and_surface_modern_denials() {
    let f = SocketFixture::new();
    for (flag, expected) in [
        (None, AUTO_CLOCK_PSTATE),
        (Some("auto"), AUTO_CLOCK_PSTATE),
        (Some("0"), 0),
        (Some("P2"), 2),
        (Some("legacy"), u32::MAX),
        (Some("4294967295"), u32::MAX),
    ] {
        let mut args = vec![
            "apply",
            "--device",
            BDF,
            "--transaction",
            "t1",
            "--graphics-offset-mhz",
            "15",
            "--memory-offset-mhz",
            "25",
            "--json",
        ];
        if let Some(flag) = flag {
            args.extend(["--pstate", flag]);
        }
        let output = f.run(&args, |req, s| {
            assert_eq!(req["method"], "apply");
            assert_eq!(
                req["params"]["settings"],
                json!([
                    {"kind":"clock_offset","domain":"graphics","pstate":expected,"mhz":15},
                    {"kind":"clock_offset","domain":"memory","pstate":expected,"mhz":25}
                ])
            );
            ok(s, report("applied"));
        });
        success(&output);
    }

    let mixed = f.run(
        &[
            "apply",
            "--device",
            BDF,
            "--transaction",
            "t1",
            "--json",
            "--setting",
            r#"{"kind":"clock_offset","domain":"graphics","mhz":10}"#,
            "--clock-offset",
            "memory:legacy=20",
        ],
        |req, s| {
            assert_eq!(
                req["params"]["settings"],
                json!([
                    {"kind":"clock_offset","domain":"graphics","pstate":AUTO_CLOCK_PSTATE,"mhz":10},
                    {"kind":"clock_offset","domain":"memory","pstate":u32::MAX,"mhz":20}
                ])
            );
            ok(s, report("applied"));
        },
    );
    success(&mixed);
    let denied = json!({"code":-32003,"message":"modern P0 setter denied","data":{"kind":"permission","api":"clock_offsets"}});
    let output = f.run(
        &[
            "apply",
            "--device",
            BDF,
            "--transaction",
            "t1",
            "--graphics-offset-mhz",
            "15",
            "--json",
        ],
        |req, s| {
            assert_eq!(req["method"], "apply");
            assert_eq!(req["params"]["settings"][0]["pstate"], AUTO_CLOCK_PSTATE);
            frame(s, &json!({"jsonrpc":"2.0","id":1,"error":denied}));
            assert_eq!(s.read(&mut [0]).unwrap(), 0);
        },
    );
    assert!(!output.status.success());
    assert_eq!(single(&output)["error"], denied);
    assert_eq!(
        f.listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn legacy_scope_is_named_in_tables_and_preserved_on_the_wire() {
    let f = SocketFixture::new();
    let mut probe = caps();
    probe["devices"][0]["driver"] = json!("535");
    probe["devices"][0]["offsets"] = json!([{"domain":"graphics","pstate":u32::MAX,"api":"legacy_vf_offset",
        "min_mhz":-200,"max_mhz":200,"current_mhz":25,"step_mhz":5,"write_support":"verified"}]);
    let human = f.run(&["probe-caps"], |_, s| ok(s, probe.clone()));
    success(&human);
    let table = std::str::from_utf8(&human.stdout).unwrap();
    assert!(table.contains("global (legacy, all P-states)") && table.contains("legacy_vf_offset"));
    assert!(!table.contains("4294967295"));
    let machine = f.run(&["probe-caps", "--json"], |_, s| ok(s, probe.clone()));
    success(&machine);
    assert_eq!(single(&machine), probe);

    let plan = json!({"settings":[],"offset_mhz":25,"cap":null,"max_abs_error_mhz":0.0,
        "rms_error_mhz":0.0,"point_count":1,"approximate":true,"offset_api":"legacy_vf_offset","pstate":u32::MAX,
        "predicted_mhz":[1525.0],"error_mhz":[0.0],"sum_squared_error_mhz2":0.0,"limitations":[]});
    let curve = r#"{"points":[{"mv":800,"base_mhz":1500,"offset_mhz":25}]}"#;
    let human = f.run(
        &[
            "vf", "plan", "--curve", curve, "--device", BDF, "--pstate", "legacy",
        ],
        |req, s| {
            assert_eq!(req["params"]["pstate"], u32::MAX);
            ok(s, plan.clone());
        },
    );
    success(&human);
    let table = std::str::from_utf8(&human.stdout).unwrap();
    assert!(table.contains("global (legacy, all P-states)") && table.contains("legacy_vf_offset"));
    let machine = f.run(
        &["vf", "plan", "--curve", curve, "--device", BDF, "--json"],
        |req, s| {
            assert_eq!(req["params"]["pstate"], AUTO_CLOCK_PSTATE);
            ok(s, plan.clone());
        },
    );
    success(&machine);
    assert_eq!(single(&machine), plan);

    let explicitly_p0 = f.run(
        &[
            "vf",
            "apply",
            "--curve",
            curve,
            "--device",
            BDF,
            "--pstate",
            "P0",
            "--transaction",
            "t1",
            "--json",
        ],
        |req, s| {
            assert_eq!(req["params"]["pstate"], 0);
            ok(s, report("applied"));
        },
    );
    success(&explicitly_p0);
}

#[test]
fn invalid_files_duplicate_fields_and_conflicting_policies_fail_before_connect() {
    let fixture = SocketFixture::new();
    let base = ["apply", "--device", BDF, "--transaction", "t1"];
    let mut duplicate = base.to_vec();
    duplicate.extend([
        "--power-mw",
        "200000",
        "--setting",
        r#"{"kind":"power_limit","mw":190000}"#,
    ]);
    let mut bad_key = base.to_vec();
    bad_key.extend([
        "--setting",
        r#"{"kind":"locked_clocks","range":{"min_mhz":0,"max_mhz":20,"typo":1}}"#,
    ]);
    for args in [
        duplicate,
        bad_key,
        vec![
            "sim-inject",
            "--device",
            BDF,
            "--fault",
            r#"{"kind":"advance","ms":1,"ms":2}"#,
        ],
        vec!["sim-inject", "--device", "bad", "--fault", "-"],
        vec!["profile", "maintenance", "--device", BDF],
        vec![
            "fan",
            "configure",
            "--index",
            "0",
            "--device",
            BDF,
            "--policy",
            "@file",
            "--zero-auto",
        ],
        vec![
            "safeguard",
            "configure",
            "--device",
            BDF,
            "--policy",
            "@file",
            "--ttl-ms",
            "12",
        ],
    ] {
        let output = isgctl()
            .arg("--json")
            .args(&args)
            .arg("--socket")
            .arg(fixture.dir.join("missing.sock"))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?} {output:?}");
        assert_eq!(single(&output)["source"], "input");
    }
    let large_value = "a".repeat(MAX_FRAME - 38);
    let payload = json!({"kind":"drop_symbol","name":large_value}).to_string();
    assert!(payload.len() <= MAX_FRAME);
    let output = isgctl()
        .arg("--json")
        .args(["sim-inject", "--device", BDF, "--fault", &payload])
        .arg("--socket")
        .arg(fixture.dir.join("missing.sock"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(single(&output)["error"]["message"]
        .as_str()
        .unwrap()
        .contains("frame limit"));
}

#[test]
fn fan_and_profile_switches_require_the_named_device_and_preserve_false_and_null() {
    let fixture = SocketFixture::new();
    for (args, method, params) in [
        (
            vec!["fan", "manual", "--index", "0", "--percent", "63"],
            "fan",
            json!({"device":BDF,"op":"manual","index":0,"percent":63}),
        ),
        (
            vec!["fan", "auto", "--index", "1"],
            "fan",
            json!({"device":BDF,"op":"auto","index":1}),
        ),
        (
            vec!["safeguard", "status"],
            "safeguard",
            json!({"device":BDF,"op":"status"}),
        ),
        (
            vec!["profile", "list"],
            "profile",
            json!({"device":BDF,"op":"list"}),
        ),
        (
            vec!["profile", "show", "--name", "quiet"],
            "profile",
            json!({"device":BDF,"op":"show","name":"quiet"}),
        ),
        (
            vec!["profile", "set-startup", "--name", "quiet"],
            "profile",
            json!({"device":BDF,"op":"set_startup","name":"quiet"}),
        ),
        (
            vec!["profile", "set-startup", "--clear"],
            "profile",
            json!({"device":BDF,"op":"set_startup","name":null}),
        ),
        (
            vec!["profile", "maintenance", "--enabled", "false"],
            "profile",
            json!({"device":BDF,"op":"maintenance","enabled":false}),
        ),
    ] {
        let mut args = args;
        args.extend(["--device", BDF, "--json"]);
        let response = fixture.run(&args, |req, s| {
            assert_eq!(req["method"], method);
            assert_eq!(req["params"], params);
            ok(s, json!({"accepted":true}));
        });
        success(&response);
    }
}
