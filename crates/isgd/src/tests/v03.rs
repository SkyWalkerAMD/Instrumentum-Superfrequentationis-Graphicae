use super::*;
use isg_protocol::Command as Rpc;
use isg_scanner_engine::ScanBackend;
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};

fn start(s: &mut service::Service) -> IsgResult<ScanProgress> {
    s.scan_start(ScanStartParams {
        device: a(),
        limits: ScanLimits::default(),
    })
}

fn advance(s: &mut service::Service) -> ScanProgress {
    for _ in 0..2_000 {
        if s.scan_tasks.is_empty() {
            return s.scan_status(&a()).unwrap();
        }
        s.step_scans();
    }
    panic!("scanner exceeded the simulated model's operation budget");
}

#[test]
fn scanner_cancel_crash_recovery_and_device_loss_are_bound() {
    let rig = Rig::new();
    let mut s = rig.open();
    let identity = s.cap(&a()).unwrap().identity;
    let mut backend = s.scanner.as_ref().unwrap().for_device(&identity);
    let original = backend.baseline().unwrap();
    let first = start(&mut s).unwrap().job_id.unwrap();
    assert!(start(&mut s).is_err());
    assert!(s.apply(trial("busy"), None, None, false).is_err());
    assert!(s
        .scan_cancel(ScanJobParams {
            device: a(),
            job_id: first + 1
        })
        .is_err());
    s.step_scans();
    let p = s
        .scan_cancel(ScanJobParams {
            device: a(),
            job_id: first,
        })
        .unwrap();
    assert_eq!(p.phase, ScanPhase::Restoring);
    let p = advance(&mut s);
    assert_eq!(p.phase, ScanPhase::Cancelled);
    assert!(p.restored && p.curve.is_none());
    assert_eq!(backend.baseline().unwrap(), original);
    start(&mut s).unwrap();
    for _ in 0..12 {
        s.step_scans();
    }
    drop(s);
    let mut recovered = rig.open();
    assert!(recovered
        .apply(trial("reserve"), None, None, false)
        .is_err());
    assert!(recovered.cleanup().unwrap());
    let p = recovered.scan_status(&a()).unwrap();
    assert!(p.restored && p.phase == ScanPhase::Aborted);
    let mut backend = recovered.scanner.as_ref().unwrap().for_device(&identity);
    assert_eq!(backend.baseline().unwrap(), original);
    start(&mut recovered).unwrap();
    inject(&mut recovered, SimFault::LoseDevice);
    assert_eq!(advance(&mut recovered).phase, ScanPhase::RestoreFailed);
    assert!(!recovered.cleanup().unwrap());
    assert!(recovered.scan_journals.contains_key(&a()));
}

#[test]
fn scanner_completed_curve_uses_existing_trial_and_watchdog() {
    let rig = Rig::new();
    let mut s = rig.open();
    let id = s.cap(&a()).unwrap().identity;
    let mut backend = s.scanner.as_ref().unwrap().for_device(&id);
    let before = backend.baseline().unwrap();
    let first = start(&mut s).unwrap().job_id.unwrap();
    let p = advance(&mut s);
    assert_eq!(p.phase, ScanPhase::Completed, "{:?}", p.reason);
    assert!(p.restored);
    assert_eq!(p.anchors.len(), 4);
    assert_eq!(p.confidence_pct, Some(90));
    assert_eq!(p.curve.unwrap().points.len(), 256);
    assert_eq!(before, backend.baseline().unwrap());
    let apply = ScanApplyParams {
        device: a(),
        job_id: first,
        transaction: "scan-apply".into(),
    };
    let report = s.scan_apply(apply.clone()).unwrap();
    assert_eq!(report["pending_confirmation"], true, "{report}");
    assert!(report["plan"]["cap"].is_null());
    assert_eq!(s.scan_apply(apply).unwrap(), report);
    assert!(start(&mut s).is_err());
    inject(
        &mut s,
        SimFault::Advance {
            ms: u64::from(trial_seconds()) * 1000,
        },
    );
    assert!(s.trial_for(&a()).unwrap().is_none());
    assert_eq!(before, backend.baseline().unwrap());
    let mut custom = before.curve.clone();
    custom.points[15].offset_mhz += 10.0;
    backend.set_curve(&custom).unwrap();
    assert!(s
        .scan_apply(ScanApplyParams {
            device: a(),
            job_id: first,
            transaction: "preserve-custom".into()
        })
        .is_err());
    assert_eq!(backend.baseline().unwrap().curve, custom);
    backend.restore(&before).unwrap();
}

