use egui::{
    CentralPanel, Context, DroppedFile, Event, FullOutput, Key, Modifiers, PointerButton, Pos2,
    RawInput, Rect,
};
use isg_gui::{
    state::Store,
    views::{
        accept::AcceptPanel, amd_tuning::AmdTuningPanel, dashboard::Dashboard,
        fan_curve::FanEditor, profiles::Profiles, replay::Replay, sim_panel::SimPanel,
        vf_curve::VfEditor,
    },
    widgets::status_bar,
};
use isg_protocol::{
    AcceptanceMode, AcceptanceProfile, AcceptanceReport, AcceptanceStep, DeviceCaps,
    DeviceIdentity, DeviceStatus, EffectiveRole, RecordingEvent, RecordingLine, Sample,
    SampleStatus, Setting, StepOutcome, StreamKey, TelemetryFrame, TimeBasis, WhoAmI,
    RECORDING_VERSION_V2,
};

fn device(bdf: &str, uuid: &str) -> DeviceCaps {
    DeviceCaps {
        identity: DeviceIdentity {
            bdf: bdf.parse().unwrap(),
            uuid: uuid.to_owned(),
            name: "Test GPU".into(),
            generation: 1,
        },
        driver: "fixture".into(),
        offsets: vec![],
        power: None,
        locked_clocks: None,
        fans: vec![],
        temperature_limit_c: None,
        locked_clock_step_mhz: None,
        locked_clock_readback: false,
        capabilities: Default::default(),
    }
}

fn editor_frame(ctx: &Context, editor: &mut VfEditor, store: &mut Store) -> FullOutput {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1200.0, 1000.0),
        )),
        ..Default::default()
    };
    ctx.run(input, |ctx| {
        CentralPanel::default().show(ctx, |ui| {
            status_bar(ui, store);
            editor.show(ui, store);
        });
    })
}

fn displays(frame: &FullOutput, needle: &str) -> bool {
    frame.shapes.iter().any(|s| match &s.shape {
        egui::Shape::Text(t) => t.galley.text().contains(needle),
        _ => false,
    })
}

#[test]
fn disconnected_desktop_starts_without_write_authority() {
    let mut store = Store::new(false);
    assert!(!store.can_write());
    assert!(!store.sim_mode());
    assert!(!store.request("apply", "apply", serde_json::json!({}), true));
}

#[test]
fn visible_vf_draft_tracks_the_selected_gpu_and_replacement_identity() {
    let ctx = Context::default();
    let mut editor = VfEditor::default();
    let mut store = Store::new(true);
    let a = device("0000:21:00.0", "GPU-A");
    let b = device("0000:42:00.0", "GPU-B");
    store.connected = true;
    store.devices = vec![a.clone(), b.clone()];
    store.select(&a.identity.bdf);
    editor.toggle_lock(&mut store);
    let _ = editor_frame(&ctx, &mut editor, &mut store);
    let frame = editor_frame(&ctx, &mut editor, &mut store);
    assert!(displays(&frame, a.identity.bdf.as_str()));
    assert!(displays(&frame, "Locked target · point"));
    assert!(displays(&frame, "Read-only session"));
    assert!(store.dirty("vf"));

    store.select(&b.identity.bdf);
    let frame = editor_frame(&ctx, &mut editor, &mut store);
    assert!(displays(&frame, b.identity.bdf.as_str()));
    assert!(!displays(&frame, "Locked target · point"));
    assert!(!store.dirty("vf"));

    store.select(&a.identity.bdf);
    assert!(displays(
        &editor_frame(&ctx, &mut editor, &mut store),
        "Locked target · point"
    ));
    store.devices[0].identity.uuid = "GPU-C".into();
    let frame = editor_frame(&ctx, &mut editor, &mut store);
    assert!(displays(&frame, "Synthetic template · 256 points"));
    assert!(!displays(&frame, "Locked target · point"));
    assert!(!store.dirty("vf"));
}

