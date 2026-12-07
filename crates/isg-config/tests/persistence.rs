#![cfg(target_os = "linux")]

mod common;

use isg_config::{ConfigStore, TrialResult, SCHEMA_VERSION};
use isg_protocol::*;
use std::{
    fs,
    os::unix::{
        fs::{symlink, PermissionsExt},
        process::ExitStatusExt,
    },
    path::Path,
    process::{Command, Stdio},
};

fn id() -> DeviceIdentity {
    DeviceIdentity {
        uuid: "GPU-A".into(),
        bdf: "0000:01:00.0".parse().unwrap(),
        generation: 1,
        name: "card".into(),
    }
}
fn power(mw: u32) -> Setting {
    Setting::PowerLimit { mw }
}
fn profile(name: &str, mw: u32) -> Profile {
    let id = id();
    Profile {
        name: name.into(),
        version: 1,
        bdf: id.bdf,
        uuid: id.uuid,
        settings: vec![power(mw)],
    }
}
fn trial(tx: &str) -> Trial {
    Trial {
        identity: id(),
        transaction: tx.into(),
        boot_id: "boot".into(),
        deadline_ns: 100,
        before: vec![power(90_000)],
        requested: vec![power(100_000)],
        phase: TrialPhase::Pending,
        profile: None,
        optional_clock_cap: None,
    }
}
fn cap_trial(tx: &str) -> Trial {
    let mut trial = trial(tx);
    let offset = |mhz| Setting::ClockOffset {
        domain: ClockDomain::Graphics,
        pstate: 0,
        mhz,
    };
    trial.before = vec![offset(0)];
    trial.requested = vec![offset(45)];
    let range = ClockRange {
        min_mhz: 1000,
        max_mhz: 1600,
    };
    trial.requested.push(Setting::LockedClocks {
        range: Some(range.clone()),
    });
    trial.optional_clock_cap = Some(range);
    trial
}
fn submit(store: &ConfigStore, trial: &Trial) {
    store.begin_trial_with_timeout(trial, 25).unwrap();
    for s in &trial.requested {
        store
            .record_attempt(&trial.identity.bdf, &trial.transaction, s)
            .unwrap();
        let read = (s.field() != Field::LockedClocks).then_some(s);
        store
            .record_step_result(
                &trial.identity.bdf,
                &trial.transaction,
                &s.field(),
                Some(true),
                read,
            )
            .unwrap();
    }
}

#[test]
fn schema_migration_preserves_identity_and_future_bytes() {
    let root = common::private_dir();
    let path = root.path().join("card-0000_01_00.0.toml");
    let source = r#"
schema_version = 1
bdf = "0000:01:00.0"
uuid = "GPU-A"
startup = "quiet"
maintenance = true
[profiles.quiet]
name = "quiet"
version = 1
bdf = "0000:01:00.0"
uuid = "GPU-A"
[[profiles.quiet.settings]]
kind = "power_limit"
mw = 80000
"#;
    fs::write(&path, source).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let store = ConfigStore::open(root.path()).unwrap();
    let p = store.get_profile(&id().bdf, "quiet").unwrap();
    assert_eq!(p.version, SCHEMA_VERSION);
    assert_eq!(p.settings, [power(80_000)]);
    assert_eq!(store.startup(&id().bdf).unwrap().as_deref(), Some("quiet"));
    assert!(store.maintenance(&id().bdf).unwrap());
    let migrated: toml::Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        migrated["schema_version"].as_integer(),
        Some(i64::from(SCHEMA_VERSION))
    );
    assert_eq!(
        migrated["profiles"]["quiet"]["version"].as_integer(),
        Some(i64::from(SCHEMA_VERSION))
    );
    let future = b"schema_version = 99\nuuid = 'GPU-A'\nfuture_setting = 'preserve verbatim'\n";
    fs::write(&path, future).unwrap();
    assert_eq!(
        store.put_profile(&profile("other", 10)).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(fs::read(&path).unwrap(), future);
}

