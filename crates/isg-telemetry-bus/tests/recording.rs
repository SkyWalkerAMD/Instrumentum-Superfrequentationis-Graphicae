use isg_protocol::v04::{
    BandwidthSample, BandwidthTimeBasis, ComputeBackend, GpuBinding, GpuObservation,
    GpuObservations, GpuVendor, StressStatus, StressWorkload, TerminationReason,
};
use isg_protocol::{
    ErrorKind, Reading, RecordReadParams, RecordStartParams, RecordedSample, RecordingEvent,
    RecordingLine, Sample, SampleStatus, ScanLimits, ScanPhase, ScanProgress, StreamKey,
    TelemetryFrame, TimeBasis, RECORDING_VERSION_V1, RECORDING_VERSION_V2,
};
use isg_telemetry_bus::{
    export_json, export_prometheus, export_v2_json, export_v2_prometheus, reading_is_fresh,
    Recorder, Replay, ReplaySummary, MAX_RECORD_BYTES,
};
use std::fs::{self, File};
use std::io::Write;
use std::time::{Duration, Instant};

fn private_fixture() -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    builder.prefix("isg-record-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir().unwrap()
}

fn sample() -> Sample {
    Sample {
        key: StreamKey {
            provider: "external".into(),
            device_id: "bench".into(),
            channel_id: "p1".into(),
            metric: "current".into(),
            unit: "A".into(),
        },
        bus_epoch: 1,
        provider_epoch: "one".into(),
        sample_seq: Some(1),
        value: Some(0.0),
        collected_at_mono_ns: Some(5_000_000),
        time_basis: TimeBasis::SourceSample,
        last_attempt_mono_ns: Some(5_000_100),
        last_status: SampleStatus::Ok,
        ttl_ns: 10_000_000,
        stale: false,
    }
}

fn frame() -> TelemetryFrame {
    TelemetryFrame {
        bus_epoch: 1,
        frame_seq: 1,
        published_at_mono_ns: 5_000_100,
        samples: vec![sample()],
    }
}

fn event(at: u64, event: RecordingEvent) -> RecordingLine {
    RecordingLine {
        version: 1,
        at_mono_ns: at,
        event,
    }
}
fn guard(at: u64) -> RecordingLine {
    event(
        at,
        RecordingEvent::Safeguard {
            device: "0000:01:00.0".parse().unwrap(),
            connector: "c1".into(),
            ceiling_mw: Some(100_000),
        },
    )
}
fn page(id: u64, offset: u64, limit: u16) -> RecordReadParams {
    RecordReadParams {
        recording_id: id,
        offset,
        limit,
    }
}

#[test]
fn record_stop_pages_recover_look_back_and_offline_seek_original_clock() {
    let temp = private_fixture();
    let store = temp.path().join("store");
    let rec = Recorder::new(store.clone()).unwrap();
    assert_eq!(rec.status().unwrap().recording_id, 0);
    let id = rec
        .start(RecordStartParams::default())
        .unwrap()
        .recording_id;
    assert_eq!(
        rec.read(&page(id, 0, 16)).unwrap_err().kind,
        ErrorKind::Conflict
    );
    assert_eq!(
        rec.start(RecordStartParams::default()).unwrap_err().kind,
        ErrorKind::Conflict
    );
    rec.publish_frame(&frame());
    rec.publish(guard(15_000_000));
    rec.publish(event(16_000_000, RecordingEvent::Gap { dropped: 2 }));
    rec.publish(guard(17_000_000));
    let mut after = frame();
    after.published_at_mono_ns = 18_000_000;
    after.frame_seq = 2;
    after.samples[0].stale = true;
    rec.publish_frame(&after);
    let stop = rec.stop().unwrap();
    assert!(!stop.active && stop.bytes > 0);
    assert_eq!(stop.dropped, 2);
    let path = temp.path().join("download.jsonl");
    let mut file = File::create(&path).unwrap();
    let mut offset = 0;
    loop {
        let p = rec.read(&page(id, offset, 17)).unwrap();
        assert_eq!(p.recording_id, id);
        assert_eq!(p.next_offset, offset + p.data.len() as u64);
        file.write_all(&p.data).unwrap();
        offset = p.next_offset;
        if p.eof {
            break;
        }
    }
    drop(file);
    assert_eq!(offset, stop.bytes);
    assert!(rec.read(&page(id, offset, 8192)).unwrap().data.is_empty());
    assert!(rec.read(&page(id, offset + 1, 1)).is_err());
    assert!(rec.read(&page(id, 0, 8193)).is_err());
    assert!(rec.read(&page(id, 0, 0)).is_err());
    assert!(rec.read(&page(0, 0, 1)).is_err());
    assert!(Recorder::new(store.clone()).is_err());
    drop(rec);
    let rec = Recorder::new(store).unwrap();
    assert_eq!(rec.status().unwrap().dropped, 2);
    assert_eq!(rec.read(&page(id, 0, 1)).unwrap().data, b"{");
    let replay = Replay::open(&path).unwrap();
    assert_eq!(replay.duration_ns(), 18_000_000 - 5_000_100);
    assert_eq!(replay.entries().len(), 5);
    assert_eq!(replay.frame_at(0).unwrap(), frame());
    assert!(!replay.frame_at(15_000_000 - 5_000_100 - 1).unwrap().samples[0].stale);
    let expired = replay.frame_at(15_000_000 - 5_000_100).unwrap();
    assert!(expired.samples[0].stale);
    assert_eq!(expired.samples[0].collected_at_mono_ns, Some(5_000_000));
    assert!(matches!(
        replay.seek(15_000_000 - 5_000_100).unwrap().event,
        RecordingEvent::Safeguard { .. }
    ));
    assert!(replay.frame_at(16_000_000 - 5_000_100).is_none());
    assert_eq!(replay.frame_at(u64::MAX).unwrap(), after);
    let second = rec.start(RecordStartParams::default()).unwrap();
    assert_ne!(id, second.recording_id);
    assert!(rec.read(&page(id, 0, 16)).is_ok());
    rec.stop().unwrap();
    rec.start(RecordStartParams::default()).unwrap();
    assert!(rec.read(&page(id, 0, 16)).is_err());
    rec.stop().unwrap();
}

#[test]
fn slow_consumer_rotation_and_oversize_preserve_accounted_complete_lines() {
    let temp = private_fixture();
    let rec = Recorder::new(temp.path().join("store")).unwrap();
    let id = rec
        .start(RecordStartParams {
            max_duration_secs: 60,
            max_bytes: 1024,
            version: RECORDING_VERSION_V1,
        })
        .unwrap()
        .recording_id;
    let count = 5000;
    for i in 0..count {
        rec.publish(guard(i));
    }
    // Intentionally exceeds the capacity of an individual entry in this spool.
    let mut huge = frame();
    huge.published_at_mono_ns = count;
    huge.samples = vec![sample(); 10];
    rec.publish_frame(&huge);
    let ended = rec.stop().unwrap();
    assert!(ended.bytes <= 1024 && ended.dropped > 0);
    let all = rec.read(&page(id, 0, 8192)).unwrap();
    assert!(all.eof && all.data.ends_with(b"\n"));
    let path = temp.path().join("ring.jsonl");
    fs::write(&path, all.data).unwrap();
    let replay = Replay::open(path).unwrap();
    let mut lost = 0;
    let mut kept = 0;
    for l in replay.entries() {
        match l.event {
            RecordingEvent::Gap { dropped } => lost += dropped,
            RecordingEvent::Safeguard { .. } => kept += 1,
            _ => panic!("unexpected recording kind"),
        }
    }
    assert_eq!(lost, ended.dropped);
    assert_eq!(kept + lost, count + 1);
}

