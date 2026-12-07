use crate::{
    conflict, invalid,
    model::{check_trial, same_settings, Attempt, Card},
    ClockCapOwner, ConfigStore, FieldProgress, TrialResult,
};
use isg_protocol::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfirmationStatus {
    Ready,
    AlreadyConfirmed,
}

impl ConfigStore {
    pub fn begin_trial(&self, trial: &Trial) -> IsgResult<()> {
        self.begin(trial, None, false)
    }

    pub fn begin_trial_with_timeout(&self, trial: &Trial, timeout_s: u32) -> IsgResult<()> {
        self.begin(trial, Some(timeout_s), false)
    }

    pub fn begin_startup_trial_with_timeout(&self, trial: &Trial, timeout_s: u32) -> IsgResult<()> {
        self.begin(trial, Some(timeout_s), true)
    }

    fn begin(&self, trial: &Trial, timeout_s: Option<u32>, startup: bool) -> IsgResult<()> {
        check_trial(trial)?;
        if trial.phase != TrialPhase::Pending {
            return Err(invalid("new trial must be pending"));
        }
        self.update(&trial.identity.bdf, |card| {
            card.enabled()?;
            card.check_current(&trial.identity)?;
            if card
                .binding_boot
                .as_ref()
                .is_some_and(|boot| boot != &trial.boot_id)
            {
                return Err(conflict("trial refers to a different system boot"));
            }
            if card.pending.is_some() || card.transactions.contains_key(&trial.transaction) {
                return Err(conflict("pending trial or previously used transaction ID"));
            }
            if startup {
                let name = trial.profile.as_deref().ok_or_else(|| invalid("startup requires a named revision"))?;
                let p = card.profile(name)?;
                if card.startup.as_deref() != Some(name) || !card.confirmed(p) || same_settings(&trial.before, &trial.requested) {
                    return Err(conflict("startup requires a selected confirmed revision and a distinct rollback target"));
                }
            }
            if card.optional_cap.is_some()
                && trial
                    .requested
                    .iter()
                    .any(|s| s.field() == Field::LockedClocks)
            {
                return Err(conflict(
                    "a previous default-reset clock cap still owns this field",
                ));
            }
            if let Some(name) = &trial.profile {
                let p = card.profile(name)?;
                if !same_settings(&p.settings, &trial.requested)
                    || card.disabled.iter().any(|r| r.matches(p))
                {
                    return Err(conflict("profile revision has changed or is disabled"));
                }
            }
            for setting in &trial.requested {
                check_ceiling(card, setting)?;
            }
            let attempt = Attempt {
                trial: trial.clone(),
                timeout_s,
                rollback: card.rollback(trial),
                result: TrialResult::Pending,
                fields: trial
                    .requested
                    .iter()
                    .map(|setting| FieldProgress {
                        requested: setting.clone(),
                        attempted: false,
                        accepted: None,
                        readback: None,
                        restore_accepted: None,
                        restore_readback: None,
                    })
                    .collect(),
                report: None,
            };
            card.uuid = Some(trial.identity.uuid.clone());
            card.generation = Some(trial.identity.generation);
            card.binding_boot = Some(trial.boot_id.clone());
            card.pending = Some(trial.transaction.clone());
            card.transactions.insert(trial.transaction.clone(), attempt);
            Ok(())
        })
    }

    pub fn trials(&self) -> IsgResult<Vec<Trial>> {
        self.collect(|mut card| {
            card.pending
                .take()
                .and_then(|tx| card.transactions.remove(&tx))
                .map(|attempt| attempt.trial)
                .into_iter()
                .collect()
        })
    }

    pub fn transaction(&self, bdf: &PciBdf, tx: &str) -> IsgResult<Option<Trial>> {
        Ok(self.read(bdf)?.transactions.remove(tx).map(|a| a.trial))
    }

