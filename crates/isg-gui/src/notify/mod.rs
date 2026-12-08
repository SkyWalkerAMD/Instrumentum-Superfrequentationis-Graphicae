#[cfg(all(target_os = "linux", feature = "desktop-notifications"))]
mod session_bus;
#[cfg(test)]
mod tests;

use isg_gui::state::{DraftKey, Store};
use isg_protocol::{GuardDetail, ScanPhase, ScanProgress, TrialPhase, WatchdogStatus};
use std::{collections::BTreeMap, time::Instant};
use tokio::sync::mpsc;

struct Notice {
    summary: &'static str,
    body: String,
    urgency: u8,
    timeout_ms: i32,
}

type QueuedNotice = (Instant, Notice);

#[derive(Default)]
struct DeviceAlerts {
    emergency: Option<(u64, String)>,
    ceiling_mw: Option<u32>,
    warned_trial: Option<(String, u64)>,
    finished_job: Option<u64>,
}

impl DeviceAlerts {
    fn safeguard(&mut self, guard: &GuardDetail) -> Option<Notice> {
        // A second emergency on the same connector can retain exactly the same ceiling.
        // Older daemons report the emergency write and its readback in this journal entry.
        let emergency = guard
            .events
            .iter()
            .rev()
            .find(|event| event.message.starts_with("Emergency power limit:"));
        let new_event = emergency.is_some_and(|event| {
            !self.emergency.as_ref().is_some_and(|(at, connector)| {
                *at == event.at_mono_ns && *connector == event.connector
            })
        });
        if new_event {
            self.emergency = emergency.map(|event| (event.at_mono_ns, event.connector.clone()));
        }
        let tightened = guard
            .protection_ceiling_mw
            .is_some_and(|mw| self.ceiling_mw.is_none_or(|prior| mw < prior));
        self.ceiling_mw = guard.protection_ceiling_mw;
        (!guard.acknowledged && (new_event || tightened)).then(|| Notice {
            summary: "Safeguard+ emergency power limit",
            body: format!(
                "Check the protection ceiling and power readback for {} in Safeguard.",
                guard.device
            ),
            urgency: 2,
            timeout_ms: -1,
        })
    }

    fn watchdog(&mut self, status: &WatchdogStatus, remaining_ms: Option<u64>) -> Option<Notice> {
        let Some(token) = status
            .transaction
            .as_deref()
            .filter(|_| status.phase == Some(TrialPhase::Pending))
        else {
            self.warned_trial = None;
            return None;
        };
        let ms = remaining_ms?;
        let threshold = match ms {
            1..=3_000 => 3,
            3_001..=10_000 => 10,
            _ => return None,
        };
        if self
            .warned_trial
            .as_ref()
            .is_some_and(|(previous, band)| previous == token && *band <= threshold)
        {
            return None;
        }
        self.warned_trial = Some((token.to_owned(), threshold));
        Some(Notice {
            summary: "Trial rollback is approaching",
            body: format!(
                "The trial on {} reached its final {} s. Open ISG to confirm it.",
                status.device,
                ms.div_ceil(1_000)
            ),
            urgency: if threshold == 3 { 2 } else { 1 },
            timeout_ms: ms as i32,
        })
    }

    fn scanner(&mut self, progress: &ScanProgress) -> Option<Notice> {
        let job = progress.job_id?;
        let (summary, detail, urgency) = match progress.phase {
            ScanPhase::Completed if progress.restored => (
                "OC Scanner completed",
                "Open OC Scanner to compare the candidate curve.",
                1,
            ),
            ScanPhase::Completed => (
                "OC Scanner completed",
                "Check the baseline restoration status in OC Scanner.",
                2,
            ),
            ScanPhase::Cancelled => (
                "OC Scanner cancelled",
                "Check the baseline restoration status in OC Scanner.",
                1,
            ),
            ScanPhase::Aborted => (
                "OC Scanner aborted",
                "Open OC Scanner to review the cause and restoration status.",
                2,
            ),
            ScanPhase::RestoreFailed => (
                "OC Scanner could not restore the baseline",
                "Check the device and restoration status in OC Scanner.",
                2,
            ),
            _ => {
                // A restarted daemon can allocate the same numeric ID to a new running job.
                if self.finished_job == Some(job) {
                    self.finished_job = None;
                }
                return None;
            }
        };
        if self.finished_job == Some(job) {
            return None;
        }
        self.finished_job = Some(job);
        Some(Notice {
            summary,
            body: format!("GPU {}. {detail}", progress.device),
            urgency,
            timeout_ms: -1,
        })
    }
}

pub(crate) struct Notifications {
    delivered: BTreeMap<DraftKey, DeviceAlerts>,
    sender: mpsc::Sender<QueuedNotice>,
}

impl Notifications {
    pub(crate) fn desktop() -> Option<Self> {
        #[cfg(all(target_os = "linux", feature = "desktop-notifications"))]
        {
            Some(Self::with_sender(session_bus::start()?))
        }
        #[cfg(not(all(target_os = "linux", feature = "desktop-notifications")))]
        {
            None
        }
    }

    fn with_sender(sender: mpsc::Sender<QueuedNotice>) -> Self {
        Self {
            delivered: BTreeMap::new(),
            sender,
        }
    }

    pub(crate) fn observe(&mut self, store: &Store) {
        if !store.connected {
            return;
        }
        let Some(key) = store.draft_key() else {
            return;
        };
        if !self.delivered.contains_key(&key) {
            self.delivered.retain(|known, _| {
                store.devices.iter().any(|caps| {
                    let id = &caps.identity;
                    id.bdf == known.bdf
                        && id.uuid == known.uuid
                        && id.generation == known.generation
                })
            });
        }
        let device = &key.bdf;
        let guard = store.guard.as_ref().filter(|g| &g.device == device);
        let watchdog = store.watchdog.as_ref().filter(|w| &w.device == device);
        let scan = store.scan.as_ref().filter(|s| &s.device == device);
        let alerts = self.delivered.entry(key).or_default();
        for notice in [
            guard.and_then(|g| alerts.safeguard(g)),
            watchdog.and_then(|w| alerts.watchdog(w, store.watchdog_remaining_ms())),
            scan.and_then(|s| alerts.scanner(s)),
        ]
        .into_iter()
        .flatten()
        {
            // A full queue or a stopped worker cannot delay UI, IPC, or protection.
            let _ = self.sender.try_send((Instant::now(), notice));
        }
    }
}
