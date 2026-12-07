use crate::state::{DraftKey, Store};
use crate::widgets::{selected_watchdog, telemetry, transaction_id};
use egui::{Button, RichText, Slider, Ui};
use isg_protocol::{
    trial_seconds, ApplyOutcome, ApplyParams, ApplyReport, ClockDomain, ConfirmParams, DeviceCaps,
    DeviceParams, DeviceStatus, Field, OffsetApi, Setting, TrialPhase, WriteSupport,
    AUTO_CLOCK_PSTATE,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const ACTION_KEY: &str = "dashboard.transaction";
const SECTION: &str = "dashboard";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Knob {
    Core,
    Memory,
    Power,
    Temperature,
}

impl Knob {
    const ALL: [Self; 4] = [Self::Core, Self::Memory, Self::Power, Self::Temperature];

    fn name(self) -> &'static str {
        match self {
            Self::Core => "Core clock offset",
            Self::Memory => "Memory clock offset",
            Self::Power => "Power limit",
            Self::Temperature => "Temperature limit",
        }
    }

    fn unit(self) -> &'static str {
        match self {
            Self::Core | Self::Memory => "MHz",
            Self::Power => "W",
            Self::Temperature => "°C",
        }
    }

    fn scale(self) -> f64 {
        if self == Self::Power {
            1000.0
        } else {
            1.0
        }
    }

    fn display(self, value: i64) -> String {
        if self == Self::Power && value % 1000 != 0 {
            let w = format!("{:.3}", value as f64 / 1000.0);
            format!("{} W", w.trim_end_matches('0'))
        } else {
            format!("{:.0} {}", value as f64 / self.scale(), self.unit())
        }
    }
}

fn value_of(setting: &Setting) -> Option<i64> {
    match setting {
        Setting::ClockOffset { mhz, .. } => Some(i64::from(*mhz)),
        Setting::PowerLimit { mw } => Some(i64::from(*mw)),
        Setting::TemperatureLimit { c } => Some(i64::from(*c)),
        _ => None,
    }
}

struct Range {
    field: Field,
    low: i64,
    high: i64,
    step: Option<u32>,
    origin: i64,
    actual: Option<i64>,
    writable: bool,
    detail: String,
}

impl Range {
    fn snap(&self, value: i64) -> Option<i64> {
        let step = i64::from(self.step.unwrap_or(1));
        if self.low > self.high || step == 0 {
            return None;
        }
        let value = value.clamp(self.low, self.high);
        let lower = self.origin + (value - self.origin).div_euclid(step) * step;
        [lower, lower + step]
            .into_iter()
            .filter(|v| (self.low..=self.high).contains(v))
            .min_by_key(|v| ((value - *v).abs(), v.abs()))
    }

    fn editable(&self) -> bool {
        self.writable
            && self.actual.is_some()
            && self.low < self.high
            && self.snap(self.low).is_some()
    }

    fn setting(&self, value: i64) -> Option<Setting> {
        Some(match self.field {
            Field::ClockOffset { domain, pstate } => Setting::ClockOffset {
                domain,
                pstate,
                mhz: i32::try_from(value).ok()?,
            },
            Field::PowerLimit => Setting::PowerLimit {
                mw: u32::try_from(value).ok()?,
            },
            Field::TemperatureLimit => Setting::TemperatureLimit {
                c: i32::try_from(value).ok()?,
            },
            _ => return None,
        })
    }
}

fn current_status(store: &Store) -> Option<&DeviceStatus> {
    let caps = store.selected_caps()?;
    store
        .status
        .as_ref()
        .filter(|status| DraftKey::from(&status.identity) == DraftKey::from(&caps.identity))
}

fn setter_available(state: Option<&String>) -> bool {
    state.is_none_or(|state| {
        let prefix = state
            .split(':')
            .next()
            .unwrap_or(state)
            .trim()
            .to_ascii_lowercase();
        matches!(
            prefix.as_str(),
            "available" | "verified" | "untested" | "driver_ack"
        )
    })
}

type Controls = BTreeMap<Knob, Range>;

