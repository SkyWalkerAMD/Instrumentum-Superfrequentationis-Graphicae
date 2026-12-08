use super::*;
use crate::scenario::ScenarioRun;
use isg_protocol::Command as Rpc;
use serde_json::json;
use std::sync::Arc;
use tokio::{
    net::UnixStream,
    sync::{mpsc, oneshot, watch},
};

pub(super) fn open_connection(
    tx: &ipc::Control,
    frames: &watch::Receiver<Option<Arc<ipc::Publication>>>,
    group: Option<libc::gid_t>,
) -> UnixStream {
    let (client, peer) = UnixStream::pair().unwrap();
    tokio::spawn(ipc::connection(peer, group, tx.clone(), frames.clone()));
    client
}

pub(super) async fn call(s: &mut UnixStream, method: &str, params: Value) -> Value {
    write_frame(
        s,
        &json!({"jsonrpc":"2.0","id":7,"method":method,"params":params}),
    )
    .await
    .unwrap();
    result_frame(s).await
}

async fn result_frame(s: &mut UnixStream) -> Value {
    let bytes = tokio::time::timeout(Duration::from_secs(5), read_frame(s))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub(super) async fn worker_poll(tx: &ipc::Control) {
    let (send, done) = oneshot::channel();
    tx.send(ipc::Work::Poll(send)).await.unwrap();
    done.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_socket_identity_deltas_and_observable_watchdog() {
    let rig = Rig::new();
    let service = rig.open();
    let (tx, rx) = mpsc::channel(32);
    let (publish, frames) = watch::channel(None);
    let (state, _) = watch::channel((service.bus.epoch(), false));
    let (ready, initialized) = oneshot::channel();
    let worker = thread::spawn(move || ipc::worker(service, rx, publish, state, ready));
    initialized.await.unwrap();
    let gid = nix::unistd::getegid().as_raw();
    let mut admin = open_connection(&tx, &frames, Some(gid));
    let mut observer = open_connection(&tx, &frames, None);
    let who = call(&mut observer, "whoami", json!({})).await;
    let is_root = nix::unistd::geteuid().is_root();
    assert_eq!(
        who["result"],
        json!({"can_write":is_root,"sim_mode":true,
        "effective_role": if is_root {"administrator"} else {"monitor"}})
    );
    assert_eq!(
        call(&mut admin, "whoami", json!({})).await["result"]["can_write"],
        true
    );
    assert_eq!(
        call(&mut admin, "whoami", json!({"can_write":true})).await["error"]["code"],
        -32602
    );
    // Exercise both permission decisions even when the test process itself runs as root.
    for command in [
        DesktopCommand::SafeguardAck(DeviceParams { device: a() }),
        DesktopCommand::SimScenario(ScenarioParams {
            device: a(),
            scenario: SimScenario::WatchdogTimeout,
        }),
    ] {
        let (out, result) = oneshot::channel();
        tx.send(ipc::Work::Request(
            Box::new(ipc::Method::Desktop(command)),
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
    if !is_root {
        assert_eq!(
            call(&mut observer, "safeguard-ack", json!({"device":a()})).await["error"]["code"],
            -32003
        );
    }
    let selected = json!({"device":a()});
    let first = call(&mut observer, "telemetry-delta", selected.clone()).await["result"].clone();
    assert_eq!(first["reset"], true);
    assert!(!first["samples"].as_array().unwrap().is_empty());
    let same = json!({"device":a(),"cursor":first["cursor"]});
    let empty = call(&mut observer, "telemetry-delta", same.clone()).await;
    assert_eq!(empty["result"]["reset"], false);
    assert_eq!(empty["result"]["samples"], json!([]));
    assert_eq!(
        call(&mut admin, "telemetry-delta", same.clone()).await["result"]["reset"],
        true
    );
    assert!(call(
        &mut admin,
        "sim-inject",
        json!({"device":a(),"fault":{"kind":"temperature","c":61}})
    )
    .await["error"]
        .is_null());
    let changed = call(&mut observer, "telemetry-delta", same.clone()).await["result"].clone();
    assert!(changed["samples"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["metric"] == "gpu_temperature" && s["value"] == 61.0));
    let other: PciBdf = "0000:42:00.0".parse().unwrap();
    assert!(call(
        &mut admin,
        "sim-inject",
        json!({"device":a(),"fault":{"kind":"psu_binding","connector":"c0","device":other}})
    )
    .await["error"]
        .is_null());
    let removal = call(
        &mut observer,
        "telemetry-delta",
        json!({"device":a(),"cursor":changed["cursor"]}),
    )
    .await;
    assert!(removal["result"]["removed"]
        .as_array()
        .unwrap()
        .iter()
        .any(|k| k["channel_id"] == "c0.pin1"));
    assert_eq!(
        call(
            &mut admin,
            "sim-scenario",
            json!({"device":a(),"scenario":"pin-imbalance"})
        )
        .await["error"]["code"],
        -32009
    );
    assert_eq!(
        call(
            &mut observer,
            "telemetry-delta",
            json!({"device":other,"cursor":first["cursor"]})
        )
        .await["result"]["reset"],
        true
    );
    assert_eq!(
        call(&mut observer, "telemetry-delta", same.clone()).await["result"]["reset"],
        true
    );
    let prior =
        call(&mut observer, "telemetry-delta", selected.clone()).await["result"]["cursor"].clone();
    for _ in 0..9 {
        call(&mut observer, "telemetry-delta", selected.clone()).await;
    }
    assert_eq!(
        call(
            &mut observer,
            "telemetry-delta",
            json!({"device":a(),"cursor":prior})
        )
        .await["result"]["reset"],
        true
    );
    for preparing in [true, false] {
        assert!(call(
            &mut admin,
            "sim-inject",
            json!({"device":a(),"fault":{"kind":"sleep","preparing":preparing}})
        )
        .await["error"]
            .is_null());
    }
    let rebound = call(&mut observer, "telemetry-delta", same).await;
    assert_eq!(rebound["result"]["reset"], true);
    assert_ne!(
        rebound["result"]["cursor"]["bus_epoch"],
        first["cursor"]["bus_epoch"]
    );

    write_frame(
        &mut admin,
        &json!({"jsonrpc":"2.0","id":9,"method":"sim-scenario",
        "params":{"device":a(),"scenario":"watchdog-timeout"}}),
    )
    .await
    .unwrap();
    let wait = Instant::now();
    let active = loop {
        let status =
            call(&mut observer, "watchdog-status", selected.clone()).await["result"].clone();
        if !status["transaction"].is_null() {
            break status;
        }
        assert!(wait.elapsed() < Duration::from_secs(3));
        tokio::task::yield_now().await;
    };
    assert_eq!(active["phase"], "pending");
    assert_eq!(active["remaining_ms"], 1000);
    worker_poll(&tx).await;
    let last = call(&mut observer, "watchdog-status", selected.clone()).await["result"].clone();
    assert_eq!(last["remaining_ms"], 1);
    assert_eq!(
        last["deadline_mono_ns"].as_u64().unwrap() - last["observed_mono_ns"].as_u64().unwrap(),
        1_000_000
    );
    worker_poll(&tx).await;
    let completed = result_frame(&mut admin).await;
    assert_eq!(completed["result"]["applied_steps"], 2, "{completed}");
    let idle = call(&mut observer, "watchdog-status", selected).await;
    assert!(
        idle["result"]["transaction"].is_null() && idle["result"]["deadline_mono_ns"].is_null()
    );
    assert!(idle["result"]["remaining_ms"].is_null() && idle["result"]["phase"].is_null());
    let (out, done) = oneshot::channel();
    tx.send(ipc::Work::Shutdown(out)).await.unwrap();
    assert!(done.await.unwrap().unwrap());
    worker.join().unwrap();
}

#[test]
fn desktop_vf_preview_uses_exact_planner_without_device_writes() {
    let rig = Rig::new();
    let mut service = rig.open();
    let mut curve = VfCurve {
        points: (0..256)
            .map(|i| VfPoint {
                mv: 600.0 + i as f64,
                base_mhz: 1200.0 + i as f64,
                offset_mhz: 9000.0,
            })
            .collect(),
        lock: VfLock::Frequency { mhz: 9999 },
    };
    let preview = service
        .vf_preview(VfPreviewParams {
            device: a(),
            curve: curve.clone(),
            pstate: automatic_clock_pstate(),
        })
        .unwrap();
    let old = service
        .dispatch(Rpc::Vf(VfRequest::Plan {
            device: a(),
            curve: curve.clone(),
            pstate: automatic_clock_pstate(),
        }))
        .unwrap();
    assert_eq!(serde_json::to_value(&preview.plan).unwrap(), old);
    assert_eq!(preview.plan.error_mhz.len(), 256);
    assert_eq!(preview.voltage_mv[255], 855.0);
    assert_eq!(preview.target_mhz[3], 10203.0);
    assert!(preview
        .clamp_notes
        .iter()
        .any(|n| n.contains("256 point offsets")));
    assert!(preview.clamp_notes.iter().any(|n| n.contains("9999 MHz")));
    curve.points.truncate(2);
    assert!(service
        .dispatch(Rpc::Vf(VfRequest::Plan {
            device: a(),
            curve: curve.clone(),
            pstate: 0
        }))
        .is_ok());
    assert_eq!(
        service
            .vf_preview(VfPreviewParams {
                device: a(),
                curve,
                pstate: 0
            })
            .unwrap_err()
            .kind,
        ErrorKind::Invalid
    );
    assert!(rig.observed()["writes"].as_array().unwrap().is_empty());
}

fn replay(service: &mut service::Service, scenario: SimScenario) -> ScenarioResult {
    let mut run = ScenarioRun::start(
        service,
        ScenarioParams {
            device: a(),
            scenario,
        },
    )
    .unwrap();
    let result = loop {
        if let Some(result) = run.advance(service).unwrap() {
            break result;
        }
    };
    run.finish(service, false).unwrap();
    assert_eq!(
        result.applied_steps as usize,
        isg_sim::scenario_steps(scenario, &a()).len()
    );
    result
}

#[test]
fn desktop_scenarios_observe_actual_fans_power_pins_and_rollback() {
    let rig = Rig::new();
    let mut service = rig.open();
    service.poll().unwrap();
    let unconfigured = service.guard_detail(a()).unwrap();
    assert!(unconfigured
        .connectors
        .iter()
        .any(|c| c.connector == "c0" && c.policy.is_none() && c.latest.is_some()));
    replay(&mut service, SimScenario::ThermalCycle);
    assert_eq!(gpu(&rig.observed())["fans"][0]["percent"], 40);
    replay(&mut service, SimScenario::PinImbalance);
    let guard = service.guard_detail(a()).unwrap();
    assert_eq!(
        (
            guard.default_mw,
            guard.device_min_mw,
            guard.protection_ceiling_mw
        ),
        (Some(240_000), Some(200_000), Some(200_000))
    );
    let frame = guard
        .connectors
        .iter()
        .find(|c| c.connector == "c0")
        .unwrap()
        .latest
        .as_ref()
        .unwrap();
    assert_eq!(
        frame.pins_ma,
        [5800, 5900, 6000, 8600, 10900, 5900].map(Some)
    );
    assert_eq!(frame.firmware_alarm, Some(false));
    assert!(!frame.currents_stale);
    assert!(guard.events.iter().any(|e| e
        .message
        .contains("previous 240000 mW, requested 200000 mW, configured readback 200000 mW")));
    assert!(guard
        .events
        .windows(2)
        .all(|p| p[0].at_mono_ns <= p[1].at_mono_ns));
    let ack = service.acknowledge_guard(a()).unwrap();
    assert!(ack.acknowledged);
    assert_eq!(
        service.acknowledge_guard(a()).unwrap().events.len(),
        ack.events.len()
    );
    let mut alarm = frame.clone();
    inject(&mut service, SimFault::Advance { ms: 1 });
    alarm.alarm_at_ns = Some(service.now().unwrap());
    alarm.firmware_alarm = Some(true);
    inject(&mut service, SimFault::Psu { frame: alarm });
    assert!(!service.guard_detail(a()).unwrap().acknowledged);
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 200000);
    replay(&mut service, SimScenario::StaleTelemetry);
    let stale = service
        .guard_detail(a())
        .unwrap()
        .connectors
        .into_iter()
        .find(|c| c.connector == "c0")
        .unwrap()
        .latest
        .unwrap();
    assert!(stale.currents_stale && !stale.alarm_stale);
    assert_eq!(stale.firmware_alarm, Some(false));
    replay(&mut service, SimScenario::ExternalFan);
    assert_eq!(gpu(&rig.observed())["fans"][0]["percent"], 77);
    inject(
        &mut service,
        SimFault::ExternalWrite {
            setting: Setting::Fan {
                index: 0,
                percent: Some(55),
            },
        },
    );
    replay(&mut service, SimScenario::ExternalFan);
    assert_eq!(gpu(&rig.observed())["fans"][0]["percent"], 77);
    assert!(service
        .store
        .owned_fans()
        .unwrap()
        .iter()
        .all(|f| f.identity.bdf != a() || f.index != 0));
    replay(&mut service, SimScenario::DriverMix);
    replay(&mut service, SimScenario::WatchdogTimeout);
    assert!(service.trial_for(&a()).unwrap().is_none());
    let observed = rig.observed();
    assert_eq!(gpu(&observed)["power_limit_mw"], 200000);
    assert_eq!(gpu(&observed)["fans"][0]["percent"], 77);
    let n = observed["writes"].as_array().unwrap().len();
    service.opts.sim = false;
    assert!(matches!(
        ScenarioRun::start(
            &mut service,
            ScenarioParams {
                device: a(),
                scenario: SimScenario::PinImbalance
            }
        ),
        Err(IsgError {
            kind: ErrorKind::Unsupported,
            ..
        })
    ));
    assert_eq!(rig.observed()["writes"].as_array().unwrap().len(), n);
}

#[test]
fn desktop_bootguard_reports_the_selected_revision_pending_and_maintenance() {
    let rig = Rig::new();
    let mut service = rig.open();
    let id = service.cap(&a()).unwrap().identity;
    let profile = Profile {
        version: SCHEMA_VERSION,
        name: "boot-draft".into(),
        bdf: a(),
        uuid: id.uuid,
        settings: vec![Setting::PowerLimit { mw: 220_000 }],
    };
    service
        .dispatch(Rpc::Profile(ProfileRequest::Save { profile }))
        .unwrap();
    service
        .dispatch(Rpc::Profile(ProfileRequest::SetStartup {
            device: a(),
            name: Some("boot-draft".into()),
        }))
        .unwrap();
    assert!(service.bootguard_status(a()).unwrap().inhibited);
    service
        .dispatch(Rpc::Profile(ProfileRequest::Apply {
            device: a(),
            name: "boot-draft".into(),
            transaction: "boot-test".into(),
        }))
        .unwrap();
    let pending = service.bootguard_status(a()).unwrap();
    assert_eq!(pending.pending_transaction.as_deref(), Some("boot-test"));
    assert_eq!(pending.startup_profile.as_deref(), Some("boot-draft"));
    assert!(pending.inhibited);
    service
        .confirm(ConfirmParams {
            device: a(),
            transaction: "boot-test".into(),
        })
        .unwrap();
    assert!(!service.bootguard_status(a()).unwrap().inhibited);
    service
        .dispatch(Rpc::Profile(ProfileRequest::Maintenance {
            device: a(),
            enabled: true,
        }))
        .unwrap();
    let maintenance = service.bootguard_status(a()).unwrap();
    assert!(
        maintenance.maintenance
            && maintenance.inhibited
            && maintenance.pending_transaction.is_none()
    );
}

#[test]
fn desktop_deadlines_use_linux_boottime_and_refuse_a_foreign_virtual_clock() {
    let rig = Rig::new();
    let mut simulated = rig.open();
    let cap = simulated.cap(&a()).unwrap();
    let real = ConfigStore::open(&rig.dir.path().join("clock-state")).unwrap();
    let mut clock_service = service::Service::new(
        Options::try_parse_from([
            "isgd",
            "--state-dir",
            rig.dir.path().join("clock-state").to_str().unwrap(),
        ])
        .unwrap(),
        real,
    )
    .unwrap();
    clock_service.caps.push(cap.clone());
    clock_service
        .store
        .verify_binding_on_boot(&cap.identity, &clock_service.boot)
        .unwrap();
    let before = isg_telemetry_bus::boottime_ns().unwrap();
    let deadline_ns = before + 1_500_000_001;
    let trial = Trial {
        identity: cap.identity,
        transaction: "clock-observation".into(),
        boot_id: clock_service.boot.clone(),
        deadline_ns,
        before: vec![Setting::PowerLimit { mw: 240_000 }],
        requested: vec![Setting::PowerLimit { mw: 220_000 }],
        phase: TrialPhase::Pending,
        profile: None,
        optional_clock_cap: None,
    };
    clock_service.store.begin_trial(&trial).unwrap();
    let status = clock_service.watchdog_status(a()).unwrap();
    let after = isg_telemetry_bus::boottime_ns().unwrap();
    assert!((before..=after).contains(&status.observed_mono_ns));
    assert_eq!(status.deadline_mono_ns, Some(deadline_ns));
    assert_eq!(
        status.remaining_ms,
        Some(
            deadline_ns
                .saturating_sub(status.observed_mono_ns)
                .div_ceil(1_000_000)
        )
    );

    inject(&mut simulated, SimFault::Advance { ms: 5000 });
    assert_eq!(
        simulated.watchdog_status(a()).unwrap().observed_mono_ns,
        simulated.now().unwrap()
    );
    isg_sim::program_socket(
        &rig.socket(),
        &a(),
        isg_sim::Program::ColdBoot {
            boot_id: "new-equipment-boot".into(),
        },
    )
    .unwrap();
    assert_eq!(
        simulated.watchdog_status(a()).unwrap_err().kind,
        ErrorKind::Stale
    );
    assert!(matches!(
        simulated.delta_snapshot(Some(a())),
        Err(IsgError {
            kind: ErrorKind::Stale,
            ..
        })
    ));
    assert!(rig.observed()["writes"].as_array().unwrap().is_empty());
}