#[test]
fn quiet_recording_expires_and_rejects_bad_limits() {
    let temp = private_fixture();
    let rec = Recorder::new(temp.path().join("store")).unwrap();
    for options in [
        RecordStartParams {
            max_duration_secs: 0,
            max_bytes: 1024,
            version: RECORDING_VERSION_V1,
        },
        RecordStartParams {
            max_duration_secs: 86401,
            max_bytes: 1024,
            version: RECORDING_VERSION_V1,
        },
        RecordStartParams {
            max_duration_secs: 1,
            max_bytes: 1023,
            version: RECORDING_VERSION_V1,
        },
        RecordStartParams {
            max_duration_secs: 1,
            max_bytes: MAX_RECORD_BYTES + 1,
            version: RECORDING_VERSION_V1,
        },
        RecordStartParams {
            max_duration_secs: 1,
            max_bytes: 1024,
            version: 0,
        },
        RecordStartParams {
            max_duration_secs: 1,
            max_bytes: 1024,
            version: 3,
        },
    ] {
        assert!(rec.start(options).is_err());
    }
    let id = rec
        .start(RecordStartParams {
            max_duration_secs: 1,
            max_bytes: 1024,
            version: RECORDING_VERSION_V1,
        })
        .unwrap()
        .recording_id;
    let expires = Instant::now() + Duration::from_secs(5);
    while rec.status().unwrap().active {
        assert!(Instant::now() < expires);
        std::thread::sleep(Duration::from_millis(10));
    }
    let p = rec.read(&page(id, 0, 1)).unwrap();
    assert!(p.data.is_empty() && p.eof);
}

#[test]
fn bounds_versions_duplicate_fields_and_clocks_rejected() {
    let dir = private_fixture();
    let path = dir.path().join("bad.jsonl");
    assert!(Replay::open(dir.path()).is_err());
    let cases = [
        "{\"version\":1,\"at_mono_ns\":0,\"kind\":\"gap\",\"dropped\":1}",
        "{\"version\":1,\"version\":1,\"at_mono_ns\":0,\"kind\":\"gap\",\"dropped\":1}\n",
        "{\"version\":0,\"at_mono_ns\":0,\"kind\":\"gap\",\"dropped\":1}\n",
        "{\"version\":3,\"at_mono_ns\":0,\"kind\":\"gap\",\"dropped\":1}\n",
        "{\"version\":1,\"at_mono_ns\":0,\"kind\":\"gpu_observations\",\"observations\":{\"simulated\":true,\"devices\":[]}}\n",
        "{\"version\":1,\"at_mono_ns\":0,\"kind\":\"gap\",\"dropped\":1}\n{\"version\":2,\"at_mono_ns\":1,\"kind\":\"gap\",\"dropped\":1}\n",
        "{\"version\":2,\"at_mono_ns\":0,\"kind\":\"gap\",\"dropped\":1}\n{\"version\":1,\"at_mono_ns\":1,\"kind\":\"gap\",\"dropped\":1}\n",
        "{\"version\":2,\"at_mono_ns\":0,\"kind\":\"gap\",\"dropped\":0}\n",
        "{\"version\":1,\"at_mono_ns\":3,\"kind\":\"gap\",\"dropped\":1}\n{\"version\":1,\"at_mono_ns\":2,\"kind\":\"gap\",\"dropped\":1}\n",
    ];
    for s in cases {
        fs::write(&path, s).unwrap();
        assert!(Replay::open(&path).is_err(), "{s}");
    }
    fs::write(&path, vec![b' '; 1024 * 1024 + 1]).unwrap();
    assert!(Replay::open(&path).is_err());
    File::create(&path)
        .unwrap()
        .set_len(MAX_RECORD_BYTES + 1)
        .unwrap();
    assert!(Replay::open(&path).is_err());
    #[cfg(target_os = "linux")]
    {
        let fifo = dir.path().join("fifo");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRUSR).unwrap();
        assert!(Replay::open(&fifo).is_err());
    }
}

