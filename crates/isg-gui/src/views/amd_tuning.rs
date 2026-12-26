use crate::state::{GpuMethod, GpuRequest, GpuResponse, GpuScope, Store};
use egui::{Button, Color32, ComboBox, DragValue, Grid, RichText, ScrollArea, Ui};
use egui_plot::{Line, LineStyle, Plot, Points};
use isg_protocol::{
    AmdFanAnchor, AmdRange, AmdTuning, AmdTuningCaps, AmdTuningRead, AmdTuningState,
    AmdTuningWrite, GpuBinding, GpuVendor, RpcError,
};
use std::time::{Duration, Instant};

const INVENTORY_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
struct TuningDiff {
    field: String,
    requested: String,
    applied: String,
}

#[derive(Debug, Clone)]
struct PendingWrite {
    requested: AmdTuning,
    clamp: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WriteOutcome {
    AppliedExact {
        clamp_requested: bool,
    },
    AppliedClamped {
        diffs: Vec<TuningDiff>,
    },
    Rejected {
        clamp: bool,
        code: i32,
        message: String,
    },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum RefusalProbe {
    #[default]
    Idle,
    Sending {
        before: Option<Box<AmdTuningState>>,
    },
    VerifyingReadback {
        before: Box<AmdTuningState>,
        refusal_message: String,
    },
    Confirmed(String),
    Failed(String),
}

impl RefusalProbe {
    fn is_active(&self) -> bool {
        matches!(self, Self::Sending { .. } | Self::VerifyingReadback { .. })
    }
}

pub struct AmdTuningPanel {
    connection: Option<(u64, bool)>,
    devices: Vec<GpuBinding>,
    selected: Option<GpuBinding>,
    initial_selection: bool,
    verified: bool,
    needs_refresh: bool,
    inventory_due: Option<Instant>,
    inventory_error: Option<String>,
    state: Option<AmdTuningState>,
    read_error: Option<RpcError>,
    draft: Option<AmdTuning>,
    pending_write: Option<PendingWrite>,
    write_outcome: Option<WriteOutcome>,
    refusal_probe: RefusalProbe,
    copy_notice: Option<String>,
    displayed: Option<(u64, GpuBinding)>,
}

impl Default for AmdTuningPanel {
    fn default() -> Self {
        Self {
            connection: None,
            devices: Vec::new(),
            selected: None,
            initial_selection: true,
            verified: false,
            needs_refresh: false,
            inventory_due: None,
            inventory_error: None,
            state: None,
            read_error: None,
            draft: None,
            pending_write: None,
            write_outcome: None,
            refusal_probe: RefusalProbe::Idle,
            copy_notice: None,
            displayed: None,
        }
    }
}

fn rpc_message(error: &RpcError) -> String {
    if error.code == -32601 {
        "This daemon does not provide v0.4 AMD OverDrive tuning.".into()
    } else {
        error.message.clone()
    }
}

fn format_range(range: Option<&AmdRange>, unit: &str, signed: bool) -> String {
    let Some(range) = range else {
        return "Range unreported".into();
    };
    let bounds = if signed {
        format!("{:+}..={:+} {unit}", range.min, range.max)
    } else {
        format!("{}..={} {unit}", range.min, range.max)
    };
    match (range.step, range.step_origin) {
        (Some(step), Some(origin)) => {
            if signed {
                format!("{bounds} · step {step} {unit} from {origin:+} {unit}")
            } else {
                format!("{bounds} · step {step} {unit} from {origin} {unit}")
            }
        }
        (Some(step), None) => format!("{bounds} · step {step} {unit}"),
        _ => bounds,
    }
}

fn canonical_probe_tuning() -> AmdTuning {
    AmdTuning {
        core_min_mhz: 500,
        core_max_mhz: 2000,
        voltage_offset_mv: 0,
        fan_curve: [(35, 0), (50, 25), (65, 50), (80, 75), (95, 100)].map(
            |(temperature_c, duty_percent)| AmdFanAnchor {
                temperature_c,
                duty_percent,
            },
        ),
    }
}

fn compute_tuning_diffs(requested: &AmdTuning, applied: &AmdTuning) -> Vec<TuningDiff> {
    let mut diffs = Vec::new();
    if requested.core_min_mhz != applied.core_min_mhz {
        diffs.push(TuningDiff {
            field: "Core min clock".into(),
            requested: format!("{} MHz", requested.core_min_mhz),
            applied: format!("{} MHz", applied.core_min_mhz),
        });
    }
    if requested.core_max_mhz != applied.core_max_mhz {
        diffs.push(TuningDiff {
            field: "Core max clock".into(),
            requested: format!("{} MHz", requested.core_max_mhz),
            applied: format!("{} MHz", applied.core_max_mhz),
        });
    }
    if requested.voltage_offset_mv != applied.voltage_offset_mv {
        diffs.push(TuningDiff {
            field: "Voltage offset".into(),
            requested: format!("{:+} mV", requested.voltage_offset_mv),
            applied: format!("{:+} mV", applied.voltage_offset_mv),
        });
    }
    for (index, (req, app)) in requested
        .fan_curve
        .iter()
        .zip(&applied.fan_curve)
        .enumerate()
    {
        if req.temperature_c != app.temperature_c {
            diffs.push(TuningDiff {
                field: format!("Fan anchor {} temperature", index + 1),
                requested: format!("{} °C", req.temperature_c),
                applied: format!("{} °C", app.temperature_c),
            });
        }
        if req.duty_percent != app.duty_percent {
            diffs.push(TuningDiff {
                field: format!("Fan anchor {} duty", index + 1),
                requested: format!("{}%", req.duty_percent),
                applied: format!("{}%", app.duty_percent),
            });
        }
    }
    diffs
}

fn show_caps_table(ui: &mut Ui, caps: &AmdTuningCaps) {
    ui.strong("Declared OverDrive capabilities");
    Grid::new("amd-tuning-caps")
        .num_columns(2)
        .striped(true)
        .show(ui, |ui| {
            for (label, value) in [
                (
                    "Core min clock range",
                    format_range(caps.core_min_mhz.as_ref(), "MHz", false),
                ),
                (
                    "Core max clock range",
                    format_range(caps.core_max_mhz.as_ref(), "MHz", false),
                ),
                (
                    "Voltage offset range",
                    format_range(caps.voltage_offset_mv.as_ref(), "mV", true),
                ),
                (
                    "Fan temperature range",
                    format_range(caps.fan_temperature_c.as_ref(), "°C", false),
                ),
                (
                    "Fan duty range",
                    format_range(caps.fan_duty_percent.as_ref(), "%", false),
                ),
            ] {
                ui.label(label);
                ui.monospace(value);
                ui.end_row();
            }
        });
}

fn show_fan_plot(ui: &mut Ui, applied: &AmdTuning, draft: Option<&AmdTuning>) {
    let [applied_color, draft_color] = if ui.visuals().dark_mode {
        [
            Color32::from_rgb(99, 217, 207),
            Color32::from_rgb(255, 183, 103),
        ]
    } else {
        [
            Color32::from_rgb(0, 109, 109),
            Color32::from_rgb(158, 73, 13),
        ]
    };
    let applied_pts: Vec<[f64; 2]> = applied
        .fan_curve
        .iter()
        .map(|a| [f64::from(a.temperature_c), f64::from(a.duty_percent)])
        .collect();
    let draft_pts: Option<Vec<[f64; 2]>> = draft.map(|d| {
        d.fan_curve
            .iter()
            .map(|a| [f64::from(a.temperature_c), f64::from(a.duty_percent)])
            .collect()
    });
    Plot::new("amd-fan-curve-plot")
        .height(170.0)
        .min_size(egui::vec2(120.0, 140.0))
        .default_x_bounds(20.0, 100.0)
        .default_y_bounds(-4.0, 104.0)
        .x_axis_label("Temperature (°C)")
        .y_axis_label("Fan duty (%)")
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_axis_zoom_drag(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .show(ui, |plot| {
            let line = Line::new("Applied fan curve", applied_pts.clone())
                .color(applied_color)
                .width(2.0_f32);
            plot.line(if draft_pts.is_some() {
                line.style(LineStyle::dashed_loose())
            } else {
                line
            });
            plot.points(
                Points::new("Applied anchors", applied_pts)
                    .color(applied_color)
                    .radius(3.5_f32),
            );
            if let Some(points) = draft_pts {
                plot.line(
                    Line::new("Draft fan curve", points.clone())
                        .color(draft_color)
                        .width(2.5_f32),
                );
                plot.points(
                    Points::new("Draft anchors", points)
                        .color(draft_color)
                        .radius(4.0_f32),
                );
            }
        });
}

impl AmdTuningPanel {
    fn has_unsaved_draft(&self, sim_mode: bool) -> bool {
        sim_mode
            && self
                .state
                .as_ref()
                .zip(self.draft.as_ref())
                .is_some_and(|(applied, draft)| applied.tuning != *draft)
    }

    fn sync_dirty(&self, store: &mut Store) {
        let dirty = self.has_unsaved_draft(store.sim_mode());
        if store.dirty("amd_tuning") != dirty {
            store.set_dirty("amd_tuning", dirty);
        }
    }

    fn reconcile_connection(&mut self, store: &Store) {
        let connection = store
            .identity
            .as_ref()
            .filter(|_| store.connected && store.connection_epoch() > 0)
            .map(|id| (store.connection_epoch(), id.sim_mode));
        if self.connection != connection {
            self.lose_connection();
            self.connection = connection;
        }
    }

    pub fn hidden(&mut self, store: &mut Store) {
        self.reconcile_connection(store);
        if self.displayed.take().is_some() {
            self.inventory_due = None;
            self.devices.clear();
            self.verified = false;
            self.needs_refresh = true;
            if !store.gpu_in_flight_in(GpuScope::AmdTuning)
                && !self.refusal_probe.is_active()
                && self.pending_write.is_none()
            {
                store.reset_gpu_in(GpuScope::AmdTuning);
            }
        }
        self.sync_dirty(store);
    }

    fn lose_connection(&mut self) {
        self.devices.clear();
        self.selected = None;
        self.initial_selection = true;
        self.verified = false;
        self.needs_refresh = false;
        self.inventory_due = None;
        self.inventory_error = None;
        self.state = None;
        self.read_error = None;
        self.draft = None;
        self.pending_write = None;
        self.write_outcome = None;
        self.refusal_probe = RefusalProbe::Idle;
        self.copy_notice = None;
        self.displayed = None;
    }

    fn change_selection(&mut self, store: &mut Store, next: Option<GpuBinding>) {
        if next != self.selected {
            self.state = None;
            self.read_error = None;
            self.draft = None;
            self.pending_write = None;
            self.write_outcome = None;
            self.refusal_probe = RefusalProbe::Idle;
            self.copy_notice = None;
            self.displayed = None;
        }
        self.selected = next;
        self.verified = self.selected.is_some();
        store.select_gpu_in(GpuScope::AmdTuning, self.selected.as_ref());
    }

    fn queue_read(&mut self, store: &mut Store, binding: &GpuBinding) {
        if store.gpu_pending_in(GpuScope::AmdTuning, GpuMethod::AmdTuningRead) {
            return;
        }
        let req = AmdTuningRead {
            binding: binding.clone(),
            require_sim: store.sim_mode(),
        };
        if let Err(error) =
            store.request_gpu_in(GpuScope::AmdTuning, GpuRequest::AmdTuningRead(req))
        {
            self.read_error = Some(error);
        }
    }

    fn queue_sim_write(&mut self, store: &mut Store, binding: &GpuBinding, clamp: bool) {
        let Some(draft) = self.draft.clone() else {
            return;
        };
        let req = AmdTuningWrite {
            binding: binding.clone(),
            require_sim: true,
            tuning: draft.clone(),
            clamp,
        };
        match store.request_gpu_in(GpuScope::AmdTuning, GpuRequest::AmdTuningWrite(req)) {
            Ok(_) => {
                self.pending_write = Some(PendingWrite {
                    requested: draft,
                    clamp,
                });
                self.write_outcome = None;
            }
            Err(error) => {
                self.write_outcome = Some(WriteOutcome::Rejected {
                    clamp,
                    code: error.code,
                    message: error.message,
                });
            }
        }
    }

    fn queue_refusal_probe(&mut self, store: &mut Store, binding: &GpuBinding) {
        let before = self.state.clone().map(Box::new);
        let tuning = before
            .as_ref()
            .map_or_else(canonical_probe_tuning, |s| s.tuning.clone());
        let req = AmdTuningWrite {
            binding: binding.clone(),
            require_sim: false,
            tuning,
            clamp: false,
        };
        match store.request_gpu_in(GpuScope::AmdTuning, GpuRequest::AmdTuningWrite(req)) {
            Ok(_) => {
                self.refusal_probe = RefusalProbe::Sending { before };
            }
            Err(error) => {
                self.refusal_probe = RefusalProbe::Failed(format!(
                    "Physical write refusal check was blocked locally ({}): {}",
                    error.code, error.message
                ));
            }
        }
    }

    fn handle_read_reply(&mut self, reply: Result<GpuResponse, RpcError>) {
        let verifying = matches!(self.refusal_probe, RefusalProbe::VerifyingReadback { .. });
        match reply {
            Ok(GpuResponse::AmdTuning(state)) => {
                self.read_error = None;
                self.needs_refresh = false;
                if verifying {
                    let probe = std::mem::take(&mut self.refusal_probe);
                    if let RefusalProbe::VerifyingReadback {
                        before,
                        refusal_message,
                    } = probe
                    {
                        if *state == *before {
                            self.refusal_probe = RefusalProbe::Confirmed(format!(
                                "Physical write refused (-32004: {refusal_message}) and readback confirmed unchanged."
                            ));
                        } else {
                            self.refusal_probe = RefusalProbe::Failed(
                                "Physical write returned -32004, but subsequent readback changed."
                                    .into(),
                            );
                        }
                    }
                }
                if self.draft.is_none() {
                    self.draft = Some(state.tuning.clone());
                }
                self.state = Some(*state);
            }
            Err(error) => {
                if verifying {
                    self.refusal_probe = RefusalProbe::Failed(format!(
                        "Physical write returned -32004, but verification readback failed ({}): {}",
                        error.code, error.message
                    ));
                }
                if error.code == -32010 || error.code == -32005 {
                    self.verified = false;
                    self.inventory_due = None;
                }
                self.state = None;
                self.read_error = Some(error);
            }
            _ => unreachable!(),
        }
    }

    fn handle_write_reply(&mut self, store: &mut Store, reply: Result<GpuResponse, RpcError>) {
        if matches!(self.refusal_probe, RefusalProbe::Sending { .. }) {
            let probe = std::mem::take(&mut self.refusal_probe);
            let RefusalProbe::Sending { before } = probe else {
                unreachable!()
            };
            match reply {
                Err(error) if error.code == -32004 => {
                    if let (Some(before), Some(binding)) = (before, self.selected.clone()) {
                        self.refusal_probe = RefusalProbe::VerifyingReadback {
                            before,
                            refusal_message: error.message,
                        };
                        self.queue_read(store, &binding);
                    } else {
                        self.refusal_probe = RefusalProbe::Confirmed(format!(
                            "Physical write refused (-32004: {}); OverDrive readback remained unavailable.",
                            error.message
                        ));
                    }
                }
                Err(error) => {
                    self.refusal_probe = RefusalProbe::Failed(format!(
                        "Expected -32004 unsupported refusal, got error {} ({}).",
                        error.code, error.message
                    ));
                }
                Ok(GpuResponse::AmdTuning(applied)) => {
                    self.state = Some(*applied);
                    self.refusal_probe = RefusalProbe::Failed(
                        "Unexpectedly accepted a physical AMD tuning write.".into(),
                    );
                }
                _ => unreachable!(),
            }
            return;
        }
        let Some(pending) = self.pending_write.take() else {
            return;
        };
        match reply {
            Ok(GpuResponse::AmdTuning(applied)) => {
                let diffs = compute_tuning_diffs(&pending.requested, &applied.tuning);
                self.draft = Some(applied.tuning.clone());
                self.state = Some(*applied);
                self.read_error = None;
                self.write_outcome = Some(if pending.clamp && !diffs.is_empty() {
                    WriteOutcome::AppliedClamped { diffs }
                } else {
                    WriteOutcome::AppliedExact {
                        clamp_requested: pending.clamp,
                    }
                });
            }
            Err(error) => {
                if error.code == -32010 || error.code == -32005 {
                    self.verified = false;
                    self.inventory_due = None;
                }
                self.write_outcome = Some(WriteOutcome::Rejected {
                    clamp: pending.clamp,
                    code: error.code,
                    message: error.message,
                });
            }
            _ => unreachable!(),
        }
    }

    fn sync(&mut self, store: &mut Store, now: Instant) {
        self.reconcile_connection(store);
        if self.connection.is_none() {
            return;
        }
        if let Some(reply) = store.take_gpu_reply_in(GpuScope::AmdTuning, GpuMethod::Inventory) {
            match reply {
                Ok(GpuResponse::Observations(_, received))
                    if now.saturating_duration_since(received) > INVENTORY_INTERVAL =>
                {
                    self.verified = false;
                    self.devices.clear();
                    self.inventory_due = None;
                }
                Ok(GpuResponse::Observations(inventory, _)) => {
                    self.inventory_error = None;
                    self.devices = inventory
                        .devices
                        .into_iter()
                        .map(|obs| obs.binding)
                        .filter(|binding| binding.vendor == GpuVendor::Amd)
                        .collect();
                    let next = if self.initial_selection {
                        self.devices.first().cloned()
                    } else {
                        self.selected
                            .as_ref()
                            .filter(|b| self.devices.contains(b))
                            .cloned()
                    };
                    if next.is_some() {
                        self.initial_selection = false;
                    }
                    self.change_selection(store, next);
                }
                Err(error) => {
                    self.verified = false;
                    self.devices.clear();
                    self.displayed = None;
                    self.inventory_error = Some(rpc_message(&error));
                }
                _ => unreachable!(),
            }
        }
        if let Some(reply) = store.take_gpu_reply_in(GpuScope::AmdTuning, GpuMethod::AmdTuningRead)
        {
            self.handle_read_reply(reply);
        }
        if let Some(reply) = store.take_gpu_reply_in(GpuScope::AmdTuning, GpuMethod::AmdTuningWrite)
        {
            self.handle_write_reply(store, reply);
        }
        if self.inventory_due.is_none_or(|t| now >= t)
            && !store.gpu_pending_in(GpuScope::AmdTuning, GpuMethod::Inventory)
        {
            self.inventory_due = Some(now + INVENTORY_INTERVAL);
            if let Err(error) = store.request_gpu_in(GpuScope::AmdTuning, GpuRequest::Inventory) {
                self.inventory_error = Some(rpc_message(&error));
                self.verified = false;
            }
        }
        if let Some(binding) = self.selected.clone().filter(|_| self.verified) {
            if (self.needs_refresh || (self.state.is_none() && self.read_error.is_none()))
                && !self.refusal_probe.is_active()
                && !store.gpu_pending_in(GpuScope::AmdTuning, GpuMethod::AmdTuningRead)
            {
                self.needs_refresh = false;
                self.queue_read(store, &binding);
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        let now = Instant::now();
        self.sync(store, now);
        ui.heading("AMD OverDrive tuning");
        if self.connection.is_none() {
            self.sync_dirty(store);
            ui.label(if store.connected {
                "Waiting for a verified daemon identity."
            } else {
                "Connect to isgd to inspect AMD OverDrive tuning."
            });
            return;
        }

        let mut choice = None;
        ui.horizontal_wrapped(|ui| {
            let label = ui.strong("AMD GPU");
            ComboBox::from_id_salt("amd-tuning-device")
                .selected_text(
                    self.selected
                        .as_ref()
                        .filter(|_| self.verified)
                        .map_or_else(|| "Select AMD GPU".into(), |b| format!("AMD · {}", b.bdf)),
                )
                .show_ui(ui, |ui| {
                    for binding in &self.devices {
                        if ui
                            .selectable_label(
                                self.selected.as_ref() == Some(binding),
                                format!("AMD · {}", binding.bdf),
                            )
                            .clicked()
                        {
                            choice = Some(binding.clone());
                        }
                    }
                })
                .response
                .labelled_by(label.id);
            ui.label(if store.sim_mode() {
                "Simulated AMD GPU (sim-amdgpu)"
            } else {
                "Physical AMD GPU"
            });
            if let Some(binding) = self.selected.clone().filter(|_| self.verified) {
                let busy = store.gpu_in_flight_in(GpuScope::AmdTuning);
                if ui.add_enabled(!busy, Button::new("Refresh")).clicked() {
                    self.read_error = None;
                    self.copy_notice = None;
                    self.queue_read(store, &binding);
                }
                let can_copy = self.state.is_some();
                if ui
                    .add_enabled(can_copy, Button::new("Copy JSON"))
                    .on_hover_text("Copy current AmdTuningState as pretty JSON")
                    .clicked()
                {
                    if let Some(serialized) = self.state.as_ref().map(serde_json::to_string_pretty)
                    {
                        match serialized {
                            Ok(json) => {
                                ui.ctx().copy_text(json);
                                self.copy_notice =
                                    Some("Copied AMD tuning JSON to clipboard.".into());
                            }
                            Err(err) => {
                                self.copy_notice =
                                    Some(format!("Could not serialize AMD tuning JSON: {err}"));
                            }
                        }
                    }
                }
            }
        });
        if let Some(notice) = &self.copy_notice {
            ui.colored_label(ui.visuals().hyperlink_color, notice);
        }
        if let Some(binding) = choice.filter(|_| self.inventory_error.is_none()) {
            self.change_selection(store, Some(binding));
        }
        if let Some(error) = &self.inventory_error {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
        let Some(binding) = self.selected.clone().filter(|_| self.verified) else {
            self.sync_dirty(store);
            if self.inventory_error.is_none() {
                ui.label(
                    if store.gpu_pending_in(GpuScope::AmdTuning, GpuMethod::Inventory) {
                        "Reading GPU inventory…"
                    } else if self.devices.is_empty() {
                        "The daemon reported no AMD GPUs."
                    } else {
                        "Select an AMD GPU from the current inventory."
                    },
                );
            }
            return;
        };

        let target = (store.connection_epoch(), binding.clone());
        let seen = self.displayed.as_ref() == Some(&target);
        ui.small(format!(
            "Generation {} · UUID {}",
            binding.generation,
            binding.uuid.as_deref().unwrap_or("unavailable")
        ));

        ScrollArea::vertical()
            .id_salt("amd-tuning-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.push_id(
                    (
                        store.connection_epoch(),
                        binding.bdf.as_str(),
                        binding.generation,
                        binding.uuid.as_deref(),
                        store.sim_mode(),
                    ),
                    |ui| {
                        ui.separator();
                        if store.sim_mode() {
                            self.show_simulated(ui, store, &binding, seen);
                        } else {
                            self.show_physical(ui, store, &binding, seen);
                        }
                    },
                );
            });
        self.displayed = Some(target);
        self.sync_dirty(store);
    }

    fn show_physical(&mut self, ui: &mut Ui, store: &mut Store, binding: &GpuBinding, seen: bool) {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "Physical AMD OverDrive tuning is read-only; physical writes are unsupported by isgd.",
        );
        if let Some(error) = &self.read_error {
            let prefix = if error.code == -32004 {
                "Physical AMD OverDrive readback unavailable (-32004)"
            } else {
                "AMD OverDrive read failed"
            };
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("{prefix}: {}", rpc_message(error)),
            );
        } else if let Some(state) = &self.state {
            ui.strong("Current OverDrive state (read-only)");
            Grid::new("amd-physical-values")
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    ui.label("Core min clock");
                    ui.monospace(format!("{} MHz", state.tuning.core_min_mhz));
                    ui.end_row();
                    ui.label("Core max clock");
                    ui.monospace(format!("{} MHz", state.tuning.core_max_mhz));
                    ui.end_row();
                    ui.label("Voltage offset");
                    ui.monospace(format!("{:+} mV", state.tuning.voltage_offset_mv));
                    ui.end_row();
                });
            ui.add_space(6.0);
            ui.strong("5-anchor fan curve (read-only)");
            Grid::new("amd-physical-fan-curve")
                .num_columns(3)
                .striped(true)
                .show(ui, |ui| {
                    ui.strong("Anchor");
                    ui.strong("Temperature");
                    ui.strong("Duty");
                    ui.end_row();
                    for (index, anchor) in state.tuning.fan_curve.iter().enumerate() {
                        ui.label(format!("Anchor {}", index + 1));
                        ui.monospace(format!("{} °C", anchor.temperature_c));
                        ui.monospace(format!("{}%", anchor.duty_percent));
                        ui.end_row();
                    }
                });
            ui.add_space(4.0);
            show_fan_plot(ui, &state.tuning, None);
            ui.add_space(6.0);
            show_caps_table(ui, &state.capabilities);
        } else {
            ui.weak("Reading physical AMD OverDrive state…");
        }

        ui.separator();
        ui.strong("Physical write refusal verification");
        let busy = store.gpu_in_flight_in(GpuScope::AmdTuning) || self.refusal_probe.is_active();
        ui.horizontal_wrapped(|ui| {
            let can_probe = seen && store.can_write() && !busy;
            if ui
                .add_enabled(can_probe, Button::new("Verify physical write refusal"))
                .on_hover_text(
                    "Send a non-destructive amd.tuning.write to verify isgd refuses physical writes with -32004",
                )
                .clicked()
            {
                self.queue_refusal_probe(store, binding);
            }
            if !store.can_write() {
                ui.weak(if store.readonly {
                    "Local --readonly session blocks write requests before transport."
                } else {
                    "Local client read-only guard blocks write requests for Monitor sessions."
                });
            }
        });
        match &self.refusal_probe {
            RefusalProbe::Idle => {}
            RefusalProbe::Sending { .. } => {
                ui.weak("Sending non-destructive amd.tuning.write probe…");
            }
            RefusalProbe::VerifyingReadback { .. } => {
                ui.weak("Daemon returned -32004; verifying unchanged readback…");
            }
            RefusalProbe::Confirmed(detail) => {
                ui.label(RichText::new(detail.as_str()).strong());
            }
            RefusalProbe::Failed(detail) => {
                ui.colored_label(ui.visuals().error_fg_color, detail);
            }
        }
    }