fn range_for(
    knob: Knob,
    caps: &DeviceCaps,
    status: Option<&DeviceStatus>,
    ceiling: Option<u32>,
) -> Option<Range> {
    let (field, low, high, step, origin, writable, detail) = match knob {
        Knob::Core | Knob::Memory => {
            let domain = if knob == Knob::Core {
                ClockDomain::Graphics
            } else {
                ClockDomain::Memory
            };
            let pstate = caps.resolve_offset_pstate(domain, AUTO_CLOCK_PSTATE).ok()?;
            let scope = caps.offsets.iter().find(|s| {
                s.domain == domain
                    && s.pstate == pstate
                    && (s.api == OffsetApi::LegacyVfOffset) == (pstate == u32::MAX)
            })?;
            let location = if scope.api == OffsetApi::LegacyVfOffset {
                "Legacy global".into()
            } else {
                format!("P{}", scope.pstate)
            };
            let access = match scope.write_support {
                WriteSupport::Verified => "verified",
                WriteSupport::Untested => "write untested",
                WriteSupport::Denied => "write denied",
                WriteSupport::ReadOnly => "read-only",
                WriteSupport::Unsupported => "write unsupported",
            };
            (
                Field::ClockOffset {
                    domain,
                    pstate: scope.pstate,
                },
                i64::from(scope.min_mhz),
                i64::from(scope.max_mhz),
                scope.step_mhz,
                0,
                matches!(
                    scope.write_support,
                    WriteSupport::Untested | WriteSupport::Verified
                ),
                format!("{location} · {access}"),
            )
        }
        Knob::Power => {
            let power = caps.power.as_ref()?;
            let capability = caps.capabilities.get("power.write");
            let max = ceiling.map_or(power.max_mw, |c| c.min(power.max_mw));
            let detail = if max < power.max_mw {
                format!("Safeguard ceiling {}", knob.display(i64::from(max)))
            } else {
                format!("Default {}", knob.display(i64::from(power.default_mw)))
            };
            (
                Field::PowerLimit,
                i64::from(power.min_mw),
                i64::from(max),
                power.step_mw,
                i64::from(power.min_mw),
                setter_available(capability),
                detail,
            )
        }
        Knob::Temperature => {
            let [low, high] = caps.temperature_limit_c?;
            (
                Field::TemperatureLimit,
                i64::from(low),
                i64::from(high),
                None,
                0,
                setter_available(caps.capabilities.get("temperature_limit.write")),
                "GPU target".into(),
            )
        }
    };
    let actual = status
        .and_then(|s| s.settings.iter().find(|s| s.field() == field))
        .and_then(value_of);
    Some(Range {
        field,
        low,
        high,
        step,
        origin,
        actual,
        writable,
        detail,
    })
}

fn controls(store: &Store) -> Controls {
    let Some(caps) = store.selected_caps() else {
        return Controls::new();
    };
    let ceiling = store
        .guard
        .as_ref()
        .filter(|g| g.device == caps.identity.bdf)
        .and_then(|g| g.protection_ceiling_mw);
    let status = current_status(store);
    Knob::ALL
        .into_iter()
        .filter_map(|k| Some((k, range_for(k, caps, status, ceiling)?)))
        .collect()
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Priority {
    #[default]
    Power,
    Temperature,
}

impl Priority {
    fn pair(self) -> (Knob, Knob) {
        match self {
            Self::Power => (Knob::Power, Knob::Temperature),
            Self::Temperature => (Knob::Temperature, Knob::Power),
        }
    }
}

#[derive(Default)]
struct Draft {
    changes: BTreeMap<Knob, Setting>,
    linked: bool,
    priority: Priority,
}

impl Draft {
    fn value(&self, knob: Knob, range: &Range) -> Option<i64> {
        self.changes
            .get(&knob)
            .filter(|s| s.field() == range.field)
            .and_then(value_of)
            .or(range.actual)
    }

    fn put(&mut self, knob: Knob, range: &Range, value: i64) {
        if !range.editable() {
            return;
        }
        if let Some(value) = range.snap(value) {
            if Some(value) == range.actual {
                self.changes.remove(&knob);
            } else if let Some(setting) = range.setting(value) {
                self.changes.insert(knob, setting);
            }
        }
    }

    fn align_link(&mut self, ranges: &Controls) {
        if !self.linked {
            return;
        }
        let (primary, follower) = self.priority.pair();
        let (Some(source), Some(target)) = (ranges.get(&primary), ranges.get(&follower)) else {
            return;
        };
        if !(source.editable() && target.editable()) {
            return;
        }
        let Some(value) = self.value(primary, source) else {
            return;
        };
        let fraction = (value.clamp(source.low, source.high) - source.low) as f64
            / (source.high - source.low) as f64;
        self.put(
            follower,
            target,
            target.low + (fraction * (target.high - target.low) as f64).round() as i64,
        );
    }

    fn edit(&mut self, knob: Knob, value: i64, ranges: &Controls) {
        if self.linked && knob == self.priority.pair().1 {
            return;
        }
        if let Some(range) = ranges.get(&knob) {
            self.put(knob, range, value);
            if knob == self.priority.pair().0 {
                self.align_link(ranges);
            }
        }
    }

    fn settings(&self, ranges: &Controls) -> Result<Vec<Setting>, &'static str> {
        let mut settings = Vec::new();
        for (knob, setting) in &self.changes {
            let range = ranges
                .get(knob)
                .filter(|r| r.editable() && r.field == setting.field())
                .ok_or("A drafted control is unavailable. Edit or discard the draft.")?;
            let value = value_of(setting).ok_or("Invalid draft")?;
            if range.snap(value) != Some(value) {
                return Err("A draft value is outside the current range or step. Edit or discard the draft.");
            }
            if range.actual != Some(value) {
                settings.push(setting.clone());
            }
        }
        Ok(settings)
    }
}

enum Action {
    Apply {
        transaction: String,
        settings: Vec<Setting>,
    },
    Confirm(String),
    Reset,
}

struct Submission {
    device: DraftKey,
    action: Action,
}

#[derive(Default)]
pub struct Dashboard {
    drafts: BTreeMap<DraftKey, Draft>,
    group: telemetry::Group,
    epochs: (u64, u64),
    submitted: Option<Submission>,
    feedback: String,
}

