use serde_json::Value;
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn command(args: &[&str]) -> Command {
    let mut cmd = Command::new(
        std::env::var_os("CARGO_BIN_EXE_isgctl")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_isgctl").into()),
    );
    cmd.env_remove("ISG_SOCKET").args(args);
    cmd
}

fn cli(args: &[&str]) -> Output {
    command(args).output().unwrap()
}

#[test]
fn cli_verifies_a_recorded_hid_disconnect_without_a_daemon() {
    let mut child = command(&["plugin", "verify-hid-replay", "--input", "-", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(include_bytes!(
            "../../isg-sim/fixtures/hid/disconnect.jsonl"
        ))
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(value["synthetic"], true);
    let last = value["events"].as_array().unwrap().last().unwrap();
    assert_eq!(last["connected"], false);
    assert!(last["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["currents_stale"] == true));
}

#[test]
fn acceptance_mode_flags_are_exclusive_and_connection_errors_omit_socket_details() {
    for arguments in [
        vec!["accept", "--sim", "--hardware", "--json"],
        vec!["accept", "--mode", "hardware", "--sim", "--json"],
        vec!["accept", "--json"],
        vec![
            "accept",
            "--mode",
            "sim",
            "--reversible-trial-secs",
            "0",
            "--json",
        ],
        vec!["accept", "--hardware", "--stress-work", "0", "--json"],
        vec![
            "accept",
            "--hardware",
            "--stress-work",
            "1073741825",
            "--json",
        ],
        vec![
            "accept",
            "--hardware",
            "--readonly",
            "--stress-work",
            "65536",
            "--json",
        ],
        vec![
            "accept",
            "--hardware",
            "--readonly",
            "--reversible-trial-secs",
            "15",
            "--json",
        ],
    ] {
        let result = cli(&arguments);
        assert_eq!(result.status.code(), Some(2), "{arguments:?} -> {result:?}");
    }
    let result = cli(&[
        "--socket",
        "missing-private-test-location",
        "accept",
        "--hardware",
        "--json",
    ]);
    assert_eq!(result.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(value["mode"], "hardware");
    assert!(value.get("profile").is_none());
    assert_eq!(value["reversible_trial_secs"], 15);
    assert_eq!(value["steps"][0]["reason"], "connection_unavailable");
    assert!(!String::from_utf8(result.stdout)
        .unwrap()
        .contains("private"));

    let readonly = cli(&[
        "--socket",
        "missing-private-test-location",
        "accept",
        "--hardware",
        "--readonly",
        "--json",
    ]);
    assert_eq!(readonly.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&readonly.stdout).unwrap();
    assert_eq!(value["mode"], "hardware");
    assert_eq!(value["profile"], "v04_readonly");
    assert_eq!(value["reversible_trial_secs"], 0);
    assert_eq!(value["steps"].as_array().unwrap().len(), 3);
    assert_eq!(value["steps"][0]["reason"], "connection_unavailable");
    assert!(!String::from_utf8(readonly.stdout)
        .unwrap()
        .contains("private"));

    for valid_work in ["1", "1073741824"] {
        let result = cli(&[
            "--socket",
            "missing-private-test-location",
            "accept",
            "--hardware",
            "--stress-work",
            valid_work,
            "--json",
        ]);
        assert_eq!(result.status.code(), Some(1), "{valid_work}");
    }
}

#[test]
fn offline_recording_exports_a_frame_and_keeps_the_selected_event() {
    use std::fs::{self, OpenOptions};
    let dir = std::env::temp_dir().join(format!("isgctl-replay-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("test.jsonl");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    writeln!(
        file,
        r#"{{"version":1,"at_mono_ns":8,"kind":"frame","bus_epoch":7,"frame_seq":2,"samples":[]}}"#
    )
    .unwrap();
    writeln!(
        file,
        r#"{{"version":1,"at_mono_ns":12,"kind":"gap","dropped":3}}"#
    )
    .unwrap();
    drop(file);
    let name = path.to_str().unwrap();
    let list = cli(&["record", "replay", name, "--json"]);
    let beginning = cli(&[
        "record",
        "replay",
        name,
        "--position-ns",
        "0",
        "--export",
        "json",
    ]);
    let prom = cli(&[
        "record",
        "replay",
        name,
        "--position-ns",
        "0",
        "--export",
        "prometheus",
        "--json",
    ]);
    let at_end = cli(&["record", "replay", name, "--position-ns", "4", "--json"]);
    let missing = cli(&["record", "replay", name, "--export", "json", "--json"]);
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
    for result in [&list, &beginning, &prom, &at_end] {
        assert!(result.status.success(), "{result:?}");
    }
    let parse = |v: &Output| serde_json::from_slice::<Value>(&v.stdout).unwrap();
    assert_eq!(parse(&list)["entry_count"], 2);
    assert_eq!(parse(&beginning)["frame_seq"], 2);
    assert!(parse(&prom)["metrics"]
        .as_str()
        .unwrap()
        .contains("isg_telemetry_fresh"));
    assert_eq!(parse(&at_end)["event"]["kind"], "gap");
    assert!(parse(&at_end)["frame"].is_null());
    assert!(!missing.status.success());
}