#[test]
fn file_and_directory_lookups_are_descriptor_relative_and_do_not_follow_links() {
    let root = common::private_dir();
    let live = root.path().join("state");
    let parked = root.path().join("parked");
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let store = ConfigStore::open(&live).unwrap();
    fs::rename(&live, &parked).unwrap();
    symlink(&outside, &live).unwrap();
    assert!(ConfigStore::open(&live).is_err());
    assert!(ConfigStore::open(&live.join("nested")).is_err());
    store.put_profile(&profile("safe", 100_000)).unwrap();
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    let name = "card-0000_01_00.0.toml";
    let victim = outside.join("innocent");
    let card = parked.join(name);
    assert_eq!(
        fs::metadata(&card).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::write(&victim, b"untouched").unwrap();
    fs::remove_file(&card).unwrap();
    symlink(&victim, &card).unwrap();
    assert!(store.put_profile(&profile("symlink", 3)).is_err());
    assert_eq!(fs::read(&victim).unwrap(), b"untouched");
    fs::remove_file(&card).unwrap();
    fs::hard_link(&victim, &card).unwrap();
    assert!(store.put_profile(&profile("hardlink", 3)).is_err());
    assert_eq!(fs::read(&victim).unwrap(), b"untouched");
    let lock = parked.join(".journal.lock");
    fs::remove_file(&lock).unwrap();
    symlink(&victim, &lock).unwrap();
    assert!(store.maintenance(&id().bdf).is_err());
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(ConfigStore::open(&outside).is_err());
}

#[test]
fn physical_binding_and_receipts_are_independent_per_card() {
    let root = common::private_dir();
    let store = ConfigStore::open(root.path()).unwrap();
    let a = id();
    let b = DeviceIdentity {
        uuid: "GPU-B".into(),
        bdf: "ffff0001:02:00.0".parse().unwrap(),
        ..a.clone()
    };
    for card in [&a, &b, &b, &a] {
        store.verify_binding_on_boot(card, "boot").unwrap();
    }
    for bad in [
        DeviceIdentity {
            bdf: b.bdf.clone(),
            ..a.clone()
        },
        DeviceIdentity {
            bdf: "0000:03:00.0".parse().unwrap(),
            ..a.clone()
        },
        DeviceIdentity {
            uuid: String::new(),
            ..a.clone()
        },
    ] {
        assert!(store.verify_binding_on_boot(&bad, "boot").is_err());
    }
    let first = trial("same-id-on-both");
    let second = Trial {
        identity: b.clone(),
        ..first.clone()
    };
    store.begin_trial(&first).unwrap();
    store.begin_trial(&second).unwrap();
    store
        .confirm(&a, &first.transaction, "boot", 99, true)
        .unwrap();
    store.mark_reverting(&b.bdf, &second.transaction).unwrap();
    assert!(store.claim_recovery(&b.bdf, &second.transaction).unwrap());
    store
        .finish_recovery(&b.bdf, &second.transaction, false)
        .unwrap();
    assert_eq!(store.trials().unwrap().len(), 1);
    assert_eq!(
        store
            .transaction_result(&a.bdf, &first.transaction)
            .unwrap(),
        Some(TrialResult::Confirmed)
    );
    assert_eq!(
        store
            .transaction_result(&b.bdf, &second.transaction)
            .unwrap(),
        Some(TrialResult::RecoveryPending)
    );
    store
        .confirm(&a, &first.transaction, "boot", 300, false)
        .unwrap();
    assert!(store.begin_trial(&first).is_err());
    let next = DeviceIdentity {
        generation: 3,
        ..a.clone()
    };
    store.verify_binding_on_boot(&next, "boot").unwrap();
    store
        .confirm(&next, &first.transaction, "boot", 500, false)
        .unwrap();
    assert!(store.verify_binding_on_boot(&a, "boot").is_err());
    store.verify_binding_on_boot(&a, "new-boot").unwrap();
    assert!(store
        .begin_trial(&Trial {
            transaction: "stale-boot".into(),
            ..first
        })
        .is_err());
    assert!(store.put_profile(&profile("../unsafe", 4)).is_err());
}

#[test]
fn a_reverted_trial_cannot_replay_an_applied_receipt() {
    let root = common::private_dir();
    let store = ConfigStore::open(root.path()).unwrap();
    let t = trial("receipt");
    submit(&store, &t);
    let bdf = &t.identity.bdf;
    let report = ApplyReport {
        transaction: t.transaction.clone(),
        bdf: bdf.clone(),
        outcome: ApplyOutcome::Applied,
        steps: vec![],
        restored: 0,
        required: 0,
        pending_confirmation: true,
    };
    store.save_report(&report).unwrap();
    assert!(store.claim_recovery(bdf, &t.transaction).unwrap());
    store.finish_recovery(bdf, &t.transaction, true).unwrap();
    let saved = store.report(bdf, &t.transaction).unwrap().unwrap();
    assert_eq!(saved.outcome, ApplyOutcome::Restored);
    assert!(!saved.pending_confirmation);
    store.save_report(&report).unwrap();
    assert_eq!(store.report(bdf, &t.transaction).unwrap().unwrap(), saved);
}

#[test]
fn high_unsigned_epoch_and_boottime_round_trip_in_toml() {
    let root = common::private_dir();
    let store = ConfigStore::open(root.path()).unwrap();
    let trial = Trial {
        identity: DeviceIdentity {
            generation: u64::MAX,
            ..id()
        },
        deadline_ns: u64::MAX,
        ..trial("wide")
    };
    store.begin_trial(&trial).unwrap();
    let reopened = ConfigStore::open(root.path()).unwrap();
    assert_eq!(
        reopened.trials().unwrap().as_slice(),
        std::slice::from_ref(&trial)
    );
    reopened
        .confirm(&trial.identity, "wide", "boot", u64::MAX - 1, true)
        .unwrap();
}

#[test]
fn startup_requires_confirmed_current_revision_and_distinct_rollback() {
    let root = common::private_dir();
    let store = ConfigStore::open(root.path()).unwrap();
    let id = id();
    let name = "boot-profile";
    store.put_profile(&profile(name, 100_000)).unwrap();
    store.set_startup(&id.bdf, Some(name)).unwrap();
    let initial = Trial {
        profile: Some(name.into()),
        ..trial("setup")
    };
    assert!(store
        .begin_startup_trial_with_timeout(&initial, 30)
        .is_err());
    submit(&store, &initial);
    store.confirm(&id, "setup", "boot", 99, true).unwrap();
    assert_eq!(
        store.transaction_timeout_s(&id.bdf, "setup").unwrap(),
        Some(25)
    );
    let replay = Trial {
        transaction: "replay".into(),
        ..initial
    };
    assert!(store
        .begin_startup_trial_with_timeout(
            &Trial {
                before: replay.requested.clone(),
                ..replay.clone()
            },
            30
        )
        .is_err());
    store.begin_startup_trial_with_timeout(&replay, 30).unwrap();
    store.mark_reverting(&id.bdf, "replay").unwrap();
    store.finish_recovery(&id.bdf, "replay", true).unwrap();
    assert!(store.profile_disabled(&id.bdf, name).unwrap());
    assert_eq!(store.startup(&id.bdf).unwrap(), None);
    store.put_profile(&profile(name, 99_000)).unwrap();
    assert!(!store.profile_disabled(&id.bdf, name).unwrap());
    assert!(!store.confirmed_profile(&id.bdf, name).unwrap());
    store.put_profile(&profile(name, 100_000)).unwrap();
    assert!(store.profile_disabled(&id.bdf, name).unwrap());
}

#[test]
fn maintenance_helpers_and_fan_claims_survive_reopen() {
    let root = common::private_dir();
    let store = ConfigStore::open(root.path()).unwrap();
    let id = id();
    let fan = FanOwner {
        identity: id.clone(),
        index: 0,
        expected_percent: 40,
        previous_percent: None,
        session: "fan-control".into(),
    };
    store.own_fan(&fan).unwrap();
    let changed = FanOwner {
        previous_percent: Some(40),
        expected_percent: 55,
        ..fan.clone()
    };
    store.own_fan(&changed).unwrap();
    assert!(store.release_owned_fan(&fan).is_err());
    let lease = store.acquire_controller().unwrap();
    let other = ConfigStore::open(root.path()).unwrap();
    assert!(other.acquire_controller().is_err());
    drop(lease);
    let _lease = other.acquire_controller().unwrap();
    let trial = trial("pending");
    store.begin_trial(&trial).unwrap();
    other.set_maintenance(&id.bdf, true).unwrap();
    assert!(store
        .record_attempt(&id.bdf, "pending", &trial.requested[0])
        .is_err());
    assert!(!store.claim_recovery(&id.bdf, "pending").unwrap());
    assert!(!store.claim_fan_release(&changed).unwrap());
    other.set_maintenance(&id.bdf, false).unwrap();
    assert!(store.claim_recovery(&id.bdf, "pending").unwrap());
    assert!(store.claim_fan_release(&changed).unwrap());
    assert!(!other.claim_fan_release(&changed).unwrap());
    assert_eq!(
        other.owned_fans().unwrap().as_slice(),
        std::slice::from_ref(&changed)
    );
    other.release_owned_fan(&changed).unwrap();
    assert!(store.owned_fans().unwrap().is_empty());
    other.tighten_protection(&id, 95_000).unwrap();
    store.tighten_protection(&id, 105_000).unwrap();
    assert_eq!(other.protection_ceiling(&id.bdf).unwrap(), Some(95_000));
    other.finish_recovery(&id.bdf, "pending", true).unwrap();
    assert!(store
        .begin_trial(&Trial {
            transaction: "too-high".into(),
            ..trial
        })
        .is_err());
    let curve = FanPolicy {
        nodes: vec![FanPoint {
            temp_c: 43.,
            percent: 61.,
        }],
        mode: FanMode::Step,
        hysteresis_c: 2.,
        interval_ms: 1000,
        force_refresh: false,
        zero_auto: false,
    };
    other.save_fan_policy(&id, 1, &curve).unwrap();
    assert_eq!(store.fan_policies(&id.bdf).unwrap(), [(1, curve)]);
    let safeguard = SafeguardPolicy {
        connector: "c0".into(),
        source: AlarmSource::Software,
        pin_limit_ma: 10_000,
        spread_limit_ma: 4000,
        hold_ms: 1000,
        recovery_ms: 1000,
        ttl_ms: 200,
        average_four: false,
    };
    other.set_safeguard_policy(&id, &safeguard).unwrap();
    assert_eq!(store.safeguard_policies(&id.bdf).unwrap(), [safeguard]);
}

fn prepare_fan_trial(path: &Path) {
    let store = ConfigStore::open(&path.join("journal")).unwrap();
    let id = id();
    let fan = |percent| Setting::Fan {
        index: 0,
        percent: Some(percent),
    };
    let base = FanOwner {
        identity: id.clone(),
        index: 0,
        expected_percent: 50,
        previous_percent: None,
        session: "prior-service".into(),
    };
    let external = FanOwner {
        index: 1,
        previous_percent: Some(30),
        ..base.clone()
    };
    assert!(store.own_fan(&external).is_err());
    store.own_fan(&base).unwrap();
    fs::write(path.join("fan-0"), "50").unwrap();
    let t = Trial {
        before: vec![fan(50)],
        requested: vec![fan(60)],
        ..trial("fan-trial")
    };
    store.begin_trial(&t).unwrap();
    let previous = FanOwner {
        expected_percent: 60,
        previous_percent: Some(50),
        ..base
    };
    store
        .record_attempt(&id.bdf, "fan-trial", &fan(60))
        .unwrap();
    store.own_fan(&previous).unwrap();
    let crash_at = std::env::var("ISG_TEST_FAN_CRASH_AT").unwrap_or_default();
    if crash_at == "before_setter" {
        nix::sys::signal::raise(nix::sys::signal::Signal::SIGKILL).unwrap();
    }
    fs::write(path.join("fan-0"), "60").unwrap();
    store
        .record_step_result(
            &id.bdf,
            "fan-trial",
            &Field::Fan { index: 0 },
            Some(true),
            Some(&fan(60)),
        )
        .unwrap();
    if crash_at == "after_restore" {
        assert!(store.claim_recovery(&id.bdf, "fan-trial").unwrap());
        let restoring = FanOwner {
            expected_percent: 50,
            previous_percent: Some(60),
            ..previous
        };
        store.own_fan(&restoring).unwrap();
        fs::write(path.join("fan-0"), "50").unwrap();
    }
    nix::sys::signal::raise(nix::sys::signal::Signal::SIGKILL).unwrap();
}

#[test]
fn observed_manual_baseline_retires_the_other_target_after_process_death() {
    let boot_identity = id();
    let current = DeviceIdentity {
        generation: 2,
        ..boot_identity.clone()
    };
    let manual = |percent| Setting::Fan {
        index: 0,
        percent: Some(percent),
    };
    for crash_at in ["before_setter", "after_restore"] {
        let root = common::private_dir();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "recovery_claim_child"])
            .env("ISG_TEST_FAN_CRASH", root.path())
            .env("ISG_TEST_FAN_CRASH_AT", crash_at)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        let measured = fs::read_to_string(root.path().join("fan-0"))
            .unwrap()
            .parse::<u8>()
            .unwrap();
        assert_eq!(measured, 50);
        let store = ConfigStore::open(&root.path().join("journal")).unwrap();
        store.verify_binding_on_boot(&current, "boot").unwrap();
        store.mark_reverting(&current.bdf, "fan-trial").unwrap();
        let old = store.owned_fans().unwrap().pop().unwrap();
        let spent = crash_at == "after_restore";
        if spent {
            assert!(store.claim_fan_release(&old).unwrap());
        }
        assert!(store
            .settle_fan_baseline(&old, &boot_identity, "fan-trial", &manual(measured))
            .is_err());
        assert!(store
            .settle_fan_baseline(&old, &current, "fan-trial", &manual(60))
            .is_err());
        store
            .settle_fan_baseline(&old, &current, "fan-trial", &manual(measured))
            .unwrap();
        let settled = store.owned_fans().unwrap().pop().unwrap();
        assert_eq!(
            settled,
            FanOwner {
                expected_percent: 50,
                previous_percent: None,
                ..old.clone()
            }
        );
        assert!(store
            .settle_fan_baseline(&old, &current, "fan-trial", &manual(measured))
            .is_err());
        store
            .finish_recovery(&current.bdf, "fan-trial", true)
            .unwrap();
        assert!(!store.claim_fan_release(&old).unwrap());
        assert_eq!(store.claim_fan_release(&settled).unwrap(), !spent);
    }
}

