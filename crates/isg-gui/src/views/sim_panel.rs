use crate::state::Store;
use egui::Ui;
use isg_protocol::{ScenarioParams, ScenarioResult, SimScenario};
use serde_json::json;

const RUN: &str = "simulator.scenario";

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

#[derive(Default)]
pub struct SimPanel {}

impl SimPanel {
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
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
