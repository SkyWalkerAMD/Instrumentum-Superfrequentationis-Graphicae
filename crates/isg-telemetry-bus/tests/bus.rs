use isg_protocol::{ErrorKind, Reading, SampleStatus, StreamKey, TimeBasis};
use isg_telemetry_bus::{sample_is_fresh, TelemetryBus};

const MS: u64 = 1_000_000;

fn key() -> StreamKey {
    StreamKey {
        provider: "sim.hid-psu".into(),
        device_id: "psu-a".into(),
        channel_id: "c0.pin1".into(),
        metric: "current".into(),
        unit: "A".into(),
    }
}

fn read(key: &StreamKey, seq: u64, ms: u64, value: f64) -> Reading {
    Reading {
        key: key.clone(),
        bus_epoch: 1,
        provider_epoch: "session-a".into(),
        sample_seq: Some(seq),
        value: Some(value),
        collected_at_mono_ns: Some(ms * MS),
        time_basis: TimeBasis::SourceSample,
        status: SampleStatus::Ok,
        ttl_ns: 200 * MS,
    }
}

fn status(key: &StreamKey, result: SampleStatus) -> Reading {
    Reading {
        sample_seq: None,
        value: None,
        collected_at_mono_ns: None,
        time_basis: TimeBasis::Unknown,
        status: result,
        ..read(key, 1, 0, 0.0)
    }
}

#[test]
fn l1_expiry_on_use_without_a_new_frame_and_independent_equal_values() {
    let k = key();
    let mut bus = TelemetryBus::new(1);
    bus.ingest(read(&k, 1, 0, 20.0), 0).unwrap();
    let frame = bus.snapshot(100 * MS);
    assert!(sample_is_fresh(&frame.samples[0], 200 * MS - 1));
    assert!(!sample_is_fresh(&frame.samples[0], 200 * MS));
    assert!(bus.fresh_for_control(&k, 200 * MS).is_none());
    assert!(bus.snapshot(200 * MS).samples[0].stale);
    bus.ingest(read(&k, 2, 210, 20.0), 210 * MS).unwrap();
    let next = bus.snapshot(210 * MS);
    assert_eq!(next.frame_seq, 3);
    assert!(!next.samples[0].stale);
    assert_eq!(next.samples[0].sample_seq, Some(2));
    assert_eq!(bus.stats(&k).unwrap().count, 2);
    assert_eq!(frame.samples[0].collected_at_mono_ns, Some(0));
}

#[test]
fn l2_failed_attempt_cached_reply_and_genuine_zero() {
    let k = key();
    let mut bus = TelemetryBus::new(1);
    let first = read(&k, 1, 0, 40.0);
    bus.ingest(first.clone(), 0).unwrap();
    bus.ingest(status(&k, SampleStatus::Timeout), 40 * MS)
        .unwrap();
    bus.ingest(first.clone(), 60 * MS).unwrap();
    for _ in 0..10 {
        let row = &bus.snapshot(60 * MS).samples[0];
        assert!(row.stale);
        assert_eq!(
            (
                row.value,
                row.collected_at_mono_ns,
                row.last_attempt_mono_ns
            ),
            (Some(40.0), Some(0), Some(40 * MS))
        );
        assert_eq!(row.last_status, SampleStatus::Timeout);
    }
    bus.ingest(status(&k, SampleStatus::Pending), 61 * MS)
        .unwrap();
    assert_eq!(
        bus.snapshot(61 * MS).samples[0].last_status,
        SampleStatus::Timeout
    );
    assert!(bus.ingest(read(&k, 2, 39, 11.0), 70 * MS).is_err());
    bus.ingest(read(&k, 2, 80, 0.0), 80 * MS).unwrap();
    assert_eq!(bus.fresh_for_control(&k, 80 * MS).unwrap().value, Some(0.0));
    let stats = bus.stats(&k).unwrap();
    assert_eq!(
        (stats.count, stats.mean, stats.min, stats.max),
        (2, Some(20.0), Some(0.0), Some(40.0))
    );
    assert!(bus.ingest(first, 81 * MS).is_err());
    assert!(bus.ingest(read(&k, 2, 80, 5.0), 82 * MS).is_err());
    bus.ingest(status(&k, SampleStatus::Pending), 100 * MS)
        .unwrap();
    assert!(bus.fresh_for_control(&k, 279 * MS).is_some());
}

#[test]
fn l3_unknown_future_and_expired_on_arrival() {
    let k = key();
    let mut bus = TelemetryBus::new(1);
    let unknown = Reading {
        value: Some(5.0),
        ..status(&k, SampleStatus::Ok)
    };
    for time in [0, 10] {
        bus.ingest(unknown.clone(), time * MS).unwrap();
    }
    let sample = &bus.snapshot(10 * MS).samples[0];
    assert_eq!(
        (sample.value, sample.collected_at_mono_ns, sample.sample_seq),
        (None, None, None)
    );
    assert_eq!(sample.last_status, SampleStatus::UnknownTime);
    let future = read(&k, 1, 30, 10.0);
    assert_eq!(
        bus.ingest(future.clone(), 20 * MS).unwrap_err().kind,
        ErrorKind::Stale
    );
    assert!(bus.ingest(future, 30 * MS).is_err());
    assert!(bus.snapshot(30 * MS).samples[0].stale);
    bus.ingest(read(&k, 2, 40, 2.0), 240 * MS).unwrap();
    assert!(bus.snapshot(240 * MS).samples[0].stale);
    assert_eq!(bus.stats(&k).unwrap().count, 0);
    bus.ingest(read(&k, 3, 241, 2.0), 241 * MS).unwrap();
    bus.ingest(unknown, 242 * MS).unwrap();
    let row = &bus.snapshot(242 * MS).samples[0];
    assert_eq!(
        (row.value, row.sample_seq, row.collected_at_mono_ns),
        (Some(2.0), Some(3), Some(241 * MS))
    );
    assert!(row.stale);
}

