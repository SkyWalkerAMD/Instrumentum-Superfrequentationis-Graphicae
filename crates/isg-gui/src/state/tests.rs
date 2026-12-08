use super::*;
use isg_protocol::{
    ProbeResult, SampleStatus, TelemetryCursor, TelemetryDelta, TimeBasis, TrialPhase,
};
use serde::Serialize;
use std::time::Duration;

const A: &str = "0000:01:00.0";
const B: &str = "0000:02:00.0";

fn device(address: &str, uuid: &str, generation: u64) -> DeviceCaps {
    DeviceCaps {
        identity: DeviceIdentity {
            bdf: address.parse().unwrap(),
            uuid: uuid.into(),
            generation,
            name: "GPU".into(),
        },
        driver: "test".into(),
        offsets: vec![],
        power: None,
        locked_clocks: None,
        fans: vec![],
        temperature_limit_c: None,
        locked_clock_step_mhz: None,
        locked_clock_readback: false,
        capabilities: BTreeMap::new(),
    }
}

fn peer(admin: bool, sim_mode: bool) -> WhoAmI {
    WhoAmI {
        can_write: admin,
        sim_mode,
        effective_role: if admin {
            EffectiveRole::Administrator
        } else {
            EffectiveRole::Monitor
        },
    }
}

fn deliver(store: &mut Store, poll: Poll, value: impl Serialize, at: Instant) {
    store.poll_result(
        poll,
        store.cursor(),
        Ok(serde_json::to_value(value).unwrap()),
        at,
    );
}

fn inventory(store: &mut Store, devices: Vec<DeviceCaps>) {
    deliver(
        store,
        Poll::Inventory,
        ProbeResult {
            mode: "sim".into(),
            devices,
        },
        Instant::now(),
    );
}

fn store(readonly: bool, admin: bool, sim: bool) -> Store {
    let mut s = Store::new(readonly);
    s.online(1, Ok(peer(admin, sim)));
    inventory(&mut s, vec![device(A, "GPU-A", 1), device(B, "GPU-B", 1)]);
    s
}

fn sample(provider: &str, channel: &str, seq: u64, collected: u64) -> Sample {
    Sample {
        key: StreamKey {
            provider: provider.into(),
            device_id: "GPU-A".into(),
            channel_id: channel.into(),
            metric: "temperature".into(),
            unit: "C".into(),
        },
        bus_epoch: 1,
        provider_epoch: "session-1".into(),
        sample_seq: Some(seq),
        value: Some(52.0),
        collected_at_mono_ns: Some(collected),
        time_basis: TimeBasis::DirectRead,
        last_attempt_mono_ns: Some(collected),
        last_status: SampleStatus::Ok,
        ttl_ns: 100,
        stale: false,
    }
}

fn delta(seq: u64, now: u64, reset: bool, samples: Vec<Sample>) -> TelemetryDelta {
    TelemetryDelta {
        cursor: TelemetryCursor {
            bus_epoch: 1,
            frame_seq: seq,
        },
        published_at_mono_ns: now,
        reset,
        samples,
        removed: vec![],
    }
}

fn watchdog(observed: u64, deadline: u64) -> WatchdogStatus {
    WatchdogStatus {
        device: A.parse().unwrap(),
        observed_mono_ns: observed,
        deadline_mono_ns: Some(deadline),
        transaction: Some("trial".into()),
        phase: Some(TrialPhase::Pending),
        remaining_ms: Some(deadline.saturating_sub(observed) / 1_000_000),
    }
}

