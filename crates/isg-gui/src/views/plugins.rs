use crate::state::Store;
use egui::{Button, Ui};
use isg_protocol::{ProviderHealth, Sample, SampleStatus, TelemetryFrame, TimeBasis};
use serde_json::{json, Value};
use std::ops::Range;
use std::time::{Duration, Instant};

const LIST: &str = "plugins.health";
const SOURCES: &str = "plugins.sources";
const POLL_EVERY: Duration = Duration::from_secs(1);
const HEALTH_MAX_AGE: Duration = Duration::from_secs(3);
pub(super) const PAGE_SIZE: usize = 8;

#[derive(Default)]
pub struct Plugins {
    scope: Option<(u64, u64)>,
    requested: Option<Instant>,
    received: Option<Instant>,
    providers: Vec<ProviderHealth>,
    selected: Option<String>,
    provider_page: usize,
    source_page: usize,
    connector_page: usize,
    sources: AllSources,
    error: Option<String>,
    unsupported: bool,
}

// External PSU bindings can name a power supply independently of every GPU.
// A bounded status snapshot leaves the per-GPU telemetry subscription's cursor intact.
#[derive(Default)]
struct AllSources {
    requested: Option<Instant>,
    frame: Option<(Instant, TelemetryFrame)>,
    error: Option<String>,
}

impl AllSources {
    fn poll(&mut self, store: &mut Store, now: Instant) {
        if let Some(mut reply) = store.take_reply(SOURCES) {
            let result = match reply.get_mut("telemetry") {
                Some(frame) => serde_json::from_value::<TelemetryFrame>(frame.take())
                    .map_err(|e| format!("Invalid telemetry snapshot. {e}")),
                None => Err(reply
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("Missing telemetry snapshot.")
                    .to_owned()),
            };
            match result {
                Ok(frame) => {
                    self.frame = self.requested.map(|at| (at, frame));
                    self.error = None;
                }
                Err(message) => {
                    self.frame = None;
                    self.error = Some(message);
                }
            }
        }
        if !store.pending(SOURCES)
            && self
                .requested
                .is_none_or(|last| now.saturating_duration_since(last) >= POLL_EVERY)
        {
            self.requested = Some(now);
            store.request(SOURCES, "status", json!({}), false);
        }
    }

    fn current(&self, now: Instant, simulator: bool) -> Option<(&TelemetryFrame, u64)> {
        let (requested, frame) = self.frame.as_ref()?;
        let elapsed = now.saturating_duration_since(*requested);
        if elapsed >= HEALTH_MAX_AGE {
            return None;
        }
        // The request time gives a conservative upper bound on hardware sample age.
        // A simulator's monotonic clock advances only when the daemon advances it.
        let extra = if simulator {
            0
        } else {
            elapsed.as_nanos() as u64
        };
        Some((frame, frame.published_at_mono_ns.saturating_add(extra)))
    }
}

fn health_label(health: &ProviderHealth) -> &'static str {
    match (health.online, health.stale) {
        (false, _) => "Offline",
        (true, true) => "Online · stale",
        (true, false) => "Online",
    }
}

fn parse_providers(value: Value) -> Result<Vec<ProviderHealth>, String> {
    // The common RPC transport bounds the full JSON frame before decoding it.
    let mut providers: Vec<ProviderHealth> =
        serde_json::from_value(value).map_err(|e| format!("Invalid provider list. {e}"))?;
    providers.sort_unstable_by(|a, b| a.provider.cmp(&b.provider));
    let invalid_id = providers.iter().any(|p| {
        !(1..=64).contains(&p.provider.len())
            || !p
                .provider
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    });
    if invalid_id
        || providers
            .windows(2)
            .any(|pair| pair[0].provider == pair[1].provider)
    {
        return Err("The daemon returned an invalid or repeated provider ID.".into());
    }
    Ok(providers)
}