#[test]
fn exports_and_local_replay_explicit_stale_are_read_only() {
    let mut fresh = frame();
    fresh.samples[0].key.device_id = "a\"\\\n".into();
    let original = fresh.clone();
    let json: TelemetryFrame = serde_json::from_str(&export_json(&fresh).unwrap()).unwrap();
    assert_eq!(json, original);
    let text = export_prometheus(&fresh);
    assert!(text.contains(r#"device="a\"\\\n""#));
    assert!(text
        .lines()
        .any(|l| l.starts_with("isg_telemetry_value{") && l.ends_with(" 0")));
    assert_eq!(fresh, original);
    let mut s = sample();
    s.stale = true;
    let line = event(
        5_000_100,
        RecordingEvent::Frame {
            bus_epoch: 1,
            frame_seq: 1,
            samples: vec![RecordedSample {
                sample: s,
                ttl_ms: 10,
            }],
        },
    );
    let dir = private_fixture();
    let path = dir.path().join("stale.jsonl");
    fs::write(
        &path,
        format!("{}\n", serde_json::to_string(&line).unwrap()),
    )
    .unwrap();
    let stale = Replay::open(path).unwrap().frame_at(0).unwrap();
    assert!(stale.samples[0].stale);
    let text = export_prometheus(&stale);
    assert!(text
        .lines()
        .any(|l| l.starts_with("isg_telemetry_fresh{") && l.ends_with(" 0")));
    assert!(!text.lines().any(|l| l.starts_with("isg_telemetry_value{")));
}

#[test]
fn failed_disk_finalization_leaves_previous_capture_and_next_session_usable() {
    let temp = private_fixture();
    let path = temp.path().join("store");
    let rec = Recorder::new(path.clone()).unwrap();
    let first = rec
        .start(RecordStartParams::default())
        .unwrap()
        .recording_id;
    rec.publish(guard(100));
    rec.stop().unwrap();
    let second = rec
        .start(RecordStartParams::default())
        .unwrap()
        .recording_id;
    // A directory at the destination makes the atomic completed-file rename fail.
    let obstruction = path.join(format!("capture-{second}.jsonl"));
    fs::create_dir(&obstruction).unwrap();
    rec.publish(guard(200));
    assert_eq!(rec.stop().unwrap_err().kind, ErrorKind::Io);
    assert!(rec.read(&page(second, 0, 512)).is_err());
    assert!(rec
        .read(&page(first, 0, 512))
        .unwrap()
        .data
        .ends_with(b"\n"));
    fs::remove_dir(obstruction).unwrap();
    let recovered = rec.start(RecordStartParams::default()).unwrap();
    rec.publish(guard(300));
    assert_eq!(rec.stop().unwrap().recording_id, recovered.recording_id);
}

#[cfg(target_os = "linux")]
#[test]
fn private_files_reject_symlinks_and_writable_ancestors() {
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    let temp = private_fixture();
    let dir = temp.path().join("private");
    let rec = Recorder::new(dir.clone()).unwrap();
    let id = rec
        .start(RecordStartParams::default())
        .unwrap()
        .recording_id;
    rec.publish(guard(1));
    rec.stop().unwrap();
    let completed = dir.join(format!("capture-{id}.jsonl"));
    assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&completed).unwrap().mode() & 0o777, 0o600);
    let original = temp.path().join("operator.jsonl");
    fs::rename(&completed, &original).unwrap();
    symlink(&original, &completed).unwrap();
    assert!(rec.read(&page(id, 0, 8192)).is_err());
    drop(rec);
    assert!(Recorder::new(dir).is_err());
    let writable = temp.path().join("public");
    fs::create_dir(&writable).unwrap();
    fs::set_permissions(&writable, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(Recorder::new(writable.join("store")).is_err());
    assert!(!writable.join("store").exists());
}

fn v2_observations(power_w: f64, at_ns: u64) -> GpuObservations {
    let nv_bdf = "0000:01:00.0";
    let nv_uuid = "GPU-sim-01";
    let amd_bdf = "0000:7e:00.0";
    GpuObservations {
        simulated: true,
        devices: vec![
            GpuObservation {
                binding: GpuBinding {
                    bdf: nv_bdf.parse().unwrap(),
                    uuid: Some(nv_uuid.into()),
                    generation: 1,
                    vendor: GpuVendor::Nvidia,
                },
                provider: "sim.nvml".into(),
                readings: vec![Reading {
                    key: StreamKey {
                        provider: "sim.nvml".into(),
                        device_id: nv_uuid.into(),
                        channel_id: "gpu".into(),
                        metric: "power_draw".into(),
                        unit: "W".into(),
                    },
                    bus_epoch: 1,
                    provider_epoch: "sim-1".into(),
                    sample_seq: Some(1),
                    value: Some(power_w),
                    collected_at_mono_ns: Some(at_ns),
                    time_basis: TimeBasis::DirectRead,
                    status: SampleStatus::Ok,
                    ttl_ns: 2_000_000_000,
                }],
            },
            GpuObservation {
                binding: GpuBinding {
                    bdf: amd_bdf.parse().unwrap(),
                    uuid: Some("SIM-AMD-7E00".into()),
                    generation: 2,
                    vendor: GpuVendor::Amd,
                },
                provider: "sim-amdgpu".into(),
                readings: vec![Reading {
                    key: StreamKey {
                        provider: "sim-amdgpu".into(),
                        device_id: amd_bdf.into(),
                        channel_id: "fan0".into(),
                        metric: "speed".into(),
                        unit: "RPM".into(),
                    },
                    bus_epoch: 1,
                    provider_epoch: "sim-amd-1".into(),
                    sample_seq: None,
                    value: None,
                    collected_at_mono_ns: None,
                    time_basis: TimeBasis::Unknown,
                    status: SampleStatus::Unsupported,
                    ttl_ns: 2_000_000_000,
                }],
            },
        ],
    }
}

fn hw_vram_stress(
    run_id: u64,
    completed_work: u64,
    reason: Option<TerminationReason>,
) -> StressStatus {
    let bytes = StressWorkload::Vram.bytes_for_work(completed_work).unwrap();
    let sample = BandwidthSample {
        bytes,
        elapsed_ns: 1_000_000,
        time_basis: BandwidthTimeBasis::DeviceTimestamp,
    };
    StressStatus {
        run_id,
        binding: GpuBinding {
            bdf: "0000:01:00.0".parse().unwrap(),
            uuid: Some("GPU-hw-01".into()),
            generation: 1,
            vendor: GpuVendor::Nvidia,
        },
        simulated: false,
        workload: StressWorkload::Vram,
        expected_min_work: 65_536,
        completed_work,
        data_errors: 0,
        termination_reason: reason,
        vram_gib_s: sample.rate(StressWorkload::Vram),
        interconnect_gb_s: None,
        backend: Some(ComputeBackend::VulkanHardware),
        measurement: Some(sample),
    }
}

fn sim_interconnect_stress(
    run_id: u64,
    completed_work: u64,
    reason: Option<TerminationReason>,
) -> StressStatus {
    StressStatus {
        run_id,
        binding: GpuBinding {
            bdf: "0000:7e:00.0".parse().unwrap(),
            uuid: Some("SIM-AMD-7E00".into()),
            generation: 2,
            vendor: GpuVendor::Amd,
        },
        simulated: true,
        workload: StressWorkload::Interconnect,
        expected_min_work: 65_536,
        completed_work,
        data_errors: 0,
        termination_reason: reason,
        vram_gib_s: None,
        interconnect_gb_s: None,
        backend: Some(ComputeBackend::Simulator),
        measurement: None,
    }
}

#[test]
fn v1_recording_silently_ignores_v2_events_with_zero_drops() {
    let temp = private_fixture();
    let store = temp.path().join("store");
    let rec = Recorder::new(store).unwrap();
    assert_eq!(rec.status().unwrap().version, None);
    assert!(rec.active_session().is_none());
    assert!(!rec.is_recording_v2());

    let started = rec.start(RecordStartParams::default()).unwrap();
    assert_eq!(started.version, None);
    assert_eq!(
        rec.active_session(),
        Some((started.recording_id, RECORDING_VERSION_V1))
    );
    assert!(!rec.is_recording_v2());

    rec.publish_frame(&frame());
    rec.publish_event(
        6_000_000,
        RecordingEvent::GpuObservations {
            observations: Box::new(v2_observations(0.0, 6_000_000)),
        },
    );
    rec.publish_event(
        7_000_000,
        RecordingEvent::StressStatus {
            status: Box::new(sim_interconnect_stress(11, 1024, None)),
        },
    );
    // Explicitly stamped v2 lines with v2 events must also be ignored silently during v1.
    rec.publish(RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 8_000_000,
        event: RecordingEvent::GpuObservations {
            observations: Box::new(v2_observations(15.0, 8_000_000)),
        },
    });
    rec.publish(guard(9_000_000));

    let stopped = rec.stop().unwrap();
    assert_eq!(stopped.version, None);
    assert_eq!(stopped.dropped, 0);
    assert!(rec.active_session().is_none());

    let page_data = rec.read(&page(started.recording_id, 0, 8192)).unwrap();
    assert!(page_data.eof);
    let path = temp.path().join("v1.jsonl");
    fs::write(&path, page_data.data).unwrap();

    let replay = Replay::open(&path).unwrap();
    assert_eq!(replay.version(), RECORDING_VERSION_V1);
    assert_eq!(replay.entries().len(), 2);
    assert!(replay
        .entries()
        .iter()
        .all(|line| line.version == RECORDING_VERSION_V1));
    assert!(replay.observations_at(u64::MAX).is_none());
    assert!(replay.stress_runs_at(u64::MAX).is_empty());
    assert!(replay.stress_event_positions().is_empty());
    assert!(replay.stress_event_timestamps().is_empty());
}