#[test]
fn values_from_the_current_peer_and_actual_nested_method_control_writes() {
    let mut monitor = store(false, false, true);
    for (method, params) in [
        ("reset", json!({"device":A})),
        ("fan", json!({"op":"auto","device":A,"index":0})),
        (
            "profile",
            json!({"op":"set_startup","device":A,"name":null}),
        ),
        ("safeguard-ack", json!({"device":A})),
        (
            "sim-scenario",
            json!({"device":A,"scenario":"thermal-cycle"}),
        ),
        ("unknown", json!({})),
    ] {
        assert!(
            !monitor.request("action", method, params, false),
            "{method}"
        );
    }
    assert!(monitor.request("fan", "fan", json!({"op":"status","device":A}), false));
    assert!(!monitor.request("fan", "fan", json!({"op":"status","device":A}), false));
    let mut readonly = store(true, true, true);
    readonly.readonly = false;
    assert!(!readonly.request("reset", "reset", json!({"device":A}), false));
    let mut admin = store(false, true, false);
    assert!(!admin.request(
        "scenario",
        "sim-scenario",
        json!({"device":A,"scenario":"thermal-cycle"}),
        false
    ));
    assert!(!admin.request("foreign", "reset", json!({"device":B}), false));
    assert!(!admin.request(
        "wrong-file",
        "profile",
        json!({"op":"save","profile":{
            "version":1,"bdf":A,"uuid":"GPU-B","name":"slot","settings":[]
        }}),
        false
    ));
    assert!(admin.request(
        "right-file",
        "profile",
        json!({"op":"save","profile":{
            "version":1,"bdf":A,"uuid":"GPU-A","name":"slot","settings":[]
        }}),
        false
    ));
    let mut inconsistent = peer(true, true);
    inconsistent.effective_role = EffectiveRole::Monitor;
    admin.online(2, Ok(inconsistent));
    assert!(admin.identity.is_none() && !admin.can_write() && !admin.sim_mode());
}

#[test]
fn late_responses_cannot_cross_switch_reconnect_or_reuse_of_the_same_key() {
    let mut s = store(false, true, true);
    let a = A.parse().unwrap();
    let b = B.parse().unwrap();
    let first_epoch = s.selection_epoch();
    s.set_dirty("fan", true);
    assert!(s.request(
        "fan-status",
        "fan",
        json!({"op":"status","device":A}),
        false
    ));
    let old = s.next_call(Instant::now()).unwrap();
    s.select(&b);
    assert!(old.cancelled.load(Ordering::Acquire));
    assert!(!s.dirty("fan"));
    s.set_dirty("profile", true);
    s.select(&a);
    assert!(s.dirty("fan") && !s.dirty("profile") && s.selection_epoch() > first_epoch);
    assert!(s.request(
        "fan-status",
        "fan",
        json!({"op":"status","device":A}),
        false
    ));
    s.complete(old, Ok(json!({"old":true})), Instant::now());
    assert!(s.pending("fan-status") && s.reply("fan-status").is_none());
    let now = Instant::now();
    let new = s.next_call(now).unwrap();
    s.complete(new, Err(RpcError::new(-32004, "unsupported")), now);
    assert_eq!(s.take_reply("fan-status").unwrap()["error"]["code"], -32004);
    assert!(!s.pending("fan-status"));
    assert!(s.request("reset", "reset", json!({"device":A}), false));
    let write = s.next_call(now).unwrap();
    s.offline(1, "disconnected".into());
    assert!(!s.can_write() && s.identity.is_none() && !s.pending("reset"));
    assert!(s.notice.contains("outcome") && write.cancelled.load(Ordering::Acquire));
    s.online(2, Ok(peer(false, false)));
    inventory(&mut s, vec![device(A, "GPU-A", 1)]);
    s.offline(1, "old connection".into());
    s.complete(write, Ok(json!({"old":true})), now);
    assert!(s.connected && !s.can_write() && s.dirty("fan") && s.reply("reset").is_none());
    assert_eq!(s.connection_epoch(), 2);
}

#[test]
fn inventory_replacement_discards_old_draft_and_poll_even_at_the_same_address() {
    let mut s = store(false, true, true);
    s.set_dirty("vf", true);
    let old_epoch = s.selection_epoch();
    assert!(s.request("plan", "fan", json!({"op":"status","device":A}), false));
    let old = s.next_call(Instant::now()).unwrap();
    inventory(&mut s, vec![device(A, "GPU-A", 2)]);
    assert!(!s.dirty("vf") && s.selection_epoch() > old_epoch);
    s.complete(old, Ok(json!({"old":true})), Instant::now());
    assert!(s.take_reply("plan").is_none());
    s.set_dirty("vf", true);
    inventory(&mut s, vec![device(A, "GPU-replacement", 2)]);
    assert!(!s.dirty("vf") && s.draft_key().unwrap().uuid == "GPU-replacement");
}

