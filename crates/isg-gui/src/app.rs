#[cfg(any(test, feature = "desktop-notifications"))]
use crate::notify::Notifications;
use crate::{
    theme::{self, Appearance, Palette},
    Options,
};
use egui::{
    vec2, Align, Align2, Button, CentralPanel, Color32, ComboBox, Context, Event, FontId, Frame,
    Key, Layout, Margin, Modifiers, Painter, Pos2, Rect, RichText, ScrollArea, Sense, SidePanel,
    Stroke, StrokeKind, TopBottomPanel, Ui, ViewportCommand,
};
use isg_gui::{
    client::Client,
    state::Store,
    views::{
        accept::AcceptPanel, amd_tuning::AmdTuningPanel, dashboard::Dashboard,
        fan_curve::FanEditor, gpu_stress::GpuPanel, plugins::Plugins, profiles::Profiles,
        replay::Replay, safeguard::Safeguard, scanner::ScannerView, sim_panel::SimPanel,
        vf_curve::VfEditor,
    },
    widgets,
};
use isg_protocol::EffectiveRole;
use std::{
    cell::Cell,
    num::NonZeroU32,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum View {
    #[default]
    Dashboard,
    Gpu,
    AmdTuning,
    Vf,
    Scanner,
    Fans,
    Safeguard,
    Profiles,
    Plugins,
    Accept,
    Replay,
    Simulator,
}

impl View {
    fn destinations(sim_mode: bool, offline_replay: bool) -> impl Iterator<Item = Self> {
        [
            Self::Dashboard,
            Self::Gpu,
            Self::AmdTuning,
            Self::Vf,
            Self::Scanner,
            Self::Fans,
            Self::Safeguard,
            Self::Profiles,
            Self::Plugins,
            Self::Accept,
            Self::Replay,
        ]
        .into_iter()
        .chain(sim_mode.then_some(Self::Simulator))
        .filter(move |view| !offline_replay || *view == Self::Replay)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Gpu => "GPU stress",
            Self::AmdTuning => "AMD tuning",
            Self::Vf => "V/F curve",
            Self::Scanner => "OC Scanner",
            Self::Fans => "Fan curves",
            Self::Safeguard => "Safeguard",
            Self::Profiles => "Profiles",
            Self::Plugins => "Plugins",
            Self::Accept => "Acceptance",
            Self::Replay => "Replay",
            Self::Simulator => "Simulator",
        }
    }

    fn is_v04_scoped(self) -> bool {
        matches!(self, Self::Gpu | Self::AmdTuning | Self::Accept)
    }

    fn dirty(self, store: &Store) -> bool {
        match self {
            Self::Dashboard => store.dirty("dashboard"),
            Self::AmdTuning => store.dirty("amd_tuning"),
            Self::Vf => store.dirty("vf") || store.dirty("vf_exact"),
            Self::Fans => store.dirty("fan"),
            Self::Profiles => store.dirty("profiles"),
            _ => false,
        }
    }
}

pub(crate) struct Desktop {
    client: Option<Client>,
    offline_replay: bool,
    #[cfg(any(test, feature = "desktop-notifications"))]
    notifications: Option<Notifications>,
    store: Store,
    socket: PathBuf,
    appearance: Appearance,
    brand: egui::TextureHandle,
    view: View,
    displayed_epoch: Option<u64>,
    dashboard: Dashboard,
    gpu: GpuPanel,
    amd_tuning: AmdTuningPanel,
    vf: VfEditor,
    scanner: ScannerView,
    fans: FanEditor,
    safeguard: Safeguard,
    profiles: Profiles,
    plugins: Plugins,
    accept: AcceptPanel,
    replay: Replay,
    simulator: SimPanel,
    smoke: Option<Smoke>,
}

impl Desktop {
    pub fn new(
        ctx: &Context,
        options: Options,
        brand: egui::ColorImage,
        smoke: Option<Smoke>,
    ) -> Self {
        theme::install(ctx, options.theme);
        let mut replay = Replay::default();
        let offline_replay = options.replay.is_some();
        if let Some(path) = options.replay {
            replay.open_file(path, ctx);
        }
        Self {
            client: (!offline_replay).then(|| Client::new(options.socket.clone(), ctx.clone())),
            offline_replay,
            #[cfg(any(test, feature = "desktop-notifications"))]
            notifications: (!offline_replay && !options.no_notifications)
                .then(Notifications::desktop)
                .flatten(),
            store: Store::new(options.readonly || offline_replay),
            socket: options.socket,
            appearance: options.theme,
            brand: ctx.load_texture("ISG window mark", brand, egui::TextureOptions::LINEAR),
            view: if offline_replay {
                View::Replay
            } else {
                View::Dashboard
            },
            displayed_epoch: None,
            dashboard: Dashboard::default(),
            gpu: GpuPanel::default(),
            amd_tuning: AmdTuningPanel::default(),
            vf: VfEditor::default(),
            scanner: ScannerView::default(),
            fans: FanEditor::default(),
            safeguard: Safeguard::default(),
            profiles: Profiles::default(),
            plugins: Plugins::default(),
            accept: AcceptPanel::default(),
            replay,
            simulator: SimPanel::default(),
            smoke,
        }
    }