#[test]
fn unverified_role_fields_cannot_authorize_editor_actions() {
    let mut store = Store::new(false);
    store.connected = true;
    // A visible cached snapshot has no authenticated transport session.
    store.identity = Some(WhoAmI {
        effective_role: EffectiveRole::Administrator,
        can_write: true,
        sim_mode: true,
    });
    store.devices.push(device("0000:21:00.0", "GPU-A"));
    let bdf = store.devices[0].identity.bdf.clone();
    store.select(&bdf);
    let mut vf = VfEditor::default();
    vf.toggle_lock(&mut store);
    vf.apply(&mut store);
    FanEditor::default().apply(&mut store);
    let mut dashboard = Dashboard::default();
    dashboard.apply(&mut store);
    dashboard.confirm(&mut store);
    dashboard.reset(&mut store);
    assert!(store.dirty("vf"));
    assert!(!Dashboard::can_confirm(&store));
    assert!(!store.can_write());
    for method in ["reset", "safeguard-ack"] {
        assert!(!store.request(method, method, serde_json::json!({"device": bdf}), false));
        assert!(!store.pending(method));
    }
}

fn panel_frame(
    ctx: &Context,
    events: Vec<Event>,
    mut draw: impl FnMut(&mut egui::Ui),
) -> FullOutput {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 1000.0))),
        events,
        ..Default::default()
    };
    ctx.run(input, |ctx| {
        CentralPanel::default().show(ctx, |ui| draw(ui));
    })
}

fn label_center(frame: &FullOutput, label: &str) -> Option<Pos2> {
    frame.shapes.iter().find_map(|shape| match &shape.shape {
        egui::Shape::Text(text) if text.galley.text() == label => {
            Some(text.pos + 0.5 * text.galley.size())
        }
        _ => None,
    })
}

fn click_label(
    ctx: &Context,
    frame: &FullOutput,
    label: &str,
    mut draw: impl FnMut(&mut egui::Ui),
) -> FullOutput {
    let pos = label_center(frame, label).unwrap_or_else(|| panic!("missing label {label:?}"));
    for pressed in [true, false] {
        let _ = panel_frame(
            ctx,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
            &mut draw,
        );
    }
    panel_frame(ctx, vec![], draw)
}

#[test]
fn amd_tuning_panel_isolates_disconnected_and_unverified_sessions() {
    let ctx = Context::default();
    let mut panel = AmdTuningPanel::default();
    let mut readonly = Store::new(true);
    let frame = panel_frame(&ctx, vec![], |ui| panel.show(ui, &mut readonly));
    assert!(displays(&frame, "AMD OverDrive tuning"));
    assert!(!readonly.can_write());
    panel.hidden(&mut readonly);
    panel.hidden(&mut readonly);

    let mut spoofed = Store::new(false);
    spoofed.connected = true;
    spoofed.identity = Some(WhoAmI {
        effective_role: EffectiveRole::Administrator,
        can_write: true,
        sim_mode: true,
    });
    let frame = panel_frame(&ctx, vec![], |ui| panel.show(ui, &mut spoofed));
    assert!(displays(&frame, "AMD OverDrive tuning"));
    assert!(!spoofed.can_write());
    assert!(!spoofed.sim_mode());
    panel.hidden(&mut spoofed);
}

#[test]
fn vf_editor_mode_switch_preserves_scalar_default_and_isolates_exact_mode() {
    let ctx = Context::default();
    let mut editor = VfEditor::default();
    let mut store = Store::new(true);
    let a = device("0000:21:00.0", "GPU-A");
    store.connected = true;
    store.devices = vec![a.clone()];
    store.select(&a.identity.bdf);

    let frame = editor_frame(&ctx, &mut editor, &mut store);
    assert!(displays(&frame, "Scalar planner (v0.3)"));
    assert!(displays(&frame, "Exact V/F table (v0.4)"));
    assert!(displays(&frame, "Synthetic template · 256 points"));
    assert!(displays(&frame, "Measured V/F table unavailable"));
    assert!(displays(&frame, "Start watchdog trial"));

    let exact_frame = click_label(&ctx, &frame, "Exact V/F table (v0.4)", |ui| {
        status_bar(ui, &mut store);
        editor.show(ui, &mut store);
    });
    assert!(!displays(&exact_frame, "Synthetic template · 256 points"));
    assert!(displays(
        &exact_frame,
        "Waiting for a verified daemon identity.",
    ));
    editor.toggle_lock(&mut store);
    editor.apply(&mut store);
    assert!(!store.dirty("vf"));
    assert!(!store.pending("vf-apply"));
    editor.hidden(&mut store);

    let scalar_frame = click_label(&ctx, &exact_frame, "Scalar planner (v0.3)", |ui| {
        status_bar(ui, &mut store);
        editor.show(ui, &mut store);
    });
    assert!(displays(&scalar_frame, "Synthetic template · 256 points"));
    editor.toggle_lock(&mut store);
    let locked_frame = editor_frame(&ctx, &mut editor, &mut store);
    assert!(store.dirty("vf"));
    assert!(displays(&locked_frame, "Locked target · point"));
}