impl Dashboard {
    fn sync(&mut self, store: &mut Store) {
        let epochs = (store.connection_epoch(), store.selection_epoch());
        if self.epochs != epochs {
            self.epochs = epochs;
            self.submitted = None;
            self.feedback.clear();
        }
        let Some(device) = store.draft_key() else {
            return;
        };
        // Once an address is reused, the previous identity's draft cannot become active again.
        self.drafts.retain(|key, _| {
            store.devices.iter().all(|caps| {
                let id = &caps.identity;
                key.bdf != id.bdf || (key.uuid == id.uuid && key.generation == id.generation)
            })
        });
        if let Some(reply) = store.take_reply(ACTION_KEY) {
            if let Some(submitted) = self.submitted.take().filter(|s| s.device == device) {
                let draft = self.drafts.entry(device.clone()).or_default();
                self.feedback = handle_reply(draft, &device, submitted.action, reply);
            }
        }
        store.set_dirty(
            SECTION,
            self.drafts
                .get(&device)
                .is_some_and(|d| !d.changes.is_empty()),
        );
    }

    fn ready(store: &Store) -> bool {
        store.can_write()
            && current_status(store).is_some()
            && selected_watchdog(store).is_some()
            && !store.pending(ACTION_KEY)
    }

    fn idle(store: &Store) -> bool {
        Self::ready(store)
            && selected_watchdog(store).is_some_and(|w| w.transaction.is_none())
            && current_status(store).is_some_and(|s| s.pending_transaction.is_none())
    }

    fn confirmable(store: &Store) -> Option<&str> {
        if !Self::ready(store) || !store.watchdog_remaining_ms().is_some_and(|ms| ms > 0) {
            return None;
        }
        let w = selected_watchdog(store)?;
        let tx = w.transaction.as_deref()?;
        if w.phase != Some(TrialPhase::Pending)
            || w.deadline_mono_ns.is_none()
            || current_status(store)?
                .pending_transaction
                .as_deref()
                .is_some_and(|other| other != tx)
        {
            return None;
        }
        Some(tx)
    }

    pub fn can_confirm(store: &Store) -> bool {
        Self::confirmable(store).is_some()
    }

    fn send(
        &mut self,
        store: &mut Store,
        method: &str,
        params: Value,
        action: Action,
        device: DraftKey,
    ) {
        if store.request(ACTION_KEY, method, params, true) {
            self.submitted = Some(Submission { device, action });
            self.feedback.clear();
        } else {
            self.feedback = if store.notice.is_empty() {
                "The request could not be queued.".into()
            } else {
                store.notice.clone()
            };
        }
    }

    pub fn apply(&mut self, store: &mut Store) {
        self.sync(store);
        if !Self::idle(store) {
            return;
        }
        let Some(device) = store.draft_key() else {
            return;
        };
        let Some(draft) = self.drafts.get(&device) else {
            return;
        };
        match draft.settings(&controls(store)) {
            Ok(settings) if !settings.is_empty() => {
                let transaction = transaction_id("dashboard");
                let params = ApplyParams {
                    device: device.bdf.clone(),
                    settings: settings.clone(),
                    transaction: transaction.clone(),
                    timeout_s: trial_seconds(),
                };
                self.send(
                    store,
                    "apply",
                    json!(params),
                    Action::Apply {
                        transaction,
                        settings,
                    },
                    device,
                );
            }
            Err(e) => self.feedback = e.into(),
            _ => (),
        }
    }

    pub fn reset(&mut self, store: &mut Store) {
        self.sync(store);
        if !Self::ready(store) {
            return;
        }
        let Some(device) = store.draft_key() else {
            return;
        };
        let params = DeviceParams {
            device: device.bdf.clone(),
        };
        self.send(store, "reset", json!(params), Action::Reset, device);
    }

    pub fn confirm(&mut self, store: &mut Store) {
        self.sync(store);
        let Some(tx) = Self::confirmable(store).map(str::to_owned) else {
            return;
        };
        let Some(device) = store.draft_key() else {
            return;
        };
        let params = ConfirmParams {
            device: device.bdf.clone(),
            transaction: tx.clone(),
        };
        self.send(store, "confirm", json!(params), Action::Confirm(tx), device);
    }