#[test]
fn recovery_session_can_restore_only_its_claimed_prior_manual_fan() {
    let root = common::private_dir();
    let id = id();
    let fan = |percent| Setting::Fan {
        index: 0,
        percent: Some(percent),
    };
    fs::write(root.path().join("fan-0"), "auto").unwrap();
    fs::write(root.path().join("fan-1"), "30").unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recovery_claim_child"])
        .env("ISG_TEST_FAN_CRASH", root.path())
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    assert_eq!(fs::read_to_string(root.path().join("fan-0")).unwrap(), "60");
    let recovery = ConfigStore::open(&root.path().join("journal")).unwrap();
    let owners = recovery.owned_fans().unwrap();
    assert_eq!(owners.len(), 1);
    let previous = owners.into_iter().next().unwrap();
    let current = DeviceIdentity {
        generation: 2,
        ..id.clone()
    };
    recovery.verify_binding_on_boot(&current, "boot").unwrap();
    let replacement = FanOwner {
        identity: current,
        expected_percent: 50,
        previous_percent: Some(60),
        session: "cleanup".into(),
        ..previous.clone()
    };
    assert!(recovery.own_fan(&replacement).is_err());
    assert!(recovery
        .adopt_fan_for_rollback(&previous, &replacement, "fan-trial")
        .is_err());
    assert!(recovery.claim_recovery(&id.bdf, "fan-trial").unwrap());
    let wrong = FanOwner {
        expected_percent: 45,
        ..replacement.clone()
    };
    assert!(recovery
        .adopt_fan_for_rollback(&previous, &wrong, "fan-trial")
        .is_err());
    recovery
        .adopt_fan_for_rollback(&previous, &replacement, "fan-trial")
        .unwrap();
    assert!(recovery
        .adopt_fan_for_rollback(&previous, &replacement, "fan-trial")
        .is_err());
    fs::write(root.path().join("fan-0"), "50").unwrap();
    recovery
        .record_restore_result(
            &id.bdf,
            "fan-trial",
            &Field::Fan { index: 0 },
            Some(true),
            Some(&fan(50)),
        )
        .unwrap();
    recovery
        .finish_recovery(&id.bdf, "fan-trial", true)
        .unwrap();
    assert!(recovery.claim_fan_release(&replacement).unwrap());
    assert!(!recovery.claim_fan_release(&replacement).unwrap());
    assert_eq!(fs::read_to_string(root.path().join("fan-0")).unwrap(), "50");
    fs::write(root.path().join("fan-0"), "auto").unwrap();
    recovery.release_owned_fan(&replacement).unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join("fan-0")).unwrap(),
        "auto"
    );
    assert_eq!(fs::read_to_string(root.path().join("fan-1")).unwrap(), "30");
}

