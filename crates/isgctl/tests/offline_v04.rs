use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const NV_BDF: &str = "0000:21:00.0";
const AMD_BDF: &str = "0000:7e:00.0";
const OTHER_BDF: &str = "0000:40:00.0";

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(contents: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "isgctl-offline-v04-{}-{}.json",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, contents).unwrap();
        Self { path }
    }

    fn at_arg(&self) -> String {
        format!("@{}", self.path.display())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn cli(args: &[&str]) -> Output {
    Command::new(
        std::env::var_os("CARGO_BIN_EXE_isgctl")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_isgctl").into()),
    )
    .env_remove("ISG_SOCKET")
    .args(args)
    .output()
    .unwrap()
}

fn assert_exit_2_input(args: &[&str]) -> Value {
    let output = cli(args);
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected exit code 2 for {args:?}, got {output:?}"
    );
    assert!(
        output.stderr.is_empty(),
        "expected empty stderr in --json mode for {args:?}, got {output:?}"
    );
    let body: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("invalid JSON stdout for {args:?}: {e}; output={output:?}"));
    assert_eq!(body["source"], "input", "{args:?}: {body}");
    body
}

fn sample_tuning_json() -> String {
    json!({
        "core_min_mhz": 500,
        "core_max_mhz": 2400,
        "voltage_offset_mv": -15,
        "fan_curve": [
            {"temperature_c": 35, "duty_percent": 0},
            {"temperature_c": 50, "duty_percent": 25},
            {"temperature_c": 65, "duty_percent": 50},
            {"temperature_c": 80, "duty_percent": 75},
            {"temperature_c": 95, "duty_percent": 100}
        ]
    })
    .to_string()
}

fn sample_amd_state(bdf: &str, simulated: bool) -> String {
    json!({
        "binding": {
            "bdf": bdf,
            "uuid": "SIM-AMD-7E00",
            "generation": 42,
            "vendor": "amd"
        },
        "simulated": simulated,
        "capabilities": {
            "core_min_mhz": {"min": 300, "max": 2500, "step": 25, "step_origin": 300},
            "core_max_mhz": {"min": 500, "max": 3000, "step": 25, "step_origin": 500},
            "voltage_offset_mv": {"min": -150, "max": 50, "step": 5, "step_origin": 0},
            "fan_temperature_c": {"min": 20, "max": 100, "step": 1, "step_origin": 20},
            "fan_duty_percent": {"min": 0, "max": 100, "step": 1, "step_origin": 0}
        },
        "tuning": serde_json::from_str::<Value>(&sample_tuning_json()).unwrap()
    })
    .to_string()
}

fn sample_vf_result(bdf: &str, simulated: bool) -> String {
    json!({
        "binding": {
            "bdf": bdf,
            "uuid": "SIM-NV-2100",
            "generation": 42,
            "vendor": "nvidia"
        },
        "simulated": simulated,
        "domain": "graphics",
        "table": "current",
        "curve": {
            "points": [{"mv": 700.0, "base_mhz": 1100.0, "offset_mhz": 0.0}],
            "lock": {"kind": "none"}
        },
        "sampled_at_ns": 1000,
        "cache_age_ms": 0,
        "cached": false,
        "source": "sim.nvidia.graphics.current"
    })
    .to_string()
}

