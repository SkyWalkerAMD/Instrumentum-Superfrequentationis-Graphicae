use crate::{conflict, invalid, validate_token};
use isg_protocol::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialResult {
    Pending,
    Confirmed,
    RecoveryPending,
    Reverted,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldProgress {
    pub requested: Setting,
    pub attempted: bool,
    pub accepted: Option<bool>,
    pub readback: Option<Setting>,
    pub restore_accepted: Option<bool>,
    pub restore_readback: Option<Setting>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Revision {
    pub name: Option<String>,
    pub settings: Vec<Setting>,
    pub optional_clock_cap: Option<ClockRange>,
}

impl Revision {
    pub fn matches(&self, profile: &Profile) -> bool {
        self.name.as_ref() == Some(&profile.name)
            && self.optional_clock_cap.is_none()
            && same_settings(&self.settings, &profile.settings)
    }

    pub fn same(&self, other: &Revision) -> bool {
        self.name == other.name
            && self.optional_clock_cap == other.optional_clock_cap
            && same_settings(&self.settings, &other.settings)
    }
}

pub(crate) fn same_settings(left: &[Setting], right: &[Setting]) -> bool {
    left.len() == right.len() && left.iter().all(|value| right.contains(value))
}

pub(crate) fn same_binding(a: &DeviceIdentity, b: &DeviceIdentity) -> bool {
    a.bdf == b.bdf && a.uuid == b.uuid && a.generation == b.generation
}

pub(crate) fn validate_profile_name(name: &str) -> IsgResult<()> {
    if name.is_empty()
        || name.len() > 64
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(invalid("invalid profile name"));
    }
    Ok(())
}

pub(crate) fn fields(settings: &[Setting]) -> IsgResult<BTreeSet<Field>> {
    let mut seen = BTreeSet::new();
    for setting in settings {
        match setting {
            Setting::Fan {
                percent: Some(p), ..
            } if *p > 100 => return Err(invalid("fan percentage exceeds 100")),
            Setting::LockedClocks { range: Some(r) } if r.min_mhz > r.max_mhz => {
                return Err(invalid("inverted lock range"))
            }
            _ => (),
        }
        if !seen.insert(setting.field()) {
            return Err(invalid("repeated setting field"));
        }
    }
    Ok(seen)
}

pub(crate) fn normalize_profile(profile: &mut Profile) -> IsgResult<()> {
    match profile.version {
        1 | SCHEMA_VERSION => profile.version = SCHEMA_VERSION,
        0 => return Err(invalid("profile schema version zero")),
        _ => return Err(IsgError::unsupported("unknown profile schema version")),
    }
    validate_profile_name(&profile.name)?;
    validate_token(&profile.uuid, "GPU UUID")?;
    fields(&profile.settings)?;
    Ok(())
}

pub(crate) fn check_trial(trial: &Trial) -> IsgResult<()> {
    validate_token(&trial.identity.uuid, "GPU UUID")?;
    validate_token(&trial.transaction, "transaction")?;
    validate_token(&trial.boot_id, "boot ID")?;
    if let Some(name) = &trial.profile {
        validate_profile_name(name)?;
    }
    if trial.requested.is_empty() {
        return Err(invalid("trial has no candidate settings"));
    }
    let mut required = fields(&trial.requested)?;
    if let Some(cap) = &trial.optional_clock_cap {
        if trial.profile.is_some()
            || !trial.requested.contains(&Setting::LockedClocks {
                range: Some(cap.clone()),
            })
        {
            return Err(invalid(
                "optional default-reset cap requires a matching manual trial setting",
            ));
        }
        required.remove(&Field::LockedClocks);
        if required.is_empty()
            || required
                .iter()
                .any(|f| !matches!(f, Field::ClockOffset { .. }))
        {
            return Err(invalid(
                "an optional V/F cap requires verifiable clock offsets",
            ));
        }
    }
    if required != fields(&trial.before)? {
        return Err(invalid(
            "rollback must cover every required candidate field",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attempt {
    pub trial: Trial,
    pub timeout_s: Option<u32>,
    pub rollback: Revision,
    pub result: TrialResult,
    pub fields: Vec<FieldProgress>,
    pub report: Option<ApplyReport>,
}

impl Attempt {
    pub fn candidate(&self) -> Revision {
        Revision {
            name: self.trial.profile.clone(),
            settings: self.trial.requested.clone(),
            optional_clock_cap: self.trial.optional_clock_cap.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FanSlot {
    pub owner: FanOwner,
    #[serde(default)]
    pub acquired_from_auto: bool,
    pub release_claimed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClockCapOwner {
    pub identity: DeviceIdentity,
    pub transaction: String,
    pub boot_id: String,
    pub range: ClockRange,
    pub reset_claimed: bool,
    pub reset_accepted: Option<bool>,
}

impl ClockCapOwner {
    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        same_binding(&self.identity, &other.identity)
            && self.transaction == other.transaction
            && self.boot_id == other.boot_id
            && self.range == other.range
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Card {
    pub schema_version: u32,
    pub bdf: PciBdf,
    pub uuid: Option<String>,
    pub generation: Option<u64>,
    pub binding_boot: Option<String>,
    #[serde(default)]
    pub maintenance: bool,
    pub startup: Option<String>,
    pub active: Option<Revision>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    #[serde(default)]
    pub disabled: Vec<Revision>,
    pub pending: Option<String>,
    #[serde(default)]
    pub transactions: BTreeMap<String, Attempt>,
    #[serde(default)]
    pub fans: Vec<FanSlot>,
    pub protection_ceiling_mw: Option<u32>,
    pub optional_cap: Option<ClockCapOwner>,
    #[serde(default)]
    pub safeguard_policies: BTreeMap<String, SafeguardPolicy>,
    #[serde(default)]
    pub fan_policies: Vec<(u32, FanPolicy)>,
}

impl Card {
    pub fn empty(bdf: &PciBdf) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            bdf: bdf.clone(),
            uuid: None,
            generation: None,
            binding_boot: None,
            maintenance: false,
            startup: None,
            active: None,
            profiles: BTreeMap::new(),
            disabled: vec![],
            pending: None,
            transactions: BTreeMap::new(),
            fans: vec![],
            protection_ceiling_mw: None,
            optional_cap: None,
            safeguard_policies: BTreeMap::new(),
            fan_policies: vec![],
        }
    }

    pub fn profile(&self, name: &str) -> IsgResult<&Profile> {
        validate_profile_name(name)?;
        self.profiles
            .get(name)
            .ok_or_else(|| invalid("unknown profile"))
    }

    pub fn enabled(&self) -> IsgResult<()> {
        if self.maintenance {
            return Err(conflict("maintenance bypass enabled"));
        }
        Ok(())
    }

    pub fn check_uuid(&self, uuid: &str) -> IsgResult<()> {
        validate_token(uuid, "GPU UUID")?;
        if self.uuid.as_deref().is_some_and(|saved| saved != uuid) {
            return Err(conflict("PCI position is bound to a different GPU UUID"));
        }
        Ok(())
    }

    pub fn check_current(&self, identity: &DeviceIdentity) -> IsgResult<()> {
        self.check_uuid(&identity.uuid)?;
        if self.bdf != identity.bdf
            || self
                .generation
                .is_some_and(|epoch| epoch != identity.generation)
        {
            return Err(conflict("device generation or PCI position has changed"));
        }
        Ok(())
    }

    pub fn current_mut(&mut self, tx: &str) -> IsgResult<&mut Attempt> {
        if self.pending.as_deref() != Some(tx) {
            return Err(conflict("not the current transaction"));
        }
        self.transactions
            .get_mut(tx)
            .ok_or_else(|| invalid("missing current transaction"))
    }

    pub fn withdraw(&mut self, tx: &str) -> IsgResult<bool> {
        let attempt = self.current_mut(tx)?;
        if attempt.trial.phase != TrialPhase::Pending {
            return Ok(false);
        }
        attempt.trial.phase = TrialPhase::NeedsRecovery;
        attempt.result = TrialResult::RecoveryPending;
        let candidate = attempt.candidate();
        if !self.disabled.iter().any(|r| r.same(&candidate)) {
            self.disabled.push(candidate);
        }
        Ok(true)
    }

    pub fn rollback(&self, trial: &Trial) -> Revision {
        let matching = |r: &Revision| same_settings(&r.settings, &trial.before);
        if let Some(active) = self.active.as_ref().filter(|r| matching(r)) {
            return active.clone();
        }
        let name = self
            .transactions
            .values()
            .filter(|a| a.result == TrialResult::Confirmed)
            .map(Attempt::candidate)
            .find(matching)
            .and_then(|r| r.name);
        Revision {
            name,
            settings: trial.before.clone(),
            optional_clock_cap: None,
        }
    }

    pub fn confirmed(&self, profile: &Profile) -> bool {
        !self.disabled.iter().any(|r| r.matches(profile))
            && self
                .transactions
                .values()
                .any(|a| a.result == TrialResult::Confirmed && a.candidate().matches(profile))
    }

    pub fn validate(&mut self, bdf: &PciBdf) -> IsgResult<()> {
        if &self.bdf != bdf {
            return Err(invalid("document PCI position disagrees with filename"));
        }
        if let Some(uuid) = &self.uuid {
            validate_token(uuid, "stored GPU UUID")?;
        }
        for (name, profile) in &mut self.profiles {
            normalize_profile(profile)?;
            if profile.name != *name
                || profile.bdf != self.bdf
                || Some(&profile.uuid) != self.uuid.as_ref()
            {
                return Err(invalid("profile differs from bound card or slot"));
            }
        }
        if let Some(name) = &self.startup {
            self.profile(name)?;
        }
        if let Some(tx) = &self.pending {
            if !self.transactions.contains_key(tx) {
                return Err(invalid("pending transaction is missing"));
            }
        }
        for (tx, attempt) in &self.transactions {
            let trial = &attempt.trial;
            check_trial(trial)?;
            if trial.transaction != *tx
                || trial.identity.bdf != self.bdf
                || Some(&trial.identity.uuid) != self.uuid.as_ref()
            {
                return Err(invalid("transaction binding differs from its card"));
            }
            let open = matches!(
                attempt.result,
                TrialResult::Pending | TrialResult::RecoveryPending
            );
            if open != (self.pending.as_deref() == Some(tx))
                || (attempt.result == TrialResult::Pending && trial.phase != TrialPhase::Pending)
                || (attempt.result == TrialResult::RecoveryPending
                    && trial.phase == TrialPhase::Pending)
            {
                return Err(invalid("inconsistent pending state"));
            }
            if attempt
                .fields
                .iter()
                .map(|f| &f.requested)
                .ne(trial.requested.iter())
            {
                return Err(invalid("transaction fields differ from candidate"));
            }
            if !same_settings(&attempt.rollback.settings, &trial.before)
                || attempt.fields.iter().any(|p| {
                    [p.readback.as_ref(), p.restore_readback.as_ref()]
                        .into_iter()
                        .flatten()
                        .any(|s| s.field() != p.requested.field())
                })
                || attempt
                    .report
                    .as_ref()
                    .is_some_and(|r| r.bdf != *bdf || r.transaction != *tx)
            {
                return Err(invalid("rollback or readback differs from its transaction"));
            }
            if matches!(
                attempt.result,
                TrialResult::Reverted | TrialResult::RecoveryPending
            ) && !self.disabled.iter().any(|r| r.same(&attempt.candidate()))
            {
                return Err(invalid("withdrawn revision missing from disabled set"));
            }
        }
        let mut channels = BTreeSet::new();
        for slot in &self.fans {
            let owner = &slot.owner;
            if owner.identity.bdf != self.bdf
                || Some(&owner.identity.uuid) != self.uuid.as_ref()
                || !channels.insert(owner.index)
                || owner.expected_percent > 100
                || owner.previous_percent.is_some_and(|p| p > 100)
            {
                return Err(invalid("invalid fan ownership record"));
            }
            validate_token(&owner.session, "fan session")?;
        }
        if let Some(owner) = &self.optional_cap {
            let a = self
                .transactions
                .get(&owner.transaction)
                .ok_or_else(|| invalid("cap owner has no transaction"))?;
            if !same_binding(&owner.identity, &a.trial.identity)
                || owner.boot_id != a.trial.boot_id
                || Some(&owner.range) != a.trial.optional_clock_cap.as_ref()
                || a.result == TrialResult::Reverted
                || !a
                    .fields
                    .iter()
                    .any(|p| p.requested.field() == Field::LockedClocks && p.attempted)
            {
                return Err(invalid("default-reset clock cap ownership mismatch"));
            }
        }
        Ok(())
    }
}