    pub fn transaction_timeout_s(&self, bdf: &PciBdf, tx: &str) -> IsgResult<Option<u32>> {
        Ok(self
            .read(bdf)?
            .transactions
            .get(tx)
            .and_then(|a| a.timeout_s))
    }

    pub fn transaction_result(&self, bdf: &PciBdf, tx: &str) -> IsgResult<Option<TrialResult>> {
        Ok(self.read(bdf)?.transactions.get(tx).map(|a| a.result))
    }

    pub fn rollback_profile(&self, bdf: &PciBdf, tx: &str) -> IsgResult<Option<String>> {
        Ok(self
            .read(bdf)?
            .transactions
            .get(tx)
            .ok_or_else(|| conflict("unknown transaction"))?
            .rollback
            .name
            .clone())
    }

    pub fn progress(&self, bdf: &PciBdf, tx: &str) -> IsgResult<Vec<FieldProgress>> {
        Ok(self
            .read(bdf)?
            .transactions
            .remove(tx)
            .ok_or_else(|| conflict("unknown transaction"))?
            .fields)
    }

    /// Durable write-ahead field intent. Only successful return authorizes a first submission.
    pub fn record_attempt(&self, bdf: &PciBdf, tx: &str, setting: &Setting) -> IsgResult<()> {
        self.update(bdf, |card| {
            card.enabled()?;
            check_ceiling(card, setting)?;
            let trial = &card
                .transactions
                .get(tx)
                .ok_or_else(|| conflict("unknown transaction"))?
                .trial;
            card.check_current(&trial.identity)?;
            if card.binding_boot.as_ref() != Some(&trial.boot_id) {
                return Err(conflict("trial boot is stale"));
            }
            let attempt = card.current_mut(tx)?;
            if attempt.trial.phase != TrialPhase::Pending {
                return Err(conflict("trial is being recovered"));
            }
            let field = attempt
                .fields
                .iter_mut()
                .find(|p| &p.requested == setting)
                .ok_or_else(|| conflict("setting differs from registered candidate"))?;
            if field.attempted {
                return Err(conflict("field submission already occupied"));
            }
            field.attempted = true;
            if setting.field() == Field::LockedClocks {
                if let Some(range) = &attempt.trial.optional_clock_cap {
                    card.optional_cap = Some(ClockCapOwner {
                        identity: attempt.trial.identity.clone(),
                        transaction: tx.to_owned(),
                        boot_id: attempt.trial.boot_id.clone(),
                        range: range.clone(),
                        reset_claimed: false,
                        reset_accepted: None,
                    });
                }
            }
            Ok(())
        })
    }

    pub fn record_step_result(
        &self,
        bdf: &PciBdf,
        tx: &str,
        field: &Field,
        accepted: Option<bool>,
        readback: Option<&Setting>,
    ) -> IsgResult<()> {
        self.record_field(bdf, tx, field, accepted, readback, false)
    }

    pub fn record_restore_result(
        &self,
        bdf: &PciBdf,
        tx: &str,
        field: &Field,
        accepted: Option<bool>,
        readback: Option<&Setting>,
    ) -> IsgResult<()> {
        self.record_field(bdf, tx, field, accepted, readback, true)
    }