#[test]
fn offline_vf_and_inventory_validation_rejects_invalid_inputs_with_exit_code_2() {
    let amd_binding =
        json!({"bdf": NV_BDF, "uuid": null, "generation": 1, "vendor": "amd"}).to_string();
    let wrong_bdf =
        json!({"bdf": OTHER_BDF, "uuid": "GPU-x", "generation": 1, "vendor": "nvidia"}).to_string();
    let zero_gen =
        json!({"bdf": NV_BDF, "uuid": "GPU-x", "generation": 0, "vendor": "nvidia"}).to_string();
    let unknown_field =
        json!({"bdf": NV_BDF, "uuid": "GPU-x", "generation": 1, "vendor": "nvidia", "extra": 1})
            .to_string();
    let hw_vf_file = TempFile::new(&sample_vf_result(NV_BDF, false));
    let hw_vf_at = hw_vf_file.at_arg();
    let empty_inv = TempFile::new(r#"{"simulated":true,"devices":[]}"#);
    let empty_inv_at = empty_inv.at_arg();
    let dup_key_points = TempFile::new(r#"[{"index":0,"index":0,"offset_mhz":10}]"#);
    let dup_key_at = dup_key_points.at_arg();
    let too_many_points = TempFile::new(
        &serde_json::to_string(
            &(0..257_u16)
                .map(|i| json!({"index": i % 256, "offset_mhz": 0}))
                .collect::<Vec<_>>(),
        )
        .unwrap(),
    );
    let too_many_at = too_many_points.at_arg();
    let missing_file = std::env::temp_dir().join(format!(
        "isgctl-offline-v04-missing-{}.json",
        std::process::id()
    ));
    let missing_at = format!("@{}", missing_file.display());

    let cases: Vec<Vec<&str>> = vec![
        vec!["telemetry", "inventory", "--device", "not-a-bdf", "--json"],
        vec![
            "vf", "read", "--device", NV_BDF, "--domain", "invalid", "--json",
        ],
        vec![
            "vf", "read", "--device", NV_BDF, "--table", "invalid", "--json",
        ],
        vec![
            "vf",
            "read",
            "--device",
            NV_BDF,
            "--binding",
            &amd_binding,
            "--json",
        ],
        vec![
            "vf",
            "read",
            "--device",
            NV_BDF,
            "--binding",
            &wrong_bdf,
            "--json",
        ],
        vec![
            "vf",
            "read",
            "--device",
            NV_BDF,
            "--binding",
            &zero_gen,
            "--json",
        ],
        vec![
            "vf",
            "read",
            "--device",
            NV_BDF,
            "--binding",
            &unknown_field,
            "--json",
        ],
        vec![
            "--sim",
            "vf",
            "read",
            "--device",
            NV_BDF,
            "--binding",
            &hw_vf_at,
            "--json",
        ],
        vec![
            "--sim",
            "vf",
            "read",
            "--device",
            NV_BDF,
            "--binding",
            &empty_inv_at,
            "--json",
        ],
        vec![
            "vf",
            "read",
            "--device",
            NV_BDF,
            "--binding",
            &missing_at,
            "--json",
        ],
        vec!["vf", "write", "--device", NV_BDF, "--json"],
        vec![
            "vf",
            "write",
            "--device",
            NV_BDF,
            "--point",
            "0=10",
            "--points",
            r#"[{"index":0,"offset_mhz":10}]"#,
            "--json",
        ],
        vec![
            "vf", "write", "--device", NV_BDF, "--point", "256=0", "--json",
        ],
        vec![
            "vf", "write", "--device", NV_BDF, "--point", "-1=0", "--json",
        ],
        vec![
            "vf",
            "write",
            "--device",
            NV_BDF,
            "--point",
            "0=not-int",
            "--json",
        ],
        vec![
            "vf", "write", "--device", NV_BDF, "--point", "3=10", "--point", "3=-5", "--json",
        ],
        vec![
            "vf", "write", "--device", NV_BDF, "--points", "[]", "--json",
        ],
        vec![
            "vf",
            "write",
            "--device",
            NV_BDF,
            "--points",
            r#"[{"index":256,"offset_mhz":0}]"#,
            "--json",
        ],
        vec![
            "vf",
            "write",
            "--device",
            NV_BDF,
            "--points",
            r#"[{"index":1,"offset_mhz":5},{"index":1,"offset_mhz":6}]"#,
            "--json",
        ],
        vec![
            "vf",
            "write",
            "--device",
            NV_BDF,
            "--points",
            r#"[{"index":1,"offset_mhz":5,"unexpected":true}]"#,
            "--json",
        ],
        vec![
            "vf",
            "write",
            "--device",
            NV_BDF,
            "--points",
            &dup_key_at,
            "--json",
        ],
        vec![
            "vf",
            "write",
            "--device",
            NV_BDF,
            "--points",
            &too_many_at,
            "--json",
        ],
        vec![
            "vf",
            "write",
            "--device",
            NV_BDF,
            "--points",
            "-",
            "--binding",
            "-",
            "--json",
        ],
    ];

    for args in &cases {
        assert_exit_2_input(args);
    }
}

#[test]
fn offline_amd_tuning_validation_rejects_invalid_inputs_with_exit_code_2() {
    let nv_binding =
        json!({"bdf": AMD_BDF, "uuid": "GPU-x", "generation": 1, "vendor": "nvidia"}).to_string();
    let wrong_bdf =
        json!({"bdf": OTHER_BDF, "uuid": null, "generation": 1, "vendor": "amd"}).to_string();
    let zero_gen =
        json!({"bdf": AMD_BDF, "uuid": null, "generation": 0, "vendor": "amd"}).to_string();
    let tuning_file = TempFile::new(&sample_tuning_json());
    let tuning_at = tuning_file.at_arg();
    let hw_state_file = TempFile::new(&sample_amd_state(AMD_BDF, false));
    let hw_state_at = hw_state_file.at_arg();
    let other_state_file = TempFile::new(&sample_amd_state(OTHER_BDF, true));
    let other_state_at = other_state_file.at_arg();
    let dup_tuning_file = TempFile::new(
        r#"{"core_min_mhz":500,"core_min_mhz":600,"core_max_mhz":2400,"voltage_offset_mv":0,"fan_curve":[{"temperature_c":35,"duty_percent":0},{"temperature_c":50,"duty_percent":25},{"temperature_c":65,"duty_percent":50},{"temperature_c":80,"duty_percent":75},{"temperature_c":95,"duty_percent":100}]}"#,
    );
    let dup_tuning_at = dup_tuning_file.at_arg();

    let cases: Vec<Vec<&str>> = vec![
        vec![
            "amd-tuning",
            "read",
            "--device",
            AMD_BDF,
            "--binding",
            &nv_binding,
            "--json",
        ],
        vec![
            "amd-tuning",
            "read",
            "--device",
            AMD_BDF,
            "--binding",
            &wrong_bdf,
            "--json",
        ],
        vec![
            "amd-tuning",
            "read",
            "--device",
            AMD_BDF,
            "--binding",
            &zero_gen,
            "--json",
        ],
        vec![
            "--sim",
            "amd-tuning",
            "read",
            "--device",
            AMD_BDF,
            "--binding",
            &hw_state_at,
            "--json",
        ],
        vec!["amd-tuning", "write", "--device", AMD_BDF, "--json"],
        // Missing --fan-point without --tuning
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--core-min-mhz",
            "500",
            "--core-max-mhz",
            "2400",
            "--voltage-offset-mv",
            "-10",
            "--json",
        ],
        // 4 fan points (too few)
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--core-min-mhz",
            "500",
            "--core-max-mhz",
            "2400",
            "--voltage-offset-mv",
            "-10",
            "--fan-point",
            "35=0",
            "--fan-point",
            "50=25",
            "--fan-point",
            "65=50",
            "--fan-point",
            "80=75",
            "--json",
        ],
        // 6 fan points (too many)
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--core-min-mhz",
            "500",
            "--core-max-mhz",
            "2400",
            "--voltage-offset-mv",
            "-10",
            "--fan-point",
            "30=0",
            "--fan-point",
            "45=20",
            "--fan-point",
            "60=40",
            "--fan-point",
            "70=60",
            "--fan-point",
            "80=80",
            "--fan-point",
            "95=100",
            "--json",
        ],
        // Partial fan-point replacement on --tuning
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &tuning_at,
            "--fan-point",
            "35=10",
            "--fan-point",
            "50=20",
            "--json",
        ],
        // Inverted core clocks rejected even with --clamp
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &tuning_at,
            "--core-min-mhz",
            "2500",
            "--clamp",
            "--json",
        ],
        // Non-increasing fan temperature rejected even with --clamp
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &tuning_at,
            "--fan-point",
            "50=0",
            "--fan-point",
            "50=25",
            "--fan-point",
            "65=50",
            "--fan-point",
            "80=75",
            "--fan-point",
            "95=100",
            "--clamp",
            "--json",
        ],
        // Decreasing fan duty rejected even with --clamp
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &tuning_at,
            "--fan-point",
            "35=30",
            "--fan-point",
            "50=25",
            "--fan-point",
            "65=50",
            "--fan-point",
            "80=75",
            "--fan-point",
            "95=100",
            "--clamp",
            "--json",
        ],
        // Duty > 100 rejected without --clamp
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &tuning_at,
            "--fan-point",
            "35=0",
            "--fan-point",
            "50=25",
            "--fan-point",
            "65=50",
            "--fan-point",
            "80=75",
            "--fan-point",
            "95=120",
            "--json",
        ],
        // Hardware state under --sim rejected
        vec![
            "--sim",
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &hw_state_at,
            "--json",
        ],
        // Mismatched BDF in AmdTuningState rejected
        vec![
            "--sim",
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &other_state_at,
            "--json",
        ],
        // Duplicate JSON keys rejected
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &dup_tuning_at,
            "--json",
        ],
        // Dual stdin rejected
        vec![
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            "-",
            "--binding",
            "-",
            "--json",
        ],
    ];

    for args in &cases {
        assert_exit_2_input(args);
    }
}

