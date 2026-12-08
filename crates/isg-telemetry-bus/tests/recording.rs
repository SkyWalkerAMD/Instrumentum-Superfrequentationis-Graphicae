use isg_protocol::{
    ErrorKind, RecordReadParams, RecordStartParams, RecordedSample, RecordingEvent, RecordingLine,
    Sample, SampleStatus, StreamKey, TelemetryFrame, TimeBasis,
};
use isg_telemetry_bus::{export_json, export_prometheus, Recorder, Replay, MAX_RECORD_BYTES};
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
        },
        RecordStartParams {
            max_duration_secs: 86401,
            max_bytes: 1024,
        },
        RecordStartParams {
            max_duration_secs: 1,
            max_bytes: 1023,
        },
        RecordStartParams {
            max_duration_secs: 1,
            max_bytes: MAX_RECORD_BYTES + 1,
        },
    ] {
        assert!(rec.start(options).is_err());
    }
    let id = rec
        .start(RecordStartParams {
            max_duration_secs: 1,
            max_bytes: 1024,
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
        "{\"version\":2,\"at_mono_ns\":0,\"kind\":\"gap\",\"dropped\":1}\n",
        "{\"version\":1,\"at_mono_ns\":3,\"kind\":\"gap\",\"dropped\":1}\n{\"version\":1,\"at_mono_ns\":2,\"kind\":\"gap\",\"dropped\":1}\n",
    ];
    for s in cases {
        fs::write(&path, s).unwrap();
        assert!(Replay::open(&path).is_err());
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
