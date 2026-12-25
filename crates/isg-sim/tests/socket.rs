#![cfg(target_os = "linux")]

mod common;

use isg_nvml_hal::GpuBackend;
use isg_protocol::{Field, PciBdf, Setting, SimFault};
use isg_sim::{inspect_socket, program_socket, Program, VirtualClient};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Running(Child);
fn private_child_dir(path: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}
fn simulator_binary() -> std::ffi::OsString {
    std::env::var_os("ISG_TEST_SIM_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_isg-sim").into())
}
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "timeout waiting for process barrier"
        );
        std::thread::sleep(Duration::from_millis(10))
    }
}
fn server(socket: &Path, dir: &Path) -> Running {
    let child = start(socket, dir);
    wait_until(|| inspect_socket(socket).is_ok());
    child
}
fn start(socket: &Path, dir: &Path) -> Running {
    Running(
        Command::new(simulator_binary())
            .arg("serve")
            .arg("--socket")
            .arg(socket)
            .arg("--state-dir")
            .arg(dir)
            .args(["--driver", "570", "--family", "modern-pair"])
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

#[test]
fn scanner_and_hal_share_the_physical_gpu_and_a_journal_can_restore_after_reconnect() {
    use isg_protocol::{ErrorKind, VfLock};
    use isg_scanner_engine::{LoadOutcome, ScanBackend};
    let dir = common::private_dir();
    let socket = dir.path().join("device.sock");
    let _server = server(&socket, &dir.path().join("equipment"));
    let mut hal = VirtualClient::connect(&socket).unwrap();
    let id = hal.devices().unwrap()[0].identity.clone();
    program_socket(
        &socket,
        &id.bdf,
        Program::ScannerBaseline {
            offsets_mhz: (0..256).map(|i| i % 11).collect(),
            lock: VfLock::Node { index: 41 },
        },
    )
    .unwrap();
    let mut chip = hal.scanner_session().for_device(&id);
    let baseline = chip.baseline().unwrap();
    assert_eq!(chip.request_offset(2, 74).unwrap(), 70);
    assert_eq!(chip.load_round(2, 5000).unwrap(), LoadOutcome::Stable);
    assert_ne!(chip.baseline().unwrap(), baseline);
    assert_eq!(hal.virtual_now_ns(), Some(5_000_000_000));
    hal.write(&id.bdf, &Setting::PowerLimit { mw: 145_000 })
        .unwrap();
    drop(chip);
    drop(hal);

    let mut restarted = VirtualClient::connect(&socket).unwrap();
    let mut recovery = restarted.scanner_session().for_device(&id);
    recovery.restore(&baseline).unwrap();
    assert_eq!(recovery.baseline().unwrap(), baseline);
    assert_eq!(
        restarted.enforced_power_limit(&id.bdf).unwrap(),
        Some(145_000)
    );
    program_socket(&socket, &id.bdf, Program::GpuReset).unwrap();
    assert_eq!(
        recovery.restore(&baseline).unwrap_err().kind,
        ErrorKind::Conflict
    );
}

#[test]
fn socket_paths_refuse_unsafe_directories_and_existing_entries() {
    use std::{
        fs,
        os::unix::{fs::symlink, net::UnixListener},
    };
    let tmp = common::private_dir();
    let marker = tmp.path().join("marker");
    fs::write(&marker, b"outside fixture").unwrap();
    let real = tmp.path().join("real.sock");
    let _real = UnixListener::bind(&real).unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
    for kind in [
        "symlink",
        "hardlink",
        "file",
        "writable_parent",
        "symlink_parent",
        "writable_socket",
        "nonprivate_socket",
    ] {
        let parent = tmp.path().join(kind);
        if kind == "symlink_parent" {
            symlink(tmp.path(), &parent).unwrap()
        } else {
            private_child_dir(&parent)
        }
        let target = parent.join("target.sock");
        match kind {
            "symlink" => symlink(&marker, &target).unwrap(),
            "hardlink" => fs::hard_link(&real, &target).unwrap(),
            "file" => fs::write(&target, b"occupied").unwrap(),
            "writable_parent" => {
                fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap()
            }
            "writable_socket" | "nonprivate_socket" => {
                drop(UnixListener::bind(&target).unwrap());
                let mode = if kind == "nonprivate_socket" {
                    0o644
                } else {
                    0o666
                };
                fs::set_permissions(&target, fs::Permissions::from_mode(mode)).unwrap()
            }
            _ => {}
        }
        let mut child = start(&target, &tmp.path().join(format!("{kind}-state")));
        wait_until(|| child.0.try_wait().unwrap().is_some());
        assert!(!child.0.wait().unwrap().success());
        assert!(inspect_socket(&target).is_err());
        assert_eq!(fs::read(&marker).unwrap(), b"outside fixture");
        match kind {
            "symlink" => assert_eq!(fs::read_link(&target).unwrap(), marker),
            "file" => assert_eq!(fs::read(&target).unwrap(), b"occupied"),
            "writable_parent" | "symlink_parent" => assert!(!target.exists()),
            _ => assert!(target.exists()),
        }
    }
}

#[test]
#[ignore = "child helper spawned by root listener test"]
fn foreign_listener_fixture() {
    use std::{fs, io::Read, os::unix::net::UnixListener};
    let dir = std::env::var_os("ISG_TEST_FOREIGN_LISTENER_DIR")
        .expect("ISG_TEST_FOREIGN_LISTENER_DIR must be set");
    let dir = Path::new(&dir);
    // This is a purpose-built child test process. The kernel records its new UID on listen().
    assert_eq!(unsafe { libc::setgid(65534) }, 0);
    assert_eq!(unsafe { libc::setuid(65534) }, 0);
    let listener = UnixListener::bind(dir.join("device.sock")).unwrap();
    fs::write(dir.join("ready"), b"listen").unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(
        stream.read(&mut [0u8; 1]).unwrap(),
        0,
        "the client sent data before authenticating the peer"
    );
}

#[test]
#[ignore = "requires root to test foreign listener peer UID"]
fn kernel_listener_uid_is_checked_before_the_first_frame_when_run_as_root() {
    use std::{fs, os::unix::fs::chown};
    assert_eq!(unsafe { libc::geteuid() }, 0, "must run as root");
    let fixture = common::private_dir();
    fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o711)).unwrap();
    let dir = fixture.path().join("listener");
    private_child_dir(&dir);
    chown(&dir, Some(65534), Some(65534)).unwrap();
    let mut child = Running(
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "foreign_listener_fixture"])
            .env("ISG_TEST_FOREIGN_LISTENER_DIR", &dir)
            .spawn()
            .unwrap(),
    );
    wait_until(|| dir.join("ready").exists());
    let socket = dir.join("device.sock");
    // A trusted pathname and socket owner alone do not authenticate the listening process.
    chown(&dir, Some(0), Some(0)).unwrap();
    chown(&socket, Some(0), Some(0)).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let err = VirtualClient::connect(&socket)
        .err()
        .expect("foreign listener accepted");
    assert_eq!(err.kind, isg_protocol::ErrorKind::Permission);
    wait_until(|| child.0.try_wait().unwrap().is_some());
    assert!(child.0.wait().unwrap().success());
}

