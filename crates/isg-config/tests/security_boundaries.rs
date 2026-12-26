#![cfg(target_os = "linux")]

mod common;

use isg_config::{startup_slot, ConfigStore};
use isg_protocol::{ErrorKind, PciBdf, Profile, Setting};
use nix::sys::stat::Mode;
use nix::unistd::mkfifo;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;

fn sample_bdf() -> PciBdf {
    "0000:01:00.0".parse().unwrap()
}

fn sample_profile(name: &str) -> Profile {
    Profile {
        name: name.into(),
        version: 2,
        bdf: sample_bdf(),
        uuid: "GPU-sec-01".into(),
        settings: vec![Setting::PowerLimit { mw: 150_000 }],
    }
}

#[test]
fn open_rejects_empty_path_and_parent_traversal_without_creating_directories() {
    let err = ConfigStore::open(Path::new(""))
        .err()
        .expect("empty path must fail");
    assert_eq!(err.kind, ErrorKind::Io);

    let root = common::private_dir();
    let existing = root.path().join("existing");
    fs::create_dir(&existing).unwrap();
    fs::set_permissions(&existing, fs::Permissions::from_mode(0o700)).unwrap();
    let via_existing = existing.join("..").join("escaped-child");
    let direct_escape = root.path().join("..").join("escaped-sibling");
    let parent_only = root.path().join("..");

    for bad in [
        via_existing.as_path(),
        direct_escape.as_path(),
        parent_only.as_path(),
    ] {
        let err = ConfigStore::open(bad)
            .err()
            .unwrap_or_else(|| panic!("traversal path must fail: {bad:?}"));
        assert_eq!(err.kind, ErrorKind::Io, "{bad:?}: {err}");
    }
    assert!(!root.path().join("escaped-child").exists());
    assert!(!root
        .path()
        .parent()
        .unwrap()
        .join("escaped-sibling")
        .exists());

    // Relative parent traversal is rejected regardless of ancestor permissions.
    let err = ConfigStore::open(Path::new("../isg-config-never-created"))
        .err()
        .expect("relative parent traversal must fail");
    assert!(
        matches!(err.kind, ErrorKind::Io | ErrorKind::Permission),
        "unexpected error kind: {err:?}"
    );
}