#[test]
fn acceptance_panel_renders_offline_report_and_guards_unverified_writes() {
    let ctx = Context::default();
    let mut panel = AcceptPanel::default();
    let mut disconnected = Store::new(true);
    let frame = panel_frame(&ctx, vec![], |ui| panel.show(ui, &mut disconnected));
    assert!(displays(&frame, "GPU acceptance"));
    assert!(displays(&frame, "Run acceptance"));
    assert!(displays(&frame, "Load JSON"));
    assert!(displays(&frame, "Read-only (v04_readonly)"));
    assert!(displays(&frame, "AMD v0.4 (amd_v04)"));
    assert!(displays(&frame, "NVIDIA 6-step"));
    assert!(displays(&frame, "No acceptance report loaded yet."));
    // Run button is disabled while disconnected and queues no RPCs.
    let _ = click_label(&ctx, &frame, "Run acceptance", |ui| {
        panel.show(ui, &mut disconnected);
    });
    assert!(!disconnected.pending("accept.rpc"));

    // Offline summary import works without a daemon connection.
    let dir = tempfile::tempdir().unwrap();
    let report_path = dir.path().join("accept-readonly.json");
    let report = AcceptanceReport {
        version: 1,
        mode: AcceptanceMode::Hardware,
        profile: Some(AcceptanceProfile::V04Readonly),
        reversible_trial_secs: 0,
        passed: true,
        steps: vec![
            AcceptanceStep {
                step: "gpu_inventory".into(),
                outcome: StepOutcome::Passed,
                reason: "amd_gpu_bound".into(),
            },
            AcceptanceStep {
                step: "amd_tuning_read".into(),
                outcome: StepOutcome::Passed,
                reason: "amd_tuning_verified".into(),
            },
        ],
    };
    std::fs::write(&report_path, serde_json::to_vec(&report).unwrap()).unwrap();
    let _ = ctx.run(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 1000.0))),
            dropped_files: vec![DroppedFile {
                path: Some(report_path),
                ..Default::default()
            }],
            ..Default::default()
        },
        |ctx| {
            CentralPanel::default().show(ctx, |ui| panel.show(ui, &mut disconnected));
        },
    );
    let loaded = panel_frame(&ctx, vec![], |ui| panel.show(ui, &mut disconnected));
    assert!(displays(&loaded, "PASSED"));
    assert!(displays(&loaded, "gpu_inventory"));
    assert!(displays(&loaded, "amd_tuning_read"));
    assert!(displays(&loaded, "amd_gpu_bound"));
    assert!(displays(&loaded, "amd_tuning_verified"));
    assert!(!displays(&loaded, "0000:"));
    assert!(!displays(&loaded, "GPU-"));
    panel.hidden(&mut disconnected);

    // An unverified cached identity cannot authorize write workflows.
    let mut spoofed = Store::new(false);
    spoofed.connected = true;
    spoofed.identity = Some(WhoAmI {
        effective_role: EffectiveRole::Administrator,
        can_write: true,
        sim_mode: true,
    });
    let frame = panel_frame(&ctx, vec![], |ui| panel.show(ui, &mut spoofed));
    let amd_frame = click_label(&ctx, &frame, "AMD v0.4 (amd_v04)", |ui| {
        panel.show(ui, &mut spoofed);
    });
    assert!(displays(
        &amd_frame,
        "Write steps require an Administrator session without --readonly",
    ));
    assert!(!spoofed.can_write());
    panel.hidden(&mut spoofed);
}

