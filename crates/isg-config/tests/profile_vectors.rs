#![cfg(target_os = "linux")]
//! A single synthetic power register supplies device I/O. Every bind, intent,
//! commit, claim, receipt and final state uses the on-disk production store.

mod common;

use isg_config::{startup_slot, ConfigStore, ConfirmationStatus, TrialResult};
use isg_protocol::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf, process::Command};
use tempfile::TempDir;

const VECTOR: &str = include_str!("../../../docs/discovery/deep/vectors/profile.json");
const NS_PER_MS: u64 = 1_000_000;
const MW_PER_PERCENT: u32 = 1000;

#[derive(Deserialize)]
struct Case {
    id: String,
    operation: String,
    input: Value,
    expected: Value,
}
#[derive(Deserialize)]
struct Suite {
    schema_version: u32,
    suite: String,
    cases: Vec<Case>,
}
#[derive(Deserialize)]
struct Initial {
    gpu_id: String,
    boot_id: String,
    device_epoch: u64,
    device_power_pct: u32,
    active: String,
    pending: Option<String>,
    disabled: Vec<String>,
}
#[derive(Deserialize)]
struct Plan {
    tx_id: String,
    candidate: String,
    rollback: String,
    deadline_ms: u64,
    tolerance_pct: u32,
}
#[derive(Deserialize)]
struct Input {
    initial: Initial,
    versions_pct: BTreeMap<String, u32>,
    trial: Plan,
    events: Vec<Event>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    kind: String,
    at_ms: u64,
    gpu_id: Option<String>,
    boot_id: Option<String>,
    device_epoch: Option<u64>,
    tx_id: Option<String>,
    available: Option<bool>,
    persist_ok: Option<bool>,
    stop_after_reserve: Option<bool>,
    restore_ok: Option<bool>,
    read_pct: Option<u32>,
    fresh: Option<bool>,
    reply_lost: Option<bool>,
}

fn power(percent: u32) -> Setting {
    Setting::PowerLimit {
        mw: percent * MW_PER_PERCENT,
    }
}
fn percent(value: &Setting) -> u32 {
    match value {
        Setting::PowerLimit { mw } => {
            assert_eq!(mw % MW_PER_PERCENT, 0);
            mw / MW_PER_PERCENT
        }
        _ => panic!("expected power"),
    }
}
fn result_name(result: TrialResult) -> &'static str {
    match result {
        TrialResult::Pending => "pending",
        TrialResult::Confirmed => "confirmed",
        TrialResult::RecoveryPending => "recovery_pending",
        TrialResult::Reverted => "reverted",
    }
}

struct Fixture {
    directory: TempDir,
    store: ConfigStore,
    device: DeviceIdentity,
    device_pct: u32,
    boot: String,
    available: bool,
    trial: Trial,
    tolerance: u32,
    events: Vec<Value>,
    persist_failed: bool,
}

