use crate::service::Service;
use isg_protocol::*;
use std::collections::{BTreeSet, VecDeque};

const MAX_GUARD_EVENTS: usize = 48;

#[derive(Default)]
pub(crate) struct GuardJournal {
    events: VecDeque<GuardEvent>,
    acknowledged: bool,
}

impl GuardJournal {
    fn push(&mut self, event: GuardEvent, acknowledged: bool) {
        if self.events.len() == MAX_GUARD_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
        self.acknowledged = acknowledged;
    }
}

impl Service {
    pub(crate) fn whoami(&self, can_write: bool) -> WhoAmI {
        WhoAmI {
            can_write,
            effective_role: if can_write {
                EffectiveRole::Administrator
            } else {
                EffectiveRole::Monitor
            },
            sim_mode: self.opts.sim,
        }
    }

    pub(crate) fn vf_preview(&self, p: VfPreviewParams) -> IsgResult<VfPreview> {
        if p.curve.points.len() != isg_vf_engine::MAX_POINTS {
            return Err(IsgError::invalid("V/F preview requires exactly 256 points"));
        }
        let cap = self.cap(&p.device)?;
        let plan = isg_vf_engine::approximate(&p.curve, &cap, p.pstate)?;
        let mut clamp_notes = Vec::new();
        if let Some(offset) = cap.offsets.iter().find(|o| {
            o.domain == ClockDomain::Graphics && o.api == plan.offset_api && o.pstate == plan.pstate
        }) {
            let outside = p
                .curve
                .points
                .iter()
                .filter(|v| {
                    !(f64::from(offset.min_mhz)..=f64::from(offset.max_mhz)).contains(&v.offset_mhz)
                })
                .count();
            if outside != 0 {
                clamp_notes.push(format!(
                    "{outside} point offsets exceed the reported graphics range of {} to {} MHz. The fitted domain offset is {} MHz.",
                    offset.min_mhz, offset.max_mhz, plan.offset_mhz
                ));
            }
        }
        let target_mhz: Vec<_> = p
            .curve
            .points
            .iter()
            .map(|v| v.base_mhz + v.offset_mhz)
            .collect();
        if let Some(clock) = &plan.cap {
            let desired = match p.curve.lock {
                VfLock::Node { index } => target_mhz[index],
                VfLock::Frequency { mhz } => f64::from(mhz),
                VfLock::None => target_mhz.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            };
            let ceiling = f64::from(clock.max_mhz);
            if desired != ceiling {
                clamp_notes.push(format!(
                    "The requested ceiling of {desired} MHz maps to {} MHz on the reported device range and grid.", clock.max_mhz
                ));
            }
            let limited = p
                .curve
                .points
                .iter()
                .filter(|v| v.base_mhz + f64::from(plan.offset_mhz) > ceiling)
                .count();
            if limited != 0 {
                clamp_notes.push(format!(
                    "The {} MHz ceiling limits {limited} predicted points.",
                    clock.max_mhz
                ));
            }
        } else if !matches!(p.curve.lock, VfLock::None) {
            clamp_notes
                .push("This GPU has no usable locked-clock ceiling for the requested lock.".into());
        }
        Ok(VfPreview {
            device: p.device,
            voltage_mv: p.curve.points.iter().map(|v| v.mv).collect(),
            target_mhz,
            plan,
            clamp_notes,
        })
    }

    pub(crate) fn watchdog_status(&self, device: PciBdf) -> IsgResult<WatchdogStatus> {
        self.selected(Some(&device))?;
        let trial = self.trial_for(&device)?;
        let observed_mono_ns = self.bound_now()?;
        // A retained recovery record from another boot has no comparable deadline.
        let deadline_mono_ns = trial
            .as_ref()
            .filter(|t| t.boot_id == self.boot)
            .map(|t| t.deadline_ns);
        Ok(WatchdogStatus {
            device,
            observed_mono_ns,
            phase: trial.as_ref().map(|t| t.phase),
            transaction: trial.map(|t| t.transaction),
            deadline_mono_ns,
            remaining_ms: deadline_mono_ns
                .map(|d| d.saturating_sub(observed_mono_ns).div_ceil(1_000_000)),
        })
    }

