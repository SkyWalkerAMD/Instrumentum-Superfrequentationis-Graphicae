//! Per-card TOML configuration and crash-consistent trial journals for Linux.
//!
//! The project's schema 1 accepts a card's `bdf`, `uuid`, named `profiles`,
//! `startup` and `maintenance` in a document tagged `schema_version = 1`.
//! Reading it upgrades the document atomically to schema 2. A generation and
//! outstanding control records are established only through live operations.
//! Profile payload version 1 likewise reads back in the canonical version 2.
//! Future schema versions are reported and their original bytes are retained.

mod codec;
mod model;
mod storage;
mod trials;

use isg_protocol::*;
use model::{normalize_profile, validate_profile_name, Card, FanSlot};
pub use model::{ClockCapOwner, FieldProgress, TrialResult, SCHEMA_VERSION};
use serde::Deserialize;
use std::{fs::File, io, path::Path};
use storage::Directory;
pub use trials::ConfirmationStatus;

fn invalid(message: &str) -> IsgError {
    IsgError::invalid(message)
}
fn conflict(message: &str) -> IsgError {
    IsgError::new(ErrorKind::Conflict, message)
}
fn io_error(error: io::Error) -> IsgError {
    let kind = match error.kind() {
        io::ErrorKind::PermissionDenied => ErrorKind::Permission,
        io::ErrorKind::WouldBlock => ErrorKind::Conflict,
        io::ErrorKind::Unsupported => ErrorKind::Unsupported,
        _ => ErrorKind::Io,
    };
    IsgError::new(kind, error.to_string())
}
fn validate_token(value: &str, label: &str) -> IsgResult<()> {
    if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err(IsgError::invalid(format!("invalid {label}")));
    }
    Ok(())
}

fn filename(bdf: &PciBdf) -> String {
    format!("card-{}.toml", bdf.as_str().replace(':', "_"))
}

fn filename_bdf(name: &str) -> IsgResult<PciBdf> {
    let encoded = name
        .strip_prefix("card-")
        .and_then(|s| s.strip_suffix(".toml"))
        .ok_or_else(|| invalid("invalid card filename"))?;
    let bdf: PciBdf = encoded
        .replace('_', ":")
        .parse()
        .map_err(IsgError::invalid)?;
    if filename(&bdf) != name {
        return Err(invalid("noncanonical card filename"));
    }
    Ok(bdf)
}

#[derive(Deserialize)]
struct Header {
    schema_version: u32,
    uuid: Option<String>,
}

fn decode<T: serde::de::DeserializeOwned>(data: &str) -> IsgResult<T> {
    toml::from_str(data).map_err(|e| IsgError::invalid(format!("invalid card document: {e}")))
}

/// Held across the controller's full device session, including independent recovery.
#[must_use]
pub struct ControllerLease {
    _file: File,
}

pub struct ConfigStore {
    directory: Directory,
}

impl ConfigStore {
    pub fn open(dir: &Path) -> IsgResult<Self> {
        Ok(Self {
            directory: Directory::open(dir).map_err(io_error)?,
        })
    }

    pub fn acquire_controller(&self) -> IsgResult<ControllerLease> {
        let file = self
            .directory
            .lock(".controller.lock", false)
            .map_err(io_error)?;
        Ok(ControllerLease { _file: file })
    }

    fn lock(&self) -> IsgResult<File> {
        self.directory.lock(".journal.lock", true).map_err(io_error)
    }

    fn save(&self, card: &Card) -> IsgResult<()> {
        let data = codec::encode(card)?;
        self.directory
            .replace(&filename(&card.bdf), data.as_bytes())
            .map_err(io_error)
    }

    fn load_locked(&self, bdf: &PciBdf) -> IsgResult<Card> {
        let Some(data) = self.directory.read(&filename(bdf)).map_err(io_error)? else {
            return Ok(Card::empty(bdf));
        };
        let header: Header = decode(&data)?;
        match header.schema_version {
            1 | SCHEMA_VERSION => (),
            0 => return Err(invalid("state schema version zero")),
            _ => return Err(IsgError::unsupported("unknown state schema version")),
        }
        let mut card = codec::decode(&data)?;
        card.validate(bdf)?;
        if card.schema_version < SCHEMA_VERSION {
            card.schema_version = SCHEMA_VERSION;
            self.save(&card)?;
        }
        Ok(card)
    }

    fn read(&self, bdf: &PciBdf) -> IsgResult<Card> {
        let _lock = self.lock()?;
        self.load_locked(bdf)
    }