    fn show_simulated(&mut self, ui: &mut Ui, store: &mut Store, binding: &GpuBinding, seen: bool) {
        ui.label(
            "Simulated AMD OverDrive (sim-amdgpu) · Test strict rejection or explicit clamping.",
        );
        if let Some(error) = &self.read_error {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("AMD OverDrive read failed: {}", rpc_message(error)),
            );
            return;
        }
        let Some(state) = self.state.clone() else {
            ui.weak("Reading simulated AMD OverDrive state…");
            return;
        };
        let draft = self
            .draft
            .get_or_insert_with(|| state.tuning.clone())
            .clone();
        let mut edited = draft;
        let editable = store.can_write();

        ui.add_enabled_ui(editable, |ui| {
            ui.strong("Core clocks and signed voltage offset");
            Grid::new("amd-sim-core-controls")
                .num_columns(3)
                .striped(true)
                .show(ui, |ui| {
                    ui.strong("Control");
                    ui.strong("Draft value");
                    ui.strong("Applied");
                    ui.end_row();

                    let min_label = ui.label("Core min clock");
                    ui.add(
                        DragValue::new(&mut edited.core_min_mhz)
                            .range(0..=10_000)
                            .speed(5.0)
                            .suffix(" MHz"),
                    )
                    .labelled_by(min_label.id);
                    ui.monospace(format!("{} MHz", state.tuning.core_min_mhz));
                    ui.end_row();

                    let max_label = ui.label("Core max clock");
                    ui.add(
                        DragValue::new(&mut edited.core_max_mhz)
                            .range(0..=10_000)
                            .speed(5.0)
                            .suffix(" MHz"),
                    )
                    .labelled_by(max_label.id);
                    ui.monospace(format!("{} MHz", state.tuning.core_max_mhz));
                    ui.end_row();

                    let mv_label = ui.label("Voltage offset");
                    ui.horizontal(|ui| {
                        ui.add(
                            DragValue::new(&mut edited.voltage_offset_mv)
                                .range(-500..=500)
                                .speed(1.0)
                                .suffix(" mV"),
                        )
                        .labelled_by(mv_label.id);
                        ui.monospace(format!("({:+} mV)", edited.voltage_offset_mv));
                    });
                    ui.monospace(format!("{:+} mV", state.tuning.voltage_offset_mv));
                    ui.end_row();
                });

            ui.add_space(6.0);
            ui.strong("5-anchor fan curve");
            Grid::new("amd-sim-fan-controls")
                .num_columns(4)
                .striped(true)
                .show(ui, |ui| {
                    ui.strong("Anchor");
                    ui.strong("Draft temp");
                    ui.strong("Draft duty");
                    ui.strong("Applied");
                    ui.end_row();
                    for (index, (draft_pt, applied_pt)) in edited
                        .fan_curve
                        .iter_mut()
                        .zip(&state.tuning.fan_curve)
                        .enumerate()
                    {
                        ui.label(format!("Anchor {}", index + 1));
                        ui.add(
                            DragValue::new(&mut draft_pt.temperature_c)
                                .range(-50..=150)
                                .speed(1.0)
                                .suffix(" °C"),
                        );
                        ui.add(
                            DragValue::new(&mut draft_pt.duty_percent)
                                .range(0..=120)
                                .speed(1.0)
                                .suffix("%"),
                        );
                        ui.monospace(format!(
                            "{} °C · {}%",
                            applied_pt.temperature_c, applied_pt.duty_percent
                        ));
                        ui.end_row();
                    }
                });
        });

