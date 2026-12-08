use crate::state::Store;
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Stroke, Ui};
use isg_protocol::{AlarmSource, ConnectorStatus, GuardDetail, PsuFrame, SafeguardPolicy, Setting};
use serde_json::json;

const ACK: &str = "safeguard.ack";

#[derive(Default)]
pub struct Safeguard {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Freshness {
    Fresh,
    Stale,
    Unknown,
}

impl Freshness {
    fn label(self) -> &'static str {
        match self {
            Self::Fresh => "Fresh",
            Self::Stale => "Stale",
            Self::Unknown => "Time unknown",
        }
    }
}

fn freshness(stale: bool, at: Option<u64>, now: Option<u64>, ttl_ms: Option<u64>) -> Freshness {
    if stale {
        return Freshness::Stale;
    }
    let Some(at) = at else {
        return Freshness::Unknown;
    };
    match (now, ttl_ms) {
        (Some(now), _) if now < at => Freshness::Unknown,
        (Some(now), Some(ttl)) if (now - at) >= ttl.saturating_mul(1_000_000) => Freshness::Stale,
        (None, Some(_)) => Freshness::Unknown,
        _ => Freshness::Fresh,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PinRange {
    min: u32,
    max: u32,
}

impl PinRange {
    fn from_frame(frame: &PsuFrame) -> Option<Self> {
        // Both extrema must describe all six pins in the same acquisition.
        let mut range = Self {
            min: u32::MAX,
            max: 0,
        };
        for pin in frame.pins_ma {
            let current = pin?;
            range.min = range.min.min(current);
            range.max = range.max.max(current);
        }
        Some(range)
    }

    fn exceeds(&self, policy: &SafeguardPolicy) -> (bool, bool) {
        (
            self.max > policy.pin_limit_ma,
            self.max - self.min > policy.spread_limit_ma,
        )
    }
}

fn amps(ma: u32) -> String {
    format!("{:.3} A", f64::from(ma) / 1000.0)
}

// Quarter-mW keeps the exact 75% fraction, including for large or odd defaults.
fn three_quarters(default_mw: Option<u32>) -> Option<u64> {
    default_mw.filter(|v| *v > 0).map(|v| u64::from(v) * 3)
}

fn power_reference(default_mw: Option<u32>, minimum_mw: Option<u32>) -> Option<u64> {
    Some(three_quarters(default_mw)?.max(u64::from(minimum_mw?) * 4))
}

fn watts(quarter_mw: Option<u64>) -> String {
    match quarter_mw {
        Some(n) => {
            let w = format!("{:.5}", n as f64 / 4000.0);
            format!("{} W", w.trim_end_matches('0').trim_end_matches('.'))
        }
        None => "Unavailable".into(),
    }
}

fn power(ui: &mut Ui, detail: &GuardDetail, configured_mw: Option<u32>) {
    ui.strong("Power limits");
    let mw = |value: Option<u32>| value.map(|v| u64::from(v) * 4);
    egui::Grid::new("connector_power")
        .striped(true)
        .show(ui, |ui| {
            for (label, value) in [
                ("Default limit", watts(mw(detail.default_mw))),
                ("75% of default", watts(three_quarters(detail.default_mw))),
                ("Device minimum", watts(mw(detail.device_min_mw))),
                (
                    "75% of default, bounded by minimum",
                    watts(power_reference(detail.default_mw, detail.device_min_mw)),
                ),
                (
                    "Retained protection ceiling",
                    detail
                        .protection_ceiling_mw
                        .map_or_else(|| "None reported".into(), |v| watts(mw(Some(v)))),
                ),
                (
                    "Configured limit · device readback",
                    watts(mw(configured_mw)),
                ),
            ] {
                ui.label(label);
                ui.monospace(value);
                ui.end_row();
            }
        });
    ui.weak("The daemon rounds the emergency request down to a supported step and preserves a lower configured limit.");
}

fn pin_chart(ui: &mut Ui, pins: &[Option<u32>; 6], age: Freshness, limit: Option<u32>) {
    let maximum = pins
        .iter()
        .copied()
        .flatten()
        .chain(limit)
        .max()
        .unwrap_or(0);
    // All bars on this connector share a scale. A missing pin never gets a filled bar.
    let scale = (f64::from(maximum.max(1)) * 1.08) as f32;
    for (i, pin) in pins.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(format!("Pin {}", i + 1));
            let width = (ui.available_width() - 95.0).clamp(42.0, 400.0);
            let (rect, _) = ui.allocate_exact_size(vec2(width, 14.0), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, 3.0, ui.visuals().faint_bg_color);
            let x = |ma: u32| rect.left() + (ma as f32 / scale) * rect.width();
            if let Some(ma) = pin {
                let color = if age != Freshness::Fresh {
                    ui.visuals().weak_text_color()
                } else if limit.is_some_and(|threshold| *ma > threshold) {
                    ui.visuals().warn_fg_color
                } else {
                    ui.visuals().selection.bg_fill
                };
                painter.rect_filled(
                    Rect::from_min_max(rect.min, pos2(x(*ma), rect.bottom())),
                    2.0,
                    color,
                );
            }
            if let Some(limit) = limit {
                painter.vline(
                    x(limit),
                    rect.y_range(),
                    Stroke::new(1.3_f32, ui.visuals().text_color()),
                );
            }
            ui.monospace(pin.map_or_else(|| "Unavailable".into(), amps));
        });
    }
}