    fn render(&mut self, ctx: &Context) {
        let actions = if ctx.current_pass_index() == 0 {
            if let Some(client) = &mut self.client {
                client.pump(&mut self.store);
            }
            #[cfg(any(test, feature = "desktop-notifications"))]
            if let Some(notifications) = &mut self.notifications {
                notifications.observe(&self.store);
            }
            if self.view == View::Simulator && !self.store.sim_mode() {
                self.view = View::Dashboard;
            }
            take_shortcuts(ctx, self.view, self.vf.is_exact_mode())
        } else {
            Vec::new()
        };
        let input_view = self.view;
        let input_vf_exact = self.vf.is_exact_mode();
        let input_epoch = self.store.selection_epoch();
        let p = Palette::for_theme(ctx.theme());
        if self.view != View::Replay {
            TopBottomPanel::top("isg-status")
                .frame(
                    Frame::NONE
                        .fill(p.surface)
                        .inner_margin(Margin::symmetric(16, 8)),
                )
                .show_separator_line(true)
                .show(ctx, |ui| {
                    if self.view.is_v04_scoped() {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(if self.store.connected {
                                "Connected"
                            } else {
                                "Offline"
                            });
                            if let Some(id) = self
                                .store
                                .identity
                                .as_ref()
                                .filter(|_| self.store.connected)
                            {
                                ui.separator();
                                ui.label(match id.effective_role {
                                    EffectiveRole::Administrator => "Administrator",
                                    EffectiveRole::Monitor => "Monitor",
                                });
                                ui.label(if id.sim_mode { "Simulator" } else { "Hardware" });
                            } else if self.store.connected {
                                ui.separator();
                                ui.weak("Role and mode unknown");
                            }
                            if self.store.readonly {
                                ui.label("Read-only session");
                            }
                        });
                    } else {
                        widgets::status_bar(ui, &mut self.store);
                        if self.view != View::Dashboard {
                            self.confirm_button(ui);
                        }
                    }
                });
        }
        if ctx.content_rect().width() >= 920.0 {
            self.sidebar(ctx, &p);
        } else {
            self.compact_navigation(ctx, &p);
        }
        CentralPanel::default()
            .frame(Frame::NONE.fill(p.canvas).inner_margin(Margin::symmetric(16, 12)))
            .show(ctx, |ui| {
                let live_view = self.view != View::Replay;
                if live_view && !self.store.connected {
                    Frame::NONE.fill(p.surface).corner_radius(6).inner_margin(10).show(ui, |ui| {
                        ui.label(RichText::new("Waiting for isgd").strong().color(p.warning));
                        if self.store.notice.is_empty() {
                            ui.monospace(self.socket.display().to_string());
                        } else {
                            ui.label(&self.store.notice);
                        }
                        ui.weak("Check that isgd is running and that your account can open this socket. The desktop retries automatically.");
                    });
                    ui.add_space(4.0);
                } else if live_view && !self.view.is_v04_scoped() && !self.store.notice.is_empty()
                {
                    ui.colored_label(p.warning, &self.store.notice);
                }
                // An input field or drag from the previous GPU must not carry into the new view.
                let epoch = if self.view.is_v04_scoped() {
                    self.store.connection_epoch()
                } else if live_view {
                    self.store.selection_epoch()
                } else {
                    0
                };
                ui.push_id((self.view.label(), epoch), |ui| match self.view {
                    View::Dashboard => self.dashboard.show(ui, &mut self.store),
                    View::Gpu => self.gpu.show(ui, &mut self.store),
                    View::AmdTuning => self.amd_tuning.show(ui, &mut self.store),
                    View::Vf => self.vf.show(ui, &mut self.store),
                    View::Scanner => {
                        if self.scanner.show(ui, &mut self.store, &mut self.vf) {
                            self.view = View::Vf;
                        }
                    }
                    View::Fans => self.fans.show(ui, &mut self.store),
                    View::Safeguard => self.safeguard.show(ui, &mut self.store),
                    View::Profiles => self.profiles.show(ui, &mut self.store),
                    View::Plugins => self.plugins.show(ui, &mut self.store),
                    View::Accept => self.accept.show(ui, &mut self.store),
                    View::Replay => {
                        let live_store =
                            (!self.offline_replay && self.client.is_some()).then_some(&mut self.store);
                        self.replay.show(ui, live_store);
                    }
                    View::Simulator => self.simulator.show(ui, &mut self.store),
                });
            });
        // A click in this input batch may have focused a text field or switched devices.
        if !actions.is_empty()
            && input_view == self.view
            && input_vf_exact == self.vf.is_exact_mode()
            && input_epoch == self.store.selection_epoch()
            && !editing_or_menu(ctx)
        {
            self.shortcuts(ctx, actions);
        }
        self.displayed_epoch = Some(self.store.selection_epoch());
        if self.view != View::Gpu {
            self.gpu.hidden();
        }
        if self.view != View::AmdTuning {
            self.amd_tuning.hidden(&mut self.store);
        }
        if self.view != View::Vf {
            self.vf.hidden(&mut self.store);
        }
        if self.view != View::Accept {
            self.accept.hidden(&mut self.store);
        }
        if let Some(smoke) = &mut self.smoke {
            smoke.frame(ctx, &self.store, &self.replay);
        }
        if self.client.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn confirm_button(&mut self, ui: &mut Ui) {
        let Some(transaction) = self
            .store
            .watchdog
            .as_ref()
            .and_then(|w| w.transaction.as_deref())
        else {
            return;
        };
        let response = ui.push_id((self.store.selection_epoch(), transaction), |ui| {
            ui.add_enabled(
                Dashboard::can_confirm(&self.store),
                Button::new("Confirm trial"),
            )
            .on_hover_text("Keep the pending settings for the selected GPU")
        });
        if response.inner.clicked() {
            self.dashboard.confirm(&mut self.store);
        }
    }

    fn sidebar(&mut self, ctx: &Context, p: &Palette) {
        SidePanel::left("isg-navigation")
            .exact_width(176.0)
            .resizable(false)
            .show_separator_line(true)
            .frame(
                Frame::NONE
                    .fill(p.surface)
                    .inner_margin(Margin::symmetric(10, 12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.image((self.brand.id(), vec2(32.0, 32.0)));
                    ui.label(RichText::new("ISG").size(21.0).strong());
                });
                ui.add_space(10.0);
                let footer_height =
                    ui.spacing().interact_size.y * 2.0 + ui.spacing().item_spacing.y * 2.0;
                ScrollArea::vertical()
                    .id_salt("isg-navigation-list")
                    .max_height((ui.available_height() - footer_height).max(0.0))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for view in View::destinations(self.store.sim_mode(), self.client.is_none())
                        {
                            if navigation_row(
                                ui,
                                p,
                                view,
                                view == self.view,
                                view.dirty(&self.store),
                            ) {
                                self.view = view;
                            }
                        }
                    });
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    let menu = self.theme_menu(ui);
                    let label = ui.label(RichText::new("Appearance").small().color(p.muted));
                    menu.labelled_by(label.id);
                });
            });
    }

    fn compact_navigation(&mut self, ctx: &Context, p: &Palette) {
        TopBottomPanel::top("isg-navigation-compact")
            .frame(
                Frame::NONE
                    .fill(p.surface)
                    .inner_margin(Margin::symmetric(12, 5)),
            )
            .show_separator_line(true)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.image((self.brand.id(), vec2(25.0, 25.0)));
                    let label = ui.label("View");
                    ComboBox::from_id_salt("view")
                        .selected_text(self.view.label())
                        .show_ui(ui, |ui| {
                            for view in
                                View::destinations(self.store.sim_mode(), self.client.is_none())
                            {
                                ui.selectable_value(&mut self.view, view, view.label());
                            }
                        })
                        .response
                        .labelled_by(label.id);
                    ui.separator();
                    let label = ui.label("Appearance");
                    self.theme_menu(ui).labelled_by(label.id);
                });
            });
    }

    fn theme_menu(&mut self, ui: &mut Ui) -> egui::Response {
        let before = self.appearance;
        let menu = ComboBox::from_id_salt("appearance")
            .width(96.0)
            .selected_text(self.appearance.label())
            .show_ui(ui, |ui| {
                for choice in [Appearance::System, Appearance::Dark, Appearance::Light] {
                    ui.selectable_value(&mut self.appearance, choice, choice.label());
                }
            })
            .response
            .on_hover_text("Choose the window appearance");
        if self.appearance != before {
            self.appearance.apply(ui.ctx());
        }
        menu
    }

    fn shortcuts(&mut self, ctx: &Context, actions: Vec<Shortcut>) {
        // The worker can discover a replacement before the operator has seen its identity.
        let same_device = self.displayed_epoch == Some(self.store.selection_epoch());
        let writable =
            same_device && self.store.can_write() && self.store.selected_caps().is_some();
        for action in actions {
            match action {
                Shortcut::Vf => self.view = View::Vf,
                Shortcut::Lock if same_device && self.view == View::Vf => {
                    self.vf.toggle_lock(&mut self.store)
                }
                Shortcut::Apply if writable => match self.view {
                    View::Dashboard => self.dashboard.apply(&mut self.store),
                    View::Vf => self.vf.apply(&mut self.store),
                    View::Fans => self.fans.apply(&mut self.store),
                    _ => {}
                },
                Shortcut::Reset
                    if writable && !(self.view == View::Vf && self.vf.is_exact_mode()) =>
                {
                    self.dashboard.reset(&mut self.store);
                }
                _ => {}
            }
            ctx.request_repaint();
        }
    }
}