#[test]
fn l4_bus_and_provider_epochs_discard_late_results() {
    let k = key();
    let mut bus = TelemetryBus::new(1);
    let old = read(&k, 10, 99, 1.0);
    bus.ingest(old.clone(), 99 * MS).unwrap();
    bus.reset_epoch(2);
    assert!(bus.ingest(old, 105 * MS).is_err());
    assert!(bus.snapshot(105 * MS).samples.is_empty());
    let mut new = read(&k, 1, 110, 52.0);
    new.bus_epoch = 2;
    bus.ingest(new.clone(), 110 * MS).unwrap();
    let frame = bus.snapshot(110 * MS);
    assert_eq!(
        (
            frame.bus_epoch,
            frame.frame_seq,
            frame.samples[0].sample_seq
        ),
        (2, 2, Some(1))
    );
    bus.set_provider_epoch(&k.provider, &k.device_id, "session-b")
        .unwrap();
    assert!(bus.ingest(new.clone(), 111 * MS).is_err());
    new.provider_epoch = "session-b".into();
    bus.ingest(new, 111 * MS).unwrap();
    assert_eq!(bus.stats(&k).unwrap().count, 1);
}

#[test]
fn l5_virtual_hardware_bus_trace_separates_firmware_and_six_pin_currents() {
    let base = key();
    let alarm = StreamKey {
        channel_id: "c0".into(),
        metric: "firmware_alarm".into(),
        unit: "flag".into(),
        ..base.clone()
    };
    let mut bus = TelemetryBus::new(1);
    for pin in 1..=6 {
        let k = StreamKey {
            channel_id: format!("c0.pin{pin}"),
            ..base.clone()
        };
        bus.ingest(read(&k, 1, 0, 6.0), 0).unwrap();
        bus.ingest(read(&k, 2, 100, 7.0), 100 * MS).unwrap();
    }
    bus.ingest(read(&alarm, 1, 0, 1.0), 0).unwrap();
    bus.ingest(status(&alarm, SampleStatus::Timeout), 100 * MS)
        .unwrap();
    for (ms, k, value, collected, seq, result, stale) in [
        (100, &base, 7.0, 100 * MS, 2, SampleStatus::Ok, false),
        (100, &alarm, 1.0, 0, 1, SampleStatus::Timeout, true),
        (300, &base, 7.0, 100 * MS, 2, SampleStatus::Ok, true),
    ] {
        let frame = bus.snapshot(ms * MS);
        assert_eq!(frame.samples.len(), 7);
        let sample = frame.samples.iter().find(|r| &r.key == k).unwrap();
        assert_eq!(
            (
                sample.value,
                sample.collected_at_mono_ns,
                sample.sample_seq,
                sample.last_status,
                sample.stale
            ),
            (Some(value), Some(collected), Some(seq), result, stale)
        );
    }
}

#[test]
fn complete_stream_identity_and_age_arithmetic_near_u64_max() {
    let k = key();
    let others = [
        StreamKey {
            provider: "other".into(),
            ..k.clone()
        },
        StreamKey {
            device_id: "psu-b".into(),
            ..k.clone()
        },
        StreamKey {
            channel_id: "c1.pin1".into(),
            ..k.clone()
        },
        StreamKey {
            metric: "peak_current".into(),
            ..k.clone()
        },
        StreamKey {
            unit: "mA".into(),
            ..k.clone()
        },
    ];
    let mut bus = TelemetryBus::new(1);
    for key in std::iter::once(&k).chain(&others) {
        let reading = Reading {
            collected_at_mono_ns: Some(u64::MAX - 1),
            ttl_ns: 2,
            ..read(key, 1, 0, 1.0)
        };
        bus.ingest(reading, u64::MAX - 1).unwrap();
    }
    assert_eq!(bus.snapshot(u64::MAX).samples.len(), 6);
    assert!(bus.fresh_for_control(&k, u64::MAX).is_some());
    bus.invalidate_device(&k.provider, &k.device_id, u64::MAX);
    assert!(bus.fresh_for_control(&k, u64::MAX).is_none());
    assert!(bus.fresh_for_control(&others[0], u64::MAX).is_some());
    assert!(bus.fresh_for_control(&others[1], u64::MAX).is_some());
}

#[test]
fn malformed_current_measurement_fails_closed_without_changing_history() {
    let k = key();
    let mut bus = TelemetryBus::new(1);
    bus.ingest(read(&k, 1, 0, 4.0), 0).unwrap();
    let invalid = Reading {
        value: None,
        ..read(&k, 2, 1, 0.0)
    };
    assert_eq!(
        bus.ingest(invalid, MS).unwrap_err().kind,
        ErrorKind::Invalid
    );
    assert!(bus.fresh_for_control(&k, MS).is_none());
    let row = &bus.snapshot(MS).samples[0];
    assert_eq!(
        (row.value, row.sample_seq, row.last_status),
        (Some(4.0), Some(1), SampleStatus::Unavailable)
    );
    assert_eq!(bus.stats(&k).unwrap().count, 1);
    bus.ingest(read(&k, 3, 2, 8.0), 2 * MS).unwrap();
    assert!(bus.fresh_for_control(&k, 2 * MS).is_some());
}