fn configure_guard(s: &mut service::Service) {
    s.dispatch(Rpc::Safeguard(SafeguardRequest::Configure {
        device: a(),
        policy: isg_sim::scenario_guard_policy(&a()),
    }))
    .unwrap();
}

fn trip_guard(s: &mut service::Service) {
    let at = s.now().unwrap();
    for f in isg_sim::scenario_steps(SimScenario::PinImbalance, &a()) {
        inject(s, isg_sim::scenario_step_at(f, at).unwrap());
    }
}

#[test]
fn scanner_safeguard_clamp_precedes_restore_and_blocks_reapply() {
    let rig = Rig::new();
    let mut s = rig.open();
    let id = s.cap(&a()).unwrap().identity;
    let mut backend = s.scanner.as_ref().unwrap().for_device(&id);
    let before = backend.baseline().unwrap();
    configure_guard(&mut s);
    let job_id = start(&mut s).unwrap().job_id.unwrap();
    for _ in 0..12 {
        s.step_scans();
    }
    trip_guard(&mut s);
    assert_eq!(s.scan_status(&a()).unwrap().phase, ScanPhase::Restoring);
    assert_eq!(
        s.gpu().unwrap().read(&a(), &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 200_000 }
    );
    let p = advance(&mut s);
    assert_eq!(p.phase, ScanPhase::Aborted);
    assert_eq!(p.reason.as_deref(), Some("safeguard"));
    assert!(p.restored && p.curve.is_none());
    assert_eq!(backend.baseline().unwrap(), before);
    assert_eq!(s.store.protection_ceiling(&a()).unwrap(), Some(200_000));
    assert_eq!(
        s.gpu().unwrap().read(&a(), &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 200_000 }
    );
    assert!(start(&mut s).is_err());
    assert!(s
        .scan_apply(ScanApplyParams {
            device: a(),
            job_id,
            transaction: "unsafe".into()
        })
        .is_err());
}

#[test]
fn rejected_emergency_power_write_retains_the_scanner_recovery_interlock() {
    let rig = Rig::new();
    let mut service = rig.open();
    configure_guard(&mut service);
    start(&mut service).unwrap();
    service.step_scans();
    inject(
        &mut service,
        SimFault::RejectNext {
            field: Field::PowerLimit,
        },
    );
    trip_guard(&mut service);
    let p = advance(&mut service);
    assert_eq!(p.phase, ScanPhase::RestoreFailed);
    assert!(!p.restored && p.curve.is_none());
    assert!(service.writable(&a()).is_err());
    assert_eq!(
        service.store.protection_ceiling(&a()).unwrap(),
        Some(200_000)
    );
    service.store.set_maintenance(&a(), true).unwrap();
    drop(service);
    let mut next = rig.open();
    assert!(!next.cleanup().unwrap());
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 240_000);
    next.gpu()
        .unwrap()
        .inject(
            &a(),
            &SimFault::ReadFailure {
                field: Field::PowerLimit,
            },
        )
        .unwrap();
    assert!(next
        .dispatch(Rpc::Profile(ProfileRequest::Maintenance {
            device: a(),
            enabled: false
        }))
        .is_err());
    assert_eq!(
        next.scan_status(&a()).unwrap().phase,
        ScanPhase::RestoreFailed
    );
    assert!(next.writable(&a()).is_err());
    next.gpu()
        .unwrap()
        .inject(&a(), &SimFault::ClearFaults)
        .unwrap();
    next.dispatch(Rpc::Profile(ProfileRequest::Maintenance {
        device: a(),
        enabled: false,
    }))
    .unwrap();
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 200_000);
    assert!(next.scan_status(&a()).unwrap().restored);
    assert!(next.scan_journals.is_empty());
}