#[cfg(target_os = "linux")]
impl eframe::App for Desktop {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.render(ctx);
    }
}

fn navigation_row(ui: &mut Ui, p: &Palette, view: View, selected: bool, dirty: bool) -> bool {
    let (response, painter) = ui.allocate_painter(vec2(ui.available_width(), 33.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            selected,
            view.label(),
        )
    });
    let rect = response.rect;
    let color = if selected { p.accent } else { p.ink };
    if selected || response.hovered() || response.has_focus() {
        painter.rect_filled(rect, 5, if selected { p.selected } else { p.canvas });
    }
    if response.has_focus() {
        painter.rect_stroke(rect, 5, Stroke::new(1.0_f32, p.accent), StrokeKind::Inside);
    }
    nav_symbol(&painter, view, rect.left_center() + vec2(17.0, 0.0), color);
    painter.text(
        rect.left_center() + vec2(34.0, 0.0),
        Align2::LEFT_CENTER,
        view.label(),
        FontId::proportional(14.0),
        color,
    );
    if dirty {
        painter.circle_filled(rect.right_center() - vec2(10.0, 0.0), 3.0, p.warning);
    }
    let clicked = response.clicked();
    if dirty {
        response.on_hover_text("Unapplied draft");
    } else if view == View::Vf {
        response.on_hover_text("Open the voltage / frequency editor (Ctrl+F)");
    }
    clicked
}

