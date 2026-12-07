use egui::{CentralPanel, Context, FullOutput, RawInput, Rect};
use isg_gui::{
    state::Store,
    views::{dashboard::Dashboard, fan_curve::FanEditor, vf_curve::VfEditor},
    widgets::status_bar,
};
use isg_protocol::{DeviceCaps, DeviceIdentity, EffectiveRole, WhoAmI};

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
