pub(crate) mod telemetry;

use crate::state::Store;
use egui::{ComboBox, RichText, Ui};
use isg_protocol::{EffectiveRole, TrialPhase, WatchdogStatus};
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// A fresh journal token for each operator action, including across desktop processes.
pub fn transaction_id(prefix: &str) -> String {
    static SESSION: OnceLock<u64> = OnceLock::new();
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    let session = SESSION.get_or_init(|| {
        RandomState::new().hash_one((std::process::id(), std::time::SystemTime::now()))
    });
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    format!("gui-{prefix}-{session:016x}-{serial:x}")
}

pub(crate) fn selected_watchdog(store: &Store) -> Option<&WatchdogStatus> {
    store.watchdog.as_ref().filter(|w| {
        store.connected
            && store.selected.as_ref() == Some(&w.device)
            && store.selected_caps().is_some()
    })
}

fn watchdog_label(store: &Store) -> String {
    let Some(watchdog) = selected_watchdog(store) else {
        return "Watchdog unavailable".into();
    };
    let Some(tx) = &watchdog.transaction else {
        return "No pending trial".into();
    };
    let phase = match watchdog.phase {
        Some(TrialPhase::Pending) => "Trial pending",
        Some(TrialPhase::RecoveryClaimed) => "Recovery in progress",
        Some(TrialPhase::NeedsRecovery) => "Recovery required",
        None => "Trial phase unknown",
    };
    match store.watchdog_remaining_ms() {
        Some(ms) if watchdog.phase == Some(TrialPhase::Pending) => {
            format!("{phase} · {}.{:01} s", ms / 1000, ms % 1000 / 100)
        }
        _ if watchdog.phase.is_some() => phase.into(),
        _ => format!("{phase} · {tx}"),
    }
}

pub fn status_bar(ui: &mut Ui, store: &mut Store) {
    ui.horizontal_wrapped(|ui| {
        let gpu_label = ui.strong("GPU");
        let selected_name = store
            .selected_caps()
            .map(|caps| format!("{}  ·  {}", caps.identity.bdf, caps.identity.name));
        let mut choice = None;
        ui.add_enabled_ui(store.connected && !store.devices.is_empty(), |ui| {
            ComboBox::from_id_salt("isg_gpu_select")
                .width(225.0_f32.min(ui.available_width().max(90.0)))
                .truncate()
                .selected_text(selected_name.as_deref().unwrap_or("No GPU selected"))
                .show_ui(ui, |ui| {
                    for caps in &store.devices {
                        let id = &caps.identity;
                        let label = format!("{}  ·  {}", id.bdf, id.name);
                        if ui
                            .selectable_label(store.selected.as_ref() == Some(&id.bdf), label)
                            .on_hover_text(&id.uuid)
                            .clicked()
                        {
                            choice = Some(id.bdf.clone());
                        }
                    }
                })
                .response
                .labelled_by(gpu_label.id);
        });
        if let Some(device) = choice {
            store.select(&device);
        }

        ui.separator();
        ui.strong(if store.connected {
            "Connected"
        } else {
            "Offline"
        });
        if let Some(id) = store.identity.as_ref().filter(|_| store.connected) {
            ui.label(match id.effective_role {
                EffectiveRole::Administrator => "Administrator",
                EffectiveRole::Monitor => "Monitor",
            });
            ui.label(if id.sim_mode { "Simulator" } else { "Hardware" });
        } else {
            ui.weak("Role and mode unknown");
        }
        if store.readonly {
            ui.label("Read-only session");
        }
        ui.separator();
        let text = watchdog_label(store);
        if let Some(w) = selected_watchdog(store).filter(|w| w.transaction.is_some()) {
            ui.label(RichText::new(text).color(ui.visuals().warn_fg_color))
                .on_hover_text(format!(
                    "Transaction {}\nDaemon observation {} ns\nDeadline {}",
                    w.transaction.as_deref().unwrap_or_default(),
                    w.observed_mono_ns,
                    w.deadline_mono_ns
                        .map_or_else(|| "unavailable".into(), |ns| format!("{ns} ns")),
                ));
        } else {
            ui.weak(text);
        }
    });
    if store.connected && store.identity.as_ref().is_some_and(|id| !id.can_write) {
        ui.small("For write access, ask an administrator to add your desktop account to isg-admin, then log out and back in.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn action_tokens_are_distinct_across_widgets_and_rapid_repeats() {
        let tokens: BTreeSet<_> = (0..128)
            .flat_map(|_| [transaction_id("dashboard"), transaction_id("vf")])
            .collect();
        assert_eq!(tokens.len(), 256);
    }

    #[test]
    fn disconnected_watchdog_never_reports_a_countdown() {
        assert_eq!(watchdog_label(&Store::default()), "Watchdog unavailable");
    }
}