fn nav_symbol(painter: &Painter, view: View, center: Pos2, color: Color32) {
    let pen = Stroke::new(1.5_f32, color);
    let point = |x: f32, y: f32| center + vec2(x, y);
    let line = |coords: &[(f32, f32)]| {
        painter.line(coords.iter().map(|&(x, y)| point(x, y)).collect(), pen);
    };
    match view {
        View::Dashboard => line(&[
            (-8., 1.),
            (-4., 1.),
            (-1., -6.),
            (2., 5.),
            (5., -1.),
            (8., -1.),
        ]),
        View::Gpu => {
            painter.rect_stroke(
                Rect::from_center_size(center, vec2(12., 10.)),
                1,
                pen,
                StrokeKind::Middle,
            );
            for x in [-4., 0., 4.] {
                line(&[(x, -7.), (x, -5.)]);
                line(&[(x, 5.), (x, 7.)]);
            }
        }
        View::AmdTuning => {
            painter.circle_stroke(center, 7.0, pen);
            line(&[(0., 0.), (4., -4.)]);
            painter.circle_filled(center, 1.8, color);
            line(&[(-4., 4.), (4., 4.)]);
        }
        View::Vf => {
            line(&[(-7., 6.), (-3., 2.), (0., 3.), (4., -4.), (8., -4.)]);
            painter.circle_filled(point(4., -4.), 2.0, color);
        }
        View::Scanner => {
            line(&[(-8., 5.), (-4., 3.), (1., -2.), (7., -5.)]);
            for (x, y) in [(-8., 5.), (-4., 3.), (1., -2.), (7., -5.)] {
                painter.circle_filled(point(x, y), 1.8, color);
            }
        }
        View::Fans => {
            painter.circle_stroke(center, 2.0, pen);
            for angle in [0.0_f32, 2.0944, 4.1888] {
                let axis = vec2(angle.sin(), -angle.cos());
                let side = axis.rot90();
                painter.line(
                    vec![
                        center + axis * 3.,
                        center + axis * 7.,
                        center + axis * 6. + side * 3.,
                        center + side * 3.,
                    ],
                    pen,
                );
            }
        }
        View::Safeguard => {
            line(&[
                (0., -7.),
                (6., -5.),
                (5., 2.),
                (0., 7.),
                (-5., 2.),
                (-6., -5.),
                (0., -7.),
            ]);
            line(&[(-3., 0.), (-1., 2.), (3., -2.)]);
        }
        View::Profiles => {
            for (y, knob) in [(-5., 2.), (0., -3.), (5., 1.)] {
                line(&[(-7., y), (7., y)]);
                painter.circle_filled(point(knob, y), 2., color);
            }
        }
        View::Plugins => {
            line(&[(-3., -7.), (-3., -3.)]);
            line(&[(3., -7.), (3., -3.)]);
            line(&[
                (-5., -3.),
                (5., -3.),
                (5., 1.),
                (2., 4.),
                (-2., 4.),
                (-5., 1.),
                (-5., -3.),
            ]);
            line(&[(0., 4.), (0., 8.)]);
        }
        View::Accept => {
            painter.rect_stroke(
                Rect::from_center_size(center, vec2(14., 14.)),
                2,
                pen,
                StrokeKind::Middle,
            );
            line(&[(-4., 0.), (-1., 3.), (4., -3.)]);
        }
        View::Replay => {
            painter.circle_stroke(center, 7.0, pen);
            line(&[(-2., -3.), (3., 0.), (-2., 3.), (-2., -3.)]);
        }
        View::Simulator => {
            painter.rect_stroke(
                Rect::from_center_size(center, vec2(16., 12.)),
                2,
                pen,
                StrokeKind::Middle,
            );
            line(&[(-5., -3.), (-2., 0.), (-5., 3.)]);
            line(&[(1., 3.), (5., 3.)]);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shortcut {
    Vf,
    Apply,
    Reset,
    Lock,
}

fn editing_or_menu(ctx: &Context) -> bool {
    let focused = ctx.memory(|m| m.focused());
    focused.is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
        || egui::Popup::is_any_open(ctx)
}

fn take_shortcuts(ctx: &Context, view: View, vf_exact: bool) -> Vec<Shortcut> {
    if view.is_v04_scoped() || (view == View::Vf && vf_exact) {
        // egui also interprets Enter as activating the focused button. A legacy
        // shortcut or held activation key must never submit a standalone v0.4 command.
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                !matches!(
                    event,
                    Event::Key {
                        key,
                        modifiers,
                        repeat,
                        ..
                    } if (modifiers.any() && matches!(key, Key::Enter | Key::Space))
                        || (modifiers.matches_exact(Modifiers::CTRL)
                            && matches!(key, Key::R | Key::F))
                        || (*repeat && matches!(key, Key::Enter | Key::Space))
                )
            })
        });
        return Vec::new();
    }
    if view == View::Replay || editing_or_menu(ctx) {
        return Vec::new();
    }
    ctx.input_mut(|input| {
        let mut actions = Vec::new();
        input.events.retain(|event| {
            let Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                ..
            } = event
            else {
                return true;
            };
            let action = match key {
                Key::F if modifiers.matches_exact(Modifiers::CTRL) => Shortcut::Vf,
                Key::Enter if modifiers.matches_exact(Modifiers::CTRL) => Shortcut::Apply,
                Key::R
                    if modifiers.matches_exact(Modifiers::CTRL)
                        && !matches!(view, View::Scanner | View::Plugins) =>
                {
                    Shortcut::Reset
                }
                Key::L if !modifiers.any() && view == View::Vf => Shortcut::Lock,
                _ => return true,
            };
            if !repeat {
                actions.push(action);
            }
            // egui also activates focused buttons with Enter. Consume repeats and the first press.
            false
        });
        actions
    })
}

