#![cfg(target_os = "linux")]

mod common;

use isg_config::ConfigStore;
use isg_protocol::{ErrorKind, PciBdf};
use nix::unistd::{chown, geteuid, Uid};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
}

fn denied(path: &Path) {
    let error = ConfigStore::open(path)
        .err()
        .expect("unsafe state path was accepted");
    assert_eq!(error.kind, ErrorKind::Permission, "{path:?}: {error}");
}

fn register(path: &Path) -> PciBdf {
    let bdf = "0000:01:00.0".parse().unwrap();
    ConfigStore::open(path)
        .unwrap()
        .set_maintenance(&bdf, true)
        .unwrap();
    bdf
}

#[test]
fn a_trusted_search_only_ancestor_supports_reopening_and_writing_existing_state() {
    let root = common::private_dir();
    let parent = root.path().join("traverse");
    let leaf = parent.join("state");
    let bdf = register(&leaf);
    mode(&parent, 0o100);
    let listing_denied = fs::read_dir(&parent).is_err();
    let result = ConfigStore::open(&leaf).and_then(|store| {
        let durable_value = store.maintenance(&bdf)?;
        store.set_maintenance(&bdf, false)?;
        Ok(durable_value)
    });
    mode(&parent, 0o700);
    if !geteuid().is_root() {
        assert!(listing_denied);
    }
    assert!(result.unwrap());
    assert!(!ConfigStore::open(&leaf).unwrap().maintenance(&bdf).unwrap());
}

#[test]
fn writable_ancestor_denies_existing_and_missing_leaves_until_permissions_are_restored() {
    let root = common::private_dir();
    let parent = root.path().join("ancestor");
    let leaf = parent.join("private").join("state");
    let new_branch = parent.join("unused");
    let bdf = register(&leaf);
    for bits in [0o770, 0o702, 0o777] {
        mode(&parent, bits);
        denied(&leaf);
        denied(&new_branch.join("state"));
        assert!(!new_branch.exists());
    }
    if !geteuid().is_root() {
        mode(&parent, 0o1777);
        denied(&leaf);
    }
    mode(&parent, 0o700);
    assert!(ConfigStore::open(&leaf).unwrap().maintenance(&bdf).unwrap());
}

#[test]
#[ignore = "requires root to assign a distinct UID to the temporary ancestor"]
fn root_owned_sticky_ancestor_allows_a_private_child_and_rejects_foreign_ownership() {
    assert!(geteuid().is_root());
    let root = common::private_dir();
    let shared = root.path().join("shared");
    fs::create_dir(&shared).unwrap();
    mode(&shared, 0o1777);
    denied(&shared);
    let private = shared.join("private");
    let leaf = private.join("state");
    let bdf = register(&leaf);
    assert!(ConfigStore::open(&leaf).unwrap().maintenance(&bdf).unwrap());

    mode(&private, 0o555);
    chown(&private, Some(Uid::from_raw(65534)), None).unwrap();
    denied(&leaf);
    chown(&private, Some(Uid::from_raw(0)), None).unwrap();
    mode(&private, 0o700);
    assert!(ConfigStore::open(&leaf).unwrap().maintenance(&bdf).unwrap());
}
