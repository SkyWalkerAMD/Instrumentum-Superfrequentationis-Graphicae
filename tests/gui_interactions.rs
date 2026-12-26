use egui::{
    CentralPanel, Context, DroppedFile, Event, FullOutput, Modifiers, PointerButton, Pos2,
    RawInput, Rect,
};
use isg_gui::{
    state::Store,
    views::{
        accept::AcceptPanel, amd_tuning::AmdTuningPanel, dashboard::Dashboard,
        fan_curve::FanEditor, vf_curve::VfEditor,
    },
    widgets::status_bar,
};
use isg_protocol::{
    AcceptanceMode, AcceptanceProfile, AcceptanceReport, AcceptanceStep, DeviceCaps,
    DeviceIdentity, EffectiveRole, StepOutcome, WhoAmI,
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