    pub(crate) fn bootguard_status(&self, device: PciBdf) -> IsgResult<BootGuardStatus> {
        let selected = self.selected(Some(&device))?;
        let startup_profile = self.store.startup(&device)?;
        let maintenance = self.store.maintenance(&device)?;
        let pending_transaction = self.trial_for(&device)?.map(|t| t.transaction);
        let mut inhibited = maintenance
            || pending_transaction.is_some()
            || self.paused()
            || self.scan_journals.contains_key(&device)
            || self.blocked.contains_key(&device);
        if let Some(name) = &startup_profile {
            inhibited |= !self.store.confirmed_profile(&device, name)?
                || self.store.get_profile(&device, name)?.uuid != selected[0].identity.uuid;
        }
        Ok(BootGuardStatus {
            device,
            startup_profile,
            maintenance,
            pending_transaction,
            inhibited,
        })
    }

    pub(crate) fn guard_event(
        &mut self,
        bdf: &PciBdf,
        connector: &str,
        at_mono_ns: u64,
        ceiling_mw: Option<u32>,
        message: String,
    ) {
        self.recording.publish(RecordingLine {
            version: 1,
            at_mono_ns,
            event: RecordingEvent::Safeguard {
                device: bdf.clone(),
                connector: connector.into(),
                ceiling_mw,
            },
        });
        self.guard_journals.entry(bdf.clone()).or_default().push(
            GuardEvent {
                at_mono_ns,
                connector: connector.into(),
                message,
            },
            false,
        );
    }

    pub(crate) fn guard_detail(&self, device: PciBdf) -> IsgResult<GuardDetail> {
        let cap = self.cap(&device)?;
        let now = self.bound_now()?;
        let names: BTreeSet<_> = self
            .guards
            .keys()
            .chain(self.psu_frames.keys())
            .filter(|(bdf, _)| *bdf == device)
            .cloned()
            .collect();
        let mut connectors = Vec::with_capacity(names.len());
        for key in names {
            let guard = self.guards.get(&key);
            let mut latest = self.psu_frames.get(&key).cloned();
            if let Some(frame) = &mut latest {
                let expired = |at: Option<u64>, ttl| {
                    at.and_then(|t| now.checked_sub(t))
                        .is_none_or(|age| age >= ttl)
                };
                // Unconfigured connectors still have independent acquisition TTLs from the HAL.
                for r in self.prior_readings.get(&device).into_iter().flatten() {
                    if r.key.channel_id == key.1
                        && r.key.metric == "firmware_alarm"
                        && r.key.unit == "bool"
                    {
                        frame.alarm_stale |= expired(frame.alarm_at_ns, r.ttl_ns);
                    } else if r.key.metric == "current"
                        && r.key.unit == "A"
                        && r.key
                            .channel_id
                            .rsplit_once(".pin")
                            .is_some_and(|(c, pin)| {
                                c == key.1 && matches!(pin, "1" | "2" | "3" | "4" | "5" | "6")
                            })
                    {
                        frame.currents_stale |= expired(frame.currents_at_ns, r.ttl_ns);
                    }
                }
                if self.paused() {
                    frame.currents_stale = true;
                    frame.alarm_stale = true;
                }
                if let Some(guard) = guard {
                    let ttl = guard.policy.ttl_ms.saturating_mul(1_000_000);
                    frame.currents_stale |= expired(frame.currents_at_ns, ttl);
                    frame.alarm_stale |= expired(frame.alarm_at_ns, ttl);
                }
            }
            connectors.push(ConnectorStatus {
                connector: key.1,
                policy: guard.map(|g| g.policy.clone()),
                latest,
            });
        }
        let journal = self.guard_journals.get(&device);
        Ok(GuardDetail {
            protection_ceiling_mw: self.store.protection_ceiling(&device)?,
            device,
            connectors,
            device_min_mw: cap.power.as_ref().map(|p| p.min_mw),
            default_mw: cap.power.as_ref().map(|p| p.default_mw),
            acknowledged: journal.is_some_and(|j| j.acknowledged),
            events: journal
                .into_iter()
                .flat_map(|j| &j.events)
                .cloned()
                .collect(),
        })
    }

    pub(crate) fn acknowledge_guard(&mut self, device: PciBdf) -> IsgResult<GuardDetail> {
        self.cap(&device)?;
        let at_mono_ns = self.bound_now()?;
        let journal = self.guard_journals.entry(device.clone()).or_default();
        if !journal.acknowledged {
            journal.push(
                GuardEvent {
                    at_mono_ns,
                    connector: String::new(),
                    message: "Operator acknowledged safeguard events for this GPU.".into(),
                },
                true,
            );
        }
        self.guard_detail(device)
    }
}