#[test]
fn legacy_commands_still_reject_sim_flag_with_exit_code_2_before_file_io() {
    for args in [
        vec!["--sim", "reset", "--device", NV_BDF, "--json"],
        vec!["vf", "import", "--input", "no-such-file", "--sim", "--json"],
        vec![
            "--sim",
            "vf",
            "preview",
            "--device",
            NV_BDF,
            "--curve",
            "no-such-file",
            "--json",
        ],
        vec![
            "--sim",
            "vf",
            "edit",
            "--curve",
            "no-such-file",
            "--edit",
            "no-such-edit",
            "--json",
        ],
        vec![
            "--sim",
            "vf",
            "export",
            "--template",
            "--output",
            "unused.json",
            "--json",
        ],
        vec![
            "--sim",
            "vf",
            "plan",
            "--device",
            NV_BDF,
            "--curve",
            "no-such-file",
            "--json",
        ],
        vec![
            "--sim",
            "vf",
            "apply",
            "--device",
            NV_BDF,
            "--curve",
            "no-such-file",
            "--transaction",
            "t1",
            "--json",
        ],
        vec![
            "--sim",
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-scenario",
            "reset",
            "--json",
        ],
        vec![
            "--sim",
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-tuning-caps",
            "no-such-file",
            "--json",
        ],
        vec!["--sim", "watchdog-status", "--device", NV_BDF, "--json"],
        vec!["--sim", "profile", "status", "--device", NV_BDF, "--json"],
    ] {
        let body = assert_exit_2_input(&args);
        assert!(
            body["error"]["message"].as_str().unwrap().contains("--sim"),
            "{args:?}: {body}"
        );
    }
}