#[test]
fn confirmed_optional_cap_has_a_separate_one_shot_default_reset() {
    let root = common::private_dir();
    let store = ConfigStore::open(root.path()).unwrap();
    let t = cap_trial("optional");
    submit(&store, &t);
    store
        .confirm(&t.identity, "optional", "boot", 99, true)
        .unwrap();
    drop(store);
    let recovered = ConfigStore::open(root.path()).unwrap();
    assert!(recovered.trials().unwrap().is_empty());
    let owner = recovered.optional_caps().unwrap().pop().unwrap();
    assert!(recovered
        .begin_trial(&cap_trial("would-overwrite"))
        .is_err());
    assert!(recovered.claim_clock_reset(&owner).unwrap());
    recovered
        .finish_clock_reset(&owner, Some(true), None)
        .unwrap();
    let store = ConfigStore::open(root.path()).unwrap();
    let spent = store.optional_caps().unwrap().pop().unwrap();
    assert_eq!(spent.reset_accepted, Some(true));
    assert!(spent.reset_claimed);
    assert!(!store.claim_clock_reset(&spent).unwrap());
    store
        .finish_clock_reset(&spent, None, Some(&Setting::LockedClocks { range: None }))
        .unwrap();
    assert!(store.optional_caps().unwrap().is_empty());
    assert_eq!(
        store.transaction_result(&id().bdf, "optional").unwrap(),
        Some(TrialResult::Confirmed)
    );
}