impl Fixture {
    fn new(input: &Input) -> Self {
        let directory = common::private_dir();
        let store = ConfigStore::open(directory.path()).unwrap();
        let initial = &input.initial;
        let device = DeviceIdentity {
            bdf: "0000:01:00.0".parse().unwrap(),
            name: "vector GPU".into(),
            uuid: initial.gpu_id.clone(),
            generation: initial.device_epoch,
        };
        store
            .verify_binding_on_boot(&device, &initial.boot_id)
            .unwrap();
        for (name, &pct) in &input.versions_pct {
            store
                .put_profile(&Profile {
                    version: 1,
                    name: name.clone(),
                    bdf: device.bdf.clone(),
                    uuid: device.uuid.clone(),
                    settings: vec![power(pct)],
                })
                .unwrap();
        }
        let initial_setting = power(input.versions_pct[&initial.active]);
        let baseline = Trial {
            identity: device.clone(),
            transaction: "fixture-initial".into(),
            boot_id: initial.boot_id.clone(),
            deadline_ns: 1,
            before: vec![power(initial.device_power_pct)],
            requested: vec![initial_setting],
            phase: TrialPhase::Pending,
            profile: Some(initial.active.clone()),
            optional_clock_cap: None,
        };
        store.begin_trial(&baseline).unwrap();
        store
            .confirm(&device, &baseline.transaction, &initial.boot_id, 0, true)
            .unwrap();
        assert_eq!(initial.pending, None);
        for name in &initial.disabled {
            let preexisting = Trial {
                transaction: format!("old-{name}"),
                profile: Some(name.clone()),
                requested: vec![power(input.versions_pct[name])],
                ..baseline.clone()
            };
            store.begin_trial(&preexisting).unwrap();
            store
                .mark_reverting(&device.bdf, &preexisting.transaction)
                .unwrap();
            store
                .finish_recovery(&device.bdf, &preexisting.transaction, true)
                .unwrap();
        }
        let trial = Trial {
            transaction: input.trial.tx_id.clone(),
            profile: Some(input.trial.candidate.clone()),
            before: vec![power(input.versions_pct[&input.trial.rollback])],
            requested: vec![power(input.versions_pct[&input.trial.candidate])],
            deadline_ns: input.trial.deadline_ms * NS_PER_MS,
            ..baseline
        };
        Fixture {
            directory,
            store,
            device,
            device_pct: initial.device_power_pct,
            boot: initial.boot_id.clone(),
            available: true,
            trial,
            tolerance: input.trial.tolerance_pct,
            events: vec![],
            persist_failed: false,
        }
    }