#[test]
fn v2_recording_recovery_and_replay_queries_handle_observations_stress_and_gaps() {
    let temp = private_fixture();
    let store = temp.path().join("store");
    let rec = Recorder::new(store.clone()).unwrap();

    let started = rec
        .start(RecordStartParams {
            version: RECORDING_VERSION_V2,
            ..RecordStartParams::default()
        })
        .unwrap();
    assert_eq!(started.version, Some(RECORDING_VERSION_V2));
    assert_eq!(
        rec.active_session(),
        Some((started.recording_id, RECORDING_VERSION_V2))
    );
    assert!(rec.is_recording_v2());

    let mut f1 = frame();
    f1.published_at_mono_ns = 10_000_000;
    rec.publish_frame(&f1);
    // Legacy v1 Safeguard line passed to publish() is upgraded seamlessly to v2.
    rec.publish(guard(11_000_000));
    let obs1 = v2_observations(0.0, 12_000_000);
    rec.publish_event(
        12_000_000,
        RecordingEvent::GpuObservations {
            observations: Box::new(obs1.clone()),
        },
    );
    let run_a_prog = hw_vram_stress(42, 32_768, None);
    rec.publish_event(
        13_000_000,
        RecordingEvent::StressStatus {
            status: Box::new(run_a_prog),
        },
    );
    let run_b_prog = sim_interconnect_stress(u64::MAX, 16_384, None);
    rec.publish_event(
        14_000_000,
        RecordingEvent::StressStatus {
            status: Box::new(run_b_prog.clone()),
        },
    );
    let run_a_done = hw_vram_stress(42, 65_536, Some(TerminationReason::Completed));
    rec.publish_event(
        15_000_000,
        RecordingEvent::StressStatus {
            status: Box::new(run_a_done.clone()),
        },
    );
    rec.publish_event(16_000_000, RecordingEvent::Gap { dropped: 3 });
    let obs2 = v2_observations(125.0, 18_000_000);
    rec.publish_event(
        18_000_000,
        RecordingEvent::GpuObservations {
            observations: Box::new(obs2.clone()),
        },
    );
    let run_b_cancelled =
        sim_interconnect_stress(u64::MAX, 32_768, Some(TerminationReason::Cancelled));
    rec.publish_event(
        19_000_000,
        RecordingEvent::StressStatus {
            status: Box::new(run_b_cancelled.clone()),
        },
    );

    let stopped = rec.stop().unwrap();
    assert!(!stopped.active);
    assert_eq!(stopped.version, Some(RECORDING_VERSION_V2));
    assert_eq!(stopped.dropped, 3);
    assert!(rec.active_session().is_none());
    assert!(!rec.is_recording_v2());

    // Restart recovery preserves version: Some(2) and dropped count.
    drop(rec);
    let rec = Recorder::new(store).unwrap();
    let recovered = rec.status().unwrap();
    assert_eq!(recovered.recording_id, started.recording_id);
    assert_eq!(recovered.version, Some(RECORDING_VERSION_V2));
    assert_eq!(recovered.dropped, 3);

    // Download via paged reads.
    let path = temp.path().join("v2.jsonl");
    let mut out = File::create(&path).unwrap();
    let mut offset = 0;
    loop {
        let p = rec.read(&page(started.recording_id, offset, 256)).unwrap();
        out.write_all(&p.data).unwrap();
        offset = p.next_offset;
        if p.eof {
            break;
        }
    }
    drop(out);

    let replay = Replay::open(&path).unwrap();
    assert_eq!(replay.version(), RECORDING_VERSION_V2);
    assert_eq!(replay.start_mono_ns(), Some(10_000_000));
    assert_eq!(replay.duration_ns(), 9_000_000);
    assert_eq!(replay.cursor_mono_ns(2_000_000), Some(12_000_000));
    assert_eq!(replay.cursor_mono_ns(u64::MAX), Some(19_000_000));
    assert!(replay
        .entries()
        .iter()
        .all(|line| line.version == RECORDING_VERSION_V2));
    assert_eq!(
        replay.stress_event_timestamps(),
        vec![13_000_000, 14_000_000, 15_000_000, 19_000_000]
    );
    assert_eq!(
        replay.stress_event_positions(),
        vec![3_000_000, 4_000_000, 5_000_000, 9_000_000]
    );

    // Before first observation / stress event.
    assert!(replay.observations_at(1_000_000).is_none());
    assert!(replay.stress_runs_at(2_000_000).is_empty());

    // First observation visible at t=12_000_000 (pos 2_000_000).
    let at_obs1 = replay.observations_at(2_000_000).unwrap();
    assert_eq!(at_obs1.captured_at_mono_ns, 12_000_000);
    assert_eq!(at_obs1.observations, obs1);

    // At t=15_000_000 (pos 5_000_000), run A is Completed, run B is in-progress, no gap yet.
    let runs_before_gap = replay.stress_runs_at(5_000_000);
    assert_eq!(runs_before_gap.len(), 2);
    assert_eq!(runs_before_gap[0].status, run_a_done);
    assert_eq!(runs_before_gap[0].at_mono_ns, 15_000_000);
    assert_eq!(runs_before_gap[0].position_ns, 5_000_000);
    assert!(!runs_before_gap[0].gap_after);
    assert_eq!(runs_before_gap[1].status, run_b_prog);
    assert_eq!(runs_before_gap[1].at_mono_ns, 14_000_000);
    assert_eq!(runs_before_gap[1].position_ns, 4_000_000);
    assert!(!runs_before_gap[1].gap_after);

    // At t=16_000_000 (pos 6_000_000), Gap invalidates frame and observations;
    // terminal run A persists with gap_after=false, non-terminal run B sets gap_after=true.
    assert!(replay.frame_at(6_000_000).is_none());
    assert!(replay.observations_at(6_000_000).is_none());
    let runs_at_gap = replay.stress_runs_at(6_000_000);
    assert_eq!(runs_at_gap.len(), 2);
    assert_eq!(runs_at_gap[0].status, run_a_done);
    assert!(runs_at_gap[0].status.passed());
    assert!(!runs_at_gap[0].gap_after);
    assert_eq!(runs_at_gap[1].status, run_b_prog);
    assert!(runs_at_gap[1].gap_after);

    // At t=18_000_000 (pos 8_000_000), second observation recovers; run B still gap_after=true.
    let at_obs2 = replay.observations_at(8_000_000).unwrap();
    assert_eq!(at_obs2.captured_at_mono_ns, 18_000_000);
    assert_eq!(at_obs2.observations, obs2);
    assert!(replay.stress_runs_at(8_000_000)[1].gap_after);

    // At end (pos u64::MAX), run B has post-gap Cancelled status with gap_after=false.
    let runs_end = replay.stress_runs_at(u64::MAX);
    assert_eq!(runs_end.len(), 2);
    assert_eq!(runs_end[0].status, run_a_done);
    assert!(!runs_end[0].gap_after);
    assert_eq!(runs_end[1].status, run_b_cancelled);
    assert!(!runs_end[1].status.passed());
    assert!(!runs_end[1].gap_after);
}

#[test]
fn v2_ring_buffer_rotation_emits_v2_gaps_and_recovers_as_v2() {
    let temp = private_fixture();
    let store = temp.path().join("store");
    let rec = Recorder::new(store.clone()).unwrap();
    let started = rec
        .start(RecordStartParams {
            max_duration_secs: 60,
            max_bytes: 1024,
            version: RECORDING_VERSION_V2,
        })
        .unwrap();
    assert_eq!(started.version, Some(RECORDING_VERSION_V2));

    let count = 1200u64;
    for i in 0..count {
        rec.publish_event(
            i,
            RecordingEvent::Safeguard {
                device: "0000:01:00.0".parse().unwrap(),
                connector: "c1".into(),
                ceiling_mw: Some(100_000),
            },
        );
    }
    // Oversize v2 observations line exceeds this 1024-byte spool capacity and drops cleanly.
    let mut huge_obs = v2_observations(55.0, count);
    for idx in 1..10 {
        let mut r = huge_obs.devices[0].readings[0].clone();
        r.key.channel_id = format!("rail-{idx}");
        huge_obs.devices[0].readings.push(r);
    }
    rec.publish_event(
        count,
        RecordingEvent::GpuObservations {
            observations: Box::new(huge_obs),
        },
    );
    let ended = rec.stop().unwrap();
    assert_eq!(ended.version, Some(RECORDING_VERSION_V2));
    assert!(ended.bytes <= 1024 && ended.dropped > 0);

    // Recovery after rotation still detects v2.
    drop(rec);
    let rec = Recorder::new(store).unwrap();
    assert_eq!(rec.status().unwrap().version, Some(RECORDING_VERSION_V2));

    let all = rec.read(&page(started.recording_id, 0, 8192)).unwrap();
    assert!(all.eof && all.data.ends_with(b"\n"));
    let path = temp.path().join("ring-v2.jsonl");
    fs::write(&path, all.data).unwrap();

    let replay = Replay::open(&path).unwrap();
    assert_eq!(replay.version(), RECORDING_VERSION_V2);
    let mut lost = 0;
    let mut kept = 0;
    for line in replay.entries() {
        assert_eq!(line.version, RECORDING_VERSION_V2);
        match line.event {
            RecordingEvent::Gap { dropped } => lost += dropped,
            RecordingEvent::Safeguard { .. } => kept += 1,
            _ => panic!("unexpected event kind in rotated v2 spool"),
        }
    }
    assert_eq!(lost, ended.dropped);
    assert_eq!(kept + lost, count + 1);
}

