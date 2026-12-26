use super::*;
use isg_config::ConfigStore;
use isg_protocol::*;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

mod amd_physical;
mod desktop;
mod v03;
mod v04;

const DEVICE: &str = "0000:21:00.0";

#[test]
fn independent_equipment_process() {
    if let Some(root) = std::env::var_os("ISG_DAEMON_TEST_DEVICE") {
        let root = PathBuf::from(root);
        isg_sim::serve(
            &root.join("device.sock"),
            &root.join("equipment"),
            "modern-pair",
            std::env::var("ISG_DAEMON_TEST_DRIVER")
                .unwrap()
                .parse()
                .unwrap(),
        )
        .unwrap();
    }
}

struct Rig {
    dir: TempDir,
    child: Child,
}
impl Rig {
    fn new() -> Self {
        Self::with_driver(570)
    }
    fn with_driver(driver: u32) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::independent_equipment_process",
                "--nocapture",
            ])
            .env("ISG_DAEMON_TEST_DEVICE", dir.path())
            .env("ISG_DAEMON_TEST_DRIVER", driver.to_string())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut rig = Self { dir, child };
        let start = Instant::now();
        while isg_sim::inspect_socket(&rig.socket()).is_err() {
            assert!(rig.child.try_wait().unwrap().is_none(), "equipment exited");
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "equipment startup deadline"
            );
            thread::sleep(Duration::from_millis(25));
        }
        rig
    }
    fn socket(&self) -> PathBuf {
        self.dir.path().join("device.sock")
    }
    fn open(&self) -> service::Service {
        let store = ConfigStore::open(&self.dir.path().join("state")).unwrap();
        let opts = Options::try_parse_from([
            "isgd",
            "--sim",
            "--state-dir",
            self.dir.path().join("state").to_str().unwrap(),
            "--sim-socket",
            self.socket().to_str().unwrap(),
        ])
        .unwrap();
        let mut s = service::Service::new(opts, store).unwrap();
        s.connect().unwrap();
        s.load_policies().unwrap();
        s
    }
    fn observed(&self) -> Value {
        isg_sim::inspect_socket(&self.socket()).unwrap()
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn a() -> PciBdf {
    DEVICE.parse().unwrap()
}
fn trial(id: &str) -> ApplyParams {
    ApplyParams {
        device: a(),
        transaction: id.into(),
        timeout_s: 30,
        settings: vec![
            Setting::PowerLimit { mw: 200_000 },
            Setting::Fan {
                index: 0,
                percent: Some(63),
            },
        ],
    }
}
fn inject(s: &mut service::Service, fault: SimFault) {
    s.inject(InjectParams { device: a(), fault }).unwrap();
}
fn gpu(state: &Value) -> &Value {
    state["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["bdf"] == DEVICE)
        .unwrap()
}

#[test]
fn persistent_trial_recovery_and_verified_retry() {
    let rig = Rig::new();
    {
        let mut s = rig.open();
        let p = trial("independent-stop");
        let report = s.apply(p.clone(), None, None, false).unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Applied);
        assert!(report.pending_confirmation);
        assert_eq!(s.apply(p.clone(), None, None, false).unwrap(), report);
        let changed = ApplyParams { timeout_s: 25, ..p };
        assert_eq!(
            s.apply(changed, None, None, false).unwrap_err().kind,
            ErrorKind::Conflict
        );
        let state = rig.observed();
        assert_eq!(state["writes"].as_array().unwrap().len(), 2);
        assert_eq!(gpu(&state)["power_limit_mw"], 200000);
        assert_eq!(gpu(&state)["fans"][0]["percent"], 63);
    }
    // The equipment holds its state while a new coordinator opens the durable store.
    let mut cleanup = rig.open();
    assert!(cleanup.cleanup().unwrap());
    let state = rig.observed();
    assert_eq!(gpu(&state)["power_limit_mw"], 240000);
    assert_eq!(gpu(&state)["fans"][0]["mode"], "auto");
    assert_eq!(state["writes"].as_array().unwrap().len(), 4);
    assert!(cleanup.cleanup().unwrap());
    assert_eq!(rig.observed()["writes"].as_array().unwrap().len(), 4);
    inject(
        &mut cleanup,
        SimFault::ExternalWrite {
            setting: Setting::Fan {
                index: 1,
                percent: Some(77),
            },
        },
    );
    cleanup
        .dispatch(isg_protocol::Command::Fan(FanRequest::Manual {
            device: a(),
            index: 0,
            percent: 50,
        }))
        .unwrap();
    cleanup
        .apply(
            ApplyParams {
                device: a(),
                transaction: "owned-fan".into(),
                timeout_s: 30,
                settings: vec![Setting::Fan {
                    index: 0,
                    percent: Some(60),
                }],
            },
            None,
            None,
            false,
        )
        .unwrap();
    drop(cleanup);
    let mut next = rig.open();
    assert!(next.cleanup().unwrap());
    let st = rig.observed();
    let writes = st["writes"].as_array().unwrap();
    assert_eq!(writes[writes.len() - 2]["setting"]["percent"], 50);
    assert_eq!(writes.last().unwrap()["setting"]["percent"], Value::Null);
    assert_eq!(gpu(&st)["fans"][0]["mode"], "auto");
    assert_eq!(gpu(&st)["fans"][1]["percent"], 77);
}

#[test]
fn strict_deadline_external_fan_and_hot_trial() {
    let rig = Rig::new();
    let mut s = rig.open();
    let p = trial("deadline");
    s.apply(p.clone(), None, None, false).unwrap();
    inject(&mut s, SimFault::Advance { ms: 30_000 });
    assert_eq!(
        s.confirm(ConfirmParams {
            device: a(),
            transaction: p.transaction
        })
        .unwrap_err()
        .kind,
        ErrorKind::Timeout
    );
    assert_eq!(gpu(&rig.observed())["power_limit_mw"], 240000);
    let p = trial("thermal");
    s.apply(p, None, None, false).unwrap();
    inject(&mut s, SimFault::Temperature { c: 87 });
    assert!(s.trial_for(&a()).unwrap().is_some());
    inject(&mut s, SimFault::Temperature { c: 88 });
    assert!(s.trial_for(&a()).unwrap().is_none());
    inject(
        &mut s,
        SimFault::ExternalWrite {
            setting: Setting::Fan {
                index: 0,
                percent: Some(79),
            },
        },
    );
    let before = rig.observed()["writes"].as_array().unwrap().len();
    assert_eq!(
        s.apply(trial("external-fan"), None, None, false)
            .unwrap_err()
            .kind,
        ErrorKind::Conflict
    );
    assert_eq!(rig.observed()["writes"].as_array().unwrap().len(), before);
    assert_eq!(gpu(&rig.observed())["fans"][0]["percent"], 79);
}

#[test]
fn optional_clock_cap_is_owned_after_confirmation() {
    let rig = Rig::new();
    let mut s = rig.open();
    inject(&mut s, SimFault::LockReadback { available: false });
    let curve = VfCurve {
        points: [1200., 1230., 1260., 1290.]
            .into_iter()
            .zip([10., 10., 0., -30.])
            .enumerate()
            .map(|(i, (base_mhz, offset_mhz))| VfPoint {
                mv: 800. + i as f64 * 10.,
                base_mhz,
                offset_mhz,
            })
            .collect(),
        lock: VfLock::None,
    };
    let make = |id: &str, opt| CommandVf::Apply {
        device: a(),
        curve: curve.clone(),
        pstate: 0,
        transaction: id.into(),
        accept_driver_ack_and_default_reset: opt,
    };
    use isg_protocol::{Command as RpcCommand, VfRequest as CommandVf};
    let strict = s.dispatch(RpcCommand::Vf(make("strict", false))).unwrap();
    assert_eq!(strict["outcome"], "rejected");
    assert!(rig.observed()["writes"].as_array().unwrap().is_empty());
    let report = s.dispatch(RpcCommand::Vf(make("opt", true))).unwrap();
    assert_eq!(report["outcome"], "applied");
    assert_eq!(report["optional_clock_cap"]["accepted"], true);
    assert!(report["optional_clock_cap"]["configured_readback"].is_null());
    s.confirm(ConfirmParams {
        device: a(),
        transaction: "opt".into(),
    })
    .unwrap();
    drop(s);
    let mut cleanup = rig.open();
    assert!(!cleanup.cleanup().unwrap());
    let n = rig.observed()["writes"].as_array().unwrap().len();
    assert!(!cleanup.cleanup().unwrap());
    assert_eq!(rig.observed()["writes"].as_array().unwrap().len(), n);
    let owner = cleanup.store.optional_caps().unwrap().pop().unwrap();
    assert!(owner.reset_claimed);
    assert_eq!(owner.reset_accepted, Some(true));
    inject(&mut cleanup, SimFault::LockReadback { available: true });
    assert!(cleanup.cleanup().unwrap());
    assert!(cleanup.store.optional_caps().unwrap().is_empty());
}

#[test]
fn local_socket_refuses_file_and_symlink_replacement() {
    use std::os::unix::fs::symlink;
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("ctl.sock");
    std::fs::write(&path, b"keep").unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .unwrap();
    let _entered = rt.enter();
    assert!(os::SocketPath::bind(&path, 0o666).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"keep");
    let link = d.path().join("alias.sock");
    symlink(Path::new("ctl.sock"), &link).unwrap();
    assert!(os::SocketPath::bind(&link, 0o666).is_err());
}

struct LoginManager;
#[zbus::interface(name = "org.freedesktop.login1.Manager")]
impl LoginManager {
    #[zbus(property)]
    fn preparing_for_sleep(&self) -> bool {
        false
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authentic_logind_signal_withdraws_and_rebinds() {
    let dir = tempfile::tempdir().unwrap();
    let address = format!("unix:path={}", dir.path().join("bus").display());
    let mut process = tokio::process::Command::new("dbus-daemon")
        .args([
            "--session",
            "--nofork",
            "--nopidfile",
            "--address",
            &address,
        ])
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !dir.path().join("bus").exists() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let proxy = zbus::connection::Builder::address(address.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    let source = zbus::connection::Builder::address(address.as_str())
        .unwrap()
        .name("org.freedesktop.login1")
        .unwrap()
        .serve_at("/org/freedesktop/login1", LoginManager)
        .unwrap()
        .build()
        .await
        .unwrap();
    let (control, mut messages) = tokio::sync::mpsc::channel(16);
    let rig = Rig::new();
    let mut service = rig.open();
    let gate = service.suspend_gate.clone();
    let watch =
        tokio::spawn(async move { logind::subscribe_on(proxy, &control, &gate).await.unwrap() });
    let previously = service.bus.epoch();
    service
        .apply(trial("sleep-rollback"), None, None, false)
        .unwrap();
    for edge in [true, true, false, false] {
        let wait = Instant::now() + Duration::from_secs(10);
        loop {
            source
                .emit_signal(
                    None::<&str>,
                    "/org/freedesktop/login1",
                    "org.freedesktop.login1.Manager",
                    "PrepareForSleep",
                    &edge,
                )
                .await
                .unwrap();
            if let Ok(Some(ipc::Work::Sleep(actual, reply))) =
                tokio::time::timeout(Duration::from_millis(100), messages.recv()).await
            {
                let res = service.transition(actual);
                let _ = reply.send(res.clone());
                res.unwrap();
                if actual == edge {
                    break;
                }
            }
            assert!(Instant::now() < wait, "logind signal did not arrive");
        }
        assert_eq!(service.sleeping, edge);
        assert!(service.trial_for(&a()).unwrap().is_none());
        assert_eq!(gpu(&rig.observed())["fans"][0]["mode"], "auto");
        if edge {
            assert!(service.apply(trial("sleeping"), None, None, false).is_err());
            assert_eq!(service.bus.epoch(), previously);
        } else {
            assert_ne!(service.bus.epoch(), previously);
        }
    }
    watch.abort();
    process.kill().await.unwrap();
}

#[test]
fn automatic_clock_scope_is_resolved_before_persistence() {
    for driver in [535, 570] {
        let rig = Rig::with_driver(driver);
        let mut service = rig.open();
        let caps = service.caps.clone();
        let bdf = if driver == 535 {
            a()
        } else {
            "0000:42:00.0".parse().unwrap()
        };
        let p = ApplyParams {
            device: bdf.clone(),
            transaction: "automatic".into(),
            timeout_s: 30,
            settings: vec![Setting::ClockOffset {
                domain: ClockDomain::Memory,
                pstate: AUTO_CLOCK_PSTATE,
                mhz: 50,
            }],
        };
        let call = || isg_protocol::Command::Apply(p.clone());
        let report = service.dispatch(call()).unwrap();
        if driver == 535 {
            assert_eq!(report["outcome"], "applied");
            assert_eq!(report["steps"][0]["requested"]["pstate"], u32::MAX);
            assert_eq!(service.dispatch(call()).unwrap(), report);
            let trial = service.trial_for(&bdf).unwrap().unwrap();
            assert_eq!(
                trial.requested[0].field(),
                Field::ClockOffset {
                    domain: ClockDomain::Memory,
                    pstate: u32::MAX
                }
            );
        } else {
            assert_ne!(report["outcome"], "applied");
            assert_eq!(report["steps"][0]["requested"]["pstate"], 0);
            assert!(rig.observed()["writes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|w| w["setting"]["pstate"] != u32::MAX));
        }
        assert_eq!(caps.len(), if driver == 535 { 1 } else { 2 });
    }
}

#[test]
fn observed_fan_baseline_retires_the_unwritten_target() {
    let rig = Rig::new();
    let mut s = rig.open();
    s.dispatch(isg_protocol::Command::Fan(FanRequest::Manual {
        device: a(),
        index: 0,
        percent: 50,
    }))
    .unwrap();
    let cap = s.writable(&a()).unwrap();
    let prior = Setting::Fan {
        index: 0,
        percent: Some(50),
    };
    let next = Setting::Fan {
        index: 0,
        percent: Some(60),
    };
    let t = Trial {
        identity: cap.identity.clone(),
        transaction: "pre-setter".into(),
        boot_id: s.boot.clone(),
        deadline_ns: s.now().unwrap() + 30_000_000_000,
        before: vec![prior.clone()],
        requested: vec![next.clone()],
        profile: None,
        optional_clock_cap: None,
        phase: TrialPhase::Pending,
    };
    s.store.begin_trial_with_timeout(&t, 30).unwrap();
    s.store.record_attempt(&a(), &t.transaction, &next).unwrap();
    s.record_fan_target(&cap, &next, &prior).unwrap();
    drop(s);
    let mut recovery = rig.open();
    let restored = recovery.recover(&t, "restart before setter").unwrap();
    assert_eq!(restored.outcome, ApplyOutcome::Restored);
    let owner = recovery.store.owned_fans().unwrap().pop().unwrap();
    assert_eq!((owner.expected_percent, owner.previous_percent), (50, None));
    inject(&mut recovery, SimFault::ExternalWrite { setting: next });
    let writes = rig.observed()["writes"].as_array().unwrap().len();
    assert!(recovery.cleanup().unwrap());
    let end = rig.observed();
    assert_eq!(writes, end["writes"].as_array().unwrap().len());
    assert_eq!(gpu(&end)["fans"][0]["percent"], 60);
}
