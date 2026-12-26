use crate::state::Store;
use egui::{ComboBox, DragValue, Ui};
use isg_protocol::{
    AmdSimScenario, InjectParams, PciBdf, ScenarioParams, ScenarioResult, SimFault, SimScenario,
};
use serde_json::json;

const RUN: &str = "simulator.scenario";
const AMD_INJECT: &str = "sim.amd.inject";
const AMD_SIM_BDF: &str = "0000:7e:00.0";
const AMD_MIN_TEMP_C: i32 = -100;
const AMD_MAX_TEMP_C: i32 = 250;
const DEFAULT_AMD_TEMP_C: i32 = 72;

const SCENES: [(SimScenario, &str, &str); 6] = [
    (
        SimScenario::ThermalCycle,
        "Thermal cycle",
        "Change GPU temperature and observe the fan response.",
    ),
    (
        SimScenario::PinImbalance,
        "Pin imbalance",
        "Load the six current channels and exercise connector protection.",
    ),
    (
        SimScenario::StaleTelemetry,
        "Stale telemetry",
        "Age the temperature and pin-current samples while firmware status stays fresh.",
    ),
    (
        SimScenario::WatchdogTimeout,
        "Watchdog timeout",
        "Start a settings trial and advance through its recovery deadline.",
    ),
    (
        SimScenario::ExternalFan,
        "External fan control",
        "Set a fan to 77% under external manual control.",
    ),
    (
        SimScenario::DriverMix,
        "Driver mix",
        "Change the virtual driver's available interfaces across the simulated GPUs.",
    ),
];

const AMD_SCENES: [(AmdSimScenario, &str, &str); 6] = [
    (
        AmdSimScenario::OverdriveClamp,
        "OverDrive clamp",
        "Tighten OverDrive capability bounds and snap stored AMD tuning.",
    ),
    (
        AmdSimScenario::ReadUnsupported,
        "Read unsupported",
        "Refuse amd.tuning.read as unsupported while keeping sensor telemetry online.",
    ),
    (
        AmdSimScenario::WriteUnsupported,
        "Write unsupported",
        "Allow amd.tuning.read while refusing amd.tuning.write as unsupported.",
    ),
    (
        AmdSimScenario::DeviceLoss,
        "Device loss",
        "Remove 0000:7e:00.0 from inventory and invalidate active stress runs.",
    ),
    (
        AmdSimScenario::GenerationChange,
        "Generation change",
        "Bump the simulated AMD binding generation while preserving stored tuning.",
    ),
    (
        AmdSimScenario::Reset,
        "Reset",
        "Restore 0000:7e:00.0 defaults, recover from device loss, and bump generation.",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AmdStaleMetric {
    Temperature,
    GpuUtilization,
    All,
}

impl AmdStaleMetric {
    const ALL: [Self; 3] = [Self::Temperature, Self::GpuUtilization, Self::All];

    fn label(self) -> &'static str {
        match self {
            Self::Temperature => "GPU temperature",
            Self::GpuUtilization => "GPU utilization",
            Self::All => "All metrics",
        }
    }

    fn wire(self) -> &'static str {
        match self {
            Self::Temperature => "temperature",
            Self::GpuUtilization => "gpu_utilization",
            Self::All => "all",
        }
    }
}

pub struct SimPanel {
    amd_temp_c: i32,
    amd_stale_metric: AmdStaleMetric,
    amd_last_action: Option<String>,
    amd_epoch: Option<u64>,
}

impl Default for SimPanel {
    fn default() -> Self {
        Self {
            amd_temp_c: DEFAULT_AMD_TEMP_C,
            amd_stale_metric: AmdStaleMetric::Temperature,
            amd_last_action: None,
            amd_epoch: None,
        }
    }
}

impl SimPanel {
    fn amd_bdf() -> PciBdf {
        AMD_SIM_BDF
            .parse()
            .expect("valid simulated AMD PCI address")
    }

    fn can_inject_amd(store: &Store) -> bool {
        store.sim_mode() && store.can_write() && store.connection_epoch() > 0
    }

    fn run(store: &mut Store, scenario: SimScenario) -> bool {
        if !store.sim_mode() || !store.can_write() || store.pending(RUN) {
            return false;
        }
        let Some(device) = store.selected_caps().map(|c| c.identity.bdf.clone()) else {
            return false;
        };
        store.request(
            RUN,
            "sim-scenario",
            json!(ScenarioParams { device, scenario }),
            true,
        )
    }