#[test]
fn replay_rejects_invalid_v2_observations_and_forged_stress_status() {
    let dir = private_fixture();
    let path = dir.path().join("bad-v2.jsonl");

    // 1. Cross-device reading in GpuObservations.
    let mut bad_obs = v2_observations(10.0, 100);
    bad_obs.devices[0].readings[0].key.device_id = "0000:7e:00.0".into();
    let bad_obs_line = format!(
        "{}\n",
        serde_json::to_string(&RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 100,
            event: RecordingEvent::GpuObservations {
                observations: Box::new(bad_obs),
            },
        })
        .unwrap()
    );
    fs::write(&path, bad_obs_line).unwrap();
    assert!(Replay::open(&path).is_err());

    // 2. Oversize provider name (> 256 bytes) in GpuObservations.
    let mut long_provider = v2_observations(10.0, 100);
    long_provider.devices[0].provider = "p".repeat(257);
    let long_provider_line = format!(
        "{}\n",
        serde_json::to_string(&RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 100,
            event: RecordingEvent::GpuObservations {
                observations: Box::new(long_provider),
            },
        })
        .unwrap()
    );
    fs::write(&path, long_provider_line).unwrap();
    assert!(Replay::open(&path).is_err());

    // 3. Forged passed=true on incomplete StressStatus.
    let valid_stress = RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 100,
        event: RecordingEvent::StressStatus {
            status: Box::new(sim_interconnect_stress(7, 100, None)),
        },
    };
    let mut forged = serde_json::to_value(&valid_stress).unwrap();
    forged["status"]["passed"] = serde_json::json!(true);
    fs::write(&path, format!("{forged}\n")).unwrap();
    assert!(Replay::open(&path).is_err());

    // 4. StressStatus on version 1 line.
    let mut v1_stress = serde_json::to_value(&valid_stress).unwrap();
    v1_stress["version"] = serde_json::json!(1);
    fs::write(&path, format!("{v1_stress}\n")).unwrap();
    assert!(Replay::open(&path).is_err());
}

#[test]
fn replay_handles_empty_file_and_same_timestamp_gap_ordering() {
    let dir = private_fixture();

    // Empty recording defaults cleanly to version 1 with empty queries.
    let empty = dir.path().join("empty.jsonl");
    fs::write(&empty, b"").unwrap();
    let replay = Replay::open(&empty).unwrap();
    assert_eq!(replay.version(), RECORDING_VERSION_V1);
    assert_eq!(replay.start_mono_ns(), None);
    assert_eq!(replay.duration_ns(), 0);
    assert_eq!(replay.cursor_mono_ns(0), None);
    assert!(replay.observations_at(0).is_none());
    assert!(replay.stress_runs_at(0).is_empty());
    assert!(replay.stress_event_positions().is_empty());
    assert!(replay.stress_event_timestamps().is_empty());

    // Same-timestamp ordering: [obs@100, stress_running@100, gap@100] invalidates obs and marks gap_after.
    let obs_then_gap = dir.path().join("obs-then-gap.jsonl");
    let lines = [
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 100,
            event: RecordingEvent::GpuObservations {
                observations: Box::new(v2_observations(12.0, 100)),
            },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 100,
            event: RecordingEvent::StressStatus {
                status: Box::new(sim_interconnect_stress(9, 100, None)),
            },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 100,
            event: RecordingEvent::Gap { dropped: 1 },
        },
    ];
    let mut raw = String::new();
    for line in &lines {
        raw.push_str(&serde_json::to_string(line).unwrap());
        raw.push('\n');
    }
    fs::write(&obs_then_gap, raw).unwrap();
    let replay = Replay::open(&obs_then_gap).unwrap();
    assert_eq!(replay.version(), RECORDING_VERSION_V2);
    assert!(replay.observations_at(0).is_none());
    let runs = replay.stress_runs_at(0);
    assert_eq!(runs.len(), 1);
    assert!(runs[0].gap_after);

    // Reverse same-timestamp ordering: [gap@100, obs@100, stress_running@100] keeps obs and gap_after=false.
    let gap_then_obs = dir.path().join("gap-then-obs.jsonl");
    let rev = [&lines[2], &lines[0], &lines[1]];
    let mut raw = String::new();
    for line in rev {
        raw.push_str(&serde_json::to_string(line).unwrap());
        raw.push('\n');
    }
    fs::write(&gap_then_obs, raw).unwrap();
    let replay = Replay::open(&gap_then_obs).unwrap();
    assert!(replay.observations_at(0).is_some());
    let runs = replay.stress_runs_at(0);
    assert_eq!(runs.len(), 1);
    assert!(!runs[0].gap_after);
}

fn hw_interconnect_stress(
    run_id: u64,
    completed_work: u64,
    reason: Option<TerminationReason>,
) -> StressStatus {
    let bytes = StressWorkload::Interconnect
        .bytes_for_work(completed_work)
        .unwrap();
    let sample = BandwidthSample {
        bytes,
        elapsed_ns: 2_000_000,
        time_basis: BandwidthTimeBasis::HostRoundTrip,
    };
    StressStatus {
        run_id,
        binding: GpuBinding {
            bdf: "0000:7e:00.0".parse().unwrap(),
            uuid: Some("AMD-hw-7E00".into()),
            generation: 2,
            vendor: GpuVendor::Amd,
        },
        simulated: false,
        workload: StressWorkload::Interconnect,
        expected_min_work: 65_536,
        completed_work,
        data_errors: 0,
        termination_reason: reason,
        vram_gib_s: None,
        interconnect_gb_s: sample.rate(StressWorkload::Interconnect),
        backend: Some(ComputeBackend::VulkanHardware),
        measurement: Some(sample),
    }
}