#[test]
fn completions_match_json_and_include_v04_subcommands_and_values() {
    for shell in ["bash", "zsh", "fish"] {
        let text = cli(&["completions", shell]);
        assert!(text.status.success(), "{shell}: {text:?}");
        assert!(text.stderr.is_empty(), "{shell}: {text:?}");
        let script = std::str::from_utf8(&text.stdout).unwrap();

        let json_out = cli(&["completions", shell, "--json"]);
        assert!(json_out.status.success(), "{shell} --json: {json_out:?}");
        let json_script: String = serde_json::from_slice(&json_out.stdout).unwrap();
        assert_eq!(json_script, script, "{shell} text vs json mismatch");

        let flag_prefix = if shell == "fish" { "-l " } else { "--" };
        for word in [
            "amd-tuning",
            "inventory",
            "preview",
            "read",
            "write",
            "graphics",
            "memory",
            "crossbar",
            "system",
            "video",
            "current",
            "base",
            "watchdog-status",
            "overdrive_clamp",
            "read_unsupported",
            "write_unsupported",
            "device_loss",
            "generation_change",
            "reset",
            "unsupported",
            "permission",
            "device_lost",
            "none",
            "v1",
            "v2",
        ] {
            assert!(script.contains(word), "{shell} completion missing {word}");
        }
        for flag in [
            "amd-scenario",
            "amd-read-fault",
            "amd-write-fault",
            "amd-tuning-caps",
            "clear-faults",
            "stress-timeout-ms",
            "format",
        ] {
            let needle = format!("{flag_prefix}{flag}");
            assert!(
                script.contains(&needle),
                "{shell} completion missing {needle}"
            );
        }
    }
}