    fn begin(&mut self, event: &Event) {
        if event.persist_ok == Some(false) {
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "pending_write_failure_child"])
                .env("ISG_TEST_FAILED_STATE", self.directory.path())
                .env(
                    "ISG_TEST_TRIAL",
                    serde_json::to_string(&self.trial).unwrap(),
                )
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{}",
                String::from_utf8_lossy(&child.stdout)
            );
            assert!(self.store.trials().unwrap().is_empty());
            self.persist_failed = true;
            self.events.push(json!(["journal_failed", "pending"]));
            return;
        }
        self.store.begin_trial(&self.trial).unwrap();
        let stored = self.store.trials().unwrap().pop().unwrap();
        let rollback = self
            .store
            .rollback_profile(&stored.identity.bdf, &stored.transaction)
            .unwrap();
        self.events.push(json!(["journal", "pending", {
            "tx_id": stored.transaction, "gpu_id": stored.identity.uuid, "boot_id": stored.boot_id,
            "device_epoch": stored.identity.generation, "candidate": stored.profile, "rollback": rollback,
            "deadline_ms": stored.deadline_ns / NS_PER_MS,
        }]));
    }

    fn apply(&mut self, event: &Event) {
        let setting = &self.trial.requested[0];
        self.store
            .record_attempt(&self.device.bdf, &self.trial.transaction, setting)
            .unwrap();
        let target = percent(setting);
        self.events.push(json!(["candidate_write", target]));
        self.device_pct = event.read_pct.unwrap_or(target);
        self.events.push(json!(["candidate_read", self.device_pct]));
        self.store
            .record_step_result(
                &self.device.bdf,
                &self.trial.transaction,
                &setting.field(),
                Some(true),
                Some(&power(self.device_pct)),
            )
            .unwrap();
        if self.device_pct.abs_diff(target) > self.tolerance {
            self.withdraw_and_read(event);
        }
    }

    fn confirm(&mut self, event: &Event) {
        let mut id = self.device.clone();
        id.uuid = event.gpu_id.clone().unwrap();
        id.generation = event.device_epoch.unwrap();
        let tx = event.tx_id.as_deref().unwrap();
        let boot = event.boot_id.as_deref().unwrap();
        let now = event.at_ms * NS_PER_MS;
        match self.store.confirmation_status(&id, tx, boot, now) {
            Ok(ConfirmationStatus::Ready) => (),
            Ok(ConfirmationStatus::AlreadyConfirmed) => return,
            Err(e) if e.kind == ErrorKind::Timeout => {
                self.events.push(json!(["journal", "reverting"]));
                self.recover(event);
                return;
            }
            Err(e) if e.kind == ErrorKind::Conflict => {
                let pending = self
                    .store
                    .trials()
                    .unwrap()
                    .iter()
                    .any(|t| t.phase == TrialPhase::Pending);
                self.events.push(json!([
                    "ignored",
                    if pending { "identity" } else { "not_pending" }
                ]));
                return;
            }
            Err(e) => panic!("{e}"),
        }
        let observed = event.read_pct.unwrap_or(self.device_pct);
        self.events.push(json!(["confirm_read", observed]));
        let verified = event.fresh.unwrap_or(false)
            && observed.abs_diff(percent(&self.trial.requested[0])) <= self.tolerance;
        match self.store.confirm(&id, tx, boot, now, verified) {
            Ok(()) => self.events.push(json!(["journal", "confirmed"])),
            Err(e) if e.kind == ErrorKind::Readback => {
                self.events.push(json!(["journal", "reverting"]));
                self.recover(event);
            }
            Err(e) => panic!("{e}"),
        }
        if event.reply_lost == Some(true) {
            // Drop the session (and all process-local state) after the commit.
            self.store = ConfigStore::open(self.directory.path()).unwrap();
        }
    }

    fn withdraw_and_read(&mut self, event: &Event) {
        let Some(pending) = self.store.trials().unwrap().pop() else {
            return;
        };
        if self
            .store
            .mark_reverting(&pending.identity.bdf, &pending.transaction)
            .unwrap()
        {
            self.events.push(json!(["journal", "reverting"]));
        }
        self.recover(event);
    }

    fn recover(&mut self, event: &Event) {
        if !self.available
            || self
                .store
                .verify_binding_on_boot(&self.device, &self.boot)
                .is_err()
        {
            return;
        }
        let trial = self.store.trials().unwrap().pop().unwrap();
        let tx = &trial.transaction;
        let bdf = &trial.identity.bdf;
        self.events.push(json!(["recovery_read", self.device_pct]));
        let target = percent(&trial.before[0]);
        if self.device_pct != target {
            let progress = self.store.progress(bdf, tx).unwrap();
            let owned = progress[0].attempted
                && progress[0].readback.as_ref() == Some(&power(self.device_pct));
            if !owned || !self.store.claim_recovery(bdf, tx).unwrap() {
                return;
            }
            self.events.push(json!(["journal", "reserved"]));
            if event.stop_after_reserve == Some(true) {
                return;
            }
            self.events.push(json!(["rollback_write", target]));
            let accepted = event.restore_ok.unwrap_or(true);
            if accepted {
                self.device_pct = target;
            }
            self.events.push(json!(["rollback_read", self.device_pct]));
            self.store
                .record_restore_result(
                    bdf,
                    tx,
                    &Field::PowerLimit,
                    Some(accepted),
                    Some(&power(self.device_pct)),
                )
                .unwrap();
        }
        let verified = self.device_pct == target;
        self.store.finish_recovery(bdf, tx, verified).unwrap();
        if verified {
            self.events.push(json!(["journal", "reverted"]));
        }
    }

    fn event(&mut self, event: &Event) {
        match event.kind.as_str() {
            "begin" => self.begin(event),
            "apply" => self.apply(event),
            "confirm" => self.confirm(event),
            "tick" => {
                if self
                    .store
                    .expire_trial(
                        &self.device.bdf,
                        &self.trial.transaction,
                        event.at_ms * NS_PER_MS,
                    )
                    .unwrap()
                {
                    self.events.push(json!(["journal", "reverting"]));
                    self.recover(event);
                }
            }
            "restart" | "wake" | "sleep" => {
                if event.kind == "restart" {
                    self.store = ConfigStore::open(self.directory.path()).unwrap();
                }
                if let Some(id) = &event.gpu_id {
                    self.device.uuid.clone_from(id);
                }
                if let Some(boot) = &event.boot_id {
                    self.boot.clone_from(boot);
                }
                if let Some(epoch) = event.device_epoch {
                    self.device.generation = epoch;
                }
                self.available = event.available.unwrap_or(true);
                self.withdraw_and_read(event);
            }
            "query" => {
                let result = self
                    .store
                    .transaction_result(&self.device.bdf, event.tx_id.as_deref().unwrap())
                    .unwrap();
                self.events.push(json!(["reply", result.map(result_name)]));
            }
            _ => panic!("unknown profile event {}", event.kind),
        }
    }

    fn result(self) -> Value {
        // The asserted state is read again from disk through a new session.
        let store = ConfigStore::open(self.directory.path()).unwrap();
        let bdf = &self.device.bdf;
        let disabled: Vec<_> = store
            .list_profiles(bdf)
            .unwrap()
            .into_iter()
            .filter(|p| store.profile_disabled(bdf, &p.name).unwrap())
            .map(|p| p.name)
            .collect();
        let pending = store
            .trials()
            .unwrap()
            .pop()
            .map(|trial| match trial.phase {
                TrialPhase::Pending => "trial",
                TrialPhase::RecoveryClaimed => "recovery_spent",
                TrialPhase::NeedsRecovery => "reverting",
            });
        let result = store
            .transaction_result(bdf, &self.trial.transaction)
            .unwrap()
            .map(result_name)
            .or_else(|| self.persist_failed.then_some("persist_failed"));
        json!({"trace": self.events, "result": result, "active": store.active_profile(bdf).unwrap(),
            "pending": pending, "disabled": disabled, "device_power_pct": self.device_pct})
    }
}

