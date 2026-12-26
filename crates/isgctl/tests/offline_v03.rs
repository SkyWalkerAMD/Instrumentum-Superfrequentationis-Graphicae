use isg_protocol::v04::{
    BandwidthSample, BandwidthTimeBasis, ComputeBackend, GpuBinding, GpuObservation,
    GpuObservations, StressStatus, StressWorkload, TerminationReason,
};
use isg_protocol::{
    PciBdf, Reading, RecordingEvent, RecordingLine, SampleStatus, StreamKey, TimeBasis,
    RECORDING_VERSION_V2,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "isgctl-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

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

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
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
fn record_start_parses_v1_and_v2_formats_and_rejects_invalid_format_with_exit_2() {
    for invalid in ["v0", "v3", "1", "2", "jsonl"] {
        let result = cli(&["record", "start", "--format", invalid, "--json"]);
        assert_eq!(result.status.code(), Some(2), "{invalid} -> {result:?}");
        let body: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(body["source"], "input");
    }

    for args in [
        vec![
            "--socket",
            "missing-record-test.sock",
            "record",
            "start",
            "--format",
            "v1",
            "--json",
        ],
        vec![
            "--socket",
            "missing-record-test.sock",
            "record",
            "start",
            "--format",
            "v2",
            "--json",
        ],
    ] {
        let result = cli(&args);
        assert_eq!(result.status.code(), Some(1), "{args:?} -> {result:?}");
        let body: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(body["source"], "transport");
    }
}

#[test]
fn offline_recording_exports_a_frame_and_keeps_the_selected_event() {
    let dir = TempDir::new("replay-v1");
    let path = dir.path().join("test.jsonl");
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
    let list_human = cli(&["record", "replay", name]);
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
    for result in [&list, &list_human, &beginning, &prom, &at_end] {
        assert!(result.status.success(), "{result:?}");
    }
    let parse = |v: &Output| serde_json::from_slice::<Value>(&v.stdout).unwrap();
    let list_json = parse(&list);
    assert_eq!(
        keys(&list_json),
        BTreeSet::from(["version", "duration_ns", "entry_count", "entries"])
    );
    assert_eq!(list_json["version"], 1);
    assert_eq!(list_json["entry_count"], 2);
    let human = String::from_utf8(list_human.stdout).unwrap();
    assert!(human.starts_with("2 events, 4 ns\n"), "{human}");
    assert!(!human.contains("Standalone stress runs"));
    assert_eq!(parse(&beginning)["frame_seq"], 2);
    assert!(parse(&prom)["metrics"]
        .as_str()
        .unwrap()
        .contains("isg_telemetry_fresh"));
    let seek_json = parse(&at_end);
    assert_eq!(
        keys(&seek_json),
        BTreeSet::from([
            "version",
            "duration_ns",
            "entry_count",
            "control",
            "event",
            "frame",
        ])
    );
    assert_eq!(seek_json["version"], 1);
    assert_eq!(seek_json["event"]["kind"], "gap");
    assert!(seek_json["frame"].is_null());
    assert!(!missing.status.success());
}

#[test]
fn offline_v2_recording_replay_projects_observations_unit_separated_stress_and_gaps() {
    let dir = TempDir::new("replay-v2");
    let path = dir.path().join("v2.jsonl");
    let nv_bdf: PciBdf = "0000:21:00.0".parse().unwrap();
    let amd_bdf: PciBdf = "0000:7e:00.0".parse().unwrap();
    let nv_binding = GpuBinding {
        bdf: nv_bdf.clone(),
        uuid: Some("GPU-nv-v2".into()),
        generation: 1,
        vendor: isg_protocol::v04::GpuVendor::Nvidia,
    };
    let amd_binding = GpuBinding {
        bdf: amd_bdf.clone(),
        uuid: Some("SIM-AMD-7E00".into()),
        generation: 2,
        vendor: isg_protocol::v04::GpuVendor::Amd,
    };

    let obs_line = RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 1_000_000,
        event: RecordingEvent::GpuObservations {
            observations: Box::new(GpuObservations {
                simulated: false,
                devices: vec![
                    GpuObservation {
                        binding: nv_binding.clone(),
                        provider: "nvml".into(),
                        readings: vec![Reading {
                            key: StreamKey {
                                provider: "nvml".into(),
                                device_id: nv_bdf.as_str().into(),
                                channel_id: "card0".into(),
                                metric: "power".into(),
                                unit: "W".into(),
                            },
                            bus_epoch: 1,
                            provider_epoch: "nv1".into(),
                            sample_seq: Some(1),
                            value: Some(0.0),
                            collected_at_mono_ns: Some(1_000_000),
                            time_basis: TimeBasis::SourceSample,
                            status: SampleStatus::Ok,
                            ttl_ns: 5_000_000_000,
                        }],
                    },
                    GpuObservation {
                        binding: amd_binding.clone(),
                        provider: "amdgpu-sysfs".into(),
                        readings: vec![Reading {
                            key: StreamKey {
                                provider: "amdgpu-sysfs".into(),
                                device_id: amd_bdf.as_str().into(),
                                channel_id: "hwmon0".into(),
                                metric: "power".into(),
                                unit: "W".into(),
                            },
                            bus_epoch: 1,
                            provider_epoch: "amd1".into(),
                            sample_seq: None,
                            value: None,
                            collected_at_mono_ns: None,
                            time_basis: TimeBasis::Unknown,
                            status: SampleStatus::Unavailable,
                            ttl_ns: 5_000_000_000,
                        }],
                    },
                ],
            }),
        },
    };
    let vram_sample = BandwidthSample {
        bytes: 4096 * 8,
        elapsed_ns: 64,
        time_basis: BandwidthTimeBasis::DeviceTimestamp,
    };
    let vram_done = RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 2_000_000,
        event: RecordingEvent::StressStatus {
            status: Box::new(StressStatus {
                run_id: u64::MAX,
                binding: nv_binding,
                simulated: false,
                workload: StressWorkload::Vram,
                expected_min_work: 4096,
                completed_work: 4096,
                data_errors: 0,
                termination_reason: Some(TerminationReason::Completed),
                vram_gib_s: vram_sample.rate(StressWorkload::Vram),
                interconnect_gb_s: None,
                backend: Some(ComputeBackend::VulkanHardware),
                measurement: Some(vram_sample),
            }),
        },
    };
    let xfer_sample = BandwidthSample {
        bytes: 8192 * 8,
        elapsed_ns: 2048,
        time_basis: BandwidthTimeBasis::HostRoundTrip,
    };
    let xfer_running = RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 3_000_000,
        event: RecordingEvent::StressStatus {
            status: Box::new(StressStatus {
                run_id: 42,
                binding: amd_binding,
                simulated: false,
                workload: StressWorkload::Interconnect,
                expected_min_work: 16384,
                completed_work: 8192,
                data_errors: 0,
                termination_reason: None,
                vram_gib_s: None,
                interconnect_gb_s: xfer_sample.rate(StressWorkload::Interconnect),
                backend: Some(ComputeBackend::VulkanHardware),
                measurement: Some(xfer_sample),
            }),
        },
    };
    let gap = RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 4_000_000,
        event: RecordingEvent::Gap { dropped: 4 },
    };

    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        for line in [&obs_line, &vram_done, &xfer_running, &gap] {
            serde_json::to_writer(&mut file, line).unwrap();
            file.write_all(b"\n").unwrap();
        }
    }

    let name = path.to_str().unwrap();
    let full = cli(&["record", "replay", name, "--json"]);
    let full_human = cli(&["record", "replay", name]);
    let before_gap = cli(&["record", "replay", name, "--seek-ms", "2", "--json"]);
    let after_gap = cli(&["record", "replay", name, "--seek-ms", "3", "--json"]);
    let after_gap_human = cli(&["record", "replay", name, "--seek-ms", "3"]);
    for out in [
        &full,
        &full_human,
        &before_gap,
        &after_gap,
        &after_gap_human,
    ] {
        assert!(out.status.success(), "{out:?}");
    }

    let parse = |v: &Output| serde_json::from_slice::<Value>(&v.stdout).unwrap();
    let full_json = parse(&full);
    assert_eq!(full_json["version"], 2);
    assert_eq!(full_json["entry_count"], 4);
    assert_eq!(full_json["entries"].as_array().unwrap().len(), 4);
    // Final entry is a gap, which invalidates gpu_observations at end.
    assert!(full_json["gpu_observations"].is_null());
    let runs = full_json["stress_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["status"]["run_id"], u64::MAX);
    assert_eq!(runs[0]["status"]["passed"], true);
    assert!(runs[0]["status"]["vram_gib_s"].as_f64().unwrap() > 476.0);
    assert!(runs[0]["status"]["interconnect_gb_s"].is_null());
    assert_eq!(runs[0]["gap_after"], false);
    assert_eq!(runs[1]["status"]["run_id"], 42);
    assert_eq!(runs[1]["status"]["passed"], false);
    assert!(runs[1]["status"]["vram_gib_s"].is_null());
    assert_eq!(runs[1]["status"]["interconnect_gb_s"], 32.0);
    assert_eq!(runs[1]["gap_after"], true);

    let before_json = parse(&before_gap);
    assert_eq!(before_json["version"], 2);
    assert_eq!(before_json["control"]["position_ns"], 2_000_000);
    assert_eq!(
        before_json["gpu_observations"]["captured_at_mono_ns"],
        1_000_000
    );
    let devices = before_json["gpu_observations"]["observations"]["devices"]
        .as_array()
        .unwrap();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0]["provider"], "nvml");
    assert_eq!(devices[0]["readings"][0]["value"], 0.0);
    assert_eq!(devices[1]["provider"], "amdgpu-sysfs");
    assert!(devices[1]["readings"][0]["value"].is_null());
    let before_runs = before_json["stress_runs"].as_array().unwrap();
    assert_eq!(before_runs.len(), 2);
    assert_eq!(before_runs[1]["gap_after"], false);

    let after_json = parse(&after_gap);
    assert_eq!(after_json["version"], 2);
    assert_eq!(after_json["event"]["kind"], "gap");
    assert!(after_json["gpu_observations"].is_null());
    assert_eq!(after_json["stress_runs"][0]["gap_after"], false);
    assert_eq!(after_json["stress_runs"][1]["gap_after"], true);

    for text_out in [full_human, after_gap_human] {
        let text = String::from_utf8(text_out.stdout).unwrap();
        assert!(text.contains("Standalone stress runs"), "{text}");
        assert!(text.contains("VRAM (GiB/s)"), "{text}");
        assert!(text.contains("INTERCONNECT (GB/s)"), "{text}");
        assert!(text.contains(&u64::MAX.to_string()), "{text}");
        assert!(text.contains("476.837"), "{text}");
        assert!(text.contains("32.000"), "{text}");
        assert!(text.contains("yes (gap after)"), "{text}");
        assert!(text.contains("Warning: recording gap"), "{text}");
    }

    // Reject mixed v1 + v2 recordings.
    let mixed = dir.path().join("mixed.jsonl");
    let mut mixed_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&mixed)
        .unwrap();
    writeln!(
        mixed_file,
        r#"{{"version":1,"at_mono_ns":10,"kind":"gap","dropped":1}}"#
    )
    .unwrap();
    writeln!(
        mixed_file,
        r#"{{"version":2,"at_mono_ns":20,"kind":"gap","dropped":1}}"#
    )
    .unwrap();
    drop(mixed_file);
    let rejected = cli(&["record", "replay", mixed.to_str().unwrap(), "--json"]);
    assert_eq!(rejected.status.code(), Some(1));
    assert_eq!(parse(&rejected)["source"], "input");
}