    fn record_field(
        &self,
        bdf: &PciBdf,
        tx: &str,
        field: &Field,
        accepted: Option<bool>,
        readback: Option<&Setting>,
        recovery: bool,
    ) -> IsgResult<()> {
        if readback.is_some_and(|s| s.field() != *field) {
            return Err(invalid("readback field mismatch"));
        }
        self.update(bdf, |card| {
            let attempt = card.current_mut(tx)?;
            if recovery == (attempt.trial.phase == TrialPhase::Pending) {
                return Err(conflict("incorrect transaction phase for readback"));
            }
            if recovery && accepted.is_some() && attempt.trial.phase != TrialPhase::RecoveryClaimed
            {
                return Err(conflict(
                    "rollback write has no durable recovery reservation",
                ));
            }
            let p = attempt
                .fields
                .iter_mut()
                .find(|p| p.requested.field() == *field)
                .ok_or_else(|| invalid("field is absent from trial"))?;
            if !p.attempted && (!recovery || accepted.is_some()) {
                return Err(conflict("field has no durable forward intent"));
            }
            let previous = if recovery {
                p.restore_accepted
            } else {
                p.accepted
            };
            if matches!((previous, accepted), (Some(a), Some(b)) if a != b) {
                return Err(conflict(
                    "contradictory acknowledgements for the same submission",
                ));
            }
            if recovery {
                if accepted.is_some() {
                    p.restore_accepted = accepted;
                }
                p.restore_readback = readback.cloned();
                if *field == Field::LockedClocks {
                    update_clock_owner(card, tx, accepted, readback)?;
                }
            } else {
                if accepted.is_some() {
                    p.accepted = accepted;
                }
                p.readback = readback.cloned();
                if *field == Field::LockedClocks
                    && accepted == Some(false)
                    && card
                        .optional_cap
                        .as_ref()
                        .is_some_and(|owner| owner.transaction == tx)
                {
                    // A definite rejection acquired no policy. An unknown result keeps ownership.
                    card.optional_cap = None;
                }
            }
            Ok(())
        })
    }

    pub fn save_report(&self, report: &ApplyReport) -> IsgResult<()> {
        self.update(&report.bdf, |card| {
            let attempt = card
                .transactions
                .get_mut(&report.transaction)
                .ok_or_else(|| conflict("unknown report transaction"))?;
            if report
                .steps
                .iter()
                .any(|s| !attempt.trial.requested.contains(&s.requested))
            {
                return Err(conflict("report differs from candidate"));
            }
            let mut stored = report.clone();
            stored.pending_confirmation =
                attempt.result == TrialResult::Pending && report.pending_confirmation;
            if attempt.result == TrialResult::Reverted && stored.outcome == ApplyOutcome::Applied {
                stored.outcome = ApplyOutcome::Restored;
            }
            attempt.report = Some(stored);
            Ok(())
        })
    }

    pub fn report(&self, bdf: &PciBdf, tx: &str) -> IsgResult<Option<ApplyReport>> {
        Ok(self
            .read(bdf)?
            .transactions
            .remove(tx)
            .and_then(|a| a.report))
    }

    /// Check the token and deadline before requesting any hardware readback.
    /// An expired matching trial commits its withdrawal before the timeout is returned.
    pub fn confirmation_status(
        &self,
        id: &DeviceIdentity,
        tx: &str,
        boot: &str,
        now_ns: u64,
    ) -> IsgResult<ConfirmationStatus> {
        self.update(&id.bdf, |card| preconfirm(card, id, tx, boot, now_ns))?
    }

    pub fn confirm(
        &self,
        id: &DeviceIdentity,
        tx: &str,
        boot: &str,
        now_ns: u64,
        verified: bool,
    ) -> IsgResult<()> {
        self.update(&id.bdf, |card| {
            match preconfirm(card, id, tx, boot, now_ns)? {
                Err(error) => return Ok(Err(error)),
                Ok(ConfirmationStatus::AlreadyConfirmed) => return Ok(Ok(())),
                Ok(ConfirmationStatus::Ready) => (),
            }
            let attempt = card.current_mut(tx)?;
            let rejected = attempt.fields.iter().any(|p| p.accepted == Some(false));
            let missing_cap_ack = attempt.trial.optional_clock_cap.is_some()
                && attempt.fields.iter().any(|p| {
                    p.requested.field() == Field::LockedClocks && p.accepted != Some(true)
                });
            if !verified || rejected || missing_cap_ack {
                card.withdraw(tx)?;
                return Ok(Err(IsgError::new(
                    ErrorKind::Readback,
                    "required fresh readback or driver acceptance was not verified",
                )));
            }
            let attempt = card.current_mut(tx)?;
            attempt.result = TrialResult::Confirmed;
            if let Some(report) = &mut attempt.report {
                report.pending_confirmation = false;
            }
            card.active = Some(attempt.candidate());
            card.pending = None;
            Ok(Ok(()))
        })?
    }