#[test]
fn offline_sim_inject_typed_flags_and_status_commands_validate_inputs() {
    let dup_caps = TempFile::new(r#"{"core_min_mhz":null,"core_min_mhz":null}"#);
    let dup_caps_at = dup_caps.at_arg();
    let unknown_caps = TempFile::new(r#"{"unknown_field":null}"#);
    let unknown_caps_at = unknown_caps.at_arg();
    for args in [
        vec!["sim-inject", "--device", AMD_BDF, "--json"],
        vec![
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-scenario",
            "invalid_scenario",
            "--json",
        ],
        vec![
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-read-fault",
            "not_an_error",
            "--json",
        ],
        vec![
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-write-fault",
            "not_an_error",
            "--json",
        ],
        vec![
            "sim-inject",
            "--device",
            AMD_BDF,
            "--fault",
            r#"{"kind":"clear_faults"}"#,
            "--amd-scenario",
            "reset",
            "--json",
        ],
        vec![
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-scenario",
            "reset",
            "--clear-faults",
            "--json",
        ],
        vec![
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-read-fault",
            "unsupported",
            "--amd-tuning-caps",
            "{}",
            "--json",
        ],
        vec![
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-write-fault",
            "permission",
            "--clear-faults",
            "--json",
        ],
        vec![
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-tuning-caps",
            &dup_caps_at,
            "--json",
        ],
        vec![
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-tuning-caps",
            &unknown_caps_at,
            "--json",
        ],
        vec!["watchdog-status", "--device", "not-a-bdf", "--json"],
        vec!["profile", "status", "--device", "not-a-bdf", "--json"],
    ] {
        assert_exit_2_input(&args);
    }

    // Valid typed sim-inject & status commands pass input parsing and reach transport error (exit 1).
    for args in [
        vec![
            "--socket",
            "missing-cli-parity.sock",
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-scenario",
            "overdrive_clamp",
            "--json",
        ],
        vec![
            "--socket",
            "missing-cli-parity.sock",
            "sim-inject",
            "--device",
            AMD_BDF,
            "--amd-read-fault",
            "unsupported",
            "--amd-write-fault",
            "none",
            "--json",
        ],
        vec![
            "--socket",
            "missing-cli-parity.sock",
            "sim-inject",
            "--device",
            AMD_BDF,
            "--clear-faults",
            "--json",
        ],
        vec![
            "--socket",
            "missing-cli-parity.sock",
            "watchdog-status",
            "--device",
            NV_BDF,
            "--json",
        ],
        vec![
            "--socket",
            "missing-cli-parity.sock",
            "profile",
            "status",
            "--device",
            NV_BDF,
            "--json",
        ],
    ] {
        let out = cli(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?} -> {out:?}");
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(body["source"], "transport", "{args:?}: {body}");
    }
}