    pub fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        self.sync(store);
        let Some(key) = store.draft_key() else {
            ui.heading("Dashboard");
            ui.weak(if store.connected {
                "Waiting for a GPU inventory"
            } else {
                "Waiting for a daemon connection"
            });
            return;
        };
        let ranges = controls(store);
        egui::TopBottomPanel::bottom("dashboard_actions")
            .frame(egui::Frame::NONE.inner_margin(6))
            .show_inside(ui, |ui| self.action_bar(ui, store, &key, &ranges));
        egui::ScrollArea::vertical()
            .id_salt("dashboard_body")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.heading("Dashboard");
                if let Some(caps) = store.selected_caps() {
                    ui.small(format!(
                        "{}  ·  Driver {}  ·  {}",
                        caps.identity.name, caps.driver, key.bdf
                    ))
                    .on_hover_text(format!(
                        "UUID {}\nDevice generation {}",
                        key.uuid, key.generation
                    ));
                }
                ui.add_space(8.0);
                let can_edit =
                    store.can_write() && self.submitted.is_none() && !store.pending(ACTION_KEY);
                let draft = self.drafts.entry(key.clone()).or_default();
                let width = ui.available_width();
                if width >= 710.0 {
                    let left = (width * 0.38).clamp(265.0, 370.0);
                    let gap = ui.spacing().item_spacing.x;
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            ui.set_width(left);
                            tuning(ui, draft, &ranges, can_edit);
                        });
                        ui.vertical(|ui| {
                            ui.set_width((width - left - gap).max(1.0));
                            telemetry::show(ui, store, &mut self.group);
                        });
                    });
                } else {
                    tuning(ui, draft, &ranges, can_edit);
                    ui.add_space(12.0);
                    telemetry::show(ui, store, &mut self.group);
                }
                store.set_dirty(SECTION, !draft.changes.is_empty());
            });
    }

    fn action_bar(&mut self, ui: &mut Ui, store: &mut Store, key: &DraftKey, ranges: &Controls) {
        ui.separator();
        let settings = self
            .drafts
            .get(key)
            .map_or(Ok(Vec::new()), |d| d.settings(ranges));
        let count = settings.as_ref().map_or(0, |changes| changes.len());
        ui.horizontal_wrapped(|ui| {
            let apply = ui
                .add_enabled(
                    Self::idle(store) && count > 0,
                    Button::new(RichText::new("Apply trial").strong()),
                )
                .on_hover_text(format!(
                    "Try edited settings for {} seconds (Ctrl+Enter)",
                    trial_seconds()
                ));
            if apply.clicked() {
                self.apply(store);
            }
            if ui
                .add_enabled(Self::can_confirm(store), Button::new("Confirm"))
                .on_hover_text("Keep the transaction currently reported by this GPU's watchdog")
                .clicked()
            {
                self.confirm(store);
            }
            if ui
                .add_enabled(Self::ready(store), Button::new("Reset GPU"))
                .on_hover_text("Roll back a pending trial or try the device defaults (Ctrl+R)")
                .clicked()
            {
                self.reset(store);
            }
            if self.submitted.is_some() {
                ui.spinner();
                ui.label("Waiting for daemon");
            } else if count == 1 {
                ui.label("1 edited setting");
            } else {
                ui.label(format!("{count} edited settings"));
            }
        });
        if let Err(message) = settings {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
        if !self.feedback.is_empty() {
            ui.label(&self.feedback);
        }
    }
}

fn handle_reply(draft: &mut Draft, key: &DraftKey, action: Action, reply: Value) -> String {
    if let Some(error) = reply.get("error") {
        return format!(
            "Request failed · {}",
            error["message"].as_str().unwrap_or("Unknown daemon error")
        );
    }
    if let Action::Confirm(tx) = action {
        return if reply["confirmed"] == true && reply["transaction"].as_str() == Some(&tx) {
            format!("Confirmed {tx}")
        } else {
            "Confirmation response did not match the trial.".into()
        };
    }
    let limitations = reply["limitations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let Ok(report) = serde_json::from_value::<ApplyReport>(reply) else {
        return "The daemon returned an unreadable transaction report.".into();
    };
    if report.bdf != key.bdf
        || matches!(&action, Action::Apply { transaction, .. } if *transaction != report.transaction)
    {
        return "Transaction report did not match the requested GPU or trial.".into();
    }
    if let Action::Apply { settings, .. } = &action {
        if report.outcome == ApplyOutcome::Applied {
            let matches = report.steps.len() == settings.len()
                && settings.iter().all(|setting| {
                    report.steps.iter().any(|step| {
                        step.requested == *setting
                            && step
                                .readback
                                .as_ref()
                                .is_some_and(|read| read.field() == setting.field())
                    })
                });
            if !matches || !report.pending_confirmation {
                return "Trial response lacks matching readback or pending confirmation. Check the GPU status.".into();
            }
            draft
                .changes
                .retain(|_, candidate| !settings.contains(candidate));
        }
    } else if matches!(
        report.outcome,
        ApplyOutcome::Applied | ApplyOutcome::Restored
    ) {
        draft.changes.clear();
    }
    let mut message = match report.outcome {
        ApplyOutcome::Applied if report.pending_confirmation => {
            "Trial applied · awaiting confirmation".into()
        }
        ApplyOutcome::Applied => "Settings applied".into(),
        ApplyOutcome::Restored => format!(
            "Restored {} of {} required settings",
            report.restored, report.required
        ),
        ApplyOutcome::Partial => format!(
            "Partial recovery · restored {} of {}",
            report.restored, report.required
        ),
        ApplyOutcome::Unknown => "The daemon could not verify the final device state".into(),
        ApplyOutcome::Rejected => "Trial rejected".into(),
    };
    if matches!(
        report.outcome,
        ApplyOutcome::Partial | ApplyOutcome::Unknown | ApplyOutcome::Rejected
    ) {
        if let Some(step) = report
            .steps
            .iter()
            .find(|s| !s.restored && !s.detail.is_empty())
        {
            message.push_str(&format!(" · {}", step.detail));
        }
    }
    if !limitations.is_empty() {
        message.push_str(&format!(" · {limitations}"));
    }
    format!("{message}  ·  {}", report.transaction)
}