#[test]
fn legacy_daemon_keeps_readonly_monitoring_and_history_without_a_verified_identity() {
    let at = Instant::now();
    let mut s = Store::new(false);
    s.online(1, Err("Unknown method".into()));
    let cap = device(A, "GPU-A", 1);
    inventory(&mut s, vec![cap.clone()]);
    s.identity = Some(peer(true, true));
    assert!(!s.can_write() && !s.sim_mode());
    s.poll_result(
        Poll::Telemetry,
        None,
        Err(RpcError::new(-32601, "unknown method")),
        at,
    );
    for seq in 1..=2 {
        let core = sample("sim.nvml", "core", seq, seq * 10);
        let mut samples = vec![core.clone()];
        if seq == 1 {
            samples.push(sample("plugin", "hotspot", seq, seq * 10));
        }
        deliver(
            &mut s,
            Poll::Status,
            json!({
                "mode":"sim","sleeping":false,"devices":[{"identity":cap.identity,"settings":[],
                    "maintenance":false,"pending_transaction":null,"diagnostics":[]}],
                "telemetry":{"bus_epoch":1,"frame_seq":seq,"published_at_mono_ns":seq*10,"samples":samples}
            }),
            at,
        );
        assert!(s.sample_is_fresh(&core));
    }
    assert_eq!(s.history.len(), 1);
    assert_eq!(s.history.values().next().unwrap().len(), 2);
    assert!(s.status.is_some());
}

#[test]
fn prior_boot_watchdog_preserves_recovery_and_only_post_write_observations_rearm_views() {
    let mut s = store(false, true, true);
    let at = Instant::now();
    let mut recovery = watchdog(0, 1_000_000);
    recovery.deadline_mono_ns = None;
    recovery.remaining_ms = None;
    recovery.phase = Some(TrialPhase::NeedsRecovery);
    deliver(&mut s, Poll::Watchdog, &recovery, at);
    assert!(s.watchdog.as_ref().unwrap().transaction.is_some());
    assert_eq!(s.watchdog_remaining_ms(), None);
    assert!(s.request("reset", "reset", json!({"device":A}), false));
    let change = s.next_call(at).unwrap();
    deliver(&mut s, Poll::Watchdog, &recovery, at);
    assert!(s.watchdog.is_none());
    s.complete(change, Ok(json!({})), at);
    assert!(s.watchdog.is_none());
    deliver(&mut s, Poll::Watchdog, &recovery, at);
    assert_eq!(s.watchdog.unwrap().phase, Some(TrialPhase::NeedsRecovery));
}

#[test]
fn delta_cursor_source_epoch_removals_and_history_preserve_stream_identity() {
    let mut s = store(false, false, true);
    let now = Instant::now();
    let core = sample("sim.nvml", "core", 1, 100);
    let mut plugin = sample("sensor", "core", 9, 100);
    plugin.key.device_id = "PSU-A".into();
    deliver(
        &mut s,
        Poll::Telemetry,
        delta(4, 100, true, vec![core.clone(), plugin.clone()]),
        now,
    );
    let first_cursor = s.cursor().unwrap();
    assert!(s.sample_is_fresh(&core) && s.sample_is_fresh(&plugin));
    let mut changed = delta(5, 130, false, vec![sample("sim.nvml", "core", 2, 130)]);
    changed.removed.push(plugin.key.clone());
    deliver(&mut s, Poll::Telemetry, changed, now);
    assert!(!s.sample_is_fresh(&core) && !s.sample_is_fresh(&plugin));
    assert_eq!(s.history[&core.key].len(), 2);
    assert!(!s.history.contains_key(&plugin.key));
    deliver(&mut s, Poll::Telemetry, delta(5, 130, false, vec![]), now);
    assert_eq!(s.history[&core.key].len(), 2);
    let mut rotated = core.clone();
    rotated.provider_epoch = "session-2".into();
    rotated.sample_seq = Some(1);
    rotated.collected_at_mono_ns = Some(140);
    deliver(
        &mut s,
        Poll::Telemetry,
        delta(6, 140, false, vec![rotated.clone()]),
        now,
    );
    assert_eq!(s.history[&core.key].len(), 1);
    assert!(s.sample_is_fresh(&rotated));
    s.poll_result(
        Poll::Telemetry,
        Some(first_cursor),
        Ok(json!(delta(7, 150, false, vec![]))),
        now,
    );
    assert!(s.cursor().is_none() && !s.sample_is_fresh(&rotated));
    let mut alien = core.clone();
    alien.key.device_id = "GPU-B".into();
    deliver(
        &mut s,
        Poll::Telemetry,
        delta(8, 170, true, vec![alien]),
        now,
    );
    assert!(s.cursor().is_none());
    let mut replacement = rotated;
    replacement.bus_epoch = 2;
    let mut reset = delta(1, 1, true, vec![replacement]);
    reset.cursor.bus_epoch = 2;
    deliver(&mut s, Poll::Telemetry, reset, now);
    assert_eq!(s.cursor().unwrap().bus_epoch, 2);
    assert_eq!(s.history[&core.key].len(), 1);
    s.select(&B.parse().unwrap());
    assert!(s.cursor().is_none() && s.history.is_empty() && s.telemetry.is_none());
}