fn flag(ui: &mut Ui, name: &str, label: &str, color: Color32) {
    ui.label(
        RichText::new(format!("{name} · {label}"))
            .color(color)
            .strong(),
    );
}

pub(super) fn connector(ui: &mut Ui, connector: &ConnectorStatus, now: Option<u64>) {
    let policy = connector
        .policy
        .as_ref()
        .filter(|p| p.connector == connector.connector);
    let frame = connector
        .latest
        .as_ref()
        .filter(|f| f.connector == connector.connector);
    let ttl = policy.map(|p| p.ttl_ms);
    let currents = frame.map_or(Freshness::Unknown, |f| {
        freshness(f.currents_stale, f.currents_at_ns, now, ttl)
    });
    let alarm_age = frame.map_or(Freshness::Unknown, |f| {
        freshness(f.alarm_stale, f.alarm_at_ns, now, ttl)
    });
    let pins = frame.map(|f| f.pins_ma).unwrap_or([None; 6]);
    let firmware = frame.and_then(|f| f.firmware_alarm);
    let normal = ui.visuals().text_color();
    let quiet = ui.visuals().weak_text_color();
    let warning = ui.visuals().warn_fg_color;
    ui.group(|ui| {
        ui.strong(format!("16-pin connector · {}", connector.connector));
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("Currents · {}", currents.label()));
            match (firmware, alarm_age) {
                (Some(alarm), Freshness::Fresh) => {
                    flag(
                        ui,
                        "Firmware",
                        if alarm { "Alarm" } else { "Clear" },
                        if alarm { warning } else { normal },
                    );
                }
                (Some(last), state) => {
                    flag(
                        ui,
                        "Firmware",
                        &format!(
                            "{} (last {})",
                            state.label(),
                            if last { "alarm" } else { "clear" }
                        ),
                        quiet,
                    );
                }
                (None, _) => flag(
                    ui,
                    "Firmware",
                    &format!("Unavailable · {}", alarm_age.label()),
                    quiet,
                ),
            }
        });
        pin_chart(ui, &pins, currents, policy.map(|p| p.pin_limit_ma));
        let range = frame.and_then(PinRange::from_frame);
        if let Some(range) = &range {
            ui.label(format!(
                "Min {}   Max {}   Spread {}   ·   {}",
                amps(range.min),
                amps(range.max),
                amps(range.max - range.min),
                currents.label()
            ));
        } else {
            ui.weak(format!(
                "{} of 6 pin readings available. Full range unavailable.",
                pins.iter().flatten().count()
            ));
        }
        if let Some(p) = policy {
            ui.label(format!(
                "Per-pin limit {} (chart marker)   ·   Max − min limit {}",
                amps(p.pin_limit_ma),
                amps(p.spread_limit_ma)
            ));
            match (range, currents) {
                (Some(range), Freshness::Fresh) => {
                    let flags = range.exceeds(p);
                    let result = match flags {
                        (true, true) => "Pin and spread limits exceeded",
                        (true, false) => "Pin limit exceeded",
                        (false, true) => "Spread limit exceeded",
                        (false, false) => "Within limits",
                    };
                    let alarm = flags != (false, false);
                    flag(ui, "Software", result, if alarm { warning } else { normal });
                }
                _ => flag(
                    ui,
                    "Software",
                    "Unknown · requires six fresh readings",
                    quiet,
                ),
            }
            let source = match p.source {
                AlarmSource::Software => "Software",
                AlarmSource::Firmware => "Firmware",
                AlarmSource::Either => "Firmware or software",
            };
            ui.weak(format!(
                "{} policy · hold {} ms · recovery {} ms · TTL {} ms · four-sample filter {}",
                source,
                p.hold_ms,
                p.recovery_ms,
                p.ttl_ms,
                if p.average_four { "on" } else { "off" }
            ));
        } else {
            ui.weak("Software thresholds unavailable · no bound policy reported.");
        }
        if let Some(f) = frame {
            let timestamp =
                |t: Option<u64>| t.map_or_else(|| "unknown".into(), |v| format!("{v} ns"));
            ui.weak(format!(
                "Daemon monotonic time · currents {} · firmware {}",
                timestamp(f.currents_at_ns),
                timestamp(f.alarm_at_ns)
            ));
        }
    });
}