#[test]
fn vf_exact_mode_blocks_ctrl_r_and_scalar_mode_keeps_ctrl_r() {
    let ctx = Context::default();
    let mut editor = VfEditor::default();
    let mut store = Store::new(true);
    let a = device("0000:21:00.0", "GPU-A");
    store.connected = true;
    store.devices = vec![a.clone()];
    store.select(&a.identity.bdf);

    assert!(!editor.is_exact_mode());
    let frame = editor_frame(&ctx, &mut editor, &mut store);
    assert!(!editor.is_exact_mode());

    let exact_frame = click_label(&ctx, &frame, "Exact V/F table (v0.4)", |ui| {
        status_bar(ui, &mut store);
        editor.show(ui, &mut store);
    });
    assert!(editor.is_exact_mode());

    // Simulate Ctrl+R while Exact V/F mode is active; the shell guard must not treat it as
    // a scalar shortcut, and legacy VfEditor lock/apply helpers must remain no-ops.
    let ctrl_r = Event::Key {
        key: Key::R,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::CTRL,
    };
    let _ = panel_frame(&ctx, vec![ctrl_r], |ui| {
        status_bar(ui, &mut store);
        editor.show(ui, &mut store);
    });
    assert!(editor.is_exact_mode());
    editor.toggle_lock(&mut store);
    editor.apply(&mut store);
    assert!(!store.dirty("vf"));
    assert!(!store.pending("vf-apply"));
    assert!(!store.pending("dashboard.transaction"));

    // Switching back to Scalar restores the default shortcut-eligible mode.
    let _ = click_label(&ctx, &exact_frame, "Scalar planner (v0.3)", |ui| {
        status_bar(ui, &mut store);
        editor.show(ui, &mut store);
    });
    assert!(!editor.is_exact_mode());
    editor.toggle_lock(&mut store);
    assert!(store.dirty("vf"));
}