#[test]
fn sample_freshness_requires_a_complete_current_source_and_uses_daemon_time() {
    let now = Instant::now();
    let mut s = store(false, false, true);
    let core = sample("sim.nvml", "core", 1, 100);
    deliver(
        &mut s,
        Poll::Telemetry,
        delta(1, 100, true, vec![core.clone()]),
        now - Duration::from_secs(60),
    );
    assert_eq!(s.server_now_ns(), Some(100));
    assert!(s.sample_is_fresh(&core));
    deliver(&mut s, Poll::Telemetry, delta(2, 200, false, vec![]), now);
    assert!(!s.sample_is_fresh(&core), "TTL expires at equality");
    let mut missing = core.clone();
    missing.value = None;
    let mut failed = core.clone();
    failed.last_status = SampleStatus::Timeout;
    let mut unknown_time = core.clone();
    unknown_time.time_basis = TimeBasis::Unknown;
    let mut future = core.clone();
    future.collected_at_mono_ns = Some(205);
    let mut server_stale = core.clone();
    server_stale.stale = true;
    let mut missing_seq = core.clone();
    missing_seq.sample_seq = None;
    for (i, mut bad) in [
        missing,
        failed,
        unknown_time,
        future,
        server_stale,
        missing_seq,
    ]
    .into_iter()
    .enumerate()
    {
        bad.ttl_ns = 1_000;
        deliver(
            &mut s,
            Poll::Telemetry,
            delta(i as u64 + 3, 200, true, vec![bad.clone()]),
            now,
        );
        assert!(!s.sample_is_fresh(&bad));
    }
    s.offline(1, "stopped".into());
    assert!(s.server_now_ns().is_none() && !s.sample_is_fresh(&core));
}

#[test]
fn monotonic_watchdog_uses_observed_deadline_and_virtual_time_domain() {
    let now = Instant::now();
    let mut real = store(false, true, false);
    deliver(
        &mut real,
        Poll::Watchdog,
        watchdog(0, 10_000_000_000),
        now - Duration::from_secs(2),
    );
    assert!((7_500..=8_000).contains(&real.watchdog_remaining_ms().unwrap()));
    let mut sim = store(false, true, true);
    deliver(
        &mut sim,
        Poll::Watchdog,
        watchdog(1_000_000, 11_000_000),
        now - Duration::from_secs(60),
    );
    assert_eq!(sim.watchdog_remaining_ms(), Some(10));
    deliver(
        &mut sim,
        Poll::Telemetry,
        delta(1, 6_000_000, true, vec![]),
        now,
    );
    assert_eq!(sim.watchdog_remaining_ms(), Some(5));
    deliver(
        &mut sim,
        Poll::Watchdog,
        watchdog(2_000_000, 11_000_000),
        now,
    );
    assert_eq!(sim.watchdog_remaining_ms(), Some(5));
    deliver(
        &mut sim,
        Poll::Telemetry,
        delta(2, 22_000_000, false, vec![]),
        now,
    );
    assert_eq!(sim.watchdog_remaining_ms(), Some(0));
    assert_eq!(sim.watchdog.unwrap().transaction.as_deref(), Some("trial"));
}

