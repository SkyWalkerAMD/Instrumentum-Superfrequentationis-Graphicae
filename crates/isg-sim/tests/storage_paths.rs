#![cfg(target_os = "linux")]

mod common;

use isg_nvml_hal::GpuBackend;
use isg_protocol::{Field, Setting};
use isg_sim::VirtualHardware;
use std::{
    ffi::CString,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, MetadataExt, PermissionsExt},
    },
    path::Path,
};

fn open(p: &Path) -> isg_protocol::IsgResult<VirtualHardware> {
    VirtualHardware::open(p, "modern-pair", 570)
}
fn mkdir(p: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(p).unwrap();
}
fn port() -> isg_protocol::PciBdf {
    "0000:21:00.0".parse().unwrap()
}

#[test]
fn every_reserved_entry_rejects_links_without_changing_the_fixture_file() {
    let tmp = common::private_dir();
    let marker = tmp.path().join("original");
    fs::write(&marker, b"test sentinel").unwrap();
    for name in [
        "equipment.json",
        "equipment.next",
        "equipment.lock",
        "producer.lock",
    ] {
        for hard in [false, true] {
            let state = tmp.path().join(format!("{name}-{hard}"));
            mkdir(&state);
            let entry = state.join(name);
            if hard {
                fs::hard_link(&marker, &entry).unwrap()
            } else {
                symlink(&marker, &entry).unwrap()
            }
            assert!(open(&state).is_err(), "accepted {entry:?}");
            assert_eq!(fs::read(&marker).unwrap(), b"test sentinel");
            if hard {
                assert_eq!(
                    fs::metadata(&entry).unwrap().ino(),
                    fs::metadata(&marker).unwrap().ino()
                )
            } else {
                assert_eq!(fs::read_link(&entry).unwrap(), marker)
            }
        }
    }
}

#[test]
fn unsafe_directory_file_modes_and_special_entries_are_refused() {
    let tmp = common::private_dir();
    for (leaf, mode) in [
        ("group", 0o770),
        ("group-workspace", 0o775),
        ("world", 0o777),
        ("sticky-final", 0o1777),
    ] {
        let p = tmp.path().join(leaf);
        mkdir(&p);
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        assert!(open(&p).is_err());
        assert!(!p.join("equipment.json").exists());
    }
    let unsafe_parent = tmp.path().join("writable");
    mkdir(&unsafe_parent);
    fs::set_permissions(&unsafe_parent, fs::Permissions::from_mode(0o777)).unwrap();
    let child = unsafe_parent.join("child");
    mkdir(&child);
    assert!(open(&child).is_err());
    let trusted = tmp.path().join("actual");
    mkdir(&trusted);
    let link = tmp.path().join("directory-link");
    symlink(&trusted, &link).unwrap();
    assert!(open(&link.join("state")).is_err());
    let fifo = trusted.join("equipment.next");
    let c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    assert!(open(&trusted).is_err());
    fs::remove_file(&fifo).unwrap();
    let lock = trusted.join("equipment.lock");
    fs::write(&lock, b"unchanged").unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(open(&trusted).is_err());
    assert_eq!(fs::read(lock).unwrap(), b"unchanged");
}

#[test]
fn replaced_ancestor_does_not_redirect_an_open_equipment_directory() {
    let tmp = common::private_dir();
    let first = tmp.path().join("at-start");
    let moved = tmp.path().join("moved");
    let other = tmp.path().join("other");
    let mut hw = open(&first).unwrap();
    let mut second = open(&other).unwrap();
    fs::rename(&first, &moved).unwrap();
    symlink(&other, &first).unwrap();
    hw.write(&port(), &Setting::PowerLimit { mw: 191_000 })
        .unwrap();
    assert_eq!(
        open(&moved)
            .unwrap()
            .read(&port(), &Field::PowerLimit)
            .unwrap(),
        Setting::PowerLimit { mw: 191_000 }
    );
    assert_eq!(
        second.read(&port(), &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 240_000 }
    );
    assert!(open(&first).is_err());
}

#[test]
fn snapshot_and_staging_substitution_preserve_the_previous_committed_state() {
    let tmp = common::private_dir();
    let dir = tmp.path().join("equipment");
    let mut hw = open(&dir).unwrap();
    let marker = tmp.path().join("marker");
    fs::write(&marker, b"test sentinel").unwrap();
    let state = dir.join("equipment.json");
    let next = dir.join("equipment.next");
    let original = fs::read(&state).unwrap();
    symlink(&marker, &next).unwrap();
    assert!(hw
        .write(&port(), &Setting::PowerLimit { mw: 189_000 })
        .is_err());
    assert_eq!(fs::read(&marker).unwrap(), b"test sentinel");
    assert_eq!(fs::read(&state).unwrap(), original);
    fs::remove_file(next).unwrap();
    let saved = dir.join("earlier");
    fs::rename(&state, &saved).unwrap();
    fs::hard_link(&marker, &state).unwrap();
    assert!(hw
        .write(&port(), &Setting::PowerLimit { mw: 189_000 })
        .is_err());
    assert_eq!(fs::read(&marker).unwrap(), b"test sentinel");
    assert_eq!(fs::read(saved).unwrap(), original);
}

#[test]
#[ignore = "requires root to test foreign UID/GID storage ownership"]
fn foreign_owned_synthetic_entries_are_refused_when_run_as_root() {
    assert_eq!(unsafe { libc::geteuid() }, 0, "must run as root");
    let tmp = common::private_dir();
    let dir = tmp.path().join("state");
    mkdir(&dir);
    let lock = dir.join("producer.lock");
    fs::write(&lock, b"private sentinel").unwrap();
    let path = CString::new(lock.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::chown(path.as_ptr(), 65534, 65534) }, 0);
    assert!(open(&dir).is_err());
    assert_eq!(fs::read(lock).unwrap(), b"private sentinel");
    let foreign = tmp.path().join("foreign-directory");
    mkdir(&foreign);
    let path = CString::new(foreign.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::chown(path.as_ptr(), 65534, 65534) }, 0);
    assert!(open(&foreign).is_err());
    assert!(!foreign.join("equipment.json").exists());
}