#[test]
fn profiles_dirty_flag_tracks_staged_and_discarded_drafts() {
    let ctx = Context::default();
    let mut profiles = Profiles::default();
    let mut store = Store::new(true);
    let gpu = device("0000:21:00.0", "GPU-PROFILES");
    store.connected = true;
    store.devices = vec![gpu.clone()];
    store.select(&gpu.identity.bdf);
    store.status = Some(DeviceStatus {
        identity: gpu.identity.clone(),
        settings: vec![Setting::PowerLimit { mw: 220_000 }],
        pending_transaction: None,
        maintenance: false,
        diagnostics: vec![],
    });

    let frame = panel_frame(&ctx, vec![], |ui| profiles.show(ui, &mut store));
    assert!(!store.dirty("profiles"));

    // Click the "Slot name" TextEdit immediately to the right of its label and type a slot name.
    let slot_label = frame
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == "Slot name" => {
                Some(text.visual_bounding_rect())
            }
            _ => None,
        })
        .expect("missing Slot name label");
    let edit_pos = Pos2::new(slot_label.max.x + 28.0, slot_label.center().y);
    for pressed in [true, false] {
        let _ = panel_frame(
            &ctx,
            vec![
                Event::PointerMoved(edit_pos),
                Event::PointerButton {
                    pos: edit_pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
            |ui| profiles.show(ui, &mut store),
        );
    }
    let named = panel_frame(&ctx, vec![Event::Text("daily".into())], |ui| {
        profiles.show(ui, &mut store);
    });
    let staged = click_label(&ctx, &named, "Capture current settings", |ui| {
        profiles.show(ui, &mut store);
    });
    assert!(store.dirty("profiles"));
    assert!(displays(&staged, "daily · draft"));

    let _ = click_label(&ctx, &staged, "Discard draft", |ui| {
        profiles.show(ui, &mut store);
    });
    assert!(!store.dirty("profiles"));
}

#[test]
fn sim_panel_hides_amd_simulator_controls_without_verified_sim_session() {
    let ctx = Context::default();
    let mut panel = SimPanel::default();

    let mut disconnected = Store::new(false);
    let frame = panel_frame(&ctx, vec![], |ui| panel.show(ui, &mut disconnected));
    assert!(!displays(&frame, "AMD simulator (0000:7e:00.0)"));
    assert!(!displays(&frame, "OverDrive clamp"));

    let mut spoofed = Store::new(false);
    spoofed.connected = true;
    spoofed.identity = Some(WhoAmI {
        effective_role: EffectiveRole::Administrator,
        can_write: true,
        sim_mode: true,
    });
    let frame = panel_frame(&ctx, vec![], |ui| panel.show(ui, &mut spoofed));
    assert!(!displays(&frame, "AMD simulator (0000:7e:00.0)"));
    assert!(!displays(&frame, "OverDrive clamp"));
}

#[test]
fn replay_hides_live_recording_when_offline_and_reports_loaded_v2_smoke_state() {
    let ctx = Context::default();
    let mut replay = Replay::default();
    assert_eq!(replay.smoke_state(), (None, String::new()));

    // Offline --replay mode passes store = None: live recording controls must not render.
    let offline = panel_frame(&ctx, vec![], |ui| replay.show(ui, None));
    assert!(displays(&offline, "Offline replay"));
    assert!(!displays(&offline, "Live recording"));
    assert!(!displays(&offline, "Start recording"));
    assert!(!displays(&offline, "v2 (GPU observations + stress)"));

    // Disconnected store also hides live recording controls.
    let mut disconnected = Store::new(true);
    let disc_frame = panel_frame(&ctx, vec![], |ui| replay.show(ui, Some(&mut disconnected)));
    assert!(displays(&disc_frame, "Offline replay"));
    assert!(!displays(&disc_frame, "Live recording"));

    // Opening a valid v2 JSONL updates smoke_state() to (Some(2), "").
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture-v2.jsonl");
    let line = RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 1_000_000_000,
        event: RecordingEvent::GpuObservations {
            observations: Box::new(isg_protocol::GpuObservations {
                simulated: true,
                devices: vec![],
            }),
        },
    };
    let mut bytes = serde_json::to_vec(&line).unwrap();
    bytes.push(b'\n');
    std::fs::write(&path, bytes).unwrap();
    replay.open_file(path, &ctx);
    let started = std::time::Instant::now();
    let loaded_frame = loop {
        let frame = panel_frame(&ctx, vec![], |ui| replay.show(ui, None));
        if replay.smoke_state().0 == Some(RECORDING_VERSION_V2) {
            break frame;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "v2 recording did not finish loading: {:?}",
            replay.smoke_state()
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!(replay.smoke_state(), (Some(2), String::new()));
    assert!(displays(
        &loaded_frame,
        "Version 2 recording · GPU observations and standalone stress included",
    ));
}

#[test]
fn telemetry_classifies_all_nine_clock_reason_streams_into_throttling() {
    let ctx = Context::default();
    let mut dashboard = Dashboard::default();
    let mut store = Store::new(true);
    let gpu = device("0000:21:00.0", "GPU-CLOCK-REASONS");
    store.connected = true;
    store.devices = vec![gpu.clone()];
    store.select(&gpu.identity.bdf);

    let reasons = [
        "clock_reason_gpu_idle",
        "clock_reason_applications_clocks_setting",
        "clock_reason_software_power_cap",
        "clock_reason_sync_boost",
        "clock_reason_hardware_slowdown",
        "clock_reason_software_thermal_slowdown",
        "clock_reason_hardware_thermal_slowdown",
        "clock_reason_hardware_power_brake",
        "clock_reason_display_clock_setting",
    ];
    let samples = reasons
        .iter()
        .enumerate()
        .map(|(i, metric)| Sample {
            key: StreamKey {
                provider: "sim.nvml".into(),
                device_id: gpu.identity.uuid.clone(),
                channel_id: "gpu".into(),
                metric: (*metric).into(),
                unit: "bool".into(),
            },
            bus_epoch: 1,
            provider_epoch: "session-1".into(),
            sample_seq: Some(i as u64 + 1),
            value: Some(if *metric == "clock_reason_software_power_cap" {
                1.0
            } else {
                0.0
            }),
            collected_at_mono_ns: Some(1_000_000_000),
            time_basis: TimeBasis::DirectRead,
            last_attempt_mono_ns: Some(1_000_000_000),
            last_status: SampleStatus::Ok,
            ttl_ns: 10_000_000_000,
            stale: false,
        })
        .collect();
    store.telemetry = Some(TelemetryFrame {
        bus_epoch: 1,
        frame_seq: 1,
        published_at_mono_ns: 1_000_000_000,
        samples,
    });

    let draw_tall = |events: Vec<Event>, dashboard: &mut Dashboard, store: &mut Store| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 2400.0))),
            events,
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            CentralPanel::default().show(ctx, |ui| dashboard.show(ui, store));
        })
    };
    let click_tab =
        |frame: &FullOutput, label: &str, dashboard: &mut Dashboard, store: &mut Store| {
            let pos = label_center(frame, label).unwrap_or_else(|| panic!("missing tab {label:?}"));
            for pressed in [true, false] {
                let _ = draw_tall(
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                    dashboard,
                    store,
                );
            }
            draw_tall(vec![], dashboard, store)
        };

    // Default "Clocks" tab must not show any clock_reason_* metrics.
    let clocks = draw_tall(vec![], &mut dashboard, &mut store);
    for metric in reasons {
        let label = metric.replace('_', " ");
        assert!(
            !displays(&clocks, &label),
            "unexpected clock reason in Clocks tab: {metric}"
        );
    }

    // "Power" tab must not capture software_power_cap or hardware_power_brake.
    let power = click_tab(&clocks, "Power", &mut dashboard, &mut store);
    assert!(!displays(&power, "clock reason software power cap"));
    assert!(!displays(&power, "clock reason hardware power brake"));

    // "Throttling" tab must contain all 9 clock_reason_* streams.
    let throttling = click_tab(&power, "Throttling", &mut dashboard, &mut store);
    for metric in reasons {
        let label = metric.replace('_', " ");
        assert!(
            displays(&throttling, &label),
            "missing clock reason in Throttling tab: {metric}"
        );
    }
}