#[test]
fn reading_is_fresh_matches_sample_ttl_boundary_and_rejects_non_ok_or_future() {
    let mut r = Reading {
        key: StreamKey {
            provider: "amdgpu-sysfs".into(),
            device_id: "0000:7e:00.0".into(),
            channel_id: "gpu".into(),
            metric: "gpu_utilization".into(),
            unit: "%".into(),
        },
        bus_epoch: 1,
        provider_epoch: "1".into(),
        sample_seq: Some(1),
        value: Some(0.0),
        collected_at_mono_ns: Some(1_000),
        time_basis: TimeBasis::DirectRead,
        status: SampleStatus::Ok,
        ttl_ns: 500,
    };

    // Fresh across [collected, collected + ttl_ns), including genuine 0.0 and sample_seq: None.
    assert!(reading_is_fresh(&r, 1_000));
    assert!(reading_is_fresh(&r, 1_499));
    assert!(!reading_is_fresh(&r, 1_500));
    assert!(!reading_is_fresh(&r, 2_000));
    // Future collection timestamp is rejected.
    assert!(!reading_is_fresh(&r, 999));

    // DRM-style readings with sample_seq: None remain fresh when timed and Ok.
    let mut drm = r.clone();
    drm.sample_seq = None;
    assert!(reading_is_fresh(&drm, 1_200));

    // Near u64::MAX arithmetic stays overflow-free.
    let mut max_edge = r.clone();
    max_edge.collected_at_mono_ns = Some(u64::MAX - 1);
    max_edge.ttl_ns = 2;
    assert!(reading_is_fresh(&max_edge, u64::MAX));
    max_edge.ttl_ns = 1;
    assert!(!reading_is_fresh(&max_edge, u64::MAX));

    // Zero TTL, missing collection time, unknown time basis, and non-finite/missing values fail closed.
    let mut zero_ttl = r.clone();
    zero_ttl.ttl_ns = 0;
    assert!(!reading_is_fresh(&zero_ttl, 1_000));

    let mut no_time = r.clone();
    no_time.collected_at_mono_ns = None;
    assert!(!reading_is_fresh(&no_time, 1_000));

    let mut unknown_basis = r.clone();
    unknown_basis.time_basis = TimeBasis::Unknown;
    assert!(!reading_is_fresh(&unknown_basis, 1_000));

    for bad_value in [
        None,
        Some(f64::NAN),
        Some(f64::INFINITY),
        Some(f64::NEG_INFINITY),
    ] {
        let mut bad = r.clone();
        bad.value = bad_value;
        assert!(!reading_is_fresh(&bad, 1_000));
    }

    // Every non-Ok status fails closed even when value and timestamp are populated.
    for status in [
        SampleStatus::Pending,
        SampleStatus::Timeout,
        SampleStatus::Unavailable,
        SampleStatus::Unsupported,
        SampleStatus::PermissionDenied,
        SampleStatus::UnknownTime,
    ] {
        r.status = status;
        assert!(!reading_is_fresh(&r, 1_000), "{status:?}");
    }
}

#[test]
fn replay_summary_gap_positions_and_observations_freshness_at() {
    let dir = private_fixture();

    // Empty recording returns zeroed summary and empty gap positions.
    let empty_path = dir.path().join("empty-summary.jsonl");
    fs::write(&empty_path, b"").unwrap();
    let empty = Replay::open(&empty_path).unwrap();
    assert!(empty.gap_positions().is_empty());
    assert_eq!(
        empty.summary(),
        ReplaySummary {
            version: RECORDING_VERSION_V1,
            entry_count: 0,
            duration_ns: 0,
            frame_count: 0,
            observation_count: 0,
            stress_event_count: 0,
            gap_count: 0,
            safeguard_count: 0,
            scanner_count: 0,
            devices: Vec::new(),
        }
    );
    assert!(empty.observations_freshness_at(0).is_none());

    // Build a rich v2 capture covering all 6 event variants, 2 gaps, and duplicate device bindings.
    let scanner = RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 11_000_000,
        event: RecordingEvent::Scanner {
            progress: Box::new(ScanProgress {
                device: "0000:01:00.0".parse().unwrap(),
                job_id: Some(1),
                phase: ScanPhase::Probe,
                limits: ScanLimits::default(),
                anchor: Some(0),
                voltage_mv: Some(950),
                frequency_mhz: Some(2100),
                quantum_mhz: Some(15),
                anchors: Vec::new(),
                confidence_pct: Some(50),
                restored: false,
                reason: None,
                curve: None,
            }),
        },
    };
    let obs_initial = v2_observations(0.0, 12_000_000);
    let stress_nv = hw_vram_stress(10, 65_536, Some(TerminationReason::Completed));
    let stress_amd = hw_interconnect_stress(11, 65_536, Some(TerminationReason::Completed));
    // Observation with a future collection timestamp relative to the recording line clock.
    let mut future_obs = v2_observations(42.0, 4_000_000_000);
    future_obs.devices[0].readings[0].collected_at_mono_ns = Some(5_000_000_000);

    let lines = [
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 10_000_000,
            event: RecordingEvent::Frame {
                bus_epoch: 1,
                frame_seq: 1,
                samples: vec![RecordedSample {
                    sample: sample(),
                    ttl_ms: 10,
                }],
            },
        },
        scanner,
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 12_000_000,
            event: RecordingEvent::GpuObservations {
                observations: Box::new(obs_initial.clone()),
            },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 13_000_000,
            event: RecordingEvent::StressStatus {
                status: Box::new(stress_nv.clone()),
            },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 2_012_000_000,
            event: RecordingEvent::Safeguard {
                device: "0000:01:00.0".parse().unwrap(),
                connector: "c1".into(),
                ceiling_mw: Some(200_000),
            },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 2_100_000_000,
            event: RecordingEvent::Gap { dropped: 4 },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 2_200_000_000,
            event: RecordingEvent::GpuObservations {
                observations: Box::new(future_obs),
            },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 2_300_000_000,
            event: RecordingEvent::StressStatus {
                status: Box::new(stress_amd.clone()),
            },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 2_400_000_000,
            event: RecordingEvent::Gap { dropped: 1 },
        },
    ];

    let v2_path = dir.path().join("summary-v2.jsonl");
    let mut raw = String::new();
    for line in &lines {
        raw.push_str(&serde_json::to_string(line).unwrap());
        raw.push('\n');
    }
    fs::write(&v2_path, raw).unwrap();
    let replay = Replay::open(&v2_path).unwrap();

    // Gap positions are relative to start_mono_ns (10_000_000) in file order.
    assert_eq!(
        replay.gap_positions(),
        vec![2_100_000_000 - 10_000_000, 2_400_000_000 - 10_000_000]
    );

    // Summary counts every variant and deduplicates/sorts observed GPU bindings.
    let mut expected_devices = vec![
        obs_initial.devices[0].binding.clone(),
        obs_initial.devices[1].binding.clone(),
        stress_nv.binding.clone(),
        stress_amd.binding.clone(),
    ];
    expected_devices.sort();
    expected_devices.dedup();
    let summary = replay.summary();
    assert_eq!(
        summary,
        ReplaySummary {
            version: RECORDING_VERSION_V2,
            entry_count: 9,
            duration_ns: 2_400_000_000 - 10_000_000,
            frame_count: 1,
            observation_count: 2,
            stress_event_count: 2,
            gap_count: 2,
            safeguard_count: 1,
            scanner_count: 1,
            devices: expected_devices,
        }
    );

    // At 1 ns before TTL expiry (collected=12_000_000, ttl=2_000_000_000 -> cursor=2_011_999_999):
    // reading stays Ok.
    let fresh_pos = 2_011_999_999 - 10_000_000;
    let fresh_obs = replay.observations_freshness_at(fresh_pos).unwrap();
    assert_eq!(
        fresh_obs.observations.devices[0].readings[0].status,
        SampleStatus::Ok
    );
    assert_eq!(
        fresh_obs.observations.devices[0].readings[0].value,
        Some(0.0)
    );
    assert_eq!(
        fresh_obs.observations.devices[1].readings[0].status,
        SampleStatus::Unsupported
    );

    // At exact TTL expiry (cursor=2_012_000_000): raw observations_at remains backward-compatible
    // (still Ok), while observations_freshness_at downgrades expired Ok -> Unavailable while
    // keeping last value and passing protocol validation.
    let expired_pos = 2_012_000_000 - 10_000_000;
    let raw_obs = replay.observations_at(expired_pos).unwrap();
    assert_eq!(
        raw_obs.observations.devices[0].readings[0].status,
        SampleStatus::Ok
    );
    let evaluated = replay.observations_freshness_at(expired_pos).unwrap();
    assert!(evaluated.observations.validate().is_ok());
    assert_eq!(
        evaluated.observations.devices[0].readings[0].status,
        SampleStatus::Unavailable
    );
    assert_eq!(
        evaluated.observations.devices[0].readings[0].value,
        Some(0.0)
    );
    assert_eq!(
        evaluated.observations.devices[1].readings[0].status,
        SampleStatus::Unsupported
    );

    // Gap invalidates observations_freshness_at.
    assert!(replay
        .observations_freshness_at(2_100_000_000 - 10_000_000)
        .is_none());

    // Future collected_at_mono_ns relative to cursor downgrades Ok -> UnknownTime.
    let future_eval = replay
        .observations_freshness_at(2_250_000_000 - 10_000_000)
        .unwrap();
    assert!(future_eval.observations.validate().is_ok());
    assert_eq!(
        future_eval.observations.devices[0].readings[0].status,
        SampleStatus::UnknownTime
    );
    assert_eq!(
        future_eval.observations.devices[0].readings[0].value,
        Some(42.0)
    );
}

