use super::*;
use isg_protocol::{DeviceCaps, GuardEvent, PciBdf};
use serde_json::json;

fn device(address: &str) -> DeviceCaps {
    serde_json::from_value(json!({
        "identity": { "bdf": address, "uuid": address, "generation": 1, "name": "Test GPU" },
        "driver":"fixture", "offsets":[], "fans":[], "capabilities":{}, "locked_clock_readback":false
    })).unwrap()
}

fn progress(device: &PciBdf, job: u64, phase: ScanPhase) -> ScanProgress {
    ScanProgress {
        device: device.clone(),
        job_id: Some(job),
        phase,
        limits: Default::default(),
        anchor: None,
        voltage_mv: None,
        frequency_mhz: None,
        quantum_mhz: None,
        anchors: Vec::new(),
        confidence_pct: None,
        restored: true,
        reason: None,
        curve: None,
    }
}

#[test]
fn emergency_journal_deduplicates_repeated_reads_and_recognizes_a_second_trigger() {
    let mut alerts = DeviceAlerts::default();
    let mut guard = GuardDetail {
        device: "0000:01:00.0".parse().unwrap(),
        connectors: vec![],
        device_min_mw: None,
        default_mw: None,
        protection_ceiling_mw: None,
        acknowledged: false,
        events: vec![],
    };
    assert!(alerts.safeguard(&guard).is_none());
    guard.events.push(GuardEvent {
        at_mono_ns: 1,
        connector: "PSU1".into(),
        message: "Connector binding lost.".into(),
    });
    assert!(alerts.safeguard(&guard).is_none());
    guard.protection_ceiling_mw = Some(180_000);
    guard.events.push(GuardEvent {
        at_mono_ns: 2,
        connector: "PSU1".into(),
        message: "Emergency power limit: recorded readback.".into(),
    });
    let first = alerts.safeguard(&guard).unwrap();
    assert_eq!(first.urgency, 2);
    assert!(first.body.contains(guard.device.as_str()));
    assert!(alerts.safeguard(&guard).is_none());
    guard.events.last_mut().unwrap().at_mono_ns = 3;
    assert!(alerts.safeguard(&guard).is_some());
    guard.acknowledged = true;
    assert!(DeviceAlerts::default().safeguard(&guard).is_none());
}

#[test]
fn countdown_uses_one_warning_per_threshold_and_pending_transaction() {
    let mut alerts = DeviceAlerts::default();
    let mut status = WatchdogStatus {
        device: "0000:01:00.0".parse().unwrap(),
        observed_mono_ns: 0,
        transaction: Some("first".into()),
        phase: Some(TrialPhase::Pending),
        deadline_mono_ns: Some(15_000_000_000),
        remaining_ms: Some(15_000),
    };
    assert!(alerts.watchdog(&status, None).is_none());
    assert!(alerts.watchdog(&status, Some(10_001)).is_none());
    let warning = alerts.watchdog(&status, Some(10_000)).unwrap();
    assert_eq!(warning.urgency, 1);
    assert_eq!(warning.timeout_ms, 10_000);
    assert!(alerts.watchdog(&status, Some(6_000)).is_none());
    let last = alerts.watchdog(&status, Some(3_000)).unwrap();
    assert_eq!(last.urgency, 2);
    assert!(last.body.contains("3 s"));
    assert!(alerts.watchdog(&status, Some(9_000)).is_none());
    assert!(alerts.watchdog(&status, Some(500)).is_none());
    assert!(alerts.watchdog(&status, Some(0)).is_none());
    status.transaction = Some("next".into());
    assert!(alerts.watchdog(&status, Some(900)).is_some());
    status.phase = Some(TrialPhase::NeedsRecovery);
    assert!(alerts.watchdog(&status, Some(500)).is_none());
}

#[test]
fn dispatch_uses_live_identity_and_deduplicates_across_gpu_switches() {
    let (sender, mut receiver) = mpsc::channel(2);
    let mut notifications = Notifications::with_sender(sender);
    let a = device("0000:01:00.0");
    let b = device("0000:02:00.0");
    let mut store = Store::new(true);
    store.connected = true;
    store.devices = vec![a.clone(), b.clone()];
    store.select(&a.identity.bdf);
    store.scan = Some(progress(&b.identity.bdf, 1, ScanPhase::Completed));
    notifications.observe(&store);
    assert!(receiver.try_recv().is_err());
    store.scan = Some(progress(&a.identity.bdf, 1, ScanPhase::Completed));
    notifications.observe(&store);
    assert_eq!(
        receiver.try_recv().unwrap().1.summary,
        "OC Scanner completed"
    );
    notifications.observe(&store);
    assert!(receiver.try_recv().is_err());
    store.select(&b.identity.bdf);
    store.scan = Some(progress(&b.identity.bdf, 1, ScanPhase::Aborted));
    notifications.observe(&store);
    assert_eq!(receiver.try_recv().unwrap().1.summary, "OC Scanner aborted");
    store.select(&a.identity.bdf);
    store.scan = Some(progress(&a.identity.bdf, 1, ScanPhase::Completed));
    notifications.observe(&store);
    assert!(receiver.try_recv().is_err());
    store.connected = false;
    store.scan = Some(progress(&a.identity.bdf, 2, ScanPhase::RestoreFailed));
    notifications.observe(&store);
    assert!(receiver.try_recv().is_err());
    store.connected = true;
    notifications.observe(&store);
    assert_eq!(receiver.try_recv().unwrap().1.urgency, 2);
    store.scan = Some(progress(&a.identity.bdf, 3, ScanPhase::Cancelled));
    notifications.observe(&store);
    assert_eq!(
        receiver.try_recv().unwrap().1.summary,
        "OC Scanner cancelled"
    );
}