#[test]
fn scanner_disk_failure_keeps_the_clamp_and_recovers_across_restart() {
    // Isolate RLIMIT_FSIZE and SIGXFSZ from other tests. The independent
    // equipment process starts before the daemon loses its ability to write.
    const CHILD: &str = "ISG_TEST_SCAN_DISK_LIMIT";
    if std::env::var_os(CHILD).is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::v03::scanner_disk_failure_keeps_the_clamp_and_recovers_across_restart",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let rig = Rig::new();
    let mut service = rig.open();
    configure_guard(&mut service);
    start(&mut service).unwrap();
    for _ in 0..12 {
        service.step_scans();
    }
    let state = service.opts.state_dir.clone();
    let mut prior = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: this single-test subprocess owns its signal and resource policy;
    // both structures passed to libc remain live for the duration of the call.
    unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut prior), 0);
        assert_ne!(libc::signal(libc::SIGXFSZ, libc::SIG_IGN), libc::SIG_ERR);
        assert_eq!(
            libc::setrlimit(
                libc::RLIMIT_FSIZE,
                &libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: prior.rlim_max
                }
            ),
            0
        );
    }
    trip_guard(&mut service);
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 200_000);
    assert_eq!(service.store.protection_ceiling(&a()).unwrap(), None);
    let persisted = scanner::journal::read(&state).unwrap();
    assert_eq!(persisted[&a()].guarded_recovery_mw, Some(180_000));
    assert_eq!(persisted[&a()].protection_ceiling_mw, None);
    assert_eq!(
        service.scan_journals[&a()].protection_ceiling_mw,
        Some(200_000)
    );
    // The disk becomes writable before the scanner's terminal readback.
    unsafe {
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &prior), 0);
    }
    let status = advance(&mut service);
    assert_eq!(status.phase, ScanPhase::RestoreFailed);
    assert!(!status.restored && status.curve.is_none());
    assert!(service.writable(&a()).is_err());
    drop(service);
    let mut next = rig.open();
    // The alarm scenario raised the minimum from the pre-scan 180 W policy
    // to 200 W. A changed device floor cannot satisfy the intact 180 W record.
    next.gpu()
        .unwrap()
        .inject(
            &a(),
            &SimFault::ExternalWrite {
                setting: Setting::PowerLimit { mw: 240_000 },
            },
        )
        .unwrap();
    assert!(!next.cleanup().unwrap());
    assert_eq!(
        next.scan_status(&a()).unwrap().phase,
        ScanPhase::RestoreFailed
    );
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 200_000);
    next.gpu()
        .unwrap()
        .inject(
            &a(),
            &SimFault::PowerBounds {
                min_mw: 100_000,
                default_mw: 240_000,
                max_mw: 300_000,
            },
        )
        .unwrap();
    next.enumerate().unwrap();
    // An independent lower configured limit must survive every recovery write.
    next.gpu()
        .unwrap()
        .inject(
            &a(),
            &SimFault::ExternalWrite {
                setting: Setting::PowerLimit { mw: 170_000 },
            },
        )
        .unwrap();
    next.dispatch(Rpc::Profile(ProfileRequest::Maintenance {
        device: a(),
        enabled: false,
    }))
    .unwrap();
    assert_eq!(next.store.protection_ceiling(&a()).unwrap(), Some(170_000));
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 170_000);
    let report = next.scan_status(&a()).unwrap();
    assert!(report.restored);
    assert_eq!(
        report.reason.as_deref(),
        Some("interrupted_clamp_recovered")
    );
}

#[test]
fn orphaned_guarded_scan_recovers_at_the_attainable_policy_ceiling() {
    let rig = Rig::new();
    let mut s = rig.open();
    configure_guard(&mut s);
    start(&mut s).unwrap();
    s.step_scans();
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 240_000);
    assert_eq!(s.store.protection_ceiling(&a()).unwrap(), None);
    let id = s.cap(&a()).unwrap().identity;
    let baseline = s.scan_journals[&a()].baseline.clone();
    drop(s);
    let mut recovered = rig.open();
    assert!(recovered.cleanup().unwrap());
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 180_000);
    assert_eq!(
        recovered.store.protection_ceiling(&a()).unwrap(),
        Some(180_000)
    );
    let mut device = recovered.scanner.as_ref().unwrap().for_device(&id);
    assert_eq!(device.baseline().unwrap(), baseline);
    let report = recovered.scan_status(&a()).unwrap();
    assert!(report.restored);
    assert_eq!(
        report.reason.as_deref(),
        Some("interrupted_guard_policy_recovered")
    );
}

#[test]
fn scanner_guarded_cancel_does_not_apply_the_crash_fallback() {
    let rig = Rig::new();
    let mut s = rig.open();
    let job_id = start(&mut s).unwrap().job_id.unwrap();
    configure_guard(&mut s);
    assert_eq!(
        scanner::journal::read(&s.opts.state_dir).unwrap()[&a()].guarded_recovery_mw,
        Some(180_000)
    );
    s.scan_cancel(ScanJobParams {
        device: a(),
        job_id,
    })
    .unwrap();
    assert_eq!(advance(&mut s).phase, ScanPhase::Cancelled);
    assert_eq!(s.store.protection_ceiling(&a()).unwrap(), None);
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 240_000);
    start(&mut s).unwrap();
    assert_eq!(advance(&mut s).phase, ScanPhase::Completed);
    assert_eq!(s.store.protection_ceiling(&a()).unwrap(), None);
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 240_000);
}