    fn check_unique_locked(&self, bdf: &PciBdf, uuid: &str) -> IsgResult<()> {
        for name in self.directory.names().map_err(io_error)? {
            if filename_bdf(&name)? == *bdf {
                continue;
            }
            if let Some(data) = self.directory.read(&name).map_err(io_error)? {
                let header: Header = decode(&data)?;
                if header.uuid.as_deref() == Some(uuid) {
                    return Err(conflict(
                        "GPU UUID is already bound to another PCI position",
                    ));
                }
            }
        }
        Ok(())
    }

    fn update<T>(&self, bdf: &PciBdf, f: impl FnOnce(&mut Card) -> IsgResult<T>) -> IsgResult<T> {
        let _lock = self.lock()?;
        let original = self.load_locked(bdf)?;
        let mut card = original.clone();
        let value = f(&mut card)?;
        if card != original {
            if card.uuid != original.uuid {
                if let Some(uuid) = &card.uuid {
                    self.check_unique_locked(bdf, uuid)?;
                }
            }
            card.validate(bdf)?;
            self.save(&card)?;
        }
        Ok(value)
    }

    fn collect<T>(&self, mut select: impl FnMut(Card) -> Vec<T>) -> IsgResult<Vec<T>> {
        let _lock = self.lock()?;
        let mut result = vec![];
        for name in self.directory.names().map_err(io_error)? {
            let card = match self.load_locked(&filename_bdf(&name)?) {
                // An unsupported card stays frozen and individually queryable.
                Err(error) if error.kind == ErrorKind::Unsupported => continue,
                result => result?,
            };
            result.extend(select(card));
        }
        Ok(result)
    }

    /// Call with the result of fresh, unambiguous device enumeration.
    pub fn verify_binding(&self, identity: &DeviceIdentity) -> IsgResult<()> {
        self.bind(identity, None)
    }

    pub fn verify_binding_on_boot(
        &self,
        identity: &DeviceIdentity,
        boot_id: &str,
    ) -> IsgResult<()> {
        validate_token(boot_id, "boot ID")?;
        self.bind(identity, Some(boot_id))
    }

    fn bind(&self, identity: &DeviceIdentity, boot: Option<&str>) -> IsgResult<()> {
        self.update(&identity.bdf, |card| {
            card.check_uuid(&identity.uuid)?;
            if card.uuid.as_ref() == Some(&identity.uuid) {
                self.check_unique_locked(&identity.bdf, &identity.uuid)?;
            }
            let new_boot = matches!((card.binding_boot.as_deref(), boot), (Some(old), Some(new)) if old != new);
            if !new_boot && card.generation.is_some_and(|epoch| epoch > identity.generation) {
                return Err(conflict("device enumeration is older than the last binding"));
            }
            card.uuid = Some(identity.uuid.clone());
            card.generation = Some(identity.generation);
            if let Some(boot) = boot { card.binding_boot = Some(boot.to_owned()); }
            Ok(())
        })
    }

    pub fn put_profile(&self, profile: &Profile) -> IsgResult<()> {
        let mut p = profile.clone();
        normalize_profile(&mut p)?;
        self.update(&profile.bdf, |card| {
            card.check_uuid(&p.uuid)?;
            card.uuid = Some(p.uuid.clone());
            card.profiles.insert(p.name.clone(), p);
            Ok(())
        })
    }

    pub fn get_profile(&self, bdf: &PciBdf, name: &str) -> IsgResult<Profile> {
        Ok(self.read(bdf)?.profile(name)?.clone())
    }

    pub fn get_bound_profile(&self, id: &DeviceIdentity, name: &str) -> IsgResult<Profile> {
        let card = self.read(&id.bdf)?;
        card.check_current(id)?;
        Ok(card.profile(name)?.clone())
    }

    pub fn list_profiles(&self, bdf: &PciBdf) -> IsgResult<Vec<Profile>> {
        Ok(self.read(bdf)?.profiles.into_values().collect())
    }

    pub fn set_startup(&self, bdf: &PciBdf, name: Option<&str>) -> IsgResult<()> {
        self.update(bdf, |card| {
            if let Some(name) = name {
                let p = card.profile(name)?;
                if card.disabled.iter().any(|r| r.matches(p)) {
                    return Err(conflict("this profile revision is disabled"));
                }
            }
            card.startup = name.map(str::to_owned);
            Ok(())
        })
    }

    pub fn startup(&self, bdf: &PciBdf) -> IsgResult<Option<String>> {
        Ok(self.read(bdf)?.startup)
    }

    pub fn profile_disabled(&self, bdf: &PciBdf, name: &str) -> IsgResult<bool> {
        let card = self.read(bdf)?;
        let p = card.profile(name)?;
        Ok(card.disabled.iter().any(|r| r.matches(p)))
    }