        self.draft = Some(edited.clone());

        ui.separator();
        let order_error = edited.validate_order().err().map(|e| e.message);
        if let Some(reason) = &order_error {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("Invalid ordering: {reason}"),
            );
        }
        let busy = store.gpu_in_flight_in(GpuScope::AmdTuning);
        let can_apply = seen && store.can_write() && !busy && order_error.is_none();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(can_apply, Button::new("Apply (strict reject)"))
                .on_hover_text(
                    "Send amd.tuning.write with clamp=false; out-of-range or off-step values are rejected",
                )
                .clicked()
            {
                self.queue_sim_write(store, binding, false);
            }
            if ui
                .add_enabled(can_apply, Button::new("Apply with clamp"))
                .on_hover_text(
                    "Send amd.tuning.write with clamp=true and inspect requested vs clamped values",
                )
                .clicked()
            {
                self.queue_sim_write(store, binding, true);
            }
            if ui
                .add_enabled(!busy, Button::new("Reset draft"))
                .clicked()
            {
                self.draft = Some(state.tuning.clone());
                self.write_outcome = None;
                self.copy_notice = None;
            }
            if !store.can_write() {
                ui.weak(if store.readonly {
                    "Local --readonly session blocks write requests."
                } else {
                    "Administrator role is required to apply simulated AMD tuning."
                });
            }
        });
        if store.gpu_pending_in(GpuScope::AmdTuning, GpuMethod::AmdTuningWrite) {
            ui.weak("Applying AMD tuning write…");
        }
        match &self.write_outcome {
            None => {}
            Some(WriteOutcome::AppliedExact { clamp_requested }) => {
                ui.label(
                    RichText::new(if *clamp_requested {
                        "Applied (clamp requested; no clamping needed)"
                    } else {
                        "Applied (strict)"
                    })
                    .strong(),
                );
            }
            Some(WriteOutcome::AppliedClamped { diffs }) => {
                ui.colored_label(ui.visuals().warn_fg_color, "Applied with clamping");
                Grid::new("amd-clamp-diff")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        ui.strong("Field");
                        ui.strong("Requested -> Clamped");
                        ui.end_row();
                        for diff in diffs {
                            ui.label(&diff.field);
                            ui.monospace(format!("{} -> {}", diff.requested, diff.applied));
                            ui.end_row();
                        }
                    });
            }
            Some(WriteOutcome::Rejected {
                clamp,
                code,
                message,
            }) => {
                let heading = if *clamp {
                    "Rejected (clamp)"
                } else {
                    "Rejected (strict)"
                };
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("{heading} · Error {code}: {message}"),
                );
            }
        }
        ui.add_space(6.0);
        show_fan_plot(ui, &state.tuning, Some(&edited));
        ui.add_space(6.0);
        show_caps_table(ui, &state.capabilities);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Queued, Route};
    use egui::{
        CentralPanel, Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect,
    };
    use isg_protocol::{EffectiveRole, GpuObservation, GpuObservations, GpuQuery, WhoAmI};
    use serde::Serialize;

    fn amd_binding(generation: u64, simulated: bool) -> GpuBinding {
        GpuBinding {
            bdf: if simulated {
                "0000:7e:00.0"
            } else {
                "0000:03:00.0"
            }
            .parse()
            .unwrap(),
            uuid: simulated.then(|| "SIM-AMD-7E00".into()),
            generation,
            vendor: GpuVendor::Amd,
        }
    }

    fn amd_range(min: i32, max: i32, step: u32, origin: i32) -> AmdRange {
        AmdRange {
            min,
            max,
            step: Some(step),
            step_origin: Some(origin),
        }
    }

    fn fixture_state(binding: &GpuBinding, simulated: bool) -> AmdTuningState {
        AmdTuningState {
            binding: binding.clone(),
            simulated,
            capabilities: AmdTuningCaps {
                core_min_mhz: Some(amd_range(300, 2500, 25, 300)),
                core_max_mhz: Some(amd_range(500, 3000, 25, 500)),
                voltage_offset_mv: Some(amd_range(-150, 50, 5, 0)),
                fan_temperature_c: Some(amd_range(20, 100, 1, 20)),
                fan_duty_percent: Some(amd_range(0, 100, 1, 0)),
            },
            tuning: AmdTuning {
                core_min_mhz: 500,
                core_max_mhz: 2400,
                voltage_offset_mv: -25,
                fan_curve: [(35, 0), (50, 25), (65, 50), (80, 75), (95, 100)].map(
                    |(temperature_c, duty_percent)| AmdFanAnchor {
                        temperature_c,
                        duty_percent,
                    },
                ),
            },
        }
    }

    fn painted(frame: &FullOutput) -> Vec<(String, Rect)> {
        frame
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text)
                    if shape.clip_rect.intersects(text.visual_bounding_rect()) =>
                {
                    Some((text.galley.text().to_owned(), text.visual_bounding_rect()))
                }
                _ => None,
            })
            .collect()
    }

    fn find_label(frame: &FullOutput, needle: &str) -> Rect {
        painted(frame)
            .into_iter()
            .find(|(text, _)| text == needle)
            .unwrap_or_else(|| {
                let all: Vec<_> = painted(frame).into_iter().map(|(t, _)| t).collect();
                panic!("missing painted label {needle:?} in {all:?}")
            })
            .1
    }

    fn has_text(frame: &FullOutput, needle: &str) -> bool {
        painted(frame).iter().any(|(text, _)| text.contains(needle))
    }

    struct Harness {
        ctx: Context,
        panel: AmdTuningPanel,
        store: Store,
        binding: GpuBinding,
    }

    impl Harness {
        fn new(simulated: bool, role: EffectiveRole, readonly: bool) -> Self {
            let mut store = Store::new(readonly);
            store.online(
                1,
                Ok(WhoAmI {
                    can_write: role == EffectiveRole::Administrator,
                    effective_role: role,
                    sim_mode: simulated,
                }),
            );
            let binding = amd_binding(7, simulated);
            Self {
                ctx: Context::default(),
                panel: AmdTuningPanel::default(),
                store,
                binding,
            }
        }

        fn frame(&mut self, events: Vec<Event>) -> FullOutput {
            self.ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1240.0, 1400.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| self.panel.show(ui, &mut self.store));
                },
            )
        }

        fn snapshot(&mut self) -> FullOutput {
            let _ = self.frame(vec![]);
            self.frame(vec![])
        }

        fn click(&mut self, label: &str) {
            let pos = find_label(&self.snapshot(), label).center();
            for pressed in [true, false] {
                let _ = self.frame(vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ]);
            }
        }

        fn take(&mut self, method: &str) -> Queued {
            let queued = self
                .store
                .next_call(Instant::now())
                .unwrap_or_else(|| panic!("expected queued RPC {method}"));
            assert_eq!(queued.call.method, method);
            assert!(matches!(queued.route, Route::Gpu(_)));
            queued
        }

        fn reply(&mut self, queued: Queued, value: impl Serialize) {
            self.store.complete(
                queued,
                Ok(serde_json::to_value(value).unwrap()),
                Instant::now(),
            );
        }

        fn fail(&mut self, queued: Queued, code: i32, message: &str) {
            self.store
                .complete(queued, Err(RpcError::new(code, message)), Instant::now());
        }

        fn init_with_state(&mut self) -> AmdTuningState {
            let _ = self.frame(vec![]);
            let inv = self.take("gpu.inventory");
            assert_eq!(
                serde_json::from_value::<GpuQuery>(inv.call.params.clone()).unwrap(),
                GpuQuery {
                    device: None,
                    require_sim: self.store.sim_mode(),
                }
            );
            let nv_other = GpuBinding {
                bdf: "0000:01:00.0".parse().unwrap(),
                uuid: Some("GPU-NV".into()),
                generation: 2,
                vendor: GpuVendor::Nvidia,
            };
            self.reply(
                inv,
                GpuObservations {
                    simulated: self.store.sim_mode(),
                    devices: vec![
                        GpuObservation {
                            binding: nv_other,
                            provider: "nvml".into(),
                            readings: vec![],
                        },
                        GpuObservation {
                            binding: self.binding.clone(),
                            provider: if self.store.sim_mode() {
                                "sim-amdgpu"
                            } else {
                                "amdgpu-sysfs"
                            }
                            .into(),
                            readings: vec![],
                        },
                    ],
                },
            );
            self.panel.inventory_due = Some(Instant::now() + Duration::from_secs(3600));
            let _ = self.frame(vec![]);
            let read = self.take("amd.tuning.read");
            let state = fixture_state(&self.binding, self.store.sim_mode());
            self.reply(read, &state);
            let _ = self.snapshot();
            state
        }
    }

    #[test]
    fn physical_amd_renders_readonly_overdrive_and_admin_verifies_32004_refusal_with_unchanged_readback(
    ) {
        let mut gui = Harness::new(false, EffectiveRole::Administrator, false);
        let initial = gui.init_with_state();
        let frame = gui.snapshot();
        assert!(has_text(&frame, "AMD OverDrive tuning"));
        assert!(has_text(
            &frame,
            "Physical AMD OverDrive tuning is read-only"
        ));
        assert!(has_text(&frame, "500 MHz"));
        assert!(has_text(&frame, "2400 MHz"));
        assert!(has_text(&frame, "-25 mV"));
        assert!(has_text(&frame, "Anchor 5"));
        assert!(has_text(&frame, "95 °C"));
        assert!(has_text(&frame, "100%"));
        assert!(has_text(&frame, "-150..=+50 mV · step 5 mV from +0 mV"));
        // Physical AMD must never expose edit/apply controls.
        assert!(!has_text(&frame, "Apply (strict reject)"));
        assert!(!has_text(&frame, "Apply with clamp"));

        gui.click("Verify physical write refusal");
        let write = gui.take("amd.tuning.write");
        assert!(write.call.write);
        let req: AmdTuningWrite = serde_json::from_value(write.call.params.clone()).unwrap();
        assert_eq!(req.binding, gui.binding);
        assert!(!req.require_sim);
        assert!(!req.clamp);
        assert_eq!(req.tuning, initial.tuning);

        gui.fail(write, -32004, "physical AMD tuning writes are unavailable");
        let _ = gui.snapshot();
        let readback = gui.take("amd.tuning.read");
        gui.reply(readback, &initial);
        let verified = gui.snapshot();
        assert!(has_text(
            &verified,
            "Physical write refused (-32004: physical AMD tuning writes are unavailable) and readback confirmed unchanged."
        ));
    }

    #[test]
    fn physical_monitor_and_readonly_block_refusal_probe_locally() {
        for (role, readonly, expected_hint) in [
            (
                EffectiveRole::Monitor,
                false,
                "Local client read-only guard blocks write requests for Monitor sessions.",
            ),
            (
                EffectiveRole::Administrator,
                true,
                "Local --readonly session blocks write requests before transport.",
            ),
        ] {
            let mut gui = Harness::new(false, role, readonly);
            gui.init_with_state();
            let frame = gui.snapshot();
            assert!(has_text(&frame, expected_hint));
            gui.click("Verify physical write refusal");
            assert!(!gui
                .store
                .gpu_pending_in(GpuScope::AmdTuning, GpuMethod::AmdTuningWrite));
            assert!(!gui.store.gpu_in_flight_in(GpuScope::AmdTuning));
            let direct = gui.store.request_gpu_in(
                GpuScope::AmdTuning,
                GpuRequest::AmdTuningWrite(AmdTuningWrite {
                    binding: gui.binding.clone(),
                    require_sim: false,
                    tuning: canonical_probe_tuning(),
                    clamp: false,
                }),
            );
            assert_eq!(direct.unwrap_err().code, -32003);
        }
    }

    #[test]
    fn simulated_amd_supports_strict_reject_preserving_state_and_clamp_diff_display() {
        let mut gui = Harness::new(true, EffectiveRole::Administrator, false);
        let initial = gui.init_with_state();
        let frame = gui.snapshot();
        assert!(has_text(&frame, "Apply (strict reject)"));
        assert!(has_text(&frame, "Apply with clamp"));

        let draft = gui.panel.draft.as_mut().unwrap();
        draft.core_max_mhz = 2413;
        draft.voltage_offset_mv = -153;
        draft.fan_curve[4].temperature_c = 105;

        gui.click("Apply (strict reject)");
        let strict = gui.take("amd.tuning.write");
        let strict_req: AmdTuningWrite =
            serde_json::from_value(strict.call.params.clone()).unwrap();
        assert!(!strict_req.clamp);
        assert!(strict_req.require_sim);
        assert_eq!(strict_req.tuning.core_max_mhz, 2413);
        assert_eq!(strict_req.tuning.voltage_offset_mv, -153);
        gui.fail(
            strict,
            -32602,
            "AMD voltage_offset_mv value -153 is outside -150..=50",
        );
        let rejected = gui.snapshot();
        assert!(has_text(&rejected, "Rejected (strict)"));
        assert_eq!(gui.panel.state.as_ref(), Some(&initial));

        gui.click("Apply with clamp");
        let clamped_call = gui.take("amd.tuning.write");
        let clamp_req: AmdTuningWrite =
            serde_json::from_value(clamped_call.call.params.clone()).unwrap();
        assert!(clamp_req.clamp);
        assert_eq!(clamp_req.tuning.core_max_mhz, 2413);
        assert_eq!(clamp_req.tuning.voltage_offset_mv, -153);

        let mut clamped_state = initial.clone();
        clamped_state.tuning.core_max_mhz = 2425;
        clamped_state.tuning.voltage_offset_mv = -150;
        clamped_state.tuning.fan_curve[4].temperature_c = 100;
        gui.reply(clamped_call, &clamped_state);

        let applied = gui.snapshot();
        assert!(has_text(&applied, "Applied with clamping"));
        assert!(has_text(&applied, "2413 MHz -> 2425 MHz"));
        assert!(has_text(&applied, "-153 mV -> -150 mV"));
        assert!(has_text(&applied, "105 °C -> 100 °C"));
        assert_eq!(gui.panel.state.as_ref(), Some(&clamped_state));
    }

    #[test]
    fn physical_amd_with_32004_readback_still_verifies_write_refusal_with_canonical_probe() {
        let mut gui = Harness::new(false, EffectiveRole::Administrator, false);
        let _ = gui.frame(vec![]);
        let inv = gui.take("gpu.inventory");
        let binding = gui.binding.clone();
        gui.reply(
            inv,
            GpuObservations {
                simulated: false,
                devices: vec![GpuObservation {
                    binding: binding.clone(),
                    provider: "amdgpu-sysfs".into(),
                    readings: vec![],
                }],
            },
        );
        gui.panel.inventory_due = Some(Instant::now() + Duration::from_secs(3600));
        let _ = gui.frame(vec![]);
        let read = gui.take("amd.tuning.read");
        gui.fail(read, -32004, "OverDrive ppfeaturemask bit is disabled");
        let frame = gui.snapshot();
        assert!(has_text(
            &frame,
            "Physical AMD OverDrive readback unavailable (-32004)"
        ));

        gui.click("Verify physical write refusal");
        let write = gui.take("amd.tuning.write");
        let req: AmdTuningWrite = serde_json::from_value(write.call.params.clone()).unwrap();
        assert_eq!(req.tuning, canonical_probe_tuning());
        assert!(!req.clamp);
        gui.fail(write, -32004, "physical AMD tuning writes are unavailable");
        let verified = gui.snapshot();
        assert!(has_text(
            &verified,
            "Physical write refused (-32004: physical AMD tuning writes are unavailable); OverDrive readback remained unavailable."
        ));
    }

    #[test]
    fn physical_refusal_probe_flags_readback_change_and_unexpected_write_success() {
        let mut gui = Harness::new(false, EffectiveRole::Administrator, false);
        let initial = gui.init_with_state();
        gui.click("Verify physical write refusal");
        let write = gui.take("amd.tuning.write");
        gui.fail(write, -32004, "unsupported");
        let _ = gui.snapshot();
        let readback = gui.take("amd.tuning.read");
        let mut mutated = initial.clone();
        mutated.tuning.voltage_offset_mv = -30;
        gui.reply(readback, &mutated);
        let failed = gui.snapshot();
        assert!(has_text(
            &failed,
            "Physical write returned -32004, but subsequent readback changed."
        ));

        let mut gui2 = Harness::new(false, EffectiveRole::Administrator, false);
        let initial2 = gui2.init_with_state();
        gui2.click("Verify physical write refusal");
        let write2 = gui2.take("amd.tuning.write");
        gui2.reply(write2, &initial2);
        let unexpected = gui2.snapshot();
        assert!(has_text(
            &unexpected,
            "Unexpectedly accepted a physical AMD tuning write."
        ));
    }

    #[test]
    fn pre_v04_daemon_32601_and_simulated_invalid_order_or_monitor_guard_render_clearly() {
        let mut legacy = Harness::new(false, EffectiveRole::Monitor, false);
        let _ = legacy.frame(vec![]);
        let inv = legacy.take("gpu.inventory");
        legacy.fail(inv, -32601, "method not found");
        let frame = legacy.snapshot();
        assert!(has_text(
            &frame,
            "This daemon does not provide v0.4 AMD OverDrive tuning."
        ));

        let mut sim = Harness::new(true, EffectiveRole::Administrator, false);
        sim.init_with_state();
        sim.panel.draft.as_mut().unwrap().core_min_mhz = 2800;
        sim.panel.draft.as_mut().unwrap().core_max_mhz = 2000;
        let bad = sim.snapshot();
        assert!(has_text(&bad, "Invalid ordering:"));
        sim.click("Apply (strict reject)");
        assert!(!sim
            .store
            .gpu_pending_in(GpuScope::AmdTuning, GpuMethod::AmdTuningWrite));

        let mut monitor = Harness::new(true, EffectiveRole::Monitor, false);
        monitor.init_with_state();
        monitor.click("Apply with clamp");
        assert!(!monitor
            .store
            .gpu_pending_in(GpuScope::AmdTuning, GpuMethod::AmdTuningWrite));
    }

    #[test]
    fn hidden_resets_idle_lane_idempotently_and_never_fabricates_binding_from_device_caps() {
        let mut fresh = Harness::new(false, EffectiveRole::Monitor, false);
        fresh.store.devices.push(isg_protocol::DeviceCaps {
            identity: isg_protocol::DeviceIdentity {
                bdf: "0000:03:00.0".parse().unwrap(),
                uuid: "GPU-LEGACY-CAPS".into(),
                name: "Legacy Caps Entry".into(),
                generation: 99,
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
        let _ = fresh.frame(vec![]);
        assert!(fresh.panel.selected.is_none());
        assert!(fresh
            .store
            .gpu_pending_in(GpuScope::AmdTuning, GpuMethod::Inventory));

        let mut gui = Harness::new(false, EffectiveRole::Monitor, false);
        gui.init_with_state();
        gui.panel.hidden(&mut gui.store);
        assert!(!gui.panel.verified);
        assert!(gui.panel.needs_refresh);
        assert!(gui.panel.devices.is_empty());
        // Calling hidden again while already hidden is a no-op.
        gui.panel.hidden(&mut gui.store);
        assert!(!gui.panel.verified);
    }

    #[test]
    fn hidden_on_same_frame_as_refusal_probe_reply_preserves_reply_and_does_not_wedge() {
        let mut gui = Harness::new(false, EffectiveRole::Administrator, false);
        let initial = gui.init_with_state();

        gui.click("Verify physical write refusal");
        let write = gui.take("amd.tuning.write");
        // Reply lands in lane.replies before the UI renders (same frame as switching tabs).
        gui.fail(write, -32004, "physical AMD tuning writes are unavailable");
        assert!(gui.panel.refusal_probe.is_active());

        // Switching away must not reset the lane and drop the waiting refusal reply.
        gui.panel.hidden(&mut gui.store);
        assert!(gui.panel.refusal_probe.is_active());

        // Returning to AMD tuning consumes the -32004 reply, triggers verification readback,
        // and refreshes inventory without wedging refusal_probe.
        let _ = gui.frame(vec![]);
        let readback = gui.take("amd.tuning.read");
        let inv = gui.take("gpu.inventory");
        gui.reply(
            inv,
            GpuObservations {
                simulated: false,
                devices: vec![GpuObservation {
                    binding: gui.binding.clone(),
                    provider: "amdgpu-sysfs".into(),
                    readings: vec![],
                }],
            },
        );
        gui.panel.inventory_due = Some(Instant::now() + Duration::from_secs(3600));
        gui.reply(readback, &initial);

        let verified = gui.snapshot();
        assert!(!gui.panel.refusal_probe.is_active());
        assert!(has_text(
            &verified,
            "Physical write refused (-32004: physical AMD tuning writes are unavailable) and readback confirmed unchanged."
        ));
    }

    #[test]
    fn simulated_unsaved_draft_syncs_dirty_flag_and_copy_json_copies_state() {
        let mut gui = Harness::new(true, EffectiveRole::Administrator, false);
        let initial = gui.init_with_state();
        assert!(!gui.panel.has_unsaved_draft(true));
        assert!(!gui.store.dirty("amd_tuning"));

        // Diverging simulated draft marks amd_tuning dirty even on an AMD-only host.
        gui.panel.draft.as_mut().unwrap().core_max_mhz = 2450;
        let _ = gui.snapshot();
        assert!(gui.panel.has_unsaved_draft(true));
        assert!(gui.store.dirty("amd_tuning"));

        // Reset draft clears the dirty flag.
        gui.click("Reset draft");
        let _ = gui.snapshot();
        assert!(!gui.panel.has_unsaved_draft(true));
        assert!(!gui.store.dirty("amd_tuning"));

        // Applying a modified draft also clears the dirty flag once accepted.
        gui.panel.draft.as_mut().unwrap().core_max_mhz = 2425;
        let _ = gui.snapshot();
        assert!(gui.store.dirty("amd_tuning"));
        gui.click("Apply (strict reject)");
        let write = gui.take("amd.tuning.write");
        let mut updated = initial.clone();
        updated.tuning.core_max_mhz = 2425;
        gui.reply(write, &updated);
        let _ = gui.snapshot();
        assert!(!gui.panel.has_unsaved_draft(true));
        assert!(!gui.store.dirty("amd_tuning"));

        // Copy JSON emits exact AmdTuningState JSON to clipboard.
        let pos = find_label(&gui.snapshot(), "Copy JSON").center();
        let _ = gui.frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        let copied_frame = gui.frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ]);
        let copied = copied_frame
            .platform_output
            .commands
            .iter()
            .find_map(|cmd| match cmd {
                egui::OutputCommand::CopyText(text) => Some(text.as_str()),
                _ => None,
            })
            .expect("expected CopyText command");
        let parsed: AmdTuningState = serde_json::from_str(copied).unwrap();
        assert_eq!(parsed, updated);
        let after = gui.snapshot();
        assert!(has_text(&after, "Copied AMD tuning JSON to clipboard."));
    }

    #[test]
    fn hidden_reconciles_connection_and_clears_stale_epoch_draft_dirty_flag() {
        let mut gui = Harness::new(true, EffectiveRole::Administrator, false);
        let _ = gui.init_with_state();
        gui.panel.draft.as_mut().unwrap().core_max_mhz = 2450;
        let _ = gui.snapshot();
        assert!(gui.panel.has_unsaved_draft(true));
        assert!(gui.store.dirty("amd_tuning"));

        // Switching tabs within the same sim epoch preserves the unsaved draft and dirty dot.
        gui.panel.hidden(&mut gui.store);
        assert!(gui.panel.has_unsaved_draft(true));
        assert!(gui.store.dirty("amd_tuning"));

        // Disconnecting and reconnecting to a new simulator epoch while still hidden must clear
        // the stale epoch-1 draft and must not re-assert "amd_tuning" dirty.
        gui.store.offline(1, "disconnected".into());
        assert!(!gui.store.dirty("amd_tuning"));
        gui.store.online(
            2,
            Ok(WhoAmI {
                can_write: true,
                effective_role: EffectiveRole::Administrator,
                sim_mode: true,
            }),
        );
        gui.panel.hidden(&mut gui.store);
        assert!(gui.panel.state.is_none());
        assert!(gui.panel.draft.is_none());
        assert!(!gui.panel.has_unsaved_draft(true));
        assert!(!gui.store.dirty("amd_tuning"));

        // Disconnecting while hidden with no immediate reconnect also clears cleanly.
        let mut offline_case = Harness::new(true, EffectiveRole::Administrator, false);
        let _ = offline_case.init_with_state();
        offline_case.panel.draft.as_mut().unwrap().core_max_mhz = 2475;
        let _ = offline_case.snapshot();
        assert!(offline_case.store.dirty("amd_tuning"));
        offline_case.panel.hidden(&mut offline_case.store);
        assert!(offline_case.store.dirty("amd_tuning"));
        offline_case.store.offline(1, "disconnected".into());
        offline_case.panel.hidden(&mut offline_case.store);
        assert!(offline_case.panel.state.is_none());
        assert!(offline_case.panel.draft.is_none());
        assert!(!offline_case.store.dirty("amd_tuning"));
    }
}