pub(super) fn page(ui: &mut Ui, label: &str, index: &mut usize, count: usize) -> Range<usize> {
    let pages = count.div_ceil(PAGE_SIZE).max(1);
    *index = (*index).min(pages - 1);
    if pages > 1 {
        ui.push_id(label, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(*index > 0, Button::new("Previous"))
                    .clicked()
                {
                    *index -= 1;
                }
                ui.label(format!("{label} · page {} of {pages}", *index + 1));
                if ui
                    .add_enabled(*index + 1 < pages, Button::new("Next"))
                    .clicked()
                {
                    *index += 1;
                }
            });
        });
    }
    let first = *index * PAGE_SIZE;
    first..(first + PAGE_SIZE).min(count)
}

fn sample_value(s: &Sample) -> String {
    match (
        s.value.filter(|v| v.is_finite()),
        s.key.unit.as_str(),
        s.key.metric.as_str(),
    ) {
        (None, _, _) => "Unavailable".into(),
        (Some(0.0), "bool", "firmware_alarm" | "software_alarm") => "Clear".into(),
        (Some(1.0), "bool", "firmware_alarm" | "software_alarm") => "Alarm".into(),
        (Some(value), unit, _) => format!("{value} {unit}"),
    }
}

pub(super) fn reading(ui: &mut Ui, s: &Sample, fresh: bool) {
    let status = match s.last_status {
        SampleStatus::Ok => "",
        SampleStatus::Pending => " · pending",
        SampleStatus::Timeout => " · timeout",
        SampleStatus::Unavailable => " · unavailable",
        SampleStatus::Unsupported => " · unsupported",
        SampleStatus::PermissionDenied => " · permission denied",
        SampleStatus::UnknownTime => " · time unknown",
    };
    let metric = match s.key.metric.as_str() {
        "firmware_alarm" => "Firmware alarm",
        "software_alarm" => "Software alarm",
        name => name,
    };
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("{} / {metric}", s.key.channel_id));
        let value = sample_value(s);
        if fresh {
            ui.monospace(value);
            ui.label(format!("Fresh{status}"));
        } else {
            if s.value.is_some() {
                ui.monospace(format!("Last {value}"));
            } else {
                ui.monospace(value);
            }
            ui.colored_label(ui.visuals().warn_fg_color, format!("Stale{status}"));
        }
    });
    let collected = s
        .collected_at_mono_ns
        .map_or_else(|| "unknown".into(), |v| format!("{v} ns"));
    ui.small(format!(
        "{} / {} · collected {collected} · TTL {} ns",
        s.key.provider, s.key.device_id, s.ttl_ns
    ))
    .on_hover_ui(|ui| {
        ui.label(format!(
            "Provider epoch {} · bus epoch {}",
            s.provider_epoch, s.bus_epoch
        ));
        ui.label(match s.time_basis {
            TimeBasis::DirectRead => "Direct read",
            TimeBasis::SourceSample => "Provider acquisition time",
            TimeBasis::Unknown => "Acquisition time unknown",
        });
        if let Some(seq) = s.sample_seq {
            ui.label(format!("Sample sequence {seq}"));
        }
    });
}