#[test]
fn orphaned_scan_respects_read_only_maintenance() {
    let rig = Rig::new();
    let mut service = rig.open();
    let id = service.cap(&a()).unwrap().identity;
    let mut backend = service.scanner.as_ref().unwrap().for_device(&id);
    let before = backend.baseline().unwrap();
    start(&mut service).unwrap();
    for _ in 0..15 {
        service.step_scans();
    }
    let interrupted = backend.baseline().unwrap();
    assert_ne!(interrupted, before);
    service.store.set_maintenance(&a(), true).unwrap();
    drop(service);
    let mut next = rig.open();
    assert!(!next.cleanup().unwrap());
    let mut backend = next.scanner.as_ref().unwrap().for_device(&id);
    assert_eq!(backend.baseline().unwrap(), interrupted);
    next.store.set_maintenance(&a(), false).unwrap();
    drop(next);
    let mut recovered = rig.open();
    assert!(recovered.cleanup().unwrap());
    let mut backend = recovered.scanner.as_ref().unwrap().for_device(&id);
    assert_eq!(backend.baseline().unwrap(), before);
}

#[test]
fn scanner_maintenance_and_sleep_restore_without_overwriting_external_fans() {
    let rig = Rig::new();
    let mut s = rig.open();
    start(&mut s).unwrap();
    s.step_scans();
    s.transition(true).unwrap();
    assert!(s.scan_status(&a()).unwrap().restored);
    assert!(start(&mut s).is_err());
    s.transition(false).unwrap();
    start(&mut s).unwrap();
    s.dispatch(Rpc::Profile(ProfileRequest::Maintenance {
        device: a(),
        enabled: true,
    }))
    .unwrap();
    assert!(s.scan_status(&a()).unwrap().restored);
    assert!(start(&mut s).is_err());
    s.dispatch(Rpc::Profile(ProfileRequest::Maintenance {
        device: a(),
        enabled: false,
    }))
    .unwrap();
    inject(
        &mut s,
        SimFault::ExternalWrite {
            setting: Setting::Fan {
                index: 0,
                percent: Some(61),
            },
        },
    );
    assert!(start(&mut s).is_err());
    assert_eq!(gpu(&rig.observed())["fans"][0]["percent"], 61);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scanner_provider_and_recording_rpc_enforce_roles_and_read_ranges() {
    let rig = Rig::new();
    let mut service = rig.open();
    let manifest: plugins::Manifest = serde_json::from_value(json!({
        "executable":"/usr/bin/true","gid":4242,"protocol_version":2,"auto_start":false,
        "binding":{"provider":"test-meter","uid":4242,"roles":["telemetry"],"sources":[]}
    }))
    .unwrap();
    // Exercise an already-admitted registry. Manifest and unit admission use
    // the independent ownership and read-only binding tests.
    service.plugins = plugins::Registry::new(&[manifest]);
    let (tx, rx) = mpsc::channel(32);
    let (publish, frames) = watch::channel(None);
    let (state, _) = watch::channel((service.bus.epoch(), false));
    let (ready, initialized) = oneshot::channel();
    let worker = thread::spawn(move || ipc::worker(service, rx, publish, state, ready));
    initialized.await.unwrap();
    let gid = nix::unistd::getegid().as_raw();
    let mut socket = desktop::open_connection(&tx, &frames, Some(gid));
    let mut observer = desktop::open_connection(&tx, &frames, None);
    for method in [
        V03Command::ScanStart(ScanStartParams {
            device: a(),
            limits: ScanLimits::default(),
        }),
        V03Command::ScanCancel(ScanJobParams {
            device: a(),
            job_id: 1,
        }),
        V03Command::ScanApplyResult(ScanApplyParams {
            device: a(),
            job_id: 1,
            transaction: "deny".into(),
        }),
        V03Command::PluginRegister(ProviderParams {
            provider: "test-meter".into(),
        }),
        V03Command::RecordStart(RecordStartParams::default()),
        V03Command::RecordStop(EmptyParams {}),
    ] {
        let (out, result) = oneshot::channel();
        tx.send(ipc::Work::Request(
            Box::new(ipc::Method::V03(method)),
            false,
            out,
        ))
        .await
        .unwrap();
        assert!(matches!(
            result.await.unwrap(),
            Err(IsgError {
                kind: ErrorKind::Permission,
                ..
            })
        ));
    }
    let list = desktop::call(&mut observer, "plugin-list", json!({})).await;
    assert_eq!(list["result"][0]["protocol_version"], 2);
    assert_eq!(list["result"][0]["online"], false);
    assert_eq!(
        desktop::call(
            &mut socket,
            "plugin-register",
            json!({"provider":"test-meter"})
        )
        .await["result"]["stale"],
        true
    );
    assert_eq!(
        desktop::call(
            &mut socket,
            "plugin-register",
            json!({"provider":"../forged"})
        )
        .await["error"]["code"],
        -32003
    );
    assert_eq!(
        desktop::call(
            &mut socket,
            "plugin-register",
            json!({"provider":"test-meter","path":"extra"})
        )
        .await["error"]["code"],
        -32602
    );
    assert_eq!(
        desktop::call(&mut socket, "record-start", json!({"path":"forged"})).await["error"]["code"],
        -32602
    );
    let record = desktop::call(&mut socket, "record-start", json!({})).await;
    let id = record["result"]["recording_id"].as_u64().unwrap();
    desktop::worker_poll(&tx).await;
    let p = desktop::call(&mut socket, "scan-start", json!({"device":a()})).await;
    let job = p["result"]["job_id"].as_u64().unwrap();
    assert_eq!(
        desktop::call(&mut observer, "scan-status", json!({"device":a()})).await["result"]
            ["job_id"],
        job
    );
    assert_eq!(
        desktop::call(
            &mut socket,
            "scan-cancel",
            json!({"device":a(),"job_id":job})
        )
        .await["result"]["phase"],
        "restoring"
    );
    for _ in 0..2 {
        let (ack, done) = oneshot::channel();
        tx.send(ipc::Work::ScanStep(ack)).await.unwrap();
        done.await.unwrap();
    }
    let stopped = desktop::call(&mut socket, "record-stop", json!({})).await;
    let bytes = stopped["result"]["bytes"].as_u64().unwrap();
    assert!(bytes > 0);
    let mut payload = Vec::new();
    loop {
        let reply = desktop::call(
            &mut observer,
            "record-read",
            json!({"recording_id":id,"offset":payload.len(),"limit":2048}),
        )
        .await;
        let page: RecordPage = serde_json::from_value(reply["result"].clone()).unwrap();
        payload.extend(page.data);
        assert_eq!(page.next_offset, payload.len() as u64);
        if page.eof {
            break;
        }
    }
    assert_eq!(payload.len() as u64, bytes);
    let lines: Vec<RecordingLine> = std::str::from_utf8(&payload)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(lines
        .iter()
        .any(|l| matches!(&l.event,RecordingEvent::Frame{samples,..} if !samples.is_empty())));
    assert!(lines.iter().any(|l|matches!(&l.event,RecordingEvent::Scanner{progress} if progress.phase==ScanPhase::Cancelled && progress.restored)));
    assert!(desktop::call(
        &mut observer,
        "record-read",
        json!({"recording_id":id,"offset":0,"limit":0})
    )
    .await["error"]
        .is_object());
    // The socket still serves the legacy status request after all v0.3 operations.
    assert!(
        desktop::call(&mut observer, "status", json!({"device":a()})).await["result"]["devices"]
            .is_array()
    );
    let (out, result) = oneshot::channel();
    tx.send(ipc::Work::Shutdown(out)).await.unwrap();
    assert!(result.await.unwrap().unwrap());
    worker.join().unwrap();
}

#[test]
fn untrusted_recording_directory_does_not_block_scanner_recovery() {
    let rig = Rig::new();
    let state = rig.dir.path().join("state");
    ConfigStore::open(&state).unwrap();
    std::fs::write(state.join("recordings"), b"existing regular file").unwrap();
    let mut service = rig.open();
    let (out, result) = oneshot::channel();
    service
        .recording
        .submit(V03Command::RecordStart(RecordStartParams::default()), out);
    assert!(result.blocking_recv().unwrap().is_err());
    start(&mut service).unwrap();
    service.step_scans();
    assert!(service.cleanup().unwrap());
    assert!(service.scan_status(&a()).unwrap().restored);
}