fn tuning(ui: &mut Ui, draft: &mut Draft, ranges: &Controls, can_edit: bool) {
    ui.heading("Operating limits");
    egui::Frame::group(ui.style())
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            for knob in Knob::ALL {
                if knob != Knob::Core {
                    ui.separator();
                }
                let label = ui.strong(knob.name());
                let Some(range) = ranges.get(&knob) else {
                    ui.weak("No device range reported");
                    continue;
                };
                ui.small(format!(
                    "{} to {}  ·  {}",
                    knob.display(range.low),
                    knob.display(range.high),
                    range.detail
                ));
                let Some(raw) = draft.value(knob, range) else {
                    ui.weak("Current setting unavailable");
                    continue;
                };
                let (Some(first), Some(last)) = (range.snap(range.low), range.snap(range.high))
                else {
                    ui.weak("No usable setting range");
                    continue;
                };
                let scale = knob.scale();
                let mut value = raw as f64 / scale;
                let follower = draft.linked && knob == draft.priority.pair().1;
                let enabled = can_edit && range.editable() && !follower;
                let response = ui
                    .push_id(knob.name(), |ui| {
                        ui.spacing_mut().slider_width =
                            (ui.available_width() - 80.0).clamp(55.0, 250.0);
                        let slider =
                            Slider::new(&mut value, first as f64 / scale..=last as f64 / scale)
                                .suffix(format!(" {}", knob.unit()))
                                .max_decimals(if knob == Knob::Power { 3 } else { 0 })
                                .step_by(f64::from(range.step.unwrap_or(1)) / scale)
                                .clamping(egui::SliderClamping::Edits)
                                .trailing_fill(true);
                        ui.add_enabled(enabled, slider).labelled_by(label.id)
                    })
                    .inner;
                if response.changed() {
                    draft.edit(knob, (value * scale).round() as i64, ranges);
                }
                let current = range
                    .actual
                    .map_or_else(|| "unavailable".into(), |v| knob.display(v));
                let precision = if !range.writable {
                    "Write unavailable".into()
                } else if follower {
                    "Linked follower".into()
                } else if let Some(step) = range.step {
                    format!("Step {}", knob.display(i64::from(step)))
                } else if knob == Knob::Temperature {
                    "Integer °C".into()
                } else {
                    "Device step unreported".into()
                };
                ui.small(format!("Readback {current}  ·  {precision}"));
            }
            ui.separator();
            let linkable = [Knob::Power, Knob::Temperature]
                .into_iter()
                .all(|k| ranges.get(&k).is_some_and(Range::editable));
            ui.add_enabled_ui(can_edit && (linkable || draft.linked), |ui| {
                let mut changed = ui
                    .checkbox(&mut draft.linked, "Link power and temperature")
                    .changed();
                if draft.linked && linkable {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Priority");
                        changed |= ui
                            .selectable_value(&mut draft.priority, Priority::Power, "Power")
                            .changed();
                        changed |= ui
                            .selectable_value(
                                &mut draft.priority,
                                Priority::Temperature,
                                "Temperature",
                            )
                            .changed();
                    });
                    ui.small(
                        "The priority control sets both drafts proportionally within their ranges.",
                    );
                }
                if changed {
                    draft.align_link(ranges);
                }
            });
            if !draft.changes.is_empty()
                && ui
                    .add_enabled(can_edit, Button::new("Discard draft"))
                    .clicked()
            {
                *draft = Draft::default();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{CentralPanel, Context, Event, Modifiers, PointerButton, RawInput, Rect};
    use isg_protocol::{
        DeviceIdentity, EffectiveRole, OffsetCaps, PciBdf, PowerCaps, WatchdogStatus, WhoAmI,
    };
    use std::time::Instant;

    fn caps(bdf: &str, uuid: &str) -> DeviceCaps {
        DeviceCaps {
            identity: DeviceIdentity {
                bdf: bdf.parse().unwrap(),
                uuid: uuid.into(),
                name: "Test GPU".into(),
                generation: 1,
            },
            driver: "sim".into(),
            offsets: [ClockDomain::Graphics, ClockDomain::Memory]
                .into_iter()
                .map(|domain| OffsetCaps {
                    domain,
                    pstate: 0,
                    api: OffsetApi::ClockOffsets,
                    min_mhz: -180,
                    max_mhz: 240,
                    current_mhz: 0,
                    step_mhz: Some(5),
                    write_support: WriteSupport::Untested,
                })
                .collect(),
            power: Some(PowerCaps {
                min_mw: 120_000,
                max_mw: 300_000,
                default_mw: 240_000,
                step_mw: Some(1_000),
            }),
            locked_clocks: None,
            fans: vec![],
            temperature_limit_c: Some([70, 90]),
            locked_clock_step_mhz: None,
            locked_clock_readback: false,
            capabilities: BTreeMap::new(),
        }
    }

    fn status(caps: &DeviceCaps) -> DeviceStatus {
        DeviceStatus {
            identity: caps.identity.clone(),
            settings: vec![
                Setting::ClockOffset {
                    domain: ClockDomain::Graphics,
                    pstate: 0,
                    mhz: 0,
                },
                Setting::ClockOffset {
                    domain: ClockDomain::Memory,
                    pstate: 0,
                    mhz: 0,
                },
                Setting::PowerLimit { mw: 240_000 },
                Setting::TemperatureLimit { c: 80 },
            ],
            pending_transaction: None,
            maintenance: false,
            diagnostics: vec![],
        }
    }

    fn watchdog(device: &PciBdf, tx: Option<&str>, ms: u64) -> WatchdogStatus {
        WatchdogStatus {
            device: device.clone(),
            observed_mono_ns: 2_000_000,
            transaction: tx.map(str::to_owned),
            phase: tx.map(|_| TrialPhase::Pending),
            deadline_mono_ns: tx.map(|_| 2_000_000 + ms * 1_000_000),
            remaining_ms: tx.map(|_| ms),
        }
    }

    // Use real store polling to establish the simulated daemon clock used for confirmation.
    fn connected(readonly: bool) -> Store {
        let mut store = Store::new(readonly);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: true,
                effective_role: EffectiveRole::Administrator,
                sim_mode: true,
            }),
        );
        refresh_device(&mut store);
        store
    }

    fn refresh_device(store: &mut Store) {
        let cap = caps("0000:21:00.0", "GPU-A");
        let at = Instant::now();
        while store.status.is_none() || store.watchdog.is_none() {
            let work = store.next_call(at).expect("device snapshot poll");
            let reply = match work.call.method.as_str() {
                "probe-caps" => json!({"mode":"sim", "devices":[cap]}),
                "telemetry-delta" => json!({"cursor":{"bus_epoch":1,"frame_seq":1}, "reset":true,
                    "published_at_mono_ns":2_000_000, "samples":[], "removed":[]}),
                "watchdog-status" => json!(watchdog(&cap.identity.bdf, None, 0)),
                "status" => json!({"mode":"sim", "devices":[status(&cap)], "sleeping":false,
                    "telemetry":{"bus_epoch":1, "frame_seq":1, "published_at_mono_ns":2_000_000, "samples":[]}}),
                other => panic!("unexpected snapshot poll {other}"),
            };
            store.complete(work, Ok(reply), at);
        }
    }

    fn put(d: &mut Dashboard, s: &Store, knob: Knob, value: i64) {
        d.drafts
            .entry(s.draft_key().unwrap())
            .or_default()
            .edit(knob, value, &controls(s));
    }

    #[test]
    fn link_follows_only_the_priority_control_and_emits_only_real_settings() {
        let store = connected(false);
        let ranges = controls(&store);
        let mut draft = Draft {
            linked: true,
            ..Draft::default()
        };
        draft.edit(Knob::Power, 210_499, &ranges);
        assert_eq!(
            draft.settings(&ranges).unwrap(),
            vec![Setting::PowerLimit { mw: 210_000 }]
        );
        draft.edit(Knob::Power, 300_000, &ranges);
        draft.edit(Knob::Temperature, 70, &ranges);
        assert_eq!(
            draft.settings(&ranges).unwrap(),
            vec![
                Setting::PowerLimit { mw: 300_000 },
                Setting::TemperatureLimit { c: 90 }
            ]
        );
        draft.priority = Priority::Temperature;
        draft.edit(Knob::Temperature, 75, &ranges);
        assert_eq!(
            draft.settings(&ranges).unwrap(),
            vec![
                Setting::PowerLimit { mw: 165_000 },
                Setting::TemperatureLimit { c: 75 }
            ]
        );
        draft.linked = false;
        draft.edit(Knob::Power, 240_000, &ranges);
        assert_eq!(
            draft.settings(&ranges).unwrap(),
            vec![Setting::TemperatureLimit { c: 75 }]
        );
    }

    #[test]
    fn capability_changes_disable_stale_scopes_and_unread_fields() {
        let mut store = connected(false);
        let mut dashboard = Dashboard::default();
        put(&mut dashboard, &store, Knob::Core, 128);
        let key = store.draft_key().unwrap();
        assert_eq!(
            dashboard.drafts[&key].settings(&controls(&store)).unwrap(),
            vec![Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: 130
            }]
        );
        store.devices[0].offsets[0].write_support = WriteSupport::Denied;
        assert!(dashboard.drafts[&key].settings(&controls(&store)).is_err());
        dashboard.apply(&mut store);
        assert!(!store.pending(ACTION_KEY));
        store.devices[0].offsets[0].write_support = WriteSupport::Verified;
        store.devices[0].offsets[0].pstate = 2;
        assert!(dashboard.drafts[&key].settings(&controls(&store)).is_err());
        store.devices[0]
            .capabilities
            .insert("power.write".into(), "Permission: refused".into());
        store
            .status
            .as_mut()
            .unwrap()
            .settings
            .retain(|v| !matches!(v, Setting::TemperatureLimit { .. }));
        let new = controls(&store);
        assert!(!new[&Knob::Power].editable());
        assert!(!new[&Knob::Temperature].editable());
        assert!(new[&Knob::Temperature].actual.is_none());
    }

    #[test]
    fn the_legacy_global_clock_scope_requires_positive_capability_evidence() {
        let mut store = connected(false);
        let scope = &mut store.devices[0].offsets[0];
        scope.pstate = u32::MAX;
        scope.api = OffsetApi::LegacyVfOffset;
        let key = "nvml.clock_offsets.getter".to_owned();
        assert!(!controls(&store).contains_key(&Knob::Core));
        store.devices[0]
            .capabilities
            .insert(key.clone(), "available".into());
        assert!(!controls(&store).contains_key(&Knob::Core));
        store.devices[0]
            .capabilities
            .insert(key, "symbol_missing".into());
        assert_eq!(
            controls(&store)[&Knob::Core].field,
            Field::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: u32::MAX
            }
        );
    }

    #[test]
    fn drafts_survive_switches_and_are_removed_on_uuid_or_generation_replacement() {
        let mut store = connected(false);
        let mut d = Dashboard::default();
        put(&mut d, &store, Knob::Power, 180_000);
        let a = store.draft_key().unwrap();
        let b = caps("0000:42:00.0", "GPU-B");
        store.devices.push(b.clone());
        store.select(&b.identity.bdf);
        store.status = Some(status(&b));
        put(&mut d, &store, Knob::Power, 270_000);
        d.sync(&mut store);
        store.select(&a.bdf);
        store.status = Some(status(&store.devices[0]));
        d.sync(&mut store);
        assert_eq!(
            d.drafts[&a].settings(&controls(&store)).unwrap(),
            vec![Setting::PowerLimit { mw: 180_000 }]
        );
        store.devices[0].identity.generation += 1;
        d.sync(&mut store);
        assert!(!d.drafts.contains_key(&a));
        let second = store.draft_key().unwrap();
        store.status = Some(status(&store.devices[0]));
        put(&mut d, &store, Knob::Power, 181_000);
        store.devices[0].identity.uuid = "replacement".into();
        d.sync(&mut store);
        assert!(!d.drafts.contains_key(&second));
        assert!(!store.dirty(SECTION));
        assert!(d.drafts.contains_key(&DraftKey::from(&b.identity)));
    }

    #[test]
    fn trial_rpc_and_receipt_are_bound_to_the_device_transaction_and_user_edits() {
        let mut store = connected(false);
        let mut d = Dashboard::default();
        put(&mut d, &store, Knob::Power, 198_000);
        d.apply(&mut store);
        d.apply(&mut store);
        let at = Instant::now();
        let work = store.next_call(at).unwrap();
        assert_eq!(work.call.method, "apply");
        assert!(work.call.write);
        let trial: ApplyParams = serde_json::from_value(work.call.params.clone()).unwrap();
        assert_eq!(trial.device, store.selected.clone().unwrap());
        assert_eq!(trial.settings, vec![Setting::PowerLimit { mw: 198_000 }]);
        assert_eq!(trial.timeout_s, trial_seconds());
        assert!(trial.transaction.starts_with("gui-dashboard-"));
        let response = |tx: &str| {
            json!({"bdf":trial.device,"transaction":tx,"outcome":"applied",
            "steps":[{"requested":trial.settings[0], "before":{"kind":"power_limit","mw":240000},
                "readback":trial.settings[0], "restored":false, "attempted":true, "detail":"verified"}],
            "restored":0,"required":1,"pending_confirmation":true})
        };
        store.complete(work, Ok(response("foreign-trial")), at);
        d.sync(&mut store);
        assert!(store.dirty(SECTION));
        refresh_device(&mut store);
        d.apply(&mut store);
        let work = store.next_call(at).unwrap();
        let tx = work.call.params["transaction"].as_str().unwrap().to_owned();
        assert_ne!(tx, trial.transaction);
        store.complete(work, Ok(response(&tx)), at);
        d.sync(&mut store);
        assert!(!store.dirty(SECTION));
        assert!(d.feedback.contains("awaiting confirmation"));
    }

    #[test]
    fn incomplete_success_report_preserves_the_draft() {
        let store = connected(false);
        let key = store.draft_key().unwrap();
        let mut draft = Draft::default();
        let ranges = controls(&store);
        draft.edit(Knob::Power, 155_000, &ranges);
        let action = Action::Apply {
            transaction: "test-token".into(),
            settings: draft.settings(&ranges).unwrap(),
        };
        let report = json!({"bdf":key.bdf,"transaction":"test-token","outcome":"applied",
            "steps":[],"restored":0,"required":0,"pending_confirmation":true});
        let feedback = handle_reply(&mut draft, &key, action, report);
        assert!(feedback.contains("readback"));
        assert_eq!(
            draft.settings(&ranges).unwrap(),
            vec![Setting::PowerLimit { mw: 155_000 }]
        );
    }

    #[test]
    fn confirm_uses_the_active_watchdog_and_reset_obeys_session_authority() {
        let mut d = Dashboard::default();
        let mut store = connected(false);
        let gpu = store.selected.clone().unwrap();
        d.confirm(&mut store);
        assert!(!store.pending(ACTION_KEY));
        store.watchdog = Some(watchdog(&gpu, Some("external-trial"), 0));
        d.confirm(&mut store);
        assert!(!store.pending(ACTION_KEY));
        store.watchdog = Some(watchdog(&gpu, Some("external-trial"), 2500));
        store.watchdog.as_mut().unwrap().phase = Some(TrialPhase::NeedsRecovery);
        d.confirm(&mut store);
        assert!(!store.pending(ACTION_KEY));
        store.watchdog.as_mut().unwrap().phase = Some(TrialPhase::Pending);
        d.confirm(&mut store);
        let at = Instant::now();
        let work = store.next_call(at).unwrap();
        assert_eq!(work.call.method, "confirm");
        assert_eq!(
            work.call.params,
            json!({"device":gpu, "transaction":"external-trial"})
        );
        store.complete(
            work,
            Ok(json!({"confirmed":true,"transaction":"external-trial"})),
            at,
        );
        refresh_device(&mut store);
        d.reset(&mut store);
        let reset = store.next_call(at).unwrap();
        assert_eq!(reset.call.method, "reset");
        assert_eq!(reset.call.params, json!({"device":gpu}));
        let mut readonly = connected(true);
        let mut monitor = Dashboard::default();
        put(&mut monitor, &readonly, Knob::Power, 190_000);
        monitor.apply(&mut readonly);
        monitor.reset(&mut readonly);
        readonly.watchdog = Some(watchdog(&gpu, Some("external-trial"), 2500));
        monitor.confirm(&mut readonly);
        assert!(!readonly.pending(ACTION_KEY));
    }

    #[test]
    fn clicking_the_visible_apply_control_queues_the_guarded_trial() {
        let ctx = Context::default();
        let mut store = connected(false);
        let mut dashboard = Dashboard::default();
        put(&mut dashboard, &store, Knob::Power, 190_000);
        let mut frame = |events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(890.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                CentralPanel::default().show(ctx, |ui| dashboard.show(ui, &mut store));
            })
        };
        frame(vec![]);
        let output = frame(vec![]);
        let apply = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "Apply trial" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("visible trial button");
        let click = |pressed| Event::PointerButton {
            pos: apply,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![Event::PointerMoved(apply), click(true)]);
        frame(vec![click(false)]);
        assert!(store.pending(ACTION_KEY));
        let work = store.next_call(Instant::now()).unwrap();
        assert_eq!(
            work.call.params["settings"],
            json!([{"kind":"power_limit","mw":190000}])
        );
    }

    #[test]
    fn status_bar_wraps_at_narrow_width_and_switches_by_full_bdf() {
        let ctx = Context::default();
        let mut store = connected(false);
        store.identity = Some(WhoAmI {
            can_write: false,
            effective_role: EffectiveRole::Monitor,
            sim_mode: true,
        });
        let second = caps("0000:42:00.0", "GPU-B");
        store.devices.push(second.clone());
        let original = store.selected.clone().unwrap();
        store.watchdog = Some(watchdog(&original, Some("pending-A"), 12_300));
        let mut frame = |events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 330.0),
                )),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                CentralPanel::default().show(ctx, |ui| crate::widgets::status_bar(ui, &mut store));
            })
        };
        let find = |out: &egui::FullOutput, text: &str| {
            out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text().contains(text) => {
                    Some(t.visual_bounding_rect())
                }
                _ => None,
            })
        };
        let click = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![]);
        let output = frame(vec![]);
        for text in [
            "Monitor",
            "Simulator",
            "Trial pending · 12.3 s",
            "isg-admin",
        ] {
            let rect = find(&output, text).unwrap_or_else(|| panic!("missing {text}"));
            assert!(
                rect.min.x >= 0.0 && rect.max.x <= 400.0,
                "{text} exceeds the viewport: {rect:?}"
            );
        }
        let menu = find(&output, original.as_str())
            .expect("GPU selector")
            .center();
        frame(vec![Event::PointerMoved(menu), click(menu, true)]);
        frame(vec![click(menu, false)]);
        let opened = frame(vec![]);
        let target = find(&opened, second.identity.bdf.as_str())
            .expect("second GPU")
            .center();
        frame(vec![Event::PointerMoved(target), click(target, true)]);
        frame(vec![click(target, false)]);
        let output = frame(vec![]);
        assert!(find(&output, "Watchdog unavailable").is_some());
        assert!(find(&output, "12.3 s").is_none());
        assert_eq!(store.selected, Some(second.identity.bdf));
    }

    #[test]
    fn live_panel_displays_independent_chip_sources_and_marks_absent_and_stale_measurements() {
        use isg_protocol::{Sample, SampleStatus, StreamKey, TimeBasis};
        let ctx = Context::default();
        let mut store = connected(false);
        store.devices[0]
            .capabilities
            .insert("memory_type".into(), "GDDR7".into());
        let mut samples = Vec::new();
        for (provider, channel, value, fresh) in [
            ("board-a", "vram.chip0", 53.0, true),
            ("board-b", "vram.chip0", 58.0, false),
            ("board-b", "vram.chip1", 0.0, true),
        ] {
            samples.push(Sample {
                key: StreamKey {
                    provider: provider.into(),
                    device_id: "GPU-A".into(),
                    channel_id: channel.into(),
                    metric: "temperature".into(),
                    unit: "C".into(),
                },
                bus_epoch: 1,
                provider_epoch: "generation-1".into(),
                sample_seq: Some(1),
                value: Some(value),
                collected_at_mono_ns: Some(1_000_000),
                time_basis: TimeBasis::SourceSample,
                last_attempt_mono_ns: Some(2_000_000),
                last_status: if fresh {
                    SampleStatus::Ok
                } else {
                    SampleStatus::Timeout
                },
                ttl_ns: 20_000_000,
                stale: !fresh,
            });
        }
        samples.sort_by(|a, b| a.key.cmp(&b.key));
        store.telemetry.as_mut().unwrap().samples = samples;
        let render = |store: &Store| {
            let output = ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 750.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        telemetry::show(ui, store, &mut telemetry::Group::Temperature)
                    });
                },
            );
            output
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let text = render(&store);
        for expected in [
            "GDDR7 chip · vram.chip0",
            "GDDR7 chip · vram.chip1",
            "53 °C",
            "Last 58 °C",
            "0 °C",
            "Fresh",
            "Stale · timeout",
            "GPU hotspot  —  Not reported",
            "board-a / vram.chip0",
            "board-b / vram.chip0",
            "t = 0.001 s",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        store.telemetry.as_mut().unwrap().samples.clear();
        assert!(render(&store).contains("Individual GDDR7 chip temperatures  —  Not reported"));
    }
}