#[test]
fn pending_optional_cap_shares_one_group_claim_and_requires_policy_readback() {
    let root = common::private_dir();
    let store = ConfigStore::open(root.path()).unwrap();
    let t = cap_trial("cap");
    submit(&store, &t);
    let bdf = &t.identity.bdf;
    let owner = store.optional_caps().unwrap().pop().unwrap();
    assert!(!store.claim_clock_reset(&owner).unwrap());
    assert!(store.claim_recovery(bdf, "cap").unwrap());
    assert!(store.optional_caps().unwrap()[0].reset_claimed);
    store
        .record_restore_result(bdf, "cap", &Field::LockedClocks, Some(true), None)
        .unwrap();
    assert_eq!(
        store.finish_recovery(bdf, "cap", true).unwrap_err().kind,
        ErrorKind::Readback
    );
    assert!(!store.claim_recovery(bdf, "cap").unwrap());
    let reset = Setting::LockedClocks { range: None };
    store
        .record_restore_result(bdf, "cap", &Field::LockedClocks, None, Some(&reset))
        .unwrap();
    store.finish_recovery(bdf, "cap", true).unwrap();
    assert!(store.optional_caps().unwrap().is_empty());
}

#[test]
fn definite_cap_rejection_and_unknown_acceptance_have_distinct_ownership() {
    for accepted in [Some(false), None] {
        let root = common::private_dir();
        let store = ConfigStore::open(root.path()).unwrap();
        let t = cap_trial("response");
        let bdf = &t.identity.bdf;
        store.begin_trial(&t).unwrap();
        let cap = &t.requested[1];
        store.record_attempt(bdf, "response", cap).unwrap();
        store
            .record_step_result(bdf, "response", &Field::LockedClocks, accepted, None)
            .unwrap();
        let known_rejected = accepted == Some(false);
        assert_eq!(store.optional_caps().unwrap().is_empty(), known_rejected);
        assert!(store
            .confirm(&t.identity, "response", "boot", 50, true)
            .is_err());
        assert_eq!(
            store.finish_recovery(bdf, "response", true).is_ok(),
            known_rejected
        );
    }
}