#[test]
fn pending_and_completed_replies_share_a_bound_and_stream_history_is_bounded() {
    let now = Instant::now();
    let mut s = store(false, false, true);
    let long = "x".repeat(isg_protocol::MAX_FRAME);
    assert!(!s.request(
        "too-large",
        "profile",
        json!({"op":"show","device":A,"name":long}),
        false
    ));
    assert!(s.connected && !s.pending("too-large"));
    for i in 0..REQUEST_LIMIT {
        assert!(s.request(
            &i.to_string(),
            "fan",
            json!({"op":"status","device":A}),
            false
        ));
    }
    assert!(!s.request("overflow", "fan", json!({"op":"status","device":A}), false));
    for i in 0..REQUEST_LIMIT {
        let work = s.next_call(now).unwrap();
        s.complete(work, Ok(json!(i)), now);
    }
    assert!(!s.request("overflow", "fan", json!({"op":"status","device":A}), false));
    assert_eq!(s.take_reply("0"), Some(json!(0)));
    assert!(s.request("overflow", "fan", json!({"op":"status","device":A}), false));
    for seq in 1..=140 {
        deliver(
            &mut s,
            Poll::Telemetry,
            delta(
                seq,
                seq,
                seq == 1,
                vec![sample("sim.nvml", "core", seq, seq)],
            ),
            now,
        );
    }
    let series = s.history.values().next().unwrap();
    assert_eq!(series.len(), 120);
    assert_eq!(series.front().unwrap().sample_seq, Some(21));
}

#[test]
fn poll_each_selected_card_with_cursor_and_never_duplicate_an_inflight_poll() {
    let mut s = store(false, false, true);
    let now = Instant::now();
    let mut initial = vec![];
    while let Some(item) = s.next_call(now) {
        assert_eq!(item.call.params["device"], A);
        initial.push(item.call.method);
    }
    assert_eq!(
        initial,
        [
            "telemetry-delta",
            "watchdog-status",
            "status",
            "safeguard-detail",
            "bootguard-status",
            "scan-status"
        ]
    );
    deliver(&mut s, Poll::Telemetry, delta(19, 100, true, vec![]), now);
    assert!(s.next_call(now + Duration::from_millis(499)).is_none());
    let next = s.next_call(now + Duration::from_millis(500)).unwrap();
    assert_eq!(
        next.call.params["cursor"],
        json!({"bus_epoch":1,"frame_seq":19})
    );
    s.select(&B.parse().unwrap());
    assert!(s.guard.is_none() && s.bootguard.is_none());
    let mut methods = vec![];
    while let Some(item) = s.next_call(now) {
        if item.call.method != "probe-caps" {
            assert_eq!(item.call.params["device"], B);
        }
        if item.call.method == "telemetry-delta" {
            assert!(item.call.params["cursor"].is_null());
        }
        methods.push(item.call.method);
    }
    assert!(
        methods.iter().any(|s| s == "safeguard-detail")
            && methods.iter().any(|s| s == "bootguard-status")
    );
}

#[test]
fn scanner_poll_and_global_recording_respect_identity_and_role() {
    let now = Instant::now();
    let mut monitor = store(false, false, true);
    assert!(monitor.request("plugins", "plugin-list", json!({}), false));
    assert!(!monitor.request("record", "record-start", json!({}), false));
    assert!(!monitor.request(
        "cancel",
        "scan-cancel",
        json!({"device": A, "job_id": 1}),
        false
    ));
    let mut admin = store(false, true, true);
    assert!(admin.request("record", "record-start", json!({}), false));
    assert!(!admin.request("wrong-card", "scan-start", json!({"device": B}), false));
    let mut observed = ScanProgress {
        device: A.parse().unwrap(),
        job_id: Some(1),
        phase: isg_protocol::ScanPhase::Probe,
        limits: Default::default(),
        anchor: Some(0),
        voltage_mv: None,
        frequency_mhz: None,
        quantum_mhz: Some(10),
        anchors: vec![],
        confidence_pct: None,
        restored: false,
        reason: None,
        curve: None,
    };
    deliver(&mut monitor, Poll::Scanner, &observed, now);
    assert_eq!(monitor.scan.as_ref(), Some(&observed));
    observed.device = B.parse().unwrap();
    deliver(&mut monitor, Poll::Scanner, &observed, now);
    assert!(monitor.scan.is_none());
    assert_eq!(monitor.scan_error.as_ref().unwrap().code, -32010);
    monitor.select(&B.parse().unwrap());
    assert!(monitor.scan_error.is_none());
}