#[test]
fn two_state_directories_cannot_replace_each_others_live_listener() {
    use std::{fs, os::unix::net::UnixListener};
    let tmp = common::private_dir();
    let sock = tmp.path().join("shared.sock");
    drop(UnixListener::bind(&sock).unwrap());
    fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();
    let mut a = start(&sock, &tmp.path().join("first"));
    let mut b = start(&sock, &tmp.path().join("second"));
    wait_until(|| {
        inspect_socket(&sock).is_ok()
            && (a.0.try_wait().unwrap().is_some() || b.0.try_wait().unwrap().is_some())
    });
    let first = a.0.try_wait().unwrap();
    let second = b.0.try_wait().unwrap();
    assert!(first.is_some() ^ second.is_some());
    assert!(!first.or(second).unwrap().success());
    assert_eq!(
        inspect_socket(&sock).unwrap()["devices"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
#[test]
fn busy_runtime_directory_keeps_the_previous_endpoint() {
    use std::{
        fs,
        os::unix::{fs::MetadataExt, net::UnixListener},
    };
    let tmp = common::private_dir();
    let socket = tmp.path().join("previous.sock");
    drop(UnixListener::bind(&socket).unwrap());
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let old = fs::metadata(&socket).unwrap().ino();
    let guard = fs::File::open(tmp.path()).unwrap();
    guard.lock().unwrap();
    let mut sim = start(&socket, &tmp.path().join("equipment"));
    wait_until(|| sim.0.try_wait().unwrap().is_some());
    assert!(!sim.0.wait().unwrap().success());
    assert_eq!(fs::metadata(&socket).unwrap().ino(), old);
}
#[test]
fn simulated_control_process() {
    let Some(path) = std::env::var_os("ISG_TEST_EQUIPMENT_SOCKET") else {
        return;
    };
    let mut hw = VirtualClient::connect(Path::new(&path)).unwrap();
    let a: PciBdf = "0000:21:00.0".parse().unwrap();
    hw.set_context("process-trial");
    hw.write(
        &a,
        &Setting::Fan {
            index: 0,
            percent: Some(63),
        },
    )
    .unwrap();
    hw.write(&a, &Setting::PowerLimit { mw: 200000 }).unwrap();
    assert_eq!(
        hw.read(&a, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 200000 }
    );
    loop {
        std::thread::park()
    }
}
#[test]
fn independent_device_survives_client_sigkill_and_device_restart() {
    let tmp = common::private_dir();
    let sock = tmp.path().join("equipment.sock");
    let dir = tmp.path().join("equipment");
    let producer = server(&sock, &dir);
    assert_eq!(
        std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut writer = Running(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "simulated_control_process"])
            .env("ISG_TEST_EQUIPMENT_SOCKET", &sock)
            .stdout(Stdio::null())
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let pid = writer.0.id();
    wait_until(|| {
        inspect_socket(&sock).unwrap()["writes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| {
                w["pid"] == pid && w["tx_id"] == "process-trial" && w["readback_status"] == "ok"
            })
    });
    writer.0.kill().unwrap();
    let status = writer.0.wait().unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    let observer = Command::new(simulator_binary())
        .arg("inspect")
        .arg("--socket")
        .arg(&sock)
        .output()
        .unwrap();
    assert!(observer.status.success());
    let view: Value = serde_json::from_slice(&observer.stdout).unwrap();
    assert_eq!(view["devices"][0]["fans"][0]["mode"], "manual");
    assert_eq!(view["devices"][0]["power_limit_mw"], 200000);
    assert_eq!(view["writes"].as_array().unwrap().len(), 2);
    let a: PciBdf = "0000:21:00.0".parse().unwrap();
    program_socket(&sock, &a, Program::At { at_ms: 17 }).unwrap();
    let mut client = VirtualClient::connect(&sock).unwrap();
    assert_eq!(client.virtual_now_ns(), Some(17_000_000));
    client
        .inject(&a, &SimFault::LockReadback { available: true })
        .unwrap();
    drop(producer);
    assert!(client.read(&a, &Field::PowerLimit).is_err());
    let _again = server(&sock, &dir);
    let mut fresh = VirtualClient::connect(&sock).unwrap();
    assert_eq!(fresh.virtual_now_ns(), Some(17_000_000));
    assert!(fresh.devices().unwrap()[0].locked_clock_readback);
    assert_eq!(
        fresh.read(&a, &Field::Fan { index: 0 }).unwrap(),
        Setting::Fan {
            index: 0,
            percent: Some(63)
        }
    );
    let reopened = inspect_socket(&sock).unwrap();
    let last_read = reopened["operations"].as_array().unwrap().last().unwrap();
    assert!(
        last_read["session"].as_u64().unwrap() > view["writes"][0]["session"].as_u64().unwrap()
    );
    assert_eq!(
        inspect_socket(&sock).unwrap()["writes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn scheduled_socket_replies_wait_for_device_time_and_cannot_cross_a_handle_epoch() {
    let tmp = common::private_dir();
    let sock = tmp.path().join("equipment.sock");
    let _owner = server(&sock, &tmp.path().join("equipment"));
    let bdf: PciBdf = "0000:21:00.0".parse().unwrap();
    let program = |nth| Program::Rule {
        rule: isg_sim::Rule {
            device_epoch: 1,
            operation: "set_power_limit".into(),
            field: Field::PowerLimit,
            nth,
            effect: isg_sim::Effect::DelayReply { delay_ms: 30 },
            required: true,
            role: None,
        },
    };
    let issue = |mw| {
        let path = sock.clone();
        let a = bdf.clone();
        std::thread::spawn(move || {
            VirtualClient::connect(&path)
                .unwrap()
                .write(&a, &Setting::PowerLimit { mw })
        })
    };
    program_socket(&sock, &bdf, program(1)).unwrap();
    let first = issue(200000);
    wait_until(|| {
        inspect_socket(&sock).unwrap()["writes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["status"] == "pending")
    });
    assert_eq!(
        inspect_socket(&sock).unwrap()["devices"][0]["power_limit_mw"],
        240000
    );
    program_socket(&sock, &bdf, Program::At { at_ms: 30 }).unwrap();
    first.join().unwrap().unwrap();
    assert_eq!(inspect_socket(&sock).unwrap()["writes"][0]["changed"], true);
    program_socket(&sock, &bdf, program(2)).unwrap();
    let old = issue(210000);
    wait_until(|| {
        inspect_socket(&sock).unwrap()["writes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["status"] == "pending")
    });
    program_socket(
        &sock,
        &bdf,
        Program::Inject {
            fault: SimFault::LoseDevice,
        },
    )
    .unwrap();
    assert_eq!(
        old.join().unwrap().unwrap_err().kind,
        isg_protocol::ErrorKind::Conflict
    );
    program_socket(
        &sock,
        &bdf,
        Program::Inject {
            fault: SimFault::Reconnect,
        },
    )
    .unwrap();
    program_socket(&sock, &bdf, Program::At { at_ms: 60 }).unwrap();
    let view = inspect_socket(&sock).unwrap();
    assert_eq!(view["devices"][0]["power_limit_mw"], 200000);
    assert_eq!(view["late_replies"][1]["reason"], "old_device_epoch");
}