    fn inject_amd(&mut self, store: &mut Store, label: &str, fault: SimFault) -> bool {
        if !Self::can_inject_amd(store) || store.pending(AMD_INJECT) {
            return false;
        }
        let sent = store.request(
            AMD_INJECT,
            "sim-inject",
            json!(InjectParams {
                device: Self::amd_bdf(),
                fault,
            }),
            true,
        );
        if sent {
            self.amd_last_action = Some(label.to_owned());
            self.amd_epoch = Some(store.connection_epoch());
        }
        sent
    }

    fn run_amd_scenario(&mut self, store: &mut Store, scenario: AmdSimScenario) -> bool {
        let name = AMD_SCENES
            .iter()
            .find(|(preset, _, _)| *preset == scenario)
            .map_or("AMD scenario", |(_, name, _)| *name);
        self.inject_amd(store, name, SimFault::AmdScenario { scenario })
    }

    pub fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        if !store.sim_mode() {
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt("simulator.scroll")
            .show(ui, |ui| {
                egui::CollapsingHeader::new("Simulator scenarios")
                    .default_open(true)
                    .show(ui, |ui| Self::scenarios(ui, store));
                ui.add_space(8.0);
                egui::CollapsingHeader::new("AMD simulator (0000:7e:00.0)")
                    .default_open(true)
                    .show(ui, |ui| self.amd_scenarios(ui, store));
            });
    }