#[cfg(unix)]
mod live_socket_tests {
    use super::*;
    use isg_gui::client::Client;
    use isg_protocol::{read_frame, write_frame, Request, Response};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::net::UnixListener;

    struct MockDaemon {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        log: Arc<Mutex<Vec<(String, Value)>>>,
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for MockDaemon {
        fn drop(&mut self) {
            if let Some(stop) = self.stop.take() {
                let _ = stop.send(());
            }
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn start_mock_daemon(sim_mode: bool, devices: Value) -> MockDaemon {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("isgd.sock");
        let bind_path = path.clone();
        let recorded = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let log = Arc::clone(&recorded);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = UnixListener::bind(&bind_path).unwrap();
                let _ = ready_tx.send(());
                let (mut stream, _) = tokio::select! {
                    _ = &mut stop_rx => return,
                    accepted = listener.accept() => match accepted {
                        Ok(pair) => pair,
                        Err(_) => return,
                    },
                };
                loop {
                    let raw = tokio::select! {
                        _ = &mut stop_rx => return,
                        frame = read_frame(&mut stream) => match frame {
                            Ok(Some(raw)) => raw,
                            _ => return,
                        },
                    };
                    let req: Request = serde_json::from_slice(&raw).unwrap();
                    log.lock()
                        .unwrap()
                        .push((req.method.clone(), req.params.clone()));
                    let result = match req.method.as_str() {
                        "whoami" => json!(WhoAmI {
                            can_write: true,
                            effective_role: EffectiveRole::Administrator,
                            sim_mode,
                        }),
                        "probe-caps" => json!({"mode": "sim", "devices": devices}),
                        "sim-inject" => {
                            json!({"injected": true, "now_ns": 77, "bus_epoch": 1})
                        }
                        "record-status" => json!({
                            "recording_id": 0,
                            "active": false,
                            "bytes": 0,
                            "dropped": 0
                        }),
                        "record-start" => json!({
                            "recording_id": 3,
                            "active": true,
                            "bytes": 0,
                            "dropped": 0,
                            "version": req.params.get("version").and_then(Value::as_u64).unwrap_or(1)
                        }),
                        "record-stop" => json!({
                            "recording_id": 3,
                            "active": false,
                            "bytes": 128,
                            "dropped": 0,
                            "version": 2
                        }),
                        _ => json!({}),
                    };
                    if write_frame(&mut stream, &Response::ok(req.id, result))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            });
        });
        ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        MockDaemon {
            _dir: dir,
            path,
            log: recorded,
            stop: Some(stop_tx),
            handle: Some(handle),
        }
    }