#[test]
fn profile_golden_vectors() {
    let suite: Suite = serde_json::from_str(VECTOR).unwrap();
    assert_eq!(suite.schema_version, 1);
    assert_eq!(suite.suite, "profile");
    assert_eq!(suite.cases.len(), 18);
    for case in suite.cases {
        let actual = match case.operation.as_str() {
            "startup_slot" => {
                #[derive(Deserialize)]
                struct Slot {
                    explicit_slot: Option<String>,
                    remember: bool,
                    ctrl_down: bool,
                    format: u32,
                }
                let s: Slot = serde_json::from_value(case.input).unwrap();
                let (slot, load) = startup_slot(
                    s.explicit_slot.as_deref(),
                    s.remember,
                    s.ctrl_down,
                    s.format,
                )
                .unwrap();
                json!({"slot": slot, "load_tuning": load})
            }
            "trial" => {
                let input: Input = serde_json::from_value(case.input).unwrap();
                let mut fixture = Fixture::new(&input);
                for event in &input.events {
                    fixture.event(event);
                }
                fixture.result()
            }
            _ => panic!("unsupported operation {}", case.operation),
        };
        assert_eq!(actual, case.expected, "{}", case.id);
        println!("{} passed", case.id);
    }
}

#[test]
fn pending_write_failure_child() {
    let Some(path) = std::env::var_os("ISG_TEST_FAILED_STATE") else {
        return;
    };
    let trial: Trial = serde_json::from_str(&std::env::var("ISG_TEST_TRIAL").unwrap()).unwrap();
    let store = ConfigStore::open(&PathBuf::from(path)).unwrap();
    // This isolated test process must receive EFBIG from the actual temporary
    // file write. The parent and its existing journal retain normal limits.
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    unsafe {
        assert_ne!(libc::signal(libc::SIGXFSZ, libc::SIG_IGN), libc::SIG_ERR);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
    assert_eq!(store.begin_trial(&trial).unwrap_err().kind, ErrorKind::Io);
}