    fn scenarios(ui: &mut Ui, store: &mut Store) {
        let Some(device) = store.selected_caps().map(|c| c.identity.bdf.clone()) else {
            ui.label("Select a simulated GPU to view its scenarios.");
            return;
        };
        ui.label(format!(
            "Simulated device · {device} · shared virtual clock"
        ));
        let writable = store.can_write();
        if !writable {
            ui.weak("This session can observe simulated devices. Running a scenario requires write access.");
        }
        if store.pending(RUN) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Running scenario on the daemon…");
            });
        } else if let Some(reply) = store.reply(RUN) {
            if let Some(error) = reply.pointer("/error/message").and_then(|v| v.as_str()) {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else {
                match serde_json::from_value::<ScenarioResult>(reply.clone()) {
                    Ok(result) if result.device == device => {
                        if let Some((_, name, _)) = SCENES.iter().find(|s| s.0 == result.scenario) {
                            ui.strong(format!(
                                "{name} · {} steps executed on {}",
                                result.applied_steps, result.device
                            ));
                        }
                    }
                    _ => {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            "The daemon returned an unexpected scenario result.",
                        );
                    }
                }
            }
        }
        for (scenario, name, detail) in SCENES {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        writable && !store.pending(RUN),
                        egui::Button::new(format!("Run {}", name.to_lowercase())),
                    )
                    .clicked()
                {
                    Self::run(store, scenario);
                }
                ui.label(detail);
            });
        }
    }

    fn amd_scenarios(&mut self, ui: &mut Ui, store: &mut Store) {
        let epoch = store.connection_epoch();
        if self.amd_epoch != Some(epoch) {
            self.amd_epoch = Some(epoch);
            self.amd_last_action = None;
        }
        ui.label(format!(
            "Simulated AMD device · {AMD_SIM_BDF} · independent of NVML selection"
        ));
        let writable = Self::can_inject_amd(store);
        if !writable {
            ui.weak(
                "This session is read-only. Injecting AMD simulator scenarios or faults requires Administrator write access without --readonly.",
            );
        }
        if store.pending(AMD_INJECT) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Injecting AMD simulator action on the daemon…");
            });
        } else if let Some(reply) = store.reply(AMD_INJECT) {
            if let Some(error) = reply.pointer("/error/message").and_then(|v| v.as_str()) {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else if reply.get("injected").and_then(|v| v.as_bool()) == Some(true) {
                let action = self
                    .amd_last_action
                    .as_deref()
                    .unwrap_or("AMD simulator action");
                match (
                    reply.get("bus_epoch").and_then(|v| v.as_u64()),
                    reply.get("now_ns").and_then(|v| v.as_u64()),
                ) {
                    (Some(bus_epoch), Some(now_ns)) => {
                        ui.strong(format!(
                            "{action} · injected on {AMD_SIM_BDF} · bus epoch {bus_epoch} · clock {now_ns} ns"
                        ));
                    }
                    _ => {
                        ui.strong(format!("{action} · injected on {AMD_SIM_BDF}"));
                    }
                }
            } else {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    "The daemon returned an unexpected AMD simulator result.",
                );
            }
        }
        for (scenario, name, detail) in AMD_SCENES {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        writable && !store.pending(AMD_INJECT),
                        egui::Button::new(name),
                    )
                    .clicked()
                {
                    self.run_amd_scenario(store, scenario);
                }
                ui.label(detail);
            });
        }
        ui.separator();
        ui.strong("Quick faults");
        ui.horizontal_wrapped(|ui| {
            ui.label("Edge temp");
            ui.add(
                DragValue::new(&mut self.amd_temp_c)
                    .range(AMD_MIN_TEMP_C..=AMD_MAX_TEMP_C)
                    .suffix(" °C"),
            );
            if ui
                .add_enabled(
                    writable && !store.pending(AMD_INJECT),
                    egui::Button::new("Temperature"),
                )
                .on_hover_text("Inject a synthetic AMD edge temperature reading")
                .clicked()
            {
                let temp = self.amd_temp_c.clamp(AMD_MIN_TEMP_C, AMD_MAX_TEMP_C);
                self.amd_temp_c = temp;
                self.inject_amd(
                    store,
                    &format!("Temperature ({temp} °C)"),
                    SimFault::Temperature { c: temp },
                );
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Stale metric");
            ComboBox::from_id_salt("sim.amd.stale_metric")
                .selected_text(self.amd_stale_metric.label())
                .show_ui(ui, |ui| {
                    for metric in AmdStaleMetric::ALL {
                        ui.selectable_value(&mut self.amd_stale_metric, metric, metric.label());
                    }
                });
            if ui
                .add_enabled(
                    writable && !store.pending(AMD_INJECT),
                    egui::Button::new("Stale"),
                )
                .on_hover_text("Mark the selected AMD simulator metric stale")
                .clicked()
            {
                let label = format!("Stale ({})", self.amd_stale_metric.label());
                self.inject_amd(
                    store,
                    &label,
                    SimFault::Stale {
                        metric: self.amd_stale_metric.wire().to_owned(),
                    },
                );
            }
            if ui
                .add_enabled(
                    writable && !store.pending(AMD_INJECT),
                    egui::Button::new("Clear faults"),
                )
                .on_hover_text("Clear injected AMD simulator faults and restore defaults")
                .clicked()
            {
                self.inject_amd(store, "Clear faults", SimFault::ClearFaults);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect};
    use isg_protocol::{DeviceCaps, DeviceIdentity, EffectiveRole, WhoAmI};
    use std::time::Instant;

    fn selected(store: &mut Store) {
        let bdf = "0000:01:00.0".parse::<isg_protocol::PciBdf>().unwrap();
        store.devices.push(DeviceCaps {
            identity: DeviceIdentity {
                bdf: bdf.clone(),
                uuid: "GPU-scene-test".into(),
                name: "Test GPU".into(),
                generation: 1,
            },
            driver: "test".into(),
            offsets: vec![],
            power: None,
            locked_clocks: None,
            fans: vec![],
            temperature_limit_c: None,
            locked_clock_step_mhz: None,
            locked_clock_readback: false,
            capabilities: Default::default(),
        });
        store.select(&bdf);
    }

    fn frame(
        ctx: &egui::Context,
        panel: &mut SimPanel,
        store: &mut Store,
        events: Vec<Event>,
    ) -> FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(960.0, 1800.0))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| panel.show(ui, store));
            },
        )
    }

    fn painted_texts(out: &FullOutput) -> Vec<&str> {
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if s.clip_rect.intersects(t.visual_bounding_rect()) => {
                    Some(t.galley.text())
                }
                _ => None,
            })
            .collect()
    }

    fn label_center(out: &FullOutput, name: &str) -> Option<Pos2> {
        out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == name => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
    }

    fn click_label(ctx: &egui::Context, panel: &mut SimPanel, store: &mut Store, name: &str) {
        let _ = frame(ctx, panel, store, vec![]);
        let out = frame(ctx, panel, store, vec![]);
        let at =
            label_center(&out, name).unwrap_or_else(|| panic!("missing clickable label {name:?}"));
        let press = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let _ = frame(
            ctx,
            panel,
            store,
            vec![Event::PointerMoved(at), press(true)],
        );
        let _ = frame(ctx, panel, store, vec![press(false)]);
    }

    #[test]
    fn drawer_uses_all_six_protocol_scenarios() {
        let names: Vec<_> = SCENES.iter().map(|(scene, _, _)| json!(scene)).collect();
        assert_eq!(
            names,
            [
                "thermal-cycle",
                "pin-imbalance",
                "stale-telemetry",
                "watchdog-timeout",
                "external-fan",
                "driver-mix"
            ]
        );
    }

    #[test]
    fn amd_drawer_uses_all_six_protocol_scenarios() {
        let names: Vec<_> = AMD_SCENES
            .iter()
            .map(|(scene, _, _)| json!(scene))
            .collect();
        assert_eq!(
            names,
            [
                "overdrive_clamp",
                "read_unsupported",
                "write_unsupported",
                "device_loss",
                "generation_change",
                "reset"
            ]
        );
    }

    #[test]
    fn hardware_readonly_and_unverified_sessions_cannot_run() {
        for (readonly, identity) in [
            (false, None),
            (
                false,
                Some(WhoAmI {
                    sim_mode: false,
                    effective_role: EffectiveRole::Administrator,
                    can_write: true,
                }),
            ),
            (
                false,
                Some(WhoAmI {
                    sim_mode: true,
                    effective_role: EffectiveRole::Monitor,
                    can_write: false,
                }),
            ),
            (
                true,
                Some(WhoAmI {
                    sim_mode: true,
                    effective_role: EffectiveRole::Administrator,
                    can_write: true,
                }),
            ),
        ] {
            let mut store = Store::new(readonly);
            store.online(1, identity.ok_or_else(|| "unverified peer".into()));
            selected(&mut store);
            assert!(!SimPanel::run(&mut store, SimScenario::PinImbalance));
            assert!(!store.pending(RUN));
        }
    }

    #[test]
    fn each_scene_dispatches_an_authenticated_device_scoped_rpc_once() {
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                sim_mode: true,
                effective_role: EffectiveRole::Administrator,
                can_write: true,
            }),
        );
        selected(&mut store);
        for (scene, _, _) in SCENES {
            assert!(SimPanel::run(&mut store, scene));
            assert!(!SimPanel::run(&mut store, scene));
            let request = store.next_call(Instant::now()).unwrap();
            assert_eq!(request.call.method, "sim-scenario");
            assert_eq!(
                request.call.params,
                json!({"device":store.selected, "scenario":scene})
            );
            assert!(request.call.write);
            store.complete(
                request,
                Ok(json!({"device":store.selected, "scenario":scene, "applied_steps":1})),
                Instant::now(),
            );
        }
    }

    #[test]
    fn drawer_visibility_follows_the_current_daemon_handshake() {
        let ctx = egui::Context::default();
        let mut store = Store::new(false);
        let mut panel = SimPanel::default();
        let mut render = |store: &mut Store| {
            ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| panel.show(ui, store));
            }).shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "Simulator scenarios"))
        };
        assert!(!render(&mut store));
        let mut monitor = WhoAmI {
            can_write: false,
            sim_mode: false,
            effective_role: EffectiveRole::Monitor,
        };
        store.online(1, Ok(monitor.clone()));
        assert!(!render(&mut store));
        monitor.sim_mode = true;
        store.online(2, Ok(monitor));
        assert!(render(&mut store));
        store.offline(2, "disconnected".into());
        assert!(!render(&mut store));
    }

    #[test]
    fn amd_simulator_dispatches_scenarios_and_quick_faults_without_nvml_gpu_selected() {
        let ctx = egui::Context::default();
        let mut panel = SimPanel::default();
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                sim_mode: true,
                effective_role: EffectiveRole::Administrator,
                can_write: true,
            }),
        );
        // No NVML GPU selected: simulates AMD-only `isgd --sim`.
        assert!(store.selected_caps().is_none());

        let _ = frame(&ctx, &mut panel, &mut store, vec![]);
        let out = frame(&ctx, &mut panel, &mut store, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.contains(&"Simulator scenarios"));
        assert!(texts.contains(&"Select a simulated GPU to view its scenarios."));
        assert!(texts.contains(&"AMD simulator (0000:7e:00.0)"));
        assert!(texts.contains(&"Quick faults"));

        for (scenario, name, _) in AMD_SCENES {
            click_label(&ctx, &mut panel, &mut store, name);
            assert!(store.pending(AMD_INJECT), "scenario {name} did not queue");
            assert!(!panel.run_amd_scenario(&mut store, scenario));
            let request = store.next_call(Instant::now()).unwrap();
            assert_eq!(request.call.key, AMD_INJECT);
            assert_eq!(request.call.method, "sim-inject");
            assert!(request.call.write);
            assert_eq!(
                request.call.params,
                json!({
                    "device": AMD_SIM_BDF,
                    "fault": { "kind": "amd_scenario", "scenario": scenario },
                })
            );
            store.complete(
                request,
                Ok(json!({"injected": true, "now_ns": 500, "bus_epoch": 2})),
                Instant::now(),
            );
            let _ = frame(&ctx, &mut panel, &mut store, vec![]);
            let out = frame(&ctx, &mut panel, &mut store, vec![]);
            let expected =
                format!("{name} · injected on {AMD_SIM_BDF} · bus epoch 2 · clock 500 ns");
            assert!(
                painted_texts(&out).contains(&expected.as_str()),
                "missing confirmation {expected:?}"
            );
        }

        // Quick faults: Temperature, Stale, Clear faults.
        click_label(&ctx, &mut panel, &mut store, "Temperature");
        let temp_req = store.next_call(Instant::now()).unwrap();
        assert_eq!(temp_req.call.method, "sim-inject");
        assert_eq!(
            temp_req.call.params,
            json!({
                "device": AMD_SIM_BDF,
                "fault": { "kind": "temperature", "c": DEFAULT_AMD_TEMP_C },
            })
        );
        store.complete(
            temp_req,
            Ok(json!({"injected": true, "now_ns": 600, "bus_epoch": 2})),
            Instant::now(),
        );

        click_label(&ctx, &mut panel, &mut store, "Stale");
        let stale_req = store.next_call(Instant::now()).unwrap();
        assert_eq!(stale_req.call.method, "sim-inject");
        assert_eq!(
            stale_req.call.params,
            json!({
                "device": AMD_SIM_BDF,
                "fault": { "kind": "stale", "metric": "temperature" },
            })
        );
        store.complete(
            stale_req,
            Ok(json!({"injected": true, "now_ns": 700, "bus_epoch": 2})),
            Instant::now(),
        );

        click_label(&ctx, &mut panel, &mut store, "Clear faults");
        let clear_req = store.next_call(Instant::now()).unwrap();
        assert_eq!(clear_req.call.method, "sim-inject");
        assert_eq!(
            clear_req.call.params,
            json!({
                "device": AMD_SIM_BDF,
                "fault": { "kind": "clear_faults" },
            })
        );
        store.complete(
            clear_req,
            Ok(json!({"injected": true, "now_ns": 800, "bus_epoch": 2})),
            Instant::now(),
        );
    }

    #[test]
    fn amd_simulator_guards_non_admin_readonly_hardware_and_unverified_sessions() {
        // Unconnected epoch == 0 cannot inject.
        let mut disconnected = Store::new(false);
        let mut panel = SimPanel::default();
        assert!(!panel.run_amd_scenario(&mut disconnected, AmdSimScenario::Reset));
        assert!(!disconnected.pending(AMD_INJECT));

        for (readonly, identity, expect_visible) in [
            (false, None, false),
            (
                false,
                Some(WhoAmI {
                    sim_mode: false,
                    effective_role: EffectiveRole::Administrator,
                    can_write: true,
                }),
                false,
            ),
            (
                false,
                Some(WhoAmI {
                    sim_mode: true,
                    effective_role: EffectiveRole::Monitor,
                    can_write: false,
                }),
                true,
            ),
            (
                true,
                Some(WhoAmI {
                    sim_mode: true,
                    effective_role: EffectiveRole::Administrator,
                    can_write: true,
                }),
                true,
            ),
        ] {
            let ctx = egui::Context::default();
            let mut panel = SimPanel::default();
            let mut store = Store::new(readonly);
            store.online(1, identity.ok_or_else(|| "unverified peer".into()));
            assert!(!panel.run_amd_scenario(&mut store, AmdSimScenario::OverdriveClamp));
            assert!(!panel.inject_amd(&mut store, "Clear faults", SimFault::ClearFaults));
            assert!(!store.pending(AMD_INJECT));

            let _ = frame(&ctx, &mut panel, &mut store, vec![]);
            let out = frame(&ctx, &mut panel, &mut store, vec![]);
            let texts = painted_texts(&out);
            assert_eq!(
                texts.contains(&"AMD simulator (0000:7e:00.0)"),
                expect_visible
            );
            if expect_visible {
                assert!(texts.contains(
                    &"This session is read-only. Injecting AMD simulator scenarios or faults requires Administrator write access without --readonly."
                ));
                click_label(&ctx, &mut panel, &mut store, "OverDrive clamp");
                click_label(&ctx, &mut panel, &mut store, "Clear faults");
                assert!(!store.pending(AMD_INJECT));
            }
        }
    }
}