#[test]
fn only_one_independent_process_can_spend_the_recovery_budget() {
    let root = common::private_dir();
    let store = ConfigStore::open(root.path()).unwrap();
    submit(&store, &trial("race"));
    let workers: Vec<_> = (0..6)
        .map(|_| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "recovery_claim_child"])
                .env("ISG_TEST_CLAIM", root.path())
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut winners = 0;
    for mut child in workers {
        let status = child.wait().unwrap();
        if status.signal() == Some(libc::SIGKILL) {
            winners += 1;
        } else {
            assert!(status.success());
        }
    }
    assert_eq!(winners, 1);
    assert!(!store.claim_recovery(&id().bdf, "race").unwrap());
    assert_eq!(
        store.trials().unwrap()[0].phase,
        TrialPhase::RecoveryClaimed
    );
}

#[test]
fn recovery_claim_child() {
    if let Some(path) = std::env::var_os("ISG_TEST_FAN_CRASH") {
        prepare_fan_trial(Path::new(&path));
        return;
    }
    let Some(path) = std::env::var_os("ISG_TEST_CLAIM") else {
        return;
    };
    let store = ConfigStore::open(Path::new(&path)).unwrap();
    if store.claim_recovery(&id().bdf, "race").unwrap() {
        // Simulate death between fsync of the reservation and the device write.
        nix::sys::signal::raise(nix::sys::signal::Signal::SIGKILL).unwrap();
    }
}