    pub fn expire_trial(&self, bdf: &PciBdf, tx: &str, now_ns: u64) -> IsgResult<bool> {
        self.update(bdf, |card| {
            if card.pending.as_deref() != Some(tx) {
                return Ok(false);
            }
            let attempt = card.current_mut(tx)?;
            if now_ns < attempt.trial.deadline_ns {
                return Ok(false);
            }
            card.withdraw(tx)
        })
    }

    pub fn mark_reverting(&self, bdf: &PciBdf, tx: &str) -> IsgResult<bool> {
        self.update(bdf, |card| {
            if card.pending.as_deref() != Some(tx) && card.transactions.contains_key(tx) {
                return Ok(false);
            }
            card.withdraw(tx)
        })
    }

    pub fn claim_recovery(&self, bdf: &PciBdf, tx: &str) -> IsgResult<bool> {
        self.update(bdf, |card| {
            if card.pending.as_deref() != Some(tx) {
                return Ok(false);
            }
            card.withdraw(tx)?;
            if card.maintenance {
                return Ok(false);
            }
            let attempt = card.current_mut(tx)?;
            if attempt.trial.phase == TrialPhase::RecoveryClaimed {
                return Ok(false);
            }
            attempt.trial.phase = TrialPhase::RecoveryClaimed;
            if let Some(owner) = card.optional_cap.as_mut().filter(|o| o.transaction == tx) {
                owner.reset_claimed = true;
            }
            Ok(true)
        })
    }

    pub fn finish_recovery(&self, bdf: &PciBdf, tx: &str, restored: bool) -> IsgResult<()> {
        self.update(bdf, |card| {
            if card
                .transactions
                .get(tx)
                .is_some_and(|a| a.result == TrialResult::Reverted)
            {
                return Ok(());
            }
            card.withdraw(tx)?;
            if !restored {
                return Ok(());
            }
            let attempt = card.current_mut(tx)?;
            if attempt.trial.optional_clock_cap.is_some()
                && attempt.fields.iter().any(|p| {
                    p.requested.field() == Field::LockedClocks
                        && p.attempted
                        && p.accepted != Some(false)
                        && p.restore_readback != Some(Setting::LockedClocks { range: None })
                })
            {
                return Err(IsgError::new(
                    ErrorKind::Readback,
                    "default lock reset has no exact policy readback",
                ));
            }
            attempt.result = TrialResult::Reverted;
            if let Some(report) = &mut attempt.report {
                report.pending_confirmation = false;
                if report.outcome == ApplyOutcome::Applied {
                    report.outcome = ApplyOutcome::Restored;
                }
            }
            let candidate = attempt.candidate();
            let rollback = attempt.rollback.clone();
            if card
                .startup
                .as_ref()
                .and_then(|name| card.profiles.get(name))
                .is_some_and(|p| candidate.matches(p))
            {
                card.startup = rollback.name.clone().filter(|name| {
                    card.profiles.get(name).is_some_and(|p| rollback.matches(p))
                        && !card.disabled.iter().any(|r| r.same(&rollback))
                });
            }
            card.active = Some(rollback);
            card.pending = None;
            Ok(())
        })
    }

    pub fn optional_caps(&self) -> IsgResult<Vec<ClockCapOwner>> {
        self.collect(|card| card.optional_cap.into_iter().collect())
    }

