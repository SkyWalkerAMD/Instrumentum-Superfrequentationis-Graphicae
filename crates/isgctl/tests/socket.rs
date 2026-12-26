#![cfg(unix)]

use isg_protocol::{Command as WireCommand, DesktopCommand, Request, AUTO_CLOCK_PSTATE, MAX_FRAME};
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
                let (value, mut stream) = self.request();
                serve(value, &mut stream);
            });
            let output = child.wait_with_output().unwrap();
            server.join().unwrap();
            output
        })
    }

    fn request(&self) -> (Value, UnixStream) {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut stream = loop {
            match self.listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("accept failed or timed out: {e}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let value = subsequent_request(&mut stream);
        (value, stream)
    }
}

#[test]
fn scanner_provider_and_recording_commands_round_trip_the_frozen_dtos() {
    let fixture = SocketFixture::new();
    let progress = json!({"device":BDF,"job_id":7,"phase":"measure_quantum","limits":isg_protocol::ScanLimits::default(),
        "anchor":null,"voltage_mv":null,"frequency_mhz":null,"quantum_mhz":null,"anchors":[],"confidence_pct":null,
        "restored":false,"reason":null,"curve":null});
    let provider = json!({"provider":"psu","protocol_version":2,"online":true,"stale":false,"source_count":6,
        "last_poll_mono_ns":7,"latency_ms":9});
    let stopped = json!({"recording_id":7,"active":false,"bytes":9000,"dropped":1});
    let cases = [
        (
            vec!["scan", "start", "--device", BDF, "--max-temp-mc", "73000"],
            "scan-start",
            json!({"device":BDF,"limits":{"max_temp_mc":73000,"max_power_mw":250000,"max_voltage_mv":1100}}),
            progress.clone(),
        ),
        (
            vec!["scan", "status", "--device", BDF],
            "scan-status",
            json!({"device":BDF}),
            progress.clone(),
        ),
        (
            vec!["scan", "cancel", "--device", BDF, "--job-id", "7"],
            "scan-cancel",
            json!({"device":BDF,"job_id":7}),
            progress.clone(),
        ),
        (
            vec![
                "scan",
                "apply-result",
                "--device",
                BDF,
                "--job-id",
                "7",
                "--transaction",
                "scan7",
            ],
            "scan-apply-result",
            json!({"device":BDF,"job_id":7,"transaction":"scan7"}),
            json!({"bdf":BDF,"transaction":"scan7","outcome":"applied","pending_confirmation":true,"steps":[],"required":0,"restored":0}),
        ),
        (
            vec!["plugin", "list"],
            "plugin-list",
            json!({}),
            json!([provider]),
        ),
        (
            vec!["plugin", "status", "--provider", "psu"],
            "plugin-status",
            json!({"provider":"psu"}),
            provider.clone(),
        ),
        (
            vec!["plugin", "register", "--provider", "psu"],
            "plugin-register",
            json!({"provider":"psu"}),
            provider,
        ),
        (
            vec![
                "record",
                "start",
                "--max-bytes",
                "8192",
                "--max-duration-secs",
                "3",
            ],
            "record-start",
            json!({"max_bytes":8192,"max_duration_secs":3}),
            json!({"recording_id":7,"active":true,"bytes":0,"dropped":0}),
        ),
        (
            vec!["record", "stop"],
            "record-stop",
            json!({}),
            stopped.clone(),
        ),
        (
            vec!["record", "status"],
            "record-status",
            json!({}),
            stopped,
        ),
    ];
    for (mut args, method, params, result) in cases {
        args.push("--json");
        let reply = fixture.run(&args, |r, s| {
            assert_eq!(r["method"], method);
            assert_eq!(r["params"], params);
            ok(s, result.clone());
        });
        success(&reply);
        assert_eq!(single(&reply), result);
    }
    let bad = fixture.run(
        &["scan", "cancel", "--device", BDF, "--job-id", "8", "--json"],
        |_, s| ok(s, progress),
    );
    assert!(!bad.status.success());
    assert_eq!(single(&bad)["source"], "protocol");
}

fn subsequent_request(stream: &mut UnixStream) -> Value {
    let mut length = [0; 4];
    stream.read_exact(&mut length).unwrap();
    let size = u32::from_be_bytes(length) as usize;
    assert!((1..=MAX_FRAME).contains(&size));
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let request: Request = serde_json::from_value(value.clone()).unwrap();
    if let Some(v04) = isg_protocol::V04Command::decode(&request) {
        v04.unwrap();
    } else if let Some(v03) = isg_protocol::V03Command::decode(&request) {
        v03.unwrap();
    } else if let Some(desktop) = DesktopCommand::decode(&request) {
        desktop.unwrap();
    } else {
        WireCommand::decode(request).unwrap();
    }
    value
}

#[test]
fn downloads_fragmented_recording_atomically_and_seeks_offline() {
    let f = SocketFixture::new();
    let path = f.dir.join("events.jsonl");
    let name = path.to_str().unwrap();
    let line = b"{\"version\":1,\"at_mono_ns\":40,\"kind\":\"gap\",\"dropped\":5}\n";
    fs::write(&path, b"existing file").unwrap();
    let status = json!({"recording_id":7,"active":false,"bytes":line.len(),"dropped":5});
    for valid in [false, true] {
        let got=f.run(&["record","stop","--output",name,"--json"], |q,s| {
            assert_eq!(q["method"],"record-stop");
            ok(s,status.clone());
            for (start,end,eof) in [(0,11,false),(11,line.len(),true)] {
                let q=subsequent_request(s);
                assert_eq!(q["method"],"record-read");
                assert_eq!(q["params"],json!({"recording_id":7,"offset":start,"limit":8192}));
                let next=if !valid && eof {end+1} else {end};
                frame(s,&json!({"jsonrpc":"2.0","id":q["id"],"result":{"recording_id":7,"next_offset":next,"data":&line[start..end],"eof":eof}}));
            }
        });
        if valid {
            success(&got);
            assert_eq!(single(&got), status);
            assert_eq!(fs::read(&path).unwrap(), line);
        } else {
            assert!(!got.status.success());
            assert_eq!(single(&got)["source"], "protocol");
            assert_eq!(fs::read(&path).unwrap(), b"existing file");
        }
    }
    let full = offline(&f, &["record", "replay", name, "--json"]);
    success(&full);
    assert_eq!(single(&full)["entries"][0]["kind"], "gap");
    let seek = offline(
        &f,
        &[
            "record",
            "replay",
            "--input",
            name,
            "--seek-ms",
            "0",
            "--json",
        ],
    );
    success(&seek);
    assert_eq!(single(&seek)["event"]["dropped"], 5);
    assert!(single(&seek)["frame"].is_null());
}

#[cfg(target_os = "linux")]
#[path = "support/terminal.rs"]
mod terminal;

#[path = "support/v04_wire.rs"]
mod v04_wire;

fn offline(fixture: &SocketFixture, args: &[&str]) -> Output {
    isgctl()
        .arg("--socket")
        .arg(fixture.dir.join("offline.sock"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn desktop_identity_guard_and_scenarios_use_the_selected_connection_and_device() {
    let f = SocketFixture::new();
    let identity = json!({"can_write":false,"effective_role":"monitor","sim_mode":true});
    let output = f.run(&["whoami", "--json"], |r, s| {
        assert_eq!(r["method"], "whoami");
        assert_eq!(r["params"], json!({}));
        ok(s, identity.clone());
    });
    success(&output);
    assert_eq!(single(&output), identity);
    let detail = json!({"device":BDF,"connectors":[],"device_min_mw":null,"default_mw":null,
        "protection_ceiling_mw":null,"acknowledged":false,"events":[]});
    for (op, method) in [("status", "safeguard-detail"), ("ack", "safeguard-ack")] {
        let mut args = vec!["safeguard", op, "--device", BDF, "--json"];
        if op == "status" {
            args.push("--detail");
        }
        let output = f.run(&args, |r, s| {
            assert_eq!(r["method"], method);
            assert_eq!(r["params"], json!({"device":BDF}));
            ok(s, detail.clone());
        });
        success(&output);
        assert_eq!(single(&output), detail);
    }
    for name in [
        "thermal-cycle",
        "pin-imbalance",
        "stale-telemetry",
        "watchdog-timeout",
        "external-fan",
        "driver-mix",
    ] {
        let output = f.run(
            &["sim-scenario", "--device", BDF, name, "--json"],
            |r, s| {
                assert_eq!(r["method"], "sim-scenario");
                assert_eq!(r["params"], json!({"device":BDF, "scenario":name}));
                ok(s, json!({"device":BDF,"scenario":name,"applied_steps":2}));
            },
        );
        success(&output);
        assert_eq!(single(&output)["applied_steps"], 2);
    }
    let wrong = f.run(
        &["sim-scenario", "--device", BDF, "driver-mix", "--json"],
        |_, s| {
            ok(
                s,
                json!({"device":"0000:40:00.0","scenario":"driver-mix","applied_steps":3}),
            );
        },
    );
    assert_eq!(single(&wrong)["source"], "protocol");
    assert!(!wrong.status.success());
    let denied = f.run(&["safeguard","ack","--device",BDF,"--json"], |_, s| {
        frame(s, &json!({"jsonrpc":"2.0","id":1,"error":{"code":-32003,"message":"monitor cannot acknowledge"}}));
    });
    assert!(!denied.status.success());
    assert_eq!(single(&denied)["source"], "daemon");
    let bad_name = offline(&f, &["sim-scenario", "--device", BDF, "unknown", "--json"]);
    assert_eq!(bad_name.status.code(), Some(2));
    assert_eq!(single(&bad_name)["source"], "input");
}

#[test]
fn vf_files_round_trip_locked_duplicates_and_leave_invalid_edits_untouched() {
    let f = SocketFixture::new();
    let a = f.dir.join("a.json");
    let b = f.dir.join("b.json");
    let a = a.to_str().unwrap();
    let b = b.to_str().unwrap();
    let curve = json!({
        "points":[{"mv":800.125,"base_mhz":1431.6751389000537,"offset_mhz":-42.25},
            {"mv":800.125,"base_mhz":1500.75,"offset_mhz":1.25}],
        "lock":{"kind":"node","index":1}
    });
    fs::write(a, curve.to_string()).unwrap();
    success(&offline(&f, &["vf", "import", "--input", a, "--output", b]));
    let exported = offline(&f, &["vf", "export", "--curve", b, "--output", a, "--json"]);
    success(&exported);
    assert_eq!(single(&exported)["points"], 2);
    assert_eq!(fs::read(a).unwrap(), fs::read(b).unwrap());
    assert_eq!(
        single(&offline(&f, &["vf", "import", "--input", a, "--json"])),
        curve
    );
    let original = fs::read(b).unwrap();
    let invalid = offline(
        &f,
        &[
            "vf",
            "edit",
            "--curve",
            b,
            "--edit",
            r#"{"op":"toggle_lock","index":4}"#,
            "--output",
            b,
            "--json",
        ],
    );
    assert_eq!(invalid.status.code(), Some(2));
    assert_eq!(fs::read(b).unwrap(), original);
    for input in [
        r#"{"points":[{"mv":2,"base_mhz":2,"offset_mhz":0},{"mv":1,"base_mhz":1,"offset_mhz":0}]}"#,
        r#"{"points":[],"lock":{"kind":"node","index":1}}"#,
        r#"{"points":[],"points":[]}"#,
        r#"{"points":[],"unexpected":0}"#,
    ] {
        fs::write(a, input).unwrap();
        let invalid = offline(&f, &["vf", "import", "--input", a, "--output", b, "--json"]);
        assert_eq!(invalid.status.code(), Some(2), "{input}");
        assert_eq!(fs::read(b).unwrap(), original);
    }
    success(&offline(
        &f,
        &[
            "vf",
            "edit",
            "--curve",
            b,
            "--edit",
            r#"{"op":"reset"}"#,
            "--output",
            b,
        ],
    ));
    let edited = single(&offline(&f, &["vf", "import", "--input", b, "--json"]));
    assert_eq!(edited["lock"], json!({"kind":"none"}));
    assert_eq!(edited["points"][0]["offset_mhz"], 0.0);
    assert_eq!(edited["points"][1]["base_mhz"], 1500.75);
    use std::os::unix::fs::{symlink, FileTypeExt, PermissionsExt};
    let link = f.dir.join("draft-link");
    symlink(b, &link).unwrap();
    fs::set_permissions(b, fs::Permissions::from_mode(0o640)).unwrap();
    success(&offline(
        &f,
        &[
            "vf",
            "export",
            "--template",
            "--output",
            link.to_str().unwrap(),
        ],
    ));
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(fs::metadata(b).unwrap().permissions().mode() & 0o777, 0o640);
    assert_eq!(
        single(&offline(&f, &["vf", "import", "--input", b, "--json"]))["points"]
            .as_array()
            .unwrap()
            .len(),
        256
    );
    let socket = f.dir.join("control.sock");
    let special = offline(
        &f,
        &[
            "vf",
            "export",
            "--template",
            "--output",
            socket.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(!special.status.success());
    assert_eq!(single(&special)["source"], "output");
    assert!(fs::metadata(socket).unwrap().file_type().is_socket());
}

#[test]
fn vf_template_and_read_only_preview_return_256_aligned_predictions() {
    let f = SocketFixture::new();
    let path = f.dir.join("curve.json");
    let path = path.to_str().unwrap();
    let synthetic = offline(
        &f,
        &["vf", "export", "--template", "--output", path, "--json"],
    );
    success(&synthetic);
    assert_eq!(single(&synthetic)["source"], "synthetic_template");
    let draft: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let points = draft["points"].as_array().unwrap();
    assert_eq!(points.len(), 256);
    assert_eq!(points[0]["mv"], 600.0);
    assert_eq!(points[255]["base_mhz"], 2535.0);
    let mv: Vec<_> = points.iter().map(|p| &p["mv"]).collect();
    let target: Vec<_> = points.iter().map(|p| &p["base_mhz"]).collect();
    let preview = json!({"device":BDF,"voltage_mv":mv,"target_mhz":target,"clamp_notes":["offset clamped"],
        "plan":{"settings":[],"offset_mhz":0,"cap":null,"max_abs_error_mhz":0.0,"rms_error_mhz":0.0,
        "point_count":256,"approximate":true,"offset_api":"clock_offsets","pstate":0,
        "predicted_mhz":target,"error_mhz":vec![0.0;256],"sum_squared_error_mhz2":0.0,"limitations":[]}});
    let args = ["vf", "preview", "--device", BDF, "--curve", path];
    let human = f.run(&args, |req, s| {
        assert_eq!(req["method"], "vf-preview");
        assert_eq!(
            req["params"],
            json!({"device":BDF,"curve":draft,"pstate":AUTO_CLOCK_PSTATE})
        );
        ok(s, preview.clone());
    });
    success(&human);
    let table = std::str::from_utf8(&human.stdout).unwrap();
    for label in [
        "TARGET MHz",
        "PREDICTED MHz",
        "ERROR MHz",
        "rms_error_mhz",
        "offset clamped",
        "2535",
    ] {
        assert!(table.contains(label), "{label}");
    }
    let mut args = args.to_vec();
    args.push("--json");
    let json = f.run(&args, |_, s| ok(s, preview.clone()));
    success(&json);
    assert_eq!(single(&json), preview);
    let incomplete = f.run(&args, |_, s| {
        let mut bad = preview.clone();
        bad["plan"]["error_mhz"].as_array_mut().unwrap().pop();
        ok(s, bad);
    });
    assert!(!incomplete.status.success());
    assert_eq!(single(&incomplete)["source"], "protocol");
    fs::write(path, r#"{"points":[]}"#).unwrap();
    let sparse = offline(&f, &args);
    assert_eq!(sparse.status.code(), Some(2));
    assert_eq!(single(&sparse)["source"], "input");
}

#[test]
fn fan_file_edits_and_preview_exercise_controller_hysteresis_refresh_and_auto() {
    let f = SocketFixture::new();
    let path = f.dir.join("fan.json");
    let path = path.to_str().unwrap();
    let edited = offline(
        &f,
        &[
            "fan",
            "edit",
            "--node",
            "35=0",
            "--node",
            "60=45",
            "--node",
            "85=90",
            "--mode",
            "linear",
            "--hysteresis-c",
            "3",
            "--interval-ms",
            "1000",
            "--zero-auto",
            "--output",
            path,
        ],
    );
    success(&edited);
    let preview = |temps: &str, extra: &[&str]| {
        let mut args = vec![
            "fan",
            "preview",
            "--policy",
            path,
            "--temp-c",
            temps,
            "--index",
            "2",
            "--min-percent",
            "20",
            "--max-percent",
            "70",
            "--json",
        ];
        args.extend(extra);
        let output = offline(&f, &args);
        success(&output);
        single(&output)
    };
    let values = preview("35,60,58,80,80", &[]);
    assert_eq!(values["assumed_caps"]["index"], 2);
    let samples = values["samples"].as_array().unwrap();
    assert_eq!(
        samples[0]["request"],
        json!({"kind":"fan","index":2,"percent":null})
    );
    assert_eq!(samples[1]["request"]["percent"], 45);
    assert!(samples[2]["request"].is_null());
    assert_eq!(samples[2]["cached_percent"], 45);
    assert_eq!(samples[3]["raw_percent"], 81.0);
    assert_eq!(samples[3]["request"]["percent"], 70);
    assert!(samples[4]["request"].is_null());
    assert_eq!(samples[4]["elapsed_ms"], 4000);
    let saved = fs::read(path).unwrap();
    let invalid = offline(
        &f,
        &[
            "fan", "edit", "--policy", path, "--node", "35=80", "--node", "70=20", "--output",
            path, "--json",
        ],
    );
    assert_eq!(invalid.status.code(), Some(2));
    assert_eq!(fs::read(path).unwrap(), saved);
    success(&offline(
        &f,
        &[
            "fan",
            "edit",
            "--policy",
            path,
            "--mode",
            "step",
            "--force-refresh",
            "--zero-auto=false",
            "--output",
            path,
        ],
    ));
    let changed = preview("35,70,70", &["--step-ms", "500"]);
    assert_eq!(changed["samples"][0]["request"]["percent"], 20);
    assert!(changed["samples"][1]["request"].is_null());
    assert_eq!(changed["samples"][2]["raw_percent"], 45.0);
    assert_eq!(changed["samples"][2]["request"]["percent"], 45);
    success(&offline(
        &f,
        &[
            "fan",
            "edit",
            "--policy",
            path,
            "--clear-nodes",
            "--output",
            path,
        ],
    ));
    let cleared = preview("60", &[]);
    assert!(cleared["samples"][0]["raw_percent"].is_null());
    assert!(cleared["samples"][0]["request"].is_null());
}

#[test]
fn completions_include_real_subcommands_and_shell_registration() {
    let f = SocketFixture::new();
    for (shell, register) in [
        ("bash", "complete "),
        ("zsh", "#compdef isgctl"),
        ("fish", "complete -c isgctl"),
    ] {
        let output = offline(&f, &["completions", shell]);
        success(&output);
        let script = std::str::from_utf8(&output.stdout).unwrap();
        let flag_prefix = if shell == "fish" { "-l " } else { "--" };
        for word in [
            register,
            "sim-scenario",
            "watchdog-timeout",
            "watchdog-status",
            "preview",
            "safeguard",
            "amd-tuning",
            "inventory",
            "read",
            "write",
            "overdrive_clamp",
            "read_unsupported",
            "write_unsupported",
            "device_loss",
            "generation_change",
            "reset",
        ] {
            assert!(script.contains(word), "{shell} script lacks {word}");
        }
        for flag in [
            "amd-scenario",
            "amd-read-fault",
            "amd-write-fault",
            "amd-tuning-caps",
            "clear-faults",
            "stress-timeout-ms",
        ] {
            let needle = format!("{flag_prefix}{flag}");
            assert!(script.contains(&needle), "{shell} script lacks {needle}");
        }
        if shell == "bash" {
            let path = f.dir.join("isgctl.bash");
            fs::write(&path, script).unwrap();
            let syntax = Command::new("bash")
                .args(["-n"])
                .arg(&path)
                .output()
                .unwrap();
            success(&syntax);
            for (parent, prefix, expected) in [
                ("vf", "pre", "preview"),
                ("vf", "r", "read"),
                ("vf", "w", "write"),
                ("telemetry", "i", "inventory"),
                ("amd-tuning", "r", "read"),
                ("amd-tuning", "w", "write"),
                ("profile", "st", "status"),
                ("sim-inject", "--amd-s", "--amd-scenario"),
                ("sim-inject", "--amd-r", "--amd-read-fault"),
                ("sim-inject", "--amd-w", "--amd-write-fault"),
                ("sim-inject", "--amd-t", "--amd-tuning-caps"),
                ("sim-inject", "--c", "--clear-faults"),
                ("accept", "--stress-t", "--stress-timeout-ms"),
            ] {
                let cmd = format!(
                    "source \"$1\"\nCOMP_WORDS=(isgctl {parent} {prefix})\nCOMP_CWORD=2\n_isgctl isgctl {prefix} {parent}\nprintf '%s\\n' \"${{COMPREPLY[@]}}\""
                );
                let run = Command::new("bash")
                    .args(["--noprofile", "--norc", "-c", &cmd, "completion-test"])
                    .arg(&path)
                    .output()
                    .unwrap();
                success(&run);
                assert_eq!(
                    std::str::from_utf8(&run.stdout).unwrap().trim(),
                    expected,
                    "{parent} {prefix}"
                );
            }
            for (words, cword, cur, prev, expected) in [
                (
                    "isgctl watchdog",
                    1,
                    "watchdog",
                    "isgctl",
                    "watchdog-status",
                ),
                (
                    "isgctl sim-inject --amd-scenario ov",
                    3,
                    "ov",
                    "--amd-scenario",
                    "overdrive_clamp",
                ),
                (
                    "isgctl sim-inject --amd-read-fault uns",
                    3,
                    "uns",
                    "--amd-read-fault",
                    "unsupported",
                ),
            ] {
                let cmd = format!(
                    "source \"$1\"\nCOMP_WORDS=({words})\nCOMP_CWORD={cword}\n_isgctl isgctl {cur} {prev}\nprintf '%s\\n' \"${{COMPREPLY[@]}}\""
                );
                let run = Command::new("bash")
                    .args(["--noprofile", "--norc", "-c", &cmd, "completion-test"])
                    .arg(&path)
                    .output()
                    .unwrap();
                success(&run);
                assert_eq!(
                    std::str::from_utf8(&run.stdout).unwrap().trim(),
                    expected,
                    "{words}"
                );
            }
        }
    }
    let bad = offline(&f, &["completions", "unknown", "--json"]);
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn redirected_live_watch_preserves_both_legacy_text_and_json_frames() {
    let f = SocketFixture::new();
    for json in [false, true] {
        let mut args = vec!["watch", "--live", "--count", "2"];
        if json {
            args.push("--json");
        }
        let output = f.run(&args, |r, s| {
            assert_eq!(r["params"], json!({"device":null,"interval_ms":1000}));
            ok(s, json!({"subscribed":true}));
            notify(s, sample_frame(7));
            notify(s, sample_frame(8));
        });
        success(&output);
        let stdout = std::str::from_utf8(&output.stdout).unwrap();
        assert!(!stdout.contains('\x1b'));
        if json {
            let frames: Vec<Value> = stdout
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(frames, vec![sample_frame(7), sample_frame(8)]);
        } else {
            assert!(stdout.contains("Samples") && stdout.contains("sim.hid-psu"));
        }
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

#[test]
fn sim_inject_typed_amd_flags_round_trip_exact_wire_faults() {
    let f = SocketFixture::new();
    let amd = "0000:7e:00.0";
    for scenario in [
        "overdrive_clamp",
        "read_unsupported",
        "write_unsupported",
        "device_loss",
        "generation_change",
        "reset",
    ] {
        let output = f.run(
            &[
                "sim-inject",
                "--device",
                amd,
                "--amd-scenario",
                scenario,
                "--json",
            ],
            |req, s| {
                assert_eq!(req["method"], "sim-inject");
                assert_eq!(
                    req["params"],
                    json!({
                        "device": amd,
                        "fault": {"kind": "amd_scenario", "scenario": scenario}
                    })
                );
                ok(s, json!({"injected": true}));
            },
        );
        success(&output);
        assert_eq!(single(&output), json!({"injected": true}));
    }

    for (args, expected_fault) in [
        (
            vec![
                "sim-inject",
                "--device",
                amd,
                "--amd-read-fault",
                "unsupported",
                "--json",
            ],
            json!({"kind": "amd_tuning_fault", "read": "unsupported", "write": null}),
        ),
        (
            vec![
                "sim-inject",
                "--device",
                amd,
                "--amd-write-fault",
                "permission",
                "--json",
            ],
            json!({"kind": "amd_tuning_fault", "read": null, "write": "permission"}),
        ),
        (
            vec![
                "sim-inject",
                "--device",
                amd,
                "--amd-read-fault",
                "timeout",
                "--amd-write-fault",
                "none",
                "--json",
            ],
            json!({"kind": "amd_tuning_fault", "read": "timeout", "write": null}),
        ),
        (
            vec!["sim-inject", "--device", amd, "--clear-faults", "--json"],
            json!({"kind": "clear_faults"}),
        ),
    ] {
        let output = f.run(&args, |req, s| {
            assert_eq!(req["method"], "sim-inject");
            assert_eq!(
                req["params"],
                json!({"device": amd, "fault": expected_fault})
            );
            ok(s, json!({"injected": true}));
        });
        success(&output);
        assert_eq!(single(&output), json!({"injected": true}));
    }

    let caps = json!({
        "core_min_mhz": {"min": 300, "max": 2000, "step": 50, "step_origin": 300},
        "core_max_mhz": {"min": 500, "max": 2200, "step": 50, "step_origin": 500},
        "voltage_offset_mv": {"min": -100, "max": 0, "step": 10, "step_origin": 0},
        "fan_temperature_c": null,
        "fan_duty_percent": null
    });
    let caps_path = f.dir.join("amd-caps.json");
    fs::write(&caps_path, caps.to_string()).unwrap();
    let caps_at = format!("@{}", caps_path.display());
    let caps_out = f.run(
        &[
            "sim-inject",
            "--device",
            amd,
            "--amd-tuning-caps",
            &caps_at,
            "--json",
        ],
        |req, s| {
            assert_eq!(req["method"], "sim-inject");
            assert_eq!(
                req["params"],
                json!({
                    "device": amd,
                    "fault": {"kind": "amd_tuning_caps", "capabilities": caps}
                })
            );
            ok(s, json!({"injected": true}));
        },
    );
    success(&caps_out);
}

#[test]
fn watchdog_status_and_profile_status_validate_device_and_render_tables() {
    let f = SocketFixture::new();
    let watchdog = json!({
        "device": BDF,
        "observed_mono_ns": 9_000_000,
        "transaction": "tx-watch",
        "phase": "pending",
        "deadline_mono_ns": 24_000_000_000_u64,
        "remaining_ms": 15_000
    });
    let wd_json = f.run(&["watchdog-status", "--device", BDF, "--json"], |req, s| {
        assert_eq!(req["method"], "watchdog-status");
        assert_eq!(req["params"], json!({"device": BDF}));
        ok(s, watchdog.clone());
    });
    success(&wd_json);
    assert_eq!(single(&wd_json), watchdog);

    let wd_human = f.run(&["watchdog-status", "--device", BDF], |_, s| {
        ok(s, watchdog.clone());
    });
    success(&wd_human);
    let wd_text = std::str::from_utf8(&wd_human.stdout).unwrap();
    for token in ["FIELD", "VALUE", "tx-watch", "pending", "15000", BDF] {
        assert!(wd_text.contains(token), "missing {token} in {wd_text}");
    }

    for (label, bad_wd) in [
        (
            "wrong device",
            json!({
                "device": "0000:40:00.0",
                "observed_mono_ns": 9_000_000,
                "transaction": null,
                "phase": null,
                "deadline_mono_ns": null,
                "remaining_ms": null
            }),
        ),
        (
            "orphan phase without transaction",
            json!({
                "device": BDF,
                "observed_mono_ns": 9_000_000,
                "transaction": null,
                "phase": "pending",
                "deadline_mono_ns": null,
                "remaining_ms": null
            }),
        ),
        (
            "deadline without transaction",
            json!({
                "device": BDF,
                "observed_mono_ns": 9_000_000,
                "transaction": null,
                "phase": null,
                "deadline_mono_ns": 10_000_000,
                "remaining_ms": 1
            }),
        ),
    ] {
        let bad = f.run(&["watchdog-status", "--device", BDF, "--json"], |_, s| {
            ok(s, bad_wd.clone());
        });
        assert!(!bad.status.success(), "{label}");
        assert_eq!(single(&bad)["source"], "protocol", "{label}");
    }

    let bootguard = json!({
        "device": BDF,
        "startup_profile": "quiet",
        "maintenance": false,
        "pending_transaction": null,
        "inhibited": true
    });
    let ps_json = f.run(
        &["profile", "status", "--device", BDF, "--json"],
        |req, s| {
            assert_eq!(req["method"], "bootguard-status");
            assert_eq!(req["params"], json!({"device": BDF}));
            ok(s, bootguard.clone());
        },
    );
    success(&ps_json);
    assert_eq!(single(&ps_json), bootguard);

    let ps_human = f.run(&["profile", "status", "--device", BDF], |_, s| {
        ok(s, bootguard.clone());
    });
    success(&ps_human);
    let ps_text = std::str::from_utf8(&ps_human.stdout).unwrap();
    for token in [
        "FIELD",
        "VALUE",
        "startup_profile",
        "quiet",
        "inhibited",
        "true",
        BDF,
    ] {
        assert!(ps_text.contains(token), "missing {token} in {ps_text}");
    }

    let wrong_ps = f.run(&["profile", "status", "--device", BDF, "--json"], |_, s| {
        let mut wrong = bootguard.clone();
        wrong["device"] = json!("0000:40:00.0");
        ok(s, wrong);
    });
    assert!(!wrong_ps.status.success());
    assert_eq!(single(&wrong_ps)["source"], "protocol");
}

#[test]
fn telemetry_gpu_human_table_renders_time_basis_and_seq_columns() {
    let f = SocketFixture::new();
    let reply = json!({
        "simulated": true,
        "devices": [{
            "binding": {"bdf": BDF, "uuid": "GPU-a", "generation": 2, "vendor": "nvidia"},
            "provider": "sim.nvml",
            "readings": [
                {
                    "key": {"provider": "sim.nvml", "device_id": BDF, "channel_id": "gpu",
                        "metric": "temperature", "unit": "C"},
                    "bus_epoch": 1, "provider_epoch": "nv1", "sample_seq": 19,
                    "value": 52.0, "collected_at_mono_ns": 5000, "time_basis": "source_sample",
                    "status": "ok", "ttl_ns": 1000000000
                },
                {
                    "key": {"provider": "sim.nvml", "device_id": BDF, "channel_id": "fan0",
                        "metric": "speed", "unit": "rpm"},
                    "bus_epoch": 1, "provider_epoch": "nv1", "sample_seq": null,
                    "value": null, "collected_at_mono_ns": null, "time_basis": "unknown",
                    "status": "unavailable", "ttl_ns": 1000000000
                }
            ]
        }]
    });
    let human = f.run(&["--sim", "telemetry", "gpu"], |req, s| {
        assert_eq!(req["method"], "gpu.observations");
        ok(s, reply.clone());
    });
    success(&human);
    let text = std::str::from_utf8(&human.stdout).unwrap();
    for token in [
        "TIME BASIS",
        "SEQ",
        "source_sample",
        "19",
        "unknown",
        "Unavailable",
    ] {
        assert!(text.contains(token), "missing {token} in {text}");
    }
    let machine = f.run(&["--sim", "telemetry", "gpu", "--json"], |_, s| {
        ok(s, reply.clone());
    });
    success(&machine);
    assert_eq!(single(&machine), reply);
}

#[test]
fn accept_stress_timeout_ms_plumbs_timeout_into_amd_stress_start() {
    let f = SocketFixture::new();
    let amd = "0000:7e:00.0";
    let binding = json!({
        "bdf": amd,
        "uuid": "SIM-AMD-7E00",
        "generation": 5,
        "vendor": "amd"
    });
    let obs = json!({
        "simulated": true,
        "devices": [{
            "binding": binding,
            "provider": "sim-amdgpu",
            "readings": [{
                "key": {"provider": "sim-amdgpu", "device_id": amd, "channel_id": "edge",
                    "metric": "gpu_temperature", "unit": "C"},
                "bus_epoch": 1, "provider_epoch": "amd1", "sample_seq": 1,
                "value": 38.0, "collected_at_mono_ns": 1000, "time_basis": "direct_read",
                "status": "ok", "ttl_ns": 1000000000
            }]
        }]
    });
    let tuning = json!({
        "binding": binding,
        "simulated": true,
        "capabilities": {
            "core_min_mhz": {"min": 300, "max": 2500, "step": 25, "step_origin": 300},
            "core_max_mhz": {"min": 500, "max": 3000, "step": 25, "step_origin": 500},
            "voltage_offset_mv": {"min": -150, "max": 50, "step": 5, "step_origin": 0},
            "fan_temperature_c": {"min": 20, "max": 100, "step": 1, "step_origin": 20},
            "fan_duty_percent": {"min": 0, "max": 100, "step": 1, "step_origin": 0}
        },
        "tuning": {
            "core_min_mhz": 500,
            "core_max_mhz": 2400,
            "voltage_offset_mv": 0,
            "fan_curve": [
                {"temperature_c": 35, "duty_percent": 0},
                {"temperature_c": 50, "duty_percent": 25},
                {"temperature_c": 65, "duty_percent": 50},
                {"temperature_c": 80, "duty_percent": 75},
                {"temperature_c": 95, "duty_percent": 100}
            ]
        }
    });
    let output = f.run(
        &[
            "accept",
            "--sim",
            "--device",
            amd,
            "--stress-work",
            "16",
            "--stress-timeout-ms",
            "5432",
            "--json",
        ],
        |first, s| {
            assert_eq!(first["method"], "whoami");
            ok(
                s,
                json!({"can_write": true, "effective_role": "administrator", "sim_mode": true}),
            );
            let mut next_run = 100_u64;
            let mut started_timeouts = Vec::new();
            loop {
                let mut len = [0_u8; 4];
                if s.read_exact(&mut len).is_err() {
                    break;
                }
                let size = u32::from_be_bytes(len) as usize;
                let mut raw = vec![0_u8; size];
                s.read_exact(&mut raw).unwrap();
                let req: Value = serde_json::from_slice(&raw).unwrap();
                let id = req["id"].as_u64().unwrap();
                let result = match req["method"].as_str().unwrap() {
                    "gpu.inventory" => json!({
                        "simulated": true,
                        "devices": [{"binding": binding, "provider": "sim-amdgpu", "readings": []}]
                    }),
                    "gpu.observations" => obs.clone(),
                    "amd.tuning.read" => tuning.clone(),
                    "stress.start" => {
                        started_timeouts.push(req["params"]["timeout_ms"].as_u64().unwrap());
                        assert_eq!(req["params"]["expected_min_work"], 16);
                        let run_id = next_run;
                        next_run += 1;
                        json!({
                            "run_id": run_id,
                            "binding": binding,
                            "simulated": true,
                            "workload": req["params"]["workload"],
                            "expected_min_work": 16,
                            "completed_work": 16,
                            "data_errors": 0,
                            "termination_reason": "completed",
                            "vram_gib_s": null,
                            "interconnect_gb_s": null,
                            "backend": "simulator",
                            "measurement": null,
                            "passed": true
                        })
                    }
                    other => panic!("unexpected method {other}"),
                };
                frame(s, &json!({"jsonrpc": "2.0", "id": id, "result": result}));
            }
            assert_eq!(started_timeouts, vec![5432, 5432]);
        },
    );
    // In sim mode with admin write enabled, step 4 (amd_write_rejection) is Unsupported,
    // so overall report.passed is false (exit 1), while both stress steps ran and passed!
    assert_eq!(output.status.code(), Some(1));
    let report = single(&output);
    assert_eq!(report["profile"], "amd_v04");
    assert_eq!(report["steps"][5]["step"], "stress_vram");
    assert_eq!(report["steps"][5]["outcome"], "passed");
    assert_eq!(report["steps"][6]["step"], "stress_interconnect");
    assert_eq!(report["steps"][6]["outcome"], "passed");
}