#[test]
fn state_and_lock_files_reject_hard_links_fifos_and_symlinks() {
    let root = common::private_dir();
    let dir = root.path().join("state");
    let store = ConfigStore::open(&dir).unwrap();
    let bdf = sample_bdf();
    store.set_maintenance(&bdf, true).unwrap();

    let card_file = dir.join("card-0000_01_00.0.toml");
    assert!(card_file.is_file());

    // 1. Hard-linked card state file (nlink == 2) is rejected until the extra link is removed.
    let card_alias = dir.join("hardlink-alias.toml");
    fs::hard_link(&card_file, &card_alias).unwrap();
    let err = store
        .maintenance(&bdf)
        .expect_err("hard-linked card state file must be rejected");
    assert_eq!(err.kind, ErrorKind::Io);
    fs::remove_file(&card_alias).unwrap();
    assert!(store.maintenance(&bdf).unwrap());

    // 2. Hard-linked controller lock file (nlink == 2) is rejected until restored.
    {
        let _lease = store.acquire_controller().unwrap();
    }
    let lock_file = dir.join(".controller.lock");
    let lock_alias = dir.join("lock-alias");
    fs::hard_link(&lock_file, &lock_alias).unwrap();
    let err = store
        .acquire_controller()
        .err()
        .expect("hard-linked lock file must be rejected");
    assert_eq!(err.kind, ErrorKind::Io);
    fs::remove_file(&lock_alias).unwrap();
    let _lease = store.acquire_controller().unwrap();

    // 3. FIFO at a card state file path fails non-blockingly.
    let fifo_dir = root.path().join("fifo-state");
    let fifo_store = ConfigStore::open(&fifo_dir).unwrap();
    let fifo_card = fifo_dir.join("card-0000_01_00.0.toml");
    mkfifo(&fifo_card, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    let err = fifo_store
        .maintenance(&bdf)
        .expect_err("FIFO card state file must be rejected");
    assert_eq!(err.kind, ErrorKind::Io);

    // 4. FIFO at a lock file path fails non-blockingly.
    let fifo_lock_dir = root.path().join("fifo-lock");
    let fifo_lock_store = ConfigStore::open(&fifo_lock_dir).unwrap();
    let fifo_lock = fifo_lock_dir.join(".controller.lock");
    mkfifo(&fifo_lock, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    let err = fifo_lock_store
        .acquire_controller()
        .err()
        .expect("FIFO lock file must be rejected");
    assert_eq!(err.kind, ErrorKind::Io);

    // 5. Symlinked card state file is rejected by O_NOFOLLOW.
    let sym_dir = root.path().join("symlink-state");
    let sym_store = ConfigStore::open(&sym_dir).unwrap();
    let target = root.path().join("outside.toml");
    fs::write(&target, b"schema_version = 2\n").unwrap();
    symlink(&target, sym_dir.join("card-0000_01_00.0.toml")).unwrap();
    let err = sym_store
        .maintenance(&bdf)
        .expect_err("symlinked card state file must be rejected");
    assert_eq!(err.kind, ErrorKind::Io);
}

#[test]
fn validate_profile_name_matrix_across_startup_slot_and_store_apis() {
    let root = common::private_dir();
    let store = ConfigStore::open(&root.path().join("profiles")).unwrap();
    let bdf = sample_bdf();

    let overlong_65 = "a".repeat(65);
    let overlong_256 = "p".repeat(256);
    let invalid_names = [
        "",
        ".",
        "..",
        "a/b",
        "/etc/passwd",
        "../escape",
        "a\\b",
        "..\\escape",
        "bad\0name",
        "\0",
        "bad\nname",
        "bad\rname",
        "bad\tname",
        "has space",
        " leading",
        "trailing ",
        "name:1",
        "name$1",
        "name@1",
        "name*1",
        "caf\u{00e9}",
        overlong_65.as_str(),
        overlong_256.as_str(),
    ];

    for name in invalid_names {
        let err = startup_slot(Some(name), true, false, 2)
            .expect_err(&format!("startup_slot must reject {name:?}"));
        assert_eq!(err.kind, ErrorKind::Invalid, "startup_slot({name:?})");

        let err = store
            .put_profile(&sample_profile(name))
            .expect_err(&format!("put_profile must reject {name:?}"));
        assert_eq!(err.kind, ErrorKind::Invalid, "put_profile({name:?})");

        let err = store
            .get_profile(&bdf, name)
            .expect_err(&format!("get_profile must reject {name:?}"));
        assert_eq!(err.kind, ErrorKind::Invalid, "get_profile({name:?})");

        let err = store
            .set_startup(&bdf, Some(name))
            .expect_err(&format!("set_startup must reject {name:?}"));
        assert_eq!(err.kind, ErrorKind::Invalid, "set_startup({name:?})");
    }

    let exact_64 = "a".repeat(64);
    let valid_names = [
        "a",
        "A",
        "0",
        "...",
        ".hidden",
        "perf-v1_2.3",
        exact_64.as_str(),
    ];

    for name in valid_names {
        let (slot, persisted) = startup_slot(Some(name), false, false, 2)
            .unwrap_or_else(|e| panic!("startup_slot must accept {name:?}: {e}"));
        assert_eq!(slot, Some(name));
        assert!(persisted);

        store
            .put_profile(&sample_profile(name))
            .unwrap_or_else(|e| panic!("put_profile must accept {name:?}: {e}"));
        assert_eq!(store.get_profile(&bdf, name).unwrap().name, name);
        store
            .set_startup(&bdf, Some(name))
            .unwrap_or_else(|e| panic!("set_startup must accept {name:?}: {e}"));
        assert_eq!(store.startup(&bdf).unwrap().as_deref(), Some(name));
    }
}