    pub fn confirmed_profile(&self, bdf: &PciBdf, name: &str) -> IsgResult<bool> {
        let card = self.read(bdf)?;
        let p = card.profile(name)?;
        Ok(card.confirmed(p))
    }

    pub fn active_profile(&self, bdf: &PciBdf) -> IsgResult<Option<String>> {
        Ok(self.read(bdf)?.active.and_then(|revision| revision.name))
    }

    pub fn set_maintenance(&self, bdf: &PciBdf, enabled: bool) -> IsgResult<()> {
        self.update(bdf, |card| {
            card.maintenance = enabled;
            Ok(())
        })
    }

    pub fn maintenance(&self, bdf: &PciBdf) -> IsgResult<bool> {
        Ok(self.read(bdf)?.maintenance)
    }

    pub fn protection_ceiling(&self, bdf: &PciBdf) -> IsgResult<Option<u32>> {
        Ok(self.read(bdf)?.protection_ceiling_mw)
    }

    pub fn tighten_protection(&self, identity: &DeviceIdentity, mw: u32) -> IsgResult<()> {
        if mw == 0 {
            return Err(invalid("power ceiling must be positive"));
        }
        self.update(&identity.bdf, |card| {
            card.enabled()?;
            card.check_current(identity)?;
            card.uuid = Some(identity.uuid.clone());
            card.generation = Some(identity.generation);
            card.protection_ceiling_mw =
                Some(card.protection_ceiling_mw.map_or(mw, |old| old.min(mw)));
            Ok(())
        })
    }

    pub fn set_safeguard_policy(
        &self,
        id: &DeviceIdentity,
        policy: &SafeguardPolicy,
    ) -> IsgResult<()> {
        validate_token(&policy.connector, "PSU connector")?;
        self.update(&id.bdf, |card| {
            card.check_current(id)?;
            card.uuid = Some(id.uuid.clone());
            card.generation = Some(id.generation);
            card.safeguard_policies
                .insert(policy.connector.clone(), policy.clone());
            Ok(())
        })
    }

    pub fn safeguard_policies(&self, bdf: &PciBdf) -> IsgResult<Vec<SafeguardPolicy>> {
        Ok(self.read(bdf)?.safeguard_policies.into_values().collect())
    }

    pub fn save_fan_policy(
        &self,
        id: &DeviceIdentity,
        index: u32,
        policy: &FanPolicy,
    ) -> IsgResult<()> {
        if !policy.hysteresis_c.is_finite()
            || policy
                .nodes
                .iter()
                .any(|p| !p.temp_c.is_finite() || !p.percent.is_finite())
        {
            return Err(invalid("non-finite fan curve"));
        }
        self.update(&id.bdf, |card| {
            card.check_current(id)?;
            card.uuid = Some(id.uuid.clone());
            card.generation = Some(id.generation);
            card.fan_policies.retain(|(i, _)| *i != index);
            card.fan_policies.push((index, policy.clone()));
            card.fan_policies.sort_by_key(|(i, _)| *i);
            Ok(())
        })
    }

    pub fn fan_policies(&self, bdf: &PciBdf) -> IsgResult<Vec<(u32, FanPolicy)>> {
        Ok(self.read(bdf)?.fan_policies)
    }

    pub fn own_fan(&self, owner: &FanOwner) -> IsgResult<()> {
        self.update(&owner.identity.bdf, |card| {
            card.enabled()?;
            card.check_current(&owner.identity)?;
            card.uuid = Some(owner.identity.uuid.clone());
            card.generation = Some(owner.identity.generation);
            if let Some(slot) = card.fans.iter_mut().find(|s| s.owner.index == owner.index) {
                if !slot.acquired_from_auto
                    || slot.release_claimed
                    || slot.owner.session != owner.session
                    || !model::same_binding(&slot.owner.identity, &owner.identity)
                {
                    return Err(conflict(
                        "fan already owned by another session or being released",
                    ));
                }
                slot.owner = owner.clone();
            } else {
                if owner.previous_percent.is_some() {
                    return Err(conflict(
                        "unowned externally manual fan must retain its owner",
                    ));
                }
                card.fans.push(FanSlot {
                    owner: owner.clone(),
                    acquired_from_auto: true,
                    release_claimed: false,
                });
            }
            Ok(())
        })
    }

    pub fn owned_fans(&self) -> IsgResult<Vec<FanOwner>> {
        self.collect(|card| card.fans.into_iter().map(|s| s.owner).collect())
    }