    /// A pending trial's clock reset is charged to its one group claim. Only a
    /// confirmed cap needs this independent shutdown/restart claim.
    pub fn claim_clock_reset(&self, owner: &ClockCapOwner) -> IsgResult<bool> {
        self.update(&owner.identity.bdf, |card| {
            if card.maintenance
                || !card
                    .transactions
                    .get(&owner.transaction)
                    .is_some_and(|a| a.result == TrialResult::Confirmed)
            {
                return Ok(false);
            }
            let Some(stored) = card.optional_cap.as_mut().filter(|o| o.same_owner(owner)) else {
                return Ok(false);
            };
            if stored.reset_claimed {
                return Ok(false);
            }
            stored.reset_claimed = true;
            Ok(true)
        })
    }

    pub fn finish_clock_reset(
        &self,
        owner: &ClockCapOwner,
        accepted: Option<bool>,
        readback: Option<&Setting>,
    ) -> IsgResult<()> {
        if readback.is_some_and(|s| s.field() != Field::LockedClocks) {
            return Err(invalid("clock policy readback required"));
        }
        self.update(&owner.identity.bdf, |card| {
            let Some(stored) = &card.optional_cap else {
                return Ok(());
            };
            if !stored.same_owner(owner) {
                return Err(conflict("clock cap ownership has changed"));
            }
            update_clock_owner(card, &owner.transaction, accepted, readback)?;
            let a = card
                .transactions
                .get_mut(&owner.transaction)
                .ok_or_else(|| invalid("missing clock cap transaction"))?;
            let p = a
                .fields
                .iter_mut()
                .find(|p| p.requested.field() == Field::LockedClocks)
                .ok_or_else(|| invalid("missing clock cap progress"))?;
            if accepted.is_some() {
                p.restore_accepted = accepted;
            }
            p.restore_readback = readback.cloned();
            Ok(())
        })
    }
}

fn update_clock_owner(
    card: &mut Card,
    tx: &str,
    accepted: Option<bool>,
    readback: Option<&Setting>,
) -> IsgResult<()> {
    if let Some(owner) = card.optional_cap.as_mut().filter(|o| o.transaction == tx) {
        if accepted.is_some() {
            if !owner.reset_claimed {
                return Err(conflict("clock reset was not reserved"));
            }
            owner.reset_accepted = accepted;
        }
        if readback == Some(&Setting::LockedClocks { range: None }) {
            card.optional_cap = None;
        }
    }
    Ok(())
}

fn check_ceiling(card: &Card, setting: &Setting) -> IsgResult<()> {
    if matches!(setting, Setting::PowerLimit { mw } if card.protection_ceiling_mw.is_some_and(|cap| *mw > cap))
    {
        return Err(conflict(
            "requested power exceeds the persisted protection ceiling",
        ));
    }
    Ok(())
}

// Inner errors whose withdrawal needs committing cross the update/commit boundary.
fn preconfirm(
    card: &mut Card,
    id: &DeviceIdentity,
    tx: &str,
    boot: &str,
    now: u64,
) -> IsgResult<IsgResult<ConfirmationStatus>> {
    let attempt = card
        .transactions
        .get(tx)
        .ok_or_else(|| conflict("unknown confirmation token"))?;
    let trial = &attempt.trial;
    if trial.identity.bdf != id.bdf || trial.identity.uuid != id.uuid || trial.boot_id != boot {
        return Err(conflict(
            "confirmation identity, generation, transaction or boot mismatch",
        ));
    }
    if attempt.result == TrialResult::Confirmed {
        return Ok(Ok(ConfirmationStatus::AlreadyConfirmed));
    }
    if trial.identity.generation != id.generation {
        return Err(conflict("confirmation device generation has changed"));
    }
    if attempt.result != TrialResult::Pending {
        return Err(conflict("trial is not pending confirmation"));
    }
    card.check_current(id)?;
    if card.binding_boot.as_deref() != Some(boot) {
        return Err(conflict("boot binding has changed"));
    }
    if now >= trial.deadline_ns {
        card.withdraw(tx)?;
        return Ok(Err(IsgError::new(
            ErrorKind::Timeout,
            "trial deadline reached",
        )));
    }
    card.enabled()?;
    Ok(Ok(ConfirmationStatus::Ready))
}