impl Plugins {
    fn poll(&mut self, store: &mut Store, now: Instant) {
        let scope = (store.connected && store.identity.is_some())
            .then(|| (store.connection_epoch(), store.selection_epoch()));
        if scope != self.scope {
            *self = Self {
                scope,
                ..Self::default()
            };
        }
        if scope.is_none() {
            return;
        }
        if let Some(value) = store.take_reply(LIST) {
            let result = if let Some(error) = value.get("error") {
                self.unsupported = error.get("code").and_then(Value::as_i64) == Some(-32601);
                Err(error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Provider health request failed.")
                    .to_owned())
            } else {
                parse_providers(value)
            };
            match result {
                Ok(providers) => {
                    self.providers = providers;
                    // A completed request can wait in Store while a different view is open.
                    self.received = self.requested;
                    self.error = None;
                }
                Err(message) => {
                    self.providers.clear();
                    self.received = None;
                    self.error = Some(message);
                }
            }
        }
        if !self.unsupported
            && !store.pending(LIST)
            && self
                .requested
                .is_none_or(|last| now.saturating_duration_since(last) >= POLL_EVERY)
        {
            self.requested = Some(now);
            store.request(LIST, "plugin-list", json!({}), false);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        let now = Instant::now();
        self.poll(store, now);
        egui::ScrollArea::vertical()
            .id_salt("plugin-page")
            .show(ui, |ui| {
                ui.heading("Plugins and HID power supplies");
                if !store.connected {
                    ui.label("Daemon disconnected. Provider health is unavailable.");
                    return;
                }
                if store.identity.is_none() {
                    ui.label("Waiting for verified daemon identity.");
                    return;
                }
                ui.strong("External providers");
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().warn_fg_color, error);
                } else if self
                    .received
                    .is_none_or(|at| now.saturating_duration_since(at) >= HEALTH_MAX_AGE)
                {
                    ui.weak("Waiting for current provider health.");
                } else if self.providers.is_empty() {
                    ui.label("No external providers are configured.");
                } else {
                    self.show_providers(ui, store, now);
                }
                ui.separator();
                ui.strong("Read-only PSU inputs");
                if store.sim_mode() {
                    let inputs = store
                        .telemetry
                        .iter()
                        .flat_map(|frame| &frame.samples)
                        .filter(|s| s.key.provider == "sim.hid-psu");
                    let (fresh, total) = inputs.fold((0, 0), |(fresh, total), s| {
                        (fresh + usize::from(store.sample_is_fresh(s)), total + 1)
                    });
                    if total > 0 {
                        ui.small(format!("sim.hid-psu · {fresh} of {total} inputs fresh"));
                    }
                }
                let Some(detail) = store
                    .guard
                    .as_ref()
                    .filter(|d| store.selected.as_ref() == Some(&d.device))
                else {
                    ui.weak("Waiting for connector data from the selected GPU.");
                    return;
                };
                if detail.connectors.is_empty() {
                    ui.weak("No PSU connector is reported for this GPU.");
                } else {
                    let now = store.server_now_ns();
                    let range = page(
                        ui,
                        "Connectors",
                        &mut self.connector_page,
                        detail.connectors.len(),
                    );
                    for connector in &detail.connectors[range] {
                        ui.push_id((&detail.device, &connector.connector), |ui| {
                            super::safeguard::connector(ui, connector, now);
                        });
                    }
                }
            });
        if self.scope.is_some() && !self.unsupported {
            ui.ctx().request_repaint_after(POLL_EVERY);
        }
    }

    fn show_providers(&mut self, ui: &mut Ui, store: &mut Store, now: Instant) {
        let range = page(
            ui,
            "Providers",
            &mut self.provider_page,
            self.providers.len(),
        );
        let visible = &self.providers[range];
        let selected_before = self.selected.clone();
        if !visible
            .iter()
            .any(|p| Some(&p.provider) == self.selected.as_ref())
        {
            self.selected = visible.first().map(|p| p.provider.clone());
        }
        for p in visible {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(Some(&p.provider) == self.selected.as_ref(), &p.provider)
                    .clicked()
                {
                    self.selected = Some(p.provider.clone());
                }
                let color = match (p.online, p.stale) {
                    (false, _) => ui.visuals().error_fg_color,
                    (true, true) => ui.visuals().warn_fg_color,
                    (true, false) => ui.visuals().text_color(),
                };
                ui.colored_label(color, health_label(p));
                let latency = p
                    .latency_ms
                    .map_or_else(|| "unknown".into(), |v| format!("{v} ms"));
                ui.label(format!("Poll latency {latency}"));
            });
        }
        if selected_before != self.selected {
            self.source_page = 0;
        }
        let Some(provider) = visible
            .iter()
            .find(|p| Some(&p.provider) == self.selected.as_ref())
        else {
            return;
        };
        let last_poll = provider
            .last_poll_mono_ns
            .map_or_else(|| "unknown".into(), |v| format!("{v} ns"));
        ui.separator();
        ui.strong(&provider.provider);
        ui.small(format!(
            "Protocol v{} · {} registered sources · last poll {last_poll}",
            provider.protocol_version, provider.source_count
        ));
        let visible = store
            .telemetry
            .iter()
            .flat_map(|f| &f.samples)
            .filter(|s| s.key.provider == provider.provider)
            .count();
        let needs_all = visible < provider.source_count as usize;
        if needs_all {
            self.sources.poll(store, now);
            if let Some(error) = &self.sources.error {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("Additional source readings unavailable. {error}"),
                );
            }
        }
        let all = if needs_all {
            self.sources.current(now, store.sim_mode())
        } else {
            None
        };
        let frame = all.map(|(f, _)| f).or(store.telemetry.as_ref());
        let samples: Vec<_> = frame
            .into_iter()
            .flat_map(|f| &f.samples)
            .filter(|s| s.key.provider == provider.provider)
            .collect();
        if samples.is_empty() {
            ui.weak(
                if needs_all && all.is_none() && self.sources.error.is_none() {
                    "Waiting for provider readings."
                } else {
                    "No readings from this provider in the current telemetry."
                },
            );
            return;
        }
        let range = page(ui, "Sources", &mut self.source_page, samples.len());
        for &sample in &samples[range] {
            let fresh = match all {
                Some((f, at)) => {
                    sample.bus_epoch == f.bus_epoch
                        && !sample.provider_epoch.is_empty()
                        && isg_telemetry_bus::sample_is_fresh(sample, at)
                }
                None => store.sample_is_fresh(sample),
            };
            reading(ui, sample, provider.online && fresh);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect};
    use isg_protocol::{EffectiveRole, RpcError, WhoAmI};

    fn provider(id: &str, online: bool, stale: bool) -> ProviderHealth {
        ProviderHealth {
            provider: id.into(),
            protocol_version: 2,
            online,
            stale,
            source_count: 3,
            last_poll_mono_ns: Some(800_000),
            latency_ms: Some(7),
        }
    }

    fn monitor() -> Store {
        let mut store = Store::new(true);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: false,
                sim_mode: false,
                effective_role: EffectiveRole::Monitor,
            }),
        );
        store
    }

    fn frame(
        ctx: &Context,
        view: &mut Plugins,
        store: &mut Store,
        events: Vec<Event>,
    ) -> FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 900.0))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| view.show(ui, store));
            },
        )
    }

    #[test]
    fn daemon_identity_and_connection_bound_the_monitor_read() {
        let mut store = Store::new(true);
        let mut view = Plugins::default();
        let now = Instant::now();
        store.online(1, Err("no verified role".into()));
        view.poll(&mut store, now);
        assert!(!store.pending(LIST));
        let mut store = monitor();
        view.poll(&mut store, now);
        assert!(store.pending(LIST));
        view.poll(&mut store, now);
        let work = store.next_call(now).unwrap();
        assert_eq!(work.call.method, "plugin-list");
        assert_eq!(work.call.params, json!({}));
        assert!(!work.call.write);
        assert!(work.device.is_none());
        let health = provider("passive.psu", true, true);
        store.complete(work, Ok(json!([health])), now);
        view.poll(&mut store, now);
        assert_eq!(health_label(&view.providers[0]), "Online · stale");
        assert_eq!(view.providers[0].latency_ms, Some(7));
        store.offline(1, "connection closed".into());
        view.poll(&mut store, now);
        assert!(view.providers.is_empty() && view.received.is_none());
    }

    #[test]
    fn late_health_does_not_acquire_a_new_poll_timestamp() {
        let mut view = Plugins::default();
        let mut store = monitor();
        let now = Instant::now();
        view.poll(&mut store, now);
        let work = store.next_call(now).unwrap();
        store.complete(work, Ok(json!([provider("psu", true, false)])), now);
        let return_to_view = now + HEALTH_MAX_AGE * 10;
        view.poll(&mut store, return_to_view);
        assert_eq!(view.received, Some(now));
        assert!(store.pending(LIST));
        let work = store.next_call(return_to_view).unwrap();
        store.complete(
            work,
            Err(RpcError::new(-32601, "method unavailable")),
            return_to_view,
        );
        view.poll(&mut store, return_to_view + POLL_EVERY);
        assert!(view.unsupported && !store.pending(LIST) && view.providers.is_empty());
        assert_eq!(view.error.as_deref(), Some("method unavailable"));
    }

    #[test]
    fn pages_render_latency_and_distinct_offline_and_stale_states() {
        let mut view = Plugins::default();
        let mut store = monitor();
        let now = Instant::now();
        view.poll(&mut store, now);
        let work = store.next_call(now).unwrap();
        let rows: Vec<_> = (0..10)
            .rev()
            .map(|i| provider(&format!("psu{i}"), i != 0, i == 1))
            .collect();
        store.complete(work, Ok(json!(rows)), now);
        let ctx = Context::default();
        frame(&ctx, &mut view, &mut store, vec![]);
        let out = frame(&ctx, &mut view, &mut store, vec![]);
        let labels: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((t.galley.text(), t.visual_bounding_rect().center())),
                _ => None,
            })
            .collect();
        for label in [
            "Offline",
            "Online · stale",
            "Online",
            "Poll latency 7 ms",
            "Providers · page 1 of 2",
        ] {
            assert!(labels.iter().any(|(text, _)| *text == label), "{label}");
        }
        assert!(!labels.iter().any(|(text, _)| *text == "psu8"));
        let at = labels.iter().find(|(text, _)| *text == "Next").unwrap().1;
        let click = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(
            &ctx,
            &mut view,
            &mut store,
            vec![Event::PointerMoved(at), click(true)],
        );
        frame(&ctx, &mut view, &mut store, vec![click(false)]);
        assert_eq!(view.selected.as_deref(), Some("psu8"));
        assert_eq!(view.provider_page, 1);
    }

    #[test]
    fn malformed_catalogue_cannot_alias_a_provider() {
        let a = provider("passive.psu", true, true);
        assert!(parse_providers(json!([a, a])).is_err());
        assert!(parse_providers(json!([provider("wrong\nrow", true, false)])).is_err());
        assert!(parse_providers(json!({})).is_err());
        assert_eq!(health_label(&provider("psu", false, false)), "Offline");
    }

    #[test]
    fn independent_psu_binding_shows_only_the_selected_providers_timed_readings() {
        let mut view = Plugins::default();
        let mut store = monitor();
        let now = Instant::now();
        view.poll(&mut store, now);
        let list = store.next_call(now).unwrap();
        store.complete(list, Ok(json!([provider("passive.psu", true, true)])), now);
        let ctx = Context::default();
        frame(&ctx, &mut view, &mut store, vec![]);
        let all = store.next_call(now).unwrap();
        assert_eq!(all.call.method, "status");
        assert_eq!(all.call.params, json!({}));
        assert!(!all.call.write);
        let firmware = Sample {
            key: isg_protocol::StreamKey {
                provider: "passive.psu".into(),
                device_id: "lab-psu".into(),
                channel_id: "c1".into(),
                metric: "firmware_alarm".into(),
                unit: "bool".into(),
            },
            bus_epoch: 4,
            provider_epoch: "epoch".into(),
            sample_seq: Some(2),
            value: Some(1.0),
            collected_at_mono_ns: Some(10),
            time_basis: TimeBasis::SourceSample,
            last_attempt_mono_ns: Some(10),
            last_status: SampleStatus::Ok,
            ttl_ns: 10_000_000_000,
            stale: false,
        };
        let mut software = firmware.clone();
        software.key.metric = "software_alarm".into();
        software.value = Some(0.0);
        software.stale = true;
        let mut unrelated = firmware.clone();
        unrelated.key.provider = "other-source".into();
        store.complete(all, Ok(json!({"telemetry": TelemetryFrame {
            bus_epoch: 4, frame_seq: 8, published_at_mono_ns: 12, samples: vec![firmware, software, unrelated],
        }})), now);
        let out = frame(&ctx, &mut view, &mut store, vec![]);
        let text: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect();
        for expected in [
            "c1 / Firmware alarm",
            "c1 / Software alarm",
            "Alarm",
            "Last Clear",
            "Fresh",
            "Stale",
        ] {
            assert!(text.contains(&expected), "{expected}");
        }
        assert!(!text.iter().any(|label| label.contains("other-source")));
    }
}