#[test]
fn v2_export_handles_amd_only_and_mixed_captures_preserving_zero_freshness_and_bandwidth_units() {
    let dir = private_fixture();

    // 1. V1 export_json and export_prometheus stay byte-identical.
    let v1_frame = frame();
    let v1_json = export_json(&v1_frame).unwrap();
    assert_eq!(v1_json, serde_json::to_string(&v1_frame).unwrap());
    let v1_prom = export_prometheus(&v1_frame);
    assert_eq!(
        v1_prom,
        "# TYPE isg_telemetry_fresh gauge\n\
         isg_telemetry_fresh{provider=\"external\",device=\"bench\",channel=\"p1\",metric=\"current\",unit=\"A\"} 1\n\
         # TYPE isg_telemetry_value gauge\n\
         isg_telemetry_value{provider=\"external\",device=\"bench\",channel=\"p1\",metric=\"current\",unit=\"A\"} 0\n"
    );

    // 2. AMD-only v2 recording (0 Frame events): frame_at() is None, observations + Interconnect stress exist.
    let amd_binding = GpuBinding {
        bdf: "0000:7e:00.0".parse().unwrap(),
        uuid: Some("AMD-hw-7E00".into()),
        generation: 2,
        vendor: GpuVendor::Amd,
    };
    let amd_obs = GpuObservations {
        simulated: false,
        devices: vec![GpuObservation {
            binding: amd_binding.clone(),
            provider: "amdgpu-sysfs".into(),
            readings: vec![
                Reading {
                    key: StreamKey {
                        provider: "amdgpu-sysfs".into(),
                        device_id: "0000:7e:00.0".into(),
                        channel_id: "gpu".into(),
                        metric: "gpu_utilization".into(),
                        unit: "%".into(),
                    },
                    bus_epoch: 1,
                    provider_epoch: "2".into(),
                    sample_seq: Some(1),
                    value: Some(0.0),
                    collected_at_mono_ns: Some(10_000_000),
                    time_basis: TimeBasis::DirectRead,
                    status: SampleStatus::Ok,
                    ttl_ns: 1_000_000_000,
                },
                Reading {
                    key: StreamKey {
                        provider: "amdgpu-sysfs".into(),
                        device_id: "0000:7e:00.0".into(),
                        channel_id: "c\"\\\n".into(),
                        metric: "edge_temp".into(),
                        unit: "C".into(),
                    },
                    bus_epoch: 1,
                    provider_epoch: "2".into(),
                    sample_seq: Some(2),
                    value: Some(42.5),
                    collected_at_mono_ns: Some(10_000_000),
                    time_basis: TimeBasis::DirectRead,
                    status: SampleStatus::Ok,
                    ttl_ns: 1_000_000_000,
                },
                Reading {
                    key: StreamKey {
                        provider: "drm-sysfs".into(),
                        device_id: "0000:7e:00.0".into(),
                        channel_id: "card0-DP-1".into(),
                        metric: "connector_connected".into(),
                        unit: "bool".into(),
                    },
                    bus_epoch: 1,
                    provider_epoch: "2".into(),
                    sample_seq: None,
                    value: Some(1.0),
                    collected_at_mono_ns: Some(10_000_000),
                    time_basis: TimeBasis::DirectRead,
                    status: SampleStatus::Ok,
                    ttl_ns: 1_000_000_000,
                },
                Reading {
                    key: StreamKey {
                        provider: "amdgpu-sysfs".into(),
                        device_id: "0000:7e:00.0".into(),
                        channel_id: "fan0".into(),
                        metric: "speed".into(),
                        unit: "RPM".into(),
                    },
                    bus_epoch: 1,
                    provider_epoch: "2".into(),
                    sample_seq: None,
                    value: None,
                    collected_at_mono_ns: None,
                    time_basis: TimeBasis::Unknown,
                    status: SampleStatus::Unsupported,
                    ttl_ns: 1_000_000_000,
                },
            ],
        }],
    };
    let amd_stress = hw_interconnect_stress(99, 65_536, Some(TerminationReason::Completed));
    let amd_lines = [
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 10_000_000,
            event: RecordingEvent::GpuObservations {
                observations: Box::new(amd_obs),
            },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 20_000_000,
            event: RecordingEvent::StressStatus {
                status: Box::new(amd_stress.clone()),
            },
        },
        RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 1_010_000_000,
            event: RecordingEvent::Safeguard {
                device: "0000:7e:00.0".parse().unwrap(),
                connector: "c1".into(),
                ceiling_mw: None,
            },
        },
    ];
    let amd_path = dir.path().join("amd-only-v2.jsonl");
    let mut raw = String::new();
    for line in &amd_lines {
        raw.push_str(&serde_json::to_string(line).unwrap());
        raw.push('\n');
    }
    fs::write(&amd_path, raw).unwrap();
    let amd_replay = Replay::open(&amd_path).unwrap();

    // Fresh cursor (t = 20_000_000, pos = 10_000_000): frame is None.
    let fresh_pos = 10_000_000;
    assert!(amd_replay.frame_at(fresh_pos).is_none());
    let obs = amd_replay.observations_at(fresh_pos).unwrap();
    let runs = amd_replay.stress_runs_at(fresh_pos);
    let cursor = amd_replay.cursor_mono_ns(fresh_pos);
    let json_text = export_v2_json(None, Some(&obs), &runs, cursor).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(parsed["version"], 2);
    assert_eq!(parsed["cursor_mono_ns"], 20_000_000);
    assert!(parsed["frame"].is_null());
    assert_eq!(
        parsed["gpu_observations"]["captured_at_mono_ns"],
        10_000_000
    );
    assert_eq!(
        parsed["gpu_observations"]["evaluated_at_mono_ns"],
        20_000_000
    );
    let readings = parsed["gpu_observations"]["devices"][0]["readings"]
        .as_array()
        .unwrap();
    // Genuine 0.0 is preserved as JSON number 0.0 (not null) with fresh=true.
    assert_eq!(readings[0]["value"], serde_json::json!(0.0));
    assert_eq!(readings[0]["fresh"], true);
    // DRM reading with sample_seq: None is fresh=true.
    assert_eq!(readings[2]["sample_seq"], serde_json::Value::Null);
    assert_eq!(readings[2]["fresh"], true);
    // Unsupported reading preserves value: null and fresh: false.
    assert!(readings[3]["value"].is_null());
    assert_eq!(readings[3]["fresh"], false);
    // Stress run keeps interconnect_gb_s populated and vram_gib_s null.
    let stress_json = &parsed["stress_runs"][0]["status"];
    assert_eq!(stress_json["passed"], true);
    assert!(stress_json["vram_gib_s"].is_null());
    assert!(stress_json["interconnect_gb_s"]
        .as_f64()
        .is_some_and(|v| v > 0.0));

    // Prometheus on AMD-only capture at fresh cursor.
    let prom_fresh = export_v2_prometheus(None, Some(&obs), &runs, cursor);
    assert!(!prom_fresh.contains("isg_telemetry_"));
    assert!(prom_fresh.contains(r#"channel="c\"\\\n""#));
    assert!(prom_fresh.lines().any(|l| {
        l.starts_with("isg_gpu_observation_fresh{")
            && l.contains(r#"metric="gpu_utilization""#)
            && l.ends_with(" 1")
    }));
    assert!(prom_fresh.lines().any(|l| {
        l.starts_with("isg_gpu_observation_value{")
            && l.contains(r#"metric="gpu_utilization""#)
            && l.ends_with(" 0")
    }));
    assert!(prom_fresh.lines().any(|l| {
        l.starts_with("isg_gpu_observation_fresh{")
            && l.contains(r#"metric="speed""#)
            && l.contains(r#"status="unsupported""#)
            && l.ends_with(" 0")
    }));
    assert!(!prom_fresh.lines().any(|l| {
        l.starts_with("isg_gpu_observation_value{") && l.contains(r#"metric="speed""#)
    }));
    assert!(prom_fresh.contains("# TYPE isg_stress_interconnect_gb_s gauge\n"));
    assert!(!prom_fresh.contains("isg_stress_vram_gib_s"));

    // Expired cursor (t = 1_010_000_000, age == 1_000_000_000 == ttl_ns):
    // JSON marks fresh=false while keeping 0.0; Prometheus sets fresh=0 and emits NO value series.
    let exp_pos = 1_000_000_000;
    let exp_cursor = amd_replay.cursor_mono_ns(exp_pos);
    let exp_json: serde_json::Value =
        serde_json::from_str(&export_v2_json(None, Some(&obs), &runs, exp_cursor).unwrap())
            .unwrap();
    assert_eq!(
        exp_json["gpu_observations"]["devices"][0]["readings"][0]["fresh"],
        false
    );
    assert_eq!(
        exp_json["gpu_observations"]["devices"][0]["readings"][0]["value"],
        serde_json::json!(0.0)
    );
    let prom_exp = export_v2_prometheus(None, Some(&obs), &runs, exp_cursor);
    assert!(prom_exp
        .lines()
        .filter(|l| l.starts_with("isg_gpu_observation_fresh{"))
        .all(|l| l.ends_with(" 0")));
    assert!(!prom_exp
        .lines()
        .any(|l| l.starts_with("isg_gpu_observation_value{")));

    // 3. Mixed NVIDIA + AMD v2 export with BOTH Frame, GpuObservations, VRAM stress, and Interconnect stress.
    let mixed_obs = isg_protocol::RecordedObservations {
        captured_at_mono_ns: 12_000_000,
        observations: v2_observations(125.0, 12_000_000),
    };
    let nv_stress = hw_vram_stress(7, 65_536, Some(TerminationReason::Completed));
    let mixed_runs = vec![
        isg_protocol::ReplayedStressRun {
            at_mono_ns: 13_000_000,
            position_ns: 8_000_000,
            status: nv_stress,
            gap_after: false,
        },
        isg_protocol::ReplayedStressRun {
            at_mono_ns: 14_000_000,
            position_ns: 9_000_000,
            status: amd_stress,
            gap_after: false,
        },
    ];
    let mixed_cursor = Some(14_000_000);
    let mixed_json: serde_json::Value = serde_json::from_str(
        &export_v2_json(Some(&v1_frame), Some(&mixed_obs), &mixed_runs, mixed_cursor).unwrap(),
    )
    .unwrap();
    // v1_frame collected at 5_000_000 with ttl 10_000_000 -> fresh at 14_000_000.
    assert_eq!(mixed_json["frame"]["samples"][0]["stale"], false);
    assert_eq!(
        mixed_json["gpu_observations"]["devices"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(mixed_json["stress_runs"].as_array().unwrap().len(), 2);
    assert!(mixed_json["stress_runs"][0]["status"]["vram_gib_s"].is_f64());
    assert!(mixed_json["stress_runs"][0]["status"]["interconnect_gb_s"].is_null());
    assert!(mixed_json["stress_runs"][1]["status"]["vram_gib_s"].is_null());
    assert!(mixed_json["stress_runs"][1]["status"]["interconnect_gb_s"].is_f64());

    let mixed_prom =
        export_v2_prometheus(Some(&v1_frame), Some(&mixed_obs), &mixed_runs, mixed_cursor);
    assert!(mixed_prom.contains("# TYPE isg_telemetry_fresh gauge\n"));
    assert!(mixed_prom.contains("# TYPE isg_telemetry_value gauge\n"));
    assert!(mixed_prom.contains("# TYPE isg_gpu_observation_fresh gauge\n"));
    assert!(mixed_prom.contains("# TYPE isg_gpu_observation_value gauge\n"));
    assert!(mixed_prom.contains("# TYPE isg_stress_vram_gib_s gauge\n"));
    assert!(mixed_prom.contains("# TYPE isg_stress_interconnect_gb_s gauge\n"));
    // Strict workload/metric separation: VRAM run only in isg_stress_vram_gib_s, Interconnect only in isg_stress_interconnect_gb_s.
    let vram_series: Vec<&str> = mixed_prom
        .lines()
        .filter(|l| l.starts_with("isg_stress_vram_gib_s{"))
        .collect();
    assert_eq!(vram_series.len(), 1);
    assert!(vram_series[0].contains(r#"run_id="7""#));
    assert!(vram_series[0].contains(r#"workload="vram""#));
    let ic_series: Vec<&str> = mixed_prom
        .lines()
        .filter(|l| l.starts_with("isg_stress_interconnect_gb_s{"))
        .collect();
    assert_eq!(ic_series.len(), 1);
    assert!(ic_series[0].contains(r#"run_id="99""#));
    assert!(ic_series[0].contains(r#"workload="interconnect""#));

    // Every # TYPE header appears at most once in valid Prometheus exposition order.
    let type_headers: Vec<&str> = mixed_prom
        .lines()
        .filter(|l| l.starts_with("# TYPE "))
        .collect();
    let unique_headers: std::collections::BTreeSet<&str> = type_headers.iter().copied().collect();
    assert_eq!(type_headers.len(), unique_headers.len());

    // 4. All-empty v2 export works cleanly.
    let empty_json: serde_json::Value =
        serde_json::from_str(&export_v2_json(None, None, &[], None).unwrap()).unwrap();
    assert_eq!(empty_json["version"], 2);
    assert!(empty_json["frame"].is_null());
    assert!(empty_json["gpu_observations"].is_null());
    assert_eq!(empty_json["stress_runs"], serde_json::json!([]));
    assert!(export_v2_prometheus(None, None, &[], None).is_empty());
}