    /// Transfer an existing manual target to the current recovery session before
    /// restoring that same owned fan's prior manual target. A later return to
    /// automatic control still requires the fan's independent release claim.
    pub fn adopt_fan_for_rollback(
        &self,
        previous: &FanOwner,
        replacement: &FanOwner,
        tx: &str,
    ) -> IsgResult<()> {
        if previous.identity.bdf != replacement.identity.bdf
            || previous.identity.uuid != replacement.identity.uuid
            || previous.index != replacement.index
            || replacement.previous_percent != Some(previous.expected_percent)
        {
            return Err(conflict(
                "fan rollback handoff does not match the existing owner",
            ));
        }
        self.update(&replacement.identity.bdf, |card| {
            card.enabled()?;
            card.check_current(&replacement.identity)?;
            let attempt = card.current_mut(tx)?;
            let target = |percent| Setting::Fan {
                index: previous.index,
                percent: Some(percent),
            };
            if attempt.trial.phase != TrialPhase::RecoveryClaimed
                || !attempt
                    .trial
                    .before
                    .contains(&target(replacement.expected_percent))
                || !attempt
                    .fields
                    .iter()
                    .any(|p| p.attempted && p.requested == target(previous.expected_percent))
            {
                return Err(conflict(
                    "fan handoff needs a claimed trial and its registered rollback target",
                ));
            }
            let slot = card
                .fans
                .iter_mut()
                .find(|s| s.owner == *previous && s.acquired_from_auto && !s.release_claimed)
                .ok_or_else(|| conflict("fan ownership or release reservation has changed"))?;
            slot.owner = replacement.clone();
            Ok(())
        })
    }

    /// An exact rollback read can retire a previous in-flight manual target
    /// without issuing a write, transferring the session or renewing its budget.
    pub fn settle_fan_baseline(
        &self,
        previous: &FanOwner,
        current_identity: &DeviceIdentity,
        tx: &str,
        observed: &Setting,
    ) -> IsgResult<()> {
        let Setting::Fan {
            index,
            percent: Some(percent),
        } = observed
        else {
            return Err(invalid("manual fan target readback required"));
        };
        if previous.identity.bdf != current_identity.bdf
            || previous.identity.uuid != current_identity.uuid
            || previous.index != *index
            || (previous.expected_percent != *percent
                && previous.previous_percent != Some(*percent))
        {
            return Err(conflict(
                "observed target is outside the recorded fan ownership",
            ));
        }
        self.update(&current_identity.bdf, |card| {
            card.check_current(current_identity)?;
            let attempt = card.current_mut(tx)?;
            if attempt.trial.phase == TrialPhase::Pending
                || !attempt.trial.before.contains(observed)
                || !attempt
                    .fields
                    .iter()
                    .any(|p| p.attempted && p.requested.field() == observed.field())
            {
                return Err(conflict(
                    "observed target is not the attempted fan's rollback value",
                ));
            }
            let slot = card
                .fans
                .iter_mut()
                .find(|s| s.owner == *previous && s.acquired_from_auto)
                .ok_or_else(|| conflict("fan ownership has changed"))?;
            slot.owner.expected_percent = *percent;
            slot.owner.previous_percent = None;
            Ok(())
        })
    }

    pub fn claim_fan_release(&self, owner: &FanOwner) -> IsgResult<bool> {
        self.update(&owner.identity.bdf, |card| {
            if card.maintenance {
                return Ok(false);
            }
            let Some(slot) = card.fans.iter_mut().find(|s| s.owner == *owner) else {
                return Ok(false);
            };
            if !slot.acquired_from_auto || slot.release_claimed {
                return Ok(false);
            }
            slot.release_claimed = true;
            Ok(true)
        })
    }

    pub fn release_owned_fan(&self, owner: &FanOwner) -> IsgResult<()> {
        self.update(&owner.identity.bdf, |card| {
            if let Some(i) = card.fans.iter().position(|s| s.owner.index == owner.index) {
                if card.fans[i].owner != *owner {
                    return Err(conflict("fan ownership has changed"));
                }
                card.fans.remove(i);
            }
            Ok(())
        })
    }

    pub fn release_fan(&self, bdf: &PciBdf, index: u32) -> IsgResult<()> {
        self.update(bdf, |card| {
            card.fans.retain(|s| s.owner.index != index);
            Ok(())
        })
    }
}

/// Offline interpretation of a legacy ordinary tuning slot as specified by the golden suite.
pub fn startup_slot(
    explicit: Option<&str>,
    remember: bool,
    ctrl_down: bool,
    format: u32,
) -> IsgResult<(Option<&str>, bool)> {
    if let Some(name) = explicit {
        validate_profile_name(name)?;
    }
    let slot = explicit.or_else(|| (remember && !ctrl_down).then_some("Startup"));
    Ok((slot, slot.is_some() && format >= 2))
}