impl Safeguard {
    pub fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        egui::ScrollArea::vertical()
            .id_salt("safeguard.scroll")
            .show(ui, |ui| Self::detail(ui, store));
    }

    fn detail(ui: &mut Ui, store: &mut Store) {
        ui.heading("Connector safeguard");
        let Some(device) = store.selected.clone().filter(|_| store.connected) else {
            ui.label("Connect and select a GPU to inspect its power connectors.");
            return;
        };
        let Some(detail) = store.guard.as_ref().filter(|d| d.device == device) else {
            ui.label("Waiting for connector status from the daemon.");
            return;
        };
        let now = store.server_now_ns();
        for c in &detail.connectors {
            ui.push_id(&c.connector, |ui| connector(ui, c, now));
        }
        if detail.connectors.is_empty() {
            ui.label("No 16-pin connector is reported for this GPU.");
        }
        ui.separator();
        let configured = store
            .status
            .as_ref()
            .filter(|s| {
                store
                    .selected_caps()
                    .is_some_and(|cap| cap.identity == s.identity)
            })
            .and_then(|s| {
                s.settings.iter().find_map(|v| {
                    if let Setting::PowerLimit { mw } = v {
                        Some(*mw)
                    } else {
                        None
                    }
                })
            });
        power(ui, detail, configured);
        ui.separator();
        ui.strong("Alarm history");
        if detail.events.is_empty() {
            ui.weak("No events reported.");
        } else {
            ui.weak("Newest first · daemon monotonic time");
            for event in detail.events.iter().rev() {
                ui.horizontal_wrapped(|ui| {
                    ui.monospace(format!("{} ns", event.at_mono_ns));
                    ui.strong(if event.connector.is_empty() {
                        "Device"
                    } else {
                        &event.connector
                    });
                    ui.label(&event.message);
                });
            }
        }
        let can_ack = !detail.events.is_empty()
            && !detail.acknowledged
            && store.can_write()
            && !store.pending(ACK);
        let label = if detail.acknowledged {
            "Acknowledged"
        } else {
            "Acknowledge events"
        };
        if ui
            .add_enabled(can_ack, egui::Button::new(label))
            .on_hover_text(
                "Record that you have seen the events. The protection ceiling stays active.",
            )
            .clicked()
        {
            store.request(ACK, "safeguard-ack", json!({"device": device}), true);
        }
        if let Some(error) = store
            .reply(ACK)
            .and_then(|reply| reply.pointer("/error/message"))
            .and_then(|v| v.as_str())
        {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (PsuFrame, SafeguardPolicy) {
        let connector = "test-16pin".to_owned();
        (
            PsuFrame {
                connector: connector.clone(),
                pins_ma: [
                    Some(1000),
                    Some(1000),
                    Some(1200),
                    Some(1000),
                    Some(1100),
                    Some(1050),
                ],
                currents_at_ns: Some(0),
                currents_stale: false,
                firmware_alarm: Some(true),
                alarm_at_ns: Some(0),
                alarm_stale: true,
            },
            SafeguardPolicy {
                connector,
                source: AlarmSource::Either,
                pin_limit_ma: 1200,
                spread_limit_ma: 200,
                hold_ms: 500,
                recovery_ms: 500,
                ttl_ms: 250,
                average_four: false,
            },
        )
    }

    #[test]
    fn six_pin_thresholds_are_strict_and_missing_is_not_zero() {
        let (mut frame, mut policy) = fixture();
        let range = PinRange::from_frame(&frame).unwrap();
        assert_eq!(range.exceeds(&policy), (false, false));
        policy.spread_limit_ma = 199;
        assert_eq!(range.exceeds(&policy), (false, true));
        policy.pin_limit_ma = 1199;
        assert_eq!(range.exceeds(&policy), (true, true));
        frame.pins_ma[0] = None;
        assert_eq!(PinRange::from_frame(&frame), None);
        frame.pins_ma[0] = Some(0);
        assert_eq!(PinRange::from_frame(&frame).unwrap().min, 0);
    }

    #[test]
    fn independent_sources_expire_at_the_exact_deadline() {
        let (f, p) = fixture();
        let age = |stale, at, now| freshness(stale, at, Some(now), Some(p.ttl_ms));
        assert_eq!(
            age(f.currents_stale, f.currents_at_ns, 249_999_999),
            Freshness::Fresh
        );
        assert_eq!(
            age(f.alarm_stale, f.alarm_at_ns, 249_999_999),
            Freshness::Stale
        );
        assert_eq!(age(false, Some(0), 250_000_000), Freshness::Stale);
        assert_eq!(age(false, None, 1), Freshness::Unknown);
        assert_eq!(age(false, Some(2), 1), Freshness::Unknown);
    }

    #[test]
    fn exact_reference_respects_the_device_floor_and_absent_inputs() {
        assert_eq!(
            watts(power_reference(Some(300_001), Some(150_000))),
            "225.00075 W"
        );
        assert_eq!(
            watts(power_reference(Some(300_000), Some(250_000))),
            "250 W"
        );
        assert_eq!(
            power_reference(Some(u32::MAX), Some(0)),
            Some(u64::from(u32::MAX) * 3)
        );
        assert_eq!(power_reference(None, Some(0)), None);
        assert_eq!(power_reference(Some(0), Some(1)), None);
        assert_eq!(power_reference(Some(300_000), None), None);
    }

    #[test]
    fn visible_history_and_acknowledgement_use_the_selected_daemon_detail() {
        use egui::{Event, Modifiers, PointerButton, Pos2, RawInput};
        use isg_protocol::{DeviceCaps, DeviceIdentity, EffectiveRole, GuardEvent, PciBdf, WhoAmI};
        use std::time::Instant;

        let bdf: PciBdf = "0000:02:00.0".parse().unwrap();
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: true,
                sim_mode: true,
                effective_role: EffectiveRole::Administrator,
            }),
        );
        store.devices.push(DeviceCaps {
            identity: DeviceIdentity {
                bdf: bdf.clone(),
                uuid: "test".into(),
                name: "Test GPU".into(),
                generation: 1,
            },
            driver: "test".into(),
            offsets: vec![],
            fans: vec![],
            power: None,
            locked_clocks: None,
            temperature_limit_c: None,
            locked_clock_step_mhz: None,
            locked_clock_readback: false,
            capabilities: Default::default(),
        });
        store.select(&bdf);
        let (mut f, p) = fixture();
        f.pins_ma[5] = None;
        let connector = p.connector.clone();
        store.guard = Some(GuardDetail {
            device: bdf.clone(),
            connectors: vec![ConnectorStatus {
                connector: connector.clone(),
                policy: Some(p),
                latest: Some(f),
            }],
            device_min_mw: Some(200_000),
            default_mw: Some(240_000),
            protection_ceiling_mw: Some(200_000),
            acknowledged: false,
            events: vec![
                GuardEvent {
                    at_mono_ns: 10,
                    connector: connector.clone(),
                    message: "first event".into(),
                },
                GuardEvent {
                    at_mono_ns: 20,
                    connector,
                    message: "second event".into(),
                },
            ],
        });
        let mut view = Safeguard::default();
        let ctx = egui::Context::default();
        let mut frame = |events: Vec<Event>| {
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 1000.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| view.show(ui, &mut store));
                },
            )
        };
        frame(vec![]);
        let output = frame(vec![]);
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((t.galley.text(), t.visual_bounding_rect().center())),
                _ => None,
            })
            .collect();
        let pos = |label| labels.iter().find(|(s, _)| *s == label).unwrap().1;
        pos("Pin 6");
        pos("Unavailable");
        pos("180 W");
        pos("200 W");
        pos("Software · Unknown · requires six fresh readings");
        assert!(pos("second event").y < pos("first event").y);
        let ack = pos("Acknowledge events");
        let click = |pressed| Event::PointerButton {
            pos: ack,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![Event::PointerMoved(ack), click(true)]);
        frame(vec![click(false)]);
        assert!(store.pending(ACK));
        let request = store.next_call(Instant::now()).unwrap();
        assert_eq!(request.call.method, "safeguard-ack");
        assert_eq!(request.call.params, json!({"device": bdf}));
    }
}