    #[test]
    fn sim_panel_amd_simulator_buttons_dispatch_without_nvml_device() {
        let daemon = start_mock_daemon(true, json!([]));
        let ctx = Context::default();
        let mut client = Client::new(daemon.path.clone(), ctx.clone());
        let mut store = Store::new(false);
        let started = Instant::now();
        while !store.sim_mode() || !store.can_write() {
            client.pump(&mut store);
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "mock daemon handshake timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(store.selected_caps().is_none());

        let mut panel = SimPanel::default();
        let frame = panel_frame(&ctx, vec![], |ui| panel.show(ui, &mut store));
        for label in [
            "AMD simulator (0000:7e:00.0)",
            "OverDrive clamp",
            "Read unsupported",
            "Write unsupported",
            "Device loss",
            "Generation change",
            "Reset",
            "Temperature",
            "Stale",
            "Clear faults",
        ] {
            assert!(displays(&frame, label), "missing AMD sim button {label:?}");
        }

        let _ = click_label(&ctx, &frame, "OverDrive clamp", |ui| {
            panel.show(ui, &mut store);
        });
        let sent_at = Instant::now();
        loop {
            client.pump(&mut store);
            let after = panel_frame(&ctx, vec![], |ui| panel.show(ui, &mut store));
            if displays(&after, "OverDrive clamp · injected on 0000:7e:00.0") {
                break;
            }
            assert!(
                sent_at.elapsed() < Duration::from_secs(5),
                "AMD sim-inject reply did not arrive"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let calls = daemon.log.lock().unwrap().clone();
        assert!(calls.iter().any(|(method, params)| {
            method == "sim-inject"
                && params["device"] == "0000:7e:00.0"
                && params["fault"]["kind"] == "amd_scenario"
                && params["fault"]["scenario"] == "overdrive_clamp"
        }));
        drop(client);
    }

    #[test]
    fn replay_shows_live_v2_recording_controls_when_online_without_nvml_device() {
        let daemon = start_mock_daemon(true, json!([]));
        let ctx = Context::default();
        let mut client = Client::new(daemon.path.clone(), ctx.clone());
        let mut store = Store::new(false);
        let started = Instant::now();
        while !store.can_write() {
            client.pump(&mut store);
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "mock daemon handshake timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        let mut replay = Replay::default();
        let frame = panel_frame(&ctx, vec![], |ui| replay.show(ui, Some(&mut store)));
        for label in [
            "Live recording",
            "v2 (GPU observations + stress)",
            "v1 (legacy)",
            "Start recording",
            "Stop recording",
            "Refresh status",
            "Download & open in Replay",
        ] {
            assert!(
                displays(&frame, label),
                "missing live replay control {label:?}"
            );
        }

        let _ = click_label(&ctx, &frame, "Start recording", |ui| {
            replay.show(ui, Some(&mut store));
        });
        let sent_at = Instant::now();
        loop {
            client.pump(&mut store);
            let after = panel_frame(&ctx, vec![], |ui| replay.show(ui, Some(&mut store)));
            if displays(&after, "id 3") && displays(&after, "Active") && displays(&after, "v2") {
                break;
            }
            assert!(
                sent_at.elapsed() < Duration::from_secs(5),
                "record-start v2 reply did not arrive"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let calls = daemon.log.lock().unwrap().clone();
        assert!(calls
            .iter()
            .any(|(method, params)| method == "record-start" && params["version"] == 2));
        drop(client);
    }
}