struct SmokeFrame(u32);

pub(crate) struct Smoke {
    target: NonZeroU32,
    renderer: String,
    issued: u32,
    observed: Rc<Cell<u32>>,
    last_progress: Instant,
    failed: bool,
}

impl Smoke {
    pub fn new(target: NonZeroU32, renderer: String, observed: Rc<Cell<u32>>) -> Self {
        Self {
            target,
            renderer,
            issued: 0,
            observed,
            last_progress: Instant::now(),
            failed: false,
        }
    }

    fn report_json(
        &self,
        pixels: Option<[usize; 2]>,
        store: &Store,
        replay: &Replay,
    ) -> serde_json::Value {
        let (replay_version, replay_error) = replay.smoke_state();
        serde_json::json!({
            "event": "isg-gui-smoke",
            "frames": self.observed.get(),
            "backend": "Glow",
            "renderer": self.renderer,
            "pixels": pixels,
            "connected": store.connected,
            "identity": store.identity,
            "device": store.selected,
            "uuid": store.selected_caps().map(|caps| &caps.identity.uuid),
            "can_write": store.can_write(),
            "readonly": store.readonly,
            "notice": store.notice,
            "replay_version": replay_version,
            "replay_error": replay_error,
        })
    }

    fn frame(&mut self, ctx: &Context, store: &Store, replay: &Replay) {
        if ctx.current_pass_index() != 0 || self.observed.get() == self.target.get() || self.failed
        {
            return;
        }
        // Glow returns a screenshot on the native event loop after painting and swapping that frame.
        // Number the requests so an extra layout pass or another screenshot cannot count twice.
        let mut pixels = None;
        ctx.input(|input| {
            for event in &input.events {
                let Event::Screenshot {
                    viewport_id,
                    user_data,
                    image,
                } = event
                else {
                    continue;
                };
                let Some(tag) = user_data
                    .data
                    .as_ref()
                    .and_then(|d| d.downcast_ref::<SmokeFrame>())
                else {
                    continue;
                };
                if *viewport_id != egui::ViewportId::ROOT
                    || tag.0 > self.issued
                    || Some(tag.0) != self.observed.get().checked_add(1)
                {
                    continue;
                }
                if image.size.contains(&0)
                    || image
                        .pixels
                        .first()
                        .is_none_or(|first| image.pixels.iter().all(|c| c == first))
                {
                    eprintln!(
                        "isg-gui smoke capture {} returned an empty or uniform framebuffer",
                        tag.0
                    );
                    self.failed = true;
                    break;
                }
                self.observed.set(tag.0);
                self.last_progress = Instant::now();
                pixels = Some(image.size);
            }
        });
        if self.issued > self.observed.get()
            && self.last_progress.elapsed() >= Duration::from_secs(60)
        {
            eprintln!("isg-gui timed out waiting for a rendered frame");
            self.failed = true;
        }
        if self.failed {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if self.observed.get() == self.target.get() {
            println!("{}", self.report_json(pixels, store, replay));
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else {
            if self.issued < self.target.get() {
                if self.issued == 0 {
                    self.last_progress = Instant::now();
                }
                self.issued += 1;
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::new(
                    SmokeFrame(self.issued),
                )));
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{ColorImage, RawInput, Theme, ViewportId};

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn shortcuts_consume_one_physical_press_and_respect_text_focus() {
        let ctx = Context::default();
        let raw = RawInput {
            events: vec![
                press(Key::F, Modifiers::CTRL),
                press(Key::Enter, Modifiers::CTRL),
                press(Key::R, Modifiers::CTRL),
                press(Key::L, Modifiers::NONE),
                press(Key::L, Modifiers::NONE),
            ],
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            assert_eq!(
                take_shortcuts(ctx, View::Vf, false),
                [
                    Shortcut::Vf,
                    Shortcut::Apply,
                    Shortcut::Reset,
                    Shortcut::Lock
                ]
            );
            assert!(take_shortcuts(ctx, View::Vf, false).is_empty());
            assert!(!ctx.input(|i| i.key_pressed(Key::Enter)));
        });

        let ctx = Context::default();
        let mut text = String::new();
        let _ = ctx.run(RawInput::default(), |ctx| {
            CentralPanel::default().show(ctx, |ui| {
                ui.text_edit_singleline(&mut text).request_focus();
            });
        });
        let raw = RawInput {
            events: vec![
                press(Key::R, Modifiers::CTRL),
                press(Key::L, Modifiers::NONE),
                Event::Text("l".into()),
            ],
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            assert!(take_shortcuts(ctx, View::Vf, false).is_empty());
            CentralPanel::default().show(ctx, |ui| {
                ui.text_edit_singleline(&mut text);
            });
        });
        assert_eq!(text, "l");
    }

    #[test]
    fn exact_vf_mode_suppresses_ctrl_r_and_legacy_shortcuts_while_scalar_keeps_them() {
        let ctx = Context::default();
        let raw = RawInput {
            events: vec![
                press(Key::R, Modifiers::CTRL),
                press(Key::Enter, Modifiers::CTRL),
                press(Key::F, Modifiers::CTRL),
                press(Key::Space, Modifiers::ALT),
                Event::Key {
                    key: Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            assert!(take_shortcuts(ctx, View::Vf, true).is_empty());
            assert!(!ctx.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space)));
        });

        let ctx = Context::default();
        let raw = RawInput {
            events: vec![
                press(Key::R, Modifiers::CTRL),
                press(Key::Enter, Modifiers::CTRL),
                press(Key::L, Modifiers::NONE),
            ],
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            assert_eq!(
                take_shortcuts(ctx, View::Vf, false),
                [Shortcut::Reset, Shortcut::Apply, Shortcut::Lock]
            );
        });
    }

    #[test]
    fn standalone_stress_does_not_route_legacy_shortcuts_or_modified_activation() {
        let ctx = Context::default();
        let raw = RawInput {
            events: vec![
                press(Key::Enter, Modifiers::CTRL),
                press(Key::R, Modifiers::CTRL),
                press(Key::F, Modifiers::CTRL),
                press(Key::Space, Modifiers::ALT),
            ],
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            assert!(take_shortcuts(ctx, View::Gpu, false).is_empty());
            assert!(!ctx.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space)));
        });
    }

    fn window(ctx: &Context, desktop: &mut Desktop, events: Vec<Event>) -> egui::FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 820.0))),
                events,
                ..Default::default()
            },
            |ctx| desktop.render(ctx),
        )
    }

    fn label_position(output: &egui::FullOutput, label: &str) -> Option<Pos2> {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                Some(text.pos + 0.5 * text.galley.size())
            }
            _ => None,
        })
    }

    #[test]
    fn sidebar_opens_scanner_plugins_and_local_replay_while_disconnected() {
        let ctx = Context::default();
        let dir = tempfile::tempdir().unwrap();
        let options = Options {
            socket: dir.path().join("absent.sock"),
            readonly: true,
            replay: None,
            no_notifications: true,
            theme: Appearance::System,
            smoke_frames: None,
        };
        let mut desktop = Desktop::new(&ctx, options, theme::window_icon().into(), None);
        let mut output = window(&ctx, &mut desktop, vec![]);
        for (view, marker) in [
            (View::Gpu, "GPU telemetry and stress"),
            (
                View::Scanner,
                "Connect to the daemon and select a GPU to view scan status.",
            ),
            (View::Plugins, "Plugins and HID power supplies"),
            (View::Replay, "Offline replay"),
        ] {
            let pos = label_position(&output, view.label()).unwrap();
            for pressed in [true, false] {
                output = window(
                    &ctx,
                    &mut desktop,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
            assert_eq!(desktop.view, view);
            assert!(label_position(&output, marker).is_some(), "{marker}");
        }
        assert!(label_position(&output, "Waiting for isgd").is_none());
    }

    #[test]
    fn replay_file_renders_recorded_protection_without_live_workers_or_shortcuts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("safeguard.jsonl");
        let event = isg_protocol::RecordingLine {
            version: 1,
            at_mono_ns: 42,
            event: isg_protocol::RecordingEvent::Safeguard {
                device: "0000:20:00.0".parse().unwrap(),
                connector: "fixture".into(),
                ceiling_mw: Some(150_000),
            },
        };
        let mut line = serde_json::to_vec(&event).unwrap();
        line.push(b'\n');
        std::fs::write(&path, line).unwrap();
        let ctx = Context::default();
        let options = Options {
            socket: dir.path().join("absent.sock"),
            readonly: false,
            replay: Some(path),
            no_notifications: false,
            theme: Appearance::System,
            smoke_frames: None,
        };
        let mut desktop = Desktop::new(&ctx, options, theme::window_icon().into(), None);
        assert!(desktop.client.is_none());
        assert!(desktop.notifications.is_none());
        assert!(desktop.store.readonly);
        assert_eq!(
            View::destinations(true, true).collect::<Vec<_>>(),
            [View::Replay]
        );
        let start = Instant::now();
        loop {
            let output = window(
                &ctx,
                &mut desktop,
                vec![
                    press(Key::F, Modifiers::CTRL),
                    press(Key::R, Modifiers::CTRL),
                ],
            );
            assert_eq!(desktop.view, View::Replay);
            assert!(label_position(&output, "Waiting for isgd").is_none());
            assert!(label_position(&output, "Confirm trial").is_none());
            if label_position(
                &output,
                "Safeguard+ · 0000:20:00.0 / fixture · ceiling 150000 mW",
            )
            .is_some()
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "recorded event did not reach the desktop"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn shell_renders_both_layouts_and_follows_system_appearance() {
        let ctx = Context::default();
        let options = Options {
            socket: PathBuf::from("/dev/null/isgd.sock"),
            readonly: true,
            replay: None,
            no_notifications: true,
            theme: Appearance::System,
            smoke_frames: None,
        };
        let icon = theme::window_icon();
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        let mut desktop = Desktop::new(&ctx, options, icon.into(), None);
        for (width, theme) in [(1200.0, Theme::Dark), (600.0, Theme::Light)] {
            desktop.view = View::Simulator;
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 600.0))),
                system_theme: Some(theme),
                ..Default::default()
            };
            let output = ctx.run(raw, |ctx| desktop.render(ctx));
            assert!(!output.shapes.is_empty());
            assert_eq!(desktop.view, View::Dashboard);
            assert_eq!(ctx.theme(), theme);
            assert_eq!(
                ctx.style().visuals.panel_fill,
                Palette::for_theme(theme).canvas
            );
        }
        let raw = RawInput {
            events: vec![press(Key::F, Modifiers::CTRL)],
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| desktop.render(ctx));
        assert_eq!(desktop.view, View::Vf);
    }

    #[test]
    fn smoke_counts_only_ordered_root_framebuffer_receipts() {
        let ctx = Context::default();
        let progress = Rc::new(Cell::new(0));
        let mut smoke = Smoke::new(
            NonZeroU32::new(2).unwrap(),
            "test renderer".into(),
            Rc::clone(&progress),
        );
        let store = Store::new(true);
        let replay = Replay::default();
        let capture = |id| Event::Screenshot {
            viewport_id: ViewportId::ROOT,
            user_data: egui::UserData::new(SmokeFrame(id)),
            image: ColorImage::new([2, 1], vec![Color32::BLACK, Color32::WHITE]).into(),
        };
        for (events, expected) in [
            (Vec::new(), 0),
            (vec![capture(2)], 0),
            (vec![capture(1), capture(1)], 1),
            (vec![capture(2)], 2),
        ] {
            let output = ctx.run(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| smoke.frame(ctx, &store, &replay),
            );
            assert_eq!(progress.get(), expected);
            let closes = output.viewport_output[&ViewportId::ROOT]
                .commands
                .iter()
                .any(|cmd| matches!(cmd, ViewportCommand::Close));
            assert_eq!(closes, expected == 2);
        }
        let report = smoke.report_json(Some([2, 1]), &store, &replay);
        assert_eq!(report["event"], "isg-gui-smoke");
        assert_eq!(report["frames"], 2);
        assert!(report["replay_version"].is_null());
        assert_eq!(report["replay_error"], "");
    }

    #[test]
    fn missing_framebuffer_receipt_fails_smoke_without_reporting_success() {
        let ctx = Context::default();
        let progress = Rc::new(Cell::new(0));
        let mut smoke = Smoke::new(
            NonZeroU32::new(1).unwrap(),
            "test renderer".into(),
            Rc::clone(&progress),
        );
        let store = Store::new(true);
        let replay = Replay::default();
        let _ = ctx.run(RawInput::default(), |ctx| smoke.frame(ctx, &store, &replay));
        smoke.last_progress = Instant::now() - Duration::from_secs(61);
        let output = ctx.run(RawInput::default(), |ctx| smoke.frame(ctx, &store, &replay));
        assert_eq!(progress.get(), 0);
        assert!(smoke.failed);
        assert!(output.viewport_output[&ViewportId::ROOT]
            .commands
            .iter()
            .any(|cmd| matches!(cmd, ViewportCommand::Close)));
    }

    #[test]
    fn amd_tuning_and_acceptance_suppress_legacy_shortcuts_and_modified_activation() {
        for view in [View::AmdTuning, View::Accept] {
            let ctx = Context::default();
            let raw = RawInput {
                events: vec![
                    press(Key::Enter, Modifiers::CTRL),
                    press(Key::R, Modifiers::CTRL),
                    press(Key::F, Modifiers::CTRL),
                    press(Key::Space, Modifiers::ALT),
                    Event::Key {
                        key: Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: true,
                        modifiers: Modifiers::NONE,
                    },
                ],
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                assert!(take_shortcuts(ctx, view, false).is_empty());
                assert!(!ctx.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space)));
            });
        }
    }

    #[test]
    fn view_dirty_tracks_profiles_amd_tuning_and_vf_exact() {
        let mut store = Store::new(false);
        assert!(!View::Profiles.dirty(&store));
        assert!(!View::AmdTuning.dirty(&store));
        assert!(!View::Vf.dirty(&store));

        // Standalone v0.4 sections show dirty dots even without an NVML DraftKey.
        store.set_dirty("amd_tuning", true);
        store.set_dirty("vf_exact", true);
        assert!(View::AmdTuning.dirty(&store));
        assert!(View::Vf.dirty(&store));

        let bdf: isg_protocol::PciBdf = "0000:21:00.0".parse().unwrap();
        store.devices.push(isg_protocol::DeviceCaps {
            identity: isg_protocol::DeviceIdentity {
                bdf: bdf.clone(),
                uuid: "GPU-DIRTY-1".into(),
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
        });
        store.select(&bdf);
        store.set_dirty("profiles", true);
        assert!(View::Profiles.dirty(&store));
        store.set_dirty("profiles", false);
        assert!(!View::Profiles.dirty(&store));
    }

    #[test]
    fn v04_status_bar_displays_role_mode_and_readonly_badges() {
        let ctx = Context::default();
        let dir = tempfile::tempdir().unwrap();
        for (readonly, identity, expected, absent) in [
            (
                false,
                Some(isg_protocol::WhoAmI {
                    can_write: true,
                    effective_role: EffectiveRole::Administrator,
                    sim_mode: true,
                }),
                &["Connected", "Administrator", "Simulator"][..],
                &["Hardware", "Monitor", "Read-only session"][..],
            ),
            (
                false,
                Some(isg_protocol::WhoAmI {
                    can_write: false,
                    effective_role: EffectiveRole::Monitor,
                    sim_mode: false,
                }),
                &["Connected", "Monitor", "Hardware"][..],
                &["Simulator", "Administrator", "Read-only session"][..],
            ),
            (
                true,
                Some(isg_protocol::WhoAmI {
                    can_write: true,
                    effective_role: EffectiveRole::Administrator,
                    sim_mode: false,
                }),
                &[
                    "Connected",
                    "Administrator",
                    "Hardware",
                    "Read-only session",
                ][..],
                &["Simulator", "Monitor"][..],
            ),
        ] {
            let options = Options {
                socket: dir.path().join("absent.sock"),
                readonly,
                replay: None,
                no_notifications: true,
                theme: Appearance::System,
                smoke_frames: None,
            };
            let mut desktop = Desktop::new(&ctx, options, theme::window_icon().into(), None);
            desktop.client = None;
            desktop.view = View::AmdTuning;
            desktop.store.connected = true;
            desktop.store.identity = identity;
            let output = window(&ctx, &mut desktop, vec![]);
            for marker in expected {
                assert!(
                    label_position(&output, marker).is_some(),
                    "expected {marker} in v0.4 top bar"
                );
            }
            for marker in absent {
                assert!(
                    label_position(&output, marker).is_none(),
                    "did not expect {marker} in v0.4 top bar"
                );
            }
        }
    }

    #[test]
    fn sidebar_opens_amd_tuning_and_acceptance_and_keeps_appearance_visible_at_min_height() {
        let ctx = Context::default();
        let dir = tempfile::tempdir().unwrap();
        let options = Options {
            socket: dir.path().join("absent.sock"),
            readonly: true,
            replay: None,
            no_notifications: true,
            theme: Appearance::System,
            smoke_frames: None,
        };
        let mut desktop = Desktop::new(&ctx, options, theme::window_icon().into(), None);
        assert_eq!(
            View::destinations(true, true).collect::<Vec<_>>(),
            [View::Replay]
        );
        let mut output = window(&ctx, &mut desktop, vec![]);
        for (view, marker) in [
            (View::AmdTuning, "AMD OverDrive tuning"),
            (View::Accept, "GPU acceptance"),
        ] {
            let pos = label_position(&output, view.label()).unwrap();
            for pressed in [true, false] {
                output = window(
                    &ctx,
                    &mut desktop,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
            assert_eq!(desktop.view, view);
            assert!(label_position(&output, marker).is_some(), "{marker}");
        }
        // Minimum window height (400 px) at sidebar width (920 px) must keep Appearance unclipped.
        let min_output = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(920.0, 400.0))),
                ..Default::default()
            },
            |ctx| desktop.render(ctx),
        );
        let appearance = label_position(&min_output, "Appearance").unwrap();
        assert!((0.0..400.0).contains(&appearance.y));
        // Default 1200x800 startup geometry shows every navigation label without scrolling.
        let default_output = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))),
                ..Default::default()
            },
            |ctx| desktop.render(ctx),
        );
        for label in [
            "Dashboard",
            "GPU stress",
            "AMD tuning",
            "Acceptance",
            "Replay",
            "Appearance",
        ] {
            assert!(label_position(&default_output, label).is_some(), "{label}");
        }
    }
}
