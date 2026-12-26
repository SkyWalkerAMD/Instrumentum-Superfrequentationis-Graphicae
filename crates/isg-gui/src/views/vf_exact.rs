use crate::state::{GpuMethod, GpuRequest, GpuResponse, GpuScope, Store};
use egui::{Button, Color32, ComboBox, DragValue, Grid, RichText, Ui};
use egui_plot::{Line, LineStyle, MarkerShape, Plot, Points};
use isg_protocol::{
    GpuBinding, GpuVendor, RpcError, VfAdjustment, VfDomain, VfLock, VfRead, VfResult, VfTable,
    VfWrite, MAX_VF_POINTS,
};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const INVENTORY_INTERVAL: Duration = Duration::from_secs(3);
const VF_PAGE_SIZE: usize = 16;

const ALL_DOMAINS: [VfDomain; 5] = [
    VfDomain::Graphics,
    VfDomain::Memory,
    VfDomain::Crossbar,
    VfDomain::System,
    VfDomain::Video,
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum WriteFeedback {
    Applied {
        count: usize,
        sampled_at_ns: u64,
        source: String,
    },
    Failed(String),
}

pub(crate) struct VfExactSection {
    connection: Option<(u64, bool)>,
    devices: Vec<GpuBinding>,
    selected: Option<GpuBinding>,
    initial_selection: bool,
    verified: bool,
    inventory_due: Option<Instant>,
    inventory_error: Option<String>,
    domain: VfDomain,
    active_table: VfTable,
    auto_read_done: bool,
    read_both_followup: bool,
    base: Option<VfResult>,
    current: Option<VfResult>,
    read_error: Option<RpcError>,
    unsupported_lockout: Option<String>,
    staged: BTreeMap<u16, i32>,
    stage_index: u16,
    stage_offset_mhz: i32,
    pending_read_domain: Option<VfDomain>,
    pending_write_domain: Option<VfDomain>,
    pending_write_count: Option<usize>,
    write_feedback: Option<WriteFeedback>,
    copy_notice: Option<String>,
    page: usize,
    displayed: Option<(u64, GpuBinding, VfDomain)>,
}

impl Default for VfExactSection {
    fn default() -> Self {
        Self {
            connection: None,
            devices: Vec::new(),
            selected: None,
            initial_selection: true,
            verified: false,
            inventory_due: None,
            inventory_error: None,
            domain: VfDomain::Graphics,
            active_table: VfTable::Current,
            auto_read_done: false,
            read_both_followup: false,
            base: None,
            current: None,
            read_error: None,
            unsupported_lockout: None,
            staged: BTreeMap::new(),
            stage_index: 0,
            stage_offset_mhz: 0,
            pending_read_domain: None,
            pending_write_domain: None,
            pending_write_count: None,
            write_feedback: None,
            copy_notice: None,
            page: 0,
            displayed: None,
        }
    }
}

fn domain_label(domain: VfDomain) -> &'static str {
    match domain {
        VfDomain::Graphics => "Graphics",
        VfDomain::Memory => "Memory",
        VfDomain::Crossbar => "Crossbar",
        VfDomain::System => "System",
        VfDomain::Video => "Video",
    }
}

fn table_label(table: VfTable) -> &'static str {
    match table {
        VfTable::Current => "Current",
        VfTable::Base => "Base",
    }
}

fn lock_label(lock: &VfLock) -> String {
    match *lock {
        VfLock::None => "None".into(),
        VfLock::Node { index } => format!("Node #{index}"),
        VfLock::Frequency { mhz } => format!("{mhz} MHz"),
    }
}

fn rpc_message(error: &RpcError) -> String {
    if error.code == -32601 {
        "This daemon does not provide v0.4 exact V/F table RPCs.".into()
    } else {
        error.message.clone()
    }
}

impl VfExactSection {
    pub(crate) fn has_staged(&self) -> bool {
        !self.staged.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn stage_point_for_test(&mut self, index: u16, offset_mhz: i32) {
        self.staged.insert(index, offset_mhz);
    }

    #[cfg(test)]
    pub(crate) fn clear_staged_for_test(&mut self) {
        self.staged.clear();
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

    pub(crate) fn hidden(&mut self, store: &mut Store) {
        self.reconcile_connection(store);
        if self.displayed.take().is_some() {
            self.inventory_due = None;
            self.devices.clear();
            self.verified = false;
            self.read_both_followup = false;
            if !store.gpu_in_flight_in(GpuScope::VfExact) && self.pending_write_count.is_none() {
                self.pending_read_domain = None;
                self.pending_write_domain = None;
                store.reset_gpu_in(GpuScope::VfExact);
            }
        }
    }

    fn clear_table_state(&mut self) {
        self.auto_read_done = false;
        self.read_both_followup = false;
        self.base = None;
        self.current = None;
        self.read_error = None;
        self.unsupported_lockout = None;
        self.staged.clear();
        self.pending_write_count = None;
        self.write_feedback = None;
        self.copy_notice = None;
        self.page = 0;
        self.displayed = None;
    }

    fn lose_connection(&mut self) {
        self.devices.clear();
        self.selected = None;
        self.initial_selection = true;
        self.verified = false;
        self.inventory_due = None;
        self.inventory_error = None;
        self.pending_read_domain = None;
        self.pending_write_domain = None;
        self.clear_table_state();
    }

    fn change_selection(&mut self, store: &mut Store, next: Option<GpuBinding>) {
        if next != self.selected {
            self.pending_read_domain = None;
            self.pending_write_domain = None;
            self.clear_table_state();
        }
        self.selected = next;
        self.verified = self.selected.is_some();
        store.select_gpu_in(GpuScope::VfExact, self.selected.as_ref());
    }

    fn change_domain(&mut self, next: VfDomain) {
        if next != self.domain {
            self.domain = next;
            self.clear_table_state();
        }
    }

    fn queue_read(&mut self, store: &mut Store, binding: &GpuBinding, table: VfTable) {
        if store.gpu_pending_in(GpuScope::VfExact, GpuMethod::VfRead) {
            return;
        }
        let req = VfRead {
            binding: binding.clone(),
            domain: self.domain,
            table,
            require_sim: store.sim_mode(),
        };
        match store.request_gpu_in(GpuScope::VfExact, GpuRequest::VfRead(req)) {
            Ok(_) => {
                self.pending_read_domain = Some(self.domain);
            }
            Err(error) => {
                self.read_both_followup = false;
                self.read_error = Some(error);
            }
        }
    }

    fn build_write(&self, binding: &GpuBinding, simulated: bool) -> VfWrite {
        VfWrite {
            binding: binding.clone(),
            domain: self.domain,
            points: self
                .staged
                .iter()
                .map(|(&index, &offset_mhz)| VfAdjustment { index, offset_mhz })
                .collect(),
            require_sim: simulated,
        }
    }

    fn queue_write(&mut self, store: &mut Store, binding: &GpuBinding) {
        if !store.sim_mode() || self.staged.is_empty() {
            return;
        }
        let req = self.build_write(binding, true);
        if let Err(error) = req.validate() {
            self.write_feedback = Some(WriteFeedback::Failed(error.message));
            return;
        }
        let count = req.points.len();
        match store.request_gpu_in(GpuScope::VfExact, GpuRequest::VfWrite(req)) {
            Ok(_) => {
                self.pending_write_count = Some(count);
                self.pending_write_domain = Some(self.domain);
                self.write_feedback = None;
            }
            Err(error) => {
                self.write_feedback = Some(WriteFeedback::Failed(format!(
                    "V/F write blocked ({}): {}",
                    error.code, error.message
                )));
            }
        }
    }

    fn sync(&mut self, store: &mut Store, now: Instant) {
        self.reconcile_connection(store);
        if self.connection.is_none() {
            return;
        }
        if let Some(reply) = store.take_gpu_reply_in(GpuScope::VfExact, GpuMethod::Inventory) {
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
                        .filter(|binding| binding.vendor == GpuVendor::Nvidia)
                        .collect();
                    let next = if self.initial_selection {
                        store
                            .selected
                            .as_ref()
                            .and_then(|bdf| self.devices.iter().find(|b| &b.bdf == bdf).cloned())
                            .or_else(|| self.devices.first().cloned())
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
        if let Some(reply) = store.take_gpu_reply_in(GpuScope::VfExact, GpuMethod::VfRead) {
            let reply_domain = self.pending_read_domain.take();
            match reply {
                Ok(GpuResponse::Vf(result)) => {
                    if result.domain == self.domain {
                        self.read_error = None;
                        self.unsupported_lockout = None;
                        let table = result.table;
                        match table {
                            VfTable::Base => self.base = Some(*result),
                            VfTable::Current => self.current = Some(*result),
                        }
                        if self.read_both_followup && table == VfTable::Base {
                            self.read_both_followup = false;
                            if let Some(binding) = self.selected.clone().filter(|_| self.verified) {
                                self.queue_read(store, &binding, VfTable::Current);
                            }
                        }
                    }
                }
                Err(error) => {
                    if reply_domain.is_none_or(|domain| domain == self.domain) {
                        self.read_both_followup = false;
                        if error.code == -32004 {
                            self.unsupported_lockout = Some(error.message.clone());
                            self.staged.clear();
                        }
                        if error.code == -32010 || error.code == -32005 {
                            self.verified = false;
                            self.inventory_due = None;
                        }
                        self.read_error = Some(error);
                    }
                }
                _ => unreachable!(),
            }
        }
        if let Some(reply) = store.take_gpu_reply_in(GpuScope::VfExact, GpuMethod::VfWrite) {
            let count = self.pending_write_count.take().unwrap_or(0);
            let reply_domain = self.pending_write_domain.take();
            match reply {
                Ok(GpuResponse::Vf(result)) => {
                    if result.domain == self.domain {
                        let sampled_at_ns = result.sampled_at_ns;
                        let source = result.source.clone();
                        self.current = Some(*result);
                        self.active_table = VfTable::Current;
                        self.staged.clear();
                        self.read_error = None;
                        self.unsupported_lockout = None;
                        self.write_feedback = Some(WriteFeedback::Applied {
                            count,
                            sampled_at_ns,
                            source,
                        });
                    }
                }
                Err(error) => {
                    if reply_domain.is_none_or(|domain| domain == self.domain) {
                        if error.code == -32004 {
                            self.unsupported_lockout = Some(error.message.clone());
                            self.staged.clear();
                        }
                        if error.code == -32010 || error.code == -32005 {
                            self.verified = false;
                            self.inventory_due = None;
                        }
                        self.write_feedback = Some(WriteFeedback::Failed(format!(
                            "V/F write failed ({}): {}",
                            error.code, error.message
                        )));
                    }
                }
                _ => unreachable!(),
            }
        }
        if self.inventory_due.is_none_or(|t| now >= t)
            && !store.gpu_pending_in(GpuScope::VfExact, GpuMethod::Inventory)
        {
            self.inventory_due = Some(now + INVENTORY_INTERVAL);
            if let Err(error) = store.request_gpu_in(GpuScope::VfExact, GpuRequest::Inventory) {
                self.inventory_error = Some(rpc_message(&error));
                self.verified = false;
            }
        }
        if let Some(binding) = self.selected.clone().filter(|_| self.verified) {
            if !self.auto_read_done
                && self.current.is_none()
                && self.base.is_none()
                && self.read_error.is_none()
                && !store.gpu_pending_in(GpuScope::VfExact, GpuMethod::VfRead)
            {
                self.auto_read_done = true;
                self.queue_read(store, &binding, self.active_table);
            }
        }
    }

    pub(crate) fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        let now = Instant::now();
        self.sync(store, now);

        if self.connection.is_none() {
            ui.label(if store.connected {
                "Waiting for a verified daemon identity."
            } else {
                "Connect to isgd to inspect exact v0.4 NVIDIA V/F tables."
            });
            return;
        }

        let mut choice = None;
        let mut next_domain = self.domain;
        ui.horizontal_wrapped(|ui| {
            let gpu_label = ui.strong("NVIDIA GPU");
            ComboBox::from_id_salt("vf-exact-device")
                .selected_text(
                    self.selected
                        .as_ref()
                        .filter(|_| self.verified)
                        .map_or_else(
                            || "Select NVIDIA GPU".into(),
                            |b| format!("NVIDIA · {}", b.bdf),
                        ),
                )
                .show_ui(ui, |ui| {
                    for binding in &self.devices {
                        if ui
                            .selectable_label(
                                self.selected.as_ref() == Some(binding),
                                format!("NVIDIA · {}", binding.bdf),
                            )
                            .clicked()
                        {
                            choice = Some(binding.clone());
                        }
                    }
                })
                .response
                .labelled_by(gpu_label.id);

            ui.separator();
            let domain_lbl = ui.strong("Domain");
            let domain_busy = store.gpu_in_flight_in(GpuScope::VfExact);
            ui.add_enabled_ui(!domain_busy, |ui| {
                ComboBox::from_id_salt("vf-exact-domain")
                    .selected_text(domain_label(self.domain))
                    .show_ui(ui, |ui| {
                        for domain in ALL_DOMAINS {
                            ui.selectable_value(&mut next_domain, domain, domain_label(domain));
                        }
                    })
                    .response
                    .labelled_by(domain_lbl.id);
            });

            ui.separator();
            ui.label(if store.sim_mode() {
                "Simulated NVIDIA GPU"
            } else {
                "Hardware NVIDIA GPU"
            });
        });

        if let Some(binding) = choice.filter(|_| self.inventory_error.is_none()) {
            self.change_selection(store, Some(binding));
        }
        if next_domain != self.domain {
            self.change_domain(next_domain);
        }
        if let Some(error) = &self.inventory_error {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
        let Some(binding) = self.selected.clone().filter(|_| self.verified) else {
            if self.inventory_error.is_none() {
                ui.label(
                    if store.gpu_pending_in(GpuScope::VfExact, GpuMethod::Inventory) {
                        "Reading GPU inventory…"
                    } else if self.devices.is_empty() {
                        "The daemon reported no NVIDIA GPUs."
                    } else {
                        "Select an NVIDIA GPU from the current inventory."
                    },
                );
            }
            return;
        };

        let target = (store.connection_epoch(), binding.clone(), self.domain);
        let seen = self.displayed.as_ref() == Some(&target);
        ui.small(format!(
            "Generation {} · UUID {}",
            binding.generation,
            binding.uuid.as_deref().unwrap_or("unavailable")
        ));

        ui.push_id(
            (
                store.connection_epoch(),
                binding.bdf.as_str(),
                binding.generation,
                binding.uuid.as_deref(),
                self.domain,
                store.sim_mode(),
            ),
            |ui| {
                let busy = store.gpu_in_flight_in(GpuScope::VfExact);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Table");
                    ui.selectable_value(&mut self.active_table, VfTable::Current, "Current");
                    ui.selectable_value(&mut self.active_table, VfTable::Base, "Base");
                    ui.separator();
                    if ui
                        .add_enabled(!busy, Button::new("Read Current"))
                        .clicked()
                    {
                        self.active_table = VfTable::Current;
                        self.read_both_followup = false;
                        self.queue_read(store, &binding, VfTable::Current);
                    }
                    if ui.add_enabled(!busy, Button::new("Read Base")).clicked() {
                        self.active_table = VfTable::Base;
                        self.read_both_followup = false;
                        self.queue_read(store, &binding, VfTable::Base);
                    }
                    if ui
                        .add_enabled(!busy, Button::new("Read Base & Current"))
                        .clicked()
                    {
                        self.active_table = VfTable::Current;
                        self.read_both_followup = true;
                        self.queue_read(store, &binding, VfTable::Base);
                    }
                    let can_copy = self.active_result().is_some();
                    if ui
                        .add_enabled(can_copy, Button::new("Copy JSON"))
                        .on_hover_text("Copy active VfResult as pretty JSON")
                        .clicked()
                    {
                        let copy = self.active_result().map(|result| {
                            (
                                result.domain,
                                result.table,
                                serde_json::to_string_pretty(result),
                            )
                        });
                        if let Some((domain, table, serialized)) = copy {
                            match serialized {
                                Ok(json) => {
                                    ui.ctx().copy_text(json);
                                    self.copy_notice = Some(format!(
                                        "Copied {} / {} V/F JSON to clipboard.",
                                        domain_label(domain),
                                        table_label(table)
                                    ));
                                }
                                Err(err) => {
                                    self.copy_notice =
                                        Some(format!("Could not serialize V/F JSON: {err}"));
                                }
                            }
                        }
                    }
                });

                if let Some(notice) = &self.copy_notice {
                    ui.colored_label(ui.visuals().hyperlink_color, notice);
                }

                if !store.sim_mode() {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "Physical NVIDIA exact V/F table is unsupported (-32004); exact V/F reads and writes are unavailable on hardware.",
                    );
                }

                if let Some(reason) = &self.unsupported_lockout {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Exact V/F table unsupported (-32004): {reason}"),
                    );
                } else if let Some(error) = &self.read_error {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("V/F read failed ({}): {}", error.code, rpc_message(error)),
                    );
                }

                self.show_provenance(ui);
                self.show_plot(ui);

                if store.sim_mode() && self.unsupported_lockout.is_none() {
                    ui.separator();
                    self.show_sim_staging(ui, store, &binding, seen);
                }

                ui.separator();
                self.show_table(ui, store.sim_mode() && store.can_write() && self.unsupported_lockout.is_none());
            },
        );
        self.displayed = Some(target);
    }

    fn active_result(&self) -> Option<&VfResult> {
        match self.active_table {
            VfTable::Current => self.current.as_ref().or(self.base.as_ref()),
            VfTable::Base => self.base.as_ref().or(self.current.as_ref()),
        }
    }

    fn show_provenance(&self, ui: &mut Ui) {
        let Some(result) = self.active_result() else {
            ui.weak("No exact V/F table loaded yet. Click Read Current or Read Base.");
            return;
        };
        ui.separator();
        ui.strong(format!(
            "Provenance · {} / {}",
            domain_label(result.domain),
            table_label(result.table)
        ));
        Grid::new("vf-exact-provenance")
            .num_columns(2)
            .striped(true)
            .show(ui, |ui| {
                ui.label("Source");
                ui.monospace(&result.source);
                ui.end_row();

                ui.label("Cache state");
                ui.monospace(if result.cached {
                    "Cached"
                } else {
                    "Fresh (uncached)"
                });
                ui.end_row();

                ui.label("Cache age");
                ui.monospace(format!("{} ms", result.cache_age_ms));
                ui.end_row();

                ui.label("Sampled at");
                ui.monospace(format!("{} ns", result.sampled_at_ns));
                ui.end_row();

                ui.label("Mode / Lock");
                ui.monospace(format!(
                    "{} · {} · {} points",
                    if result.simulated {
                        "Simulated"
                    } else {
                        "Hardware"
                    },
                    lock_label(&result.curve.lock),
                    result.curve.points.len()
                ));
                ui.end_row();
            });
        let other = match result.table {
            VfTable::Current => self.base.as_ref(),
            VfTable::Base => self.current.as_ref(),
        };
        if let Some(other) = other {
            ui.small(format!(
                "{} also loaded · {} · {} · cache age {} ms · sampled at {} ns",
                table_label(other.table),
                other.source,
                if other.cached { "Cached" } else { "Fresh" },
                other.cache_age_ms,
                other.sampled_at_ns
            ));
        }
    }

    fn show_plot(&self, ui: &mut Ui) {
        if self.base.is_none() && self.current.is_none() {
            return;
        }
        let [current_color, base_color, staged_color] = if ui.visuals().dark_mode {
            [
                Color32::from_rgb(99, 217, 207),
                Color32::from_rgb(255, 183, 103),
                Color32::from_rgb(255, 140, 140),
            ]
        } else {
            [
                Color32::from_rgb(0, 109, 109),
                Color32::from_rgb(158, 73, 13),
                Color32::from_rgb(180, 40, 40),
            ]
        };
        ui.add_space(4.0);
        Plot::new("vf-exact-plot")
            .height(220.0)
            .min_size(egui::vec2(120.0, 150.0))
            .x_axis_label("Voltage (mV)")
            .y_axis_label("Frequency (MHz)")
            .allow_drag(false)
            .allow_zoom(false)
            .allow_scroll(false)
            .allow_axis_zoom_drag(false)
            .allow_boxed_zoom(false)
            .allow_double_click_reset(false)
            .show(ui, |plot| {
                if let Some(base) = &self.base {
                    let pts: Vec<[f64; 2]> = base
                        .curve
                        .points
                        .iter()
                        .map(|p| [p.mv, p.base_mhz + p.offset_mhz])
                        .collect();
                    plot.line(
                        Line::new("Base curve", pts)
                            .color(base_color)
                            .width(2.0_f32)
                            .style(LineStyle::dashed_loose()),
                    );
                }
                if let Some(current) = &self.current {
                    let pts: Vec<[f64; 2]> = current
                        .curve
                        .points
                        .iter()
                        .map(|p| [p.mv, p.base_mhz + p.offset_mhz])
                        .collect();
                    plot.line(
                        Line::new("Current curve", pts)
                            .color(current_color)
                            .width(2.5_f32),
                    );
                    if !self.staged.is_empty() {
                        let staged_pts: Vec<[f64; 2]> = self
                            .staged
                            .iter()
                            .filter_map(|(&index, &offset)| {
                                let p = current.curve.points.get(usize::from(index))?;
                                Some([p.mv, p.base_mhz + f64::from(offset)])
                            })
                            .collect();
                        plot.points(
                            Points::new("Staged sparse edits", staged_pts)
                                .color(staged_color)
                                .shape(MarkerShape::Diamond)
                                .radius(5.0_f32),
                        );
                    }
                }
            });
    }

    fn show_sim_staging(
        &mut self,
        ui: &mut Ui,
        store: &mut Store,
        binding: &GpuBinding,
        seen: bool,
    ) {
        ui.strong("Simulated sparse vf.write staging");
        if !store.can_write() {
            ui.weak(if store.readonly {
                "Local --readonly session blocks sparse vf.write requests."
            } else {
                "Administrator role is required to submit sparse vf.write requests."
            });
            return;
        }
        let Some(point_count) = self.current.as_ref().map(|c| c.curve.points.len()) else {
            ui.weak("Read Current table before staging sparse V/F point offsets.");
            return;
        };
        let max_index = point_count.saturating_sub(1).min(MAX_VF_POINTS - 1) as u16;
        self.stage_index = self.stage_index.min(max_index);

        ui.horizontal_wrapped(|ui| {
            let idx_label = ui.label("Point index");
            ui.add(DragValue::new(&mut self.stage_index).range(0..=max_index))
                .labelled_by(idx_label.id);
            let off_label = ui.label("Offset");
            ui.add(
                DragValue::new(&mut self.stage_offset_mhz)
                    .range(-1000..=1000)
                    .speed(1.0)
                    .suffix(" MHz"),
            )
            .labelled_by(off_label.id);
            if ui.button("Stage point").clicked() {
                self.staged.insert(self.stage_index, self.stage_offset_mhz);
                self.write_feedback = None;
            }
            if ui
                .add_enabled(point_count > 0, Button::new("Reset all to Base (0 MHz)"))
                .on_hover_text("Stage 0 MHz offset for all points in the loaded curve")
                .clicked()
            {
                self.staged.clear();
                let count = point_count.min(MAX_VF_POINTS);
                for index in 0..count {
                    self.staged.insert(index as u16, 0);
                }
                self.write_feedback = None;
            }
            if ui
                .add_enabled(!self.staged.is_empty(), Button::new("Clear staged"))
                .clicked()
            {
                self.staged.clear();
                self.write_feedback = None;
            }
        });

        let validation_error = if self.staged.is_empty() {
            None
        } else if let Err(err) = self.build_write(binding, true).validate() {
            Some(err.message)
        } else if self
            .staged
            .keys()
            .any(|&idx| usize::from(idx) >= point_count)
        {
            Some("A staged point index exceeds the loaded curve length.".into())
        } else {
            None
        };

        let busy = store.gpu_in_flight_in(GpuScope::VfExact);
        if !self.staged.is_empty() {
            let mut summary: Vec<String> = self
                .staged
                .iter()
                .take(8)
                .map(|(idx, off)| format!("#{idx}: {off:+} MHz"))
                .collect();
            if self.staged.len() > 8 {
                summary.push(format!("+{} more", self.staged.len() - 8));
            }
            ui.small(format!("Staged: {}", summary.join(", ")));
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("{} staged point(s)", self.staged.len()));
            let can_apply = seen
                && store.can_write()
                && !self.staged.is_empty()
                && validation_error.is_none()
                && !busy;
            if ui
                .add_enabled(can_apply, Button::new("Apply sparse write (vf.write)"))
                .on_hover_text("Submit staged sparse point offsets and verify uncached readback")
                .clicked()
            {
                self.queue_write(store, binding);
            }
        });
        if let Some(err) = validation_error {
            ui.colored_label(ui.visuals().warn_fg_color, err);
        }
        if store.gpu_pending_in(GpuScope::VfExact, GpuMethod::VfWrite) {
            ui.weak("Submitting sparse vf.write and awaiting uncached readback…");
        }
        match &self.write_feedback {
            None => {}
            Some(WriteFeedback::Applied {
                count,
                sampled_at_ns,
                source,
            }) => {
                ui.label(
                    RichText::new(format!(
                        "Sparse write verified (uncached readback · {count} point(s) · sampled at {sampled_at_ns} ns · {source})"
                    ))
                    .strong(),
                );
            }
            Some(WriteFeedback::Failed(message)) => {
                ui.colored_label(ui.visuals().error_fg_color, message);
            }
        }
    }

    fn show_table(&mut self, ui: &mut Ui, show_staging: bool) {
        let Some(result) = self.active_result().cloned() else {
            return;
        };
        let total = result.curve.points.len();
        let pages = total.div_ceil(VF_PAGE_SIZE).max(1);
        self.page = self.page.min(pages - 1);
        let start = self.page * VF_PAGE_SIZE;
        let end = (start + VF_PAGE_SIZE).min(total);

        ui.horizontal_wrapped(|ui| {
            ui.strong(format!(
                "V/F points ({}) · {}-{} of {}",
                table_label(result.table),
                start + 1,
                end,
                total
            ));
            if ui
                .add_enabled(self.page > 0, Button::new("Previous page"))
                .clicked()
            {
                self.page = self.page.saturating_sub(1);
            }
            ui.label(format!("Page {} / {}", self.page + 1, pages));
            if ui
                .add_enabled(self.page + 1 < pages, Button::new("Next page"))
                .clicked()
            {
                self.page += 1;
            }
        });

        let columns = if show_staging { 7 } else { 6 };
        let base_points = self.base.as_ref().map(|b| &b.curve.points);
        let mut remove_staged = None;
        let mut select_for_stage = None;
        Grid::new("vf-exact-points-table")
            .num_columns(columns)
            .striped(true)
            .show(ui, |ui| {
                ui.strong("Index");
                ui.strong("mV");
                ui.strong("Base MHz");
                ui.strong("Offset MHz");
                ui.strong("Effective MHz");
                ui.strong("Delta vs Base");
                if show_staging {
                    ui.strong("Staged");
                }
                ui.end_row();

                for (offset, point) in result.curve.points[start..end].iter().enumerate() {
                    let idx = start + offset;
                    let effective = point.base_mhz + point.offset_mhz;
                    let delta = base_points
                        .and_then(|pts| pts.get(idx))
                        .map_or(point.offset_mhz, |b| {
                            effective - (b.base_mhz + b.offset_mhz)
                        });
                    ui.monospace(idx.to_string());
                    ui.monospace(format!("{:.1}", point.mv));
                    ui.monospace(format!("{:.1}", point.base_mhz));
                    ui.monospace(format!("{:+.1}", point.offset_mhz));
                    ui.monospace(format!("{effective:.1}"));
                    ui.monospace(format!("{delta:+.1}"));
                    if show_staging {
                        let key = idx as u16;
                        ui.horizontal(|ui| {
                            if let Some(&offset) = self.staged.get(&key) {
                                ui.monospace(format!("{offset:+} MHz"));
                                if ui.button("Remove").clicked() {
                                    remove_staged = Some(key);
                                }
                            } else if ui.button("Select").clicked() {
                                let current_offset = self
                                    .current
                                    .as_ref()
                                    .and_then(|c| c.curve.points.get(idx))
                                    .map_or(point.offset_mhz, |p| p.offset_mhz);
                                select_for_stage = Some((key, current_offset.round() as i32));
                            }
                        });
                    }
                    ui.end_row();
                }
            });
        if let Some(key) = remove_staged {
            self.staged.remove(&key);
        }
        if let Some((key, offset)) = select_for_stage {
            self.stage_index = key;
            self.stage_offset_mhz = offset;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Queued, Route};
    use egui::{
        CentralPanel, Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect,
    };
    use isg_protocol::{
        EffectiveRole, GpuObservation, GpuObservations, GpuQuery, VfCurve, VfPoint, WhoAmI,
    };
    use serde::Serialize;

    fn nv_binding(generation: u64, uuid: &str) -> GpuBinding {
        GpuBinding {
            bdf: "0000:01:00.0".parse().unwrap(),
            uuid: Some(uuid.into()),
            generation,
            vendor: GpuVendor::Nvidia,
        }
    }

    fn curve_256(offset_for: impl Fn(usize) -> f64) -> VfCurve {
        let points = (0..MAX_VF_POINTS)
            .map(|i| VfPoint {
                mv: 600.0 + 2.0 * i as f64,
                base_mhz: 800.0 + 6.0 * i as f64,
                offset_mhz: offset_for(i),
            })
            .collect();
        VfCurve {
            points,
            lock: VfLock::None,
        }
    }

    fn vf_reply(
        binding: &GpuBinding,
        simulated: bool,
        table: VfTable,
        cached_age_ms: Option<u64>,
        sampled_at_ns: u64,
        offset_7: f64,
    ) -> VfResult {
        VfResult {
            binding: binding.clone(),
            simulated,
            domain: VfDomain::Graphics,
            table,
            curve: curve_256(|i| if i == 7 { offset_7 } else { 0.0 }),
            sampled_at_ns,
            cache_age_ms: cached_age_ms.unwrap_or(0),
            cached: cached_age_ms.is_some(),
            source: match (simulated, table) {
                (true, VfTable::Base) => "sim.nvidia.graphics.base".into(),
                (true, VfTable::Current) => "sim.nvidia.graphics.current".into(),
                (false, VfTable::Base) => "nvml.graphics.base".into(),
                (false, VfTable::Current) => "nvml.graphics.current".into(),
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
        section: VfExactSection,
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
            let binding = nv_binding(11, "GPU-NV-1");
            Self {
                ctx: Context::default(),
                section: VfExactSection::default(),
                store,
                binding,
            }
        }

        fn frame(&mut self, events: Vec<Event>) -> FullOutput {
            self.ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1240.0, 1600.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            self.section.show(ui, &mut self.store);
                        });
                    });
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

        fn deliver_inventory(&mut self, binding: GpuBinding) {
            let _ = self.frame(vec![]);
            let inv = self.take("gpu.inventory");
            assert_eq!(
                serde_json::from_value::<GpuQuery>(inv.call.params.clone()).unwrap(),
                GpuQuery {
                    device: None,
                    require_sim: self.store.sim_mode(),
                }
            );
            self.reply(
                inv,
                GpuObservations {
                    simulated: self.store.sim_mode(),
                    devices: vec![GpuObservation {
                        binding,
                        provider: if self.store.sim_mode() {
                            "sim.nvml"
                        } else {
                            "nvml"
                        }
                        .into(),
                        readings: vec![],
                    }],
                },
            );
            self.section.inventory_due = Some(Instant::now() + Duration::from_secs(3600));
        }
    }

    #[test]
    fn renders_base_current_provenance_cached_age_and_pagination() {
        let mut gui = Harness::new(true, EffectiveRole::Monitor, false);
        let binding = gui.binding.clone();
        gui.deliver_inventory(binding.clone());
        let _ = gui.frame(vec![]);
        let initial_read = gui.take("vf.read");
        gui.reply(
            initial_read,
            vf_reply(&binding, true, VfTable::Current, None, 50_000, 15.0),
        );
        let fresh = gui.snapshot();
        assert!(has_text(&fresh, "sim.nvidia.graphics.current"));
        assert!(has_text(&fresh, "Fresh (uncached)"));
        assert!(has_text(&fresh, "0 ms"));
        assert!(has_text(&fresh, "50000 ns"));
        assert!(has_text(&fresh, "Page 1 / 16"));

        gui.click("Read Current");
        let cached_read = gui.take("vf.read");
        gui.reply(
            cached_read,
            vf_reply(&binding, true, VfTable::Current, Some(420), 50_000, 15.0),
        );
        let cached = gui.snapshot();
        assert!(has_text(&cached, "Cached"));
        assert!(has_text(&cached, "420 ms"));

        gui.click("Read Base");
        let base_read = gui.take("vf.read");
        let req: VfRead = serde_json::from_value(base_read.call.params.clone()).unwrap();
        assert_eq!(req.table, VfTable::Base);
        gui.reply(
            base_read,
            vf_reply(&binding, true, VfTable::Base, None, 51_000, 0.0),
        );
        let base_frame = gui.snapshot();
        assert!(has_text(&base_frame, "sim.nvidia.graphics.base"));
        assert!(has_text(&base_frame, "51000 ns"));

        gui.click("Next page");
        let page2 = gui.snapshot();
        assert!(has_text(&page2, "Page 2 / 16"));
    }

    #[test]
    fn physical_nvidia_32004_enforces_unsupported_lockout_without_write_controls() {
        let mut gui = Harness::new(false, EffectiveRole::Administrator, false);
        let binding = gui.binding.clone();
        gui.deliver_inventory(binding);
        let _ = gui.frame(vec![]);
        let read = gui.take("vf.read");
        gui.fail(
            read,
            -32004,
            "exact V/F table read is unsupported on this hardware driver",
        );
        let frame = gui.snapshot();
        assert!(has_text(
            &frame,
            "Physical NVIDIA exact V/F table is unsupported (-32004)"
        ));
        assert!(!has_text(&frame, "read-only"));
        assert!(has_text(
            &frame,
            "Exact V/F table unsupported (-32004): exact V/F table read is unsupported on this hardware driver"
        ));
        assert!(!has_text(&frame, "Apply sparse write (vf.write)"));
        assert!(!has_text(&frame, "Stage point"));
        assert!(!has_text(&frame, "Reset all to Base (0 MHz)"));
    }

    #[test]
    fn simulated_sparse_write_stages_validates_applies_uncached_and_clears_on_binding_change() {
        let mut gui = Harness::new(true, EffectiveRole::Administrator, false);
        let binding = gui.binding.clone();
        gui.deliver_inventory(binding.clone());
        let _ = gui.frame(vec![]);
        let read = gui.take("vf.read");
        gui.reply(
            read,
            vf_reply(&binding, true, VfTable::Current, None, 10_000, 0.0),
        );
        let _ = gui.snapshot();

        gui.section.stage_index = 7;
        gui.section.stage_offset_mhz = 30;
        gui.click("Stage point");
        assert_eq!(gui.section.staged.get(&7), Some(&30));

        gui.click("Apply sparse write (vf.write)");
        let write = gui.take("vf.write");
        assert!(write.call.write);
        let req: VfWrite = serde_json::from_value(write.call.params.clone()).unwrap();
        assert_eq!(req.binding, binding);
        assert_eq!(req.domain, VfDomain::Graphics);
        assert!(req.require_sim);
        assert_eq!(
            req.points,
            vec![VfAdjustment {
                index: 7,
                offset_mhz: 30,
            }]
        );
        gui.reply(
            write,
            vf_reply(&binding, true, VfTable::Current, None, 20_000, 30.0),
        );
        let applied = gui.snapshot();
        assert!(gui.section.staged.is_empty());
        assert!(has_text(
            &applied,
            "Sparse write verified (uncached readback · 1 point(s) · sampled at 20000 ns · sim.nvidia.graphics.current)"
        ));

        // Stage another edit, then simulate a GPU generation replacement and confirm staged edits clear.
        gui.section.staged.insert(9, -15);
        gui.section.inventory_due = None;
        let replacement = nv_binding(12, "GPU-NV-REPLACED");
        gui.deliver_inventory(replacement);
        let _ = gui.frame(vec![]);
        assert!(gui.section.staged.is_empty());
        assert!(gui.section.current.is_none());
    }

    #[test]
    fn read_base_and_current_chains_both_tables_and_renders_delta_vs_base() {
        let mut gui = Harness::new(true, EffectiveRole::Administrator, false);
        let binding = gui.binding.clone();
        gui.deliver_inventory(binding.clone());
        let _ = gui.frame(vec![]);
        let initial = gui.take("vf.read");
        gui.reply(
            initial,
            vf_reply(&binding, true, VfTable::Current, None, 10_000, 0.0),
        );
        let _ = gui.snapshot();

        gui.click("Read Base & Current");
        let base_call = gui.take("vf.read");
        let base_req: VfRead = serde_json::from_value(base_call.call.params.clone()).unwrap();
        assert_eq!(base_req.table, VfTable::Base);
        gui.reply(
            base_call,
            vf_reply(&binding, true, VfTable::Base, None, 11_000, 0.0),
        );
        let _ = gui.frame(vec![]);
        let curr_call = gui.take("vf.read");
        let curr_req: VfRead = serde_json::from_value(curr_call.call.params.clone()).unwrap();
        assert_eq!(curr_req.table, VfTable::Current);
        gui.reply(
            curr_call,
            vf_reply(&binding, true, VfTable::Current, Some(50), 11_500, 45.0),
        );
        let both = gui.snapshot();
        assert!(has_text(
            &both,
            "Base also loaded · sim.nvidia.graphics.base"
        ));
        assert!(has_text(&both, "+45.0"));
    }

    #[test]
    fn domain_change_clears_staged_edits_and_readonly_or_monitor_blocks_writes() {
        let mut gui = Harness::new(true, EffectiveRole::Administrator, false);
        let binding = gui.binding.clone();
        gui.deliver_inventory(binding.clone());
        let _ = gui.frame(vec![]);
        let read = gui.take("vf.read");
        gui.reply(
            read,
            vf_reply(&binding, true, VfTable::Current, None, 10_000, 0.0),
        );
        let _ = gui.snapshot();
        gui.section.staged.insert(3, 15);
        gui.section.change_domain(VfDomain::Memory);
        assert!(gui.section.staged.is_empty());
        assert!(gui.section.current.is_none());
        let _ = gui.frame(vec![]);
        let mem_read = gui.take("vf.read");
        let mem_req: VfRead = serde_json::from_value(mem_read.call.params.clone()).unwrap();
        assert_eq!(mem_req.domain, VfDomain::Memory);
        gui.fail(mem_read, -32004, "memory V/F domain unsupported");
        let locked = gui.snapshot();
        assert!(has_text(
            &locked,
            "Exact V/F table unsupported (-32004): memory V/F domain unsupported"
        ));
        assert!(!has_text(&locked, "Apply sparse write (vf.write)"));

        for (role, readonly, expected) in [
            (
                EffectiveRole::Monitor,
                false,
                "Administrator role is required to submit sparse vf.write requests.",
            ),
            (
                EffectiveRole::Administrator,
                true,
                "Local --readonly session blocks sparse vf.write requests.",
            ),
        ] {
            let mut restricted = Harness::new(true, role, readonly);
            let b = restricted.binding.clone();
            restricted.deliver_inventory(b.clone());
            let _ = restricted.frame(vec![]);
            let r = restricted.take("vf.read");
            restricted.reply(r, vf_reply(&b, true, VfTable::Current, None, 10_000, 0.0));
            let view = restricted.snapshot();
            assert!(has_text(&view, expected));
            assert!(!has_text(&view, "Apply sparse write (vf.write)"));
        }

        gui.section.hidden(&mut gui.store);
        assert!(!gui.section.verified);
        assert!(gui.section.devices.is_empty());
        gui.section.hidden(&mut gui.store);
        assert!(!gui.section.verified);
    }

    #[test]
    fn stale_previous_domain_errors_do_not_lock_out_newly_selected_domain() {
        let mut gui = Harness::new(true, EffectiveRole::Administrator, false);
        let binding = gui.binding.clone();
        gui.deliver_inventory(binding.clone());
        let _ = gui.frame(vec![]);
        let initial = gui.take("vf.read");
        gui.reply(
            initial,
            vf_reply(&binding, true, VfTable::Current, None, 10_000, 0.0),
        );
        let _ = gui.snapshot();

        // Dispatch a Memory read, then switch back to Graphics before its -32004 arrives.
        gui.section.change_domain(VfDomain::Memory);
        let _ = gui.frame(vec![]);
        let mem_read = gui.take("vf.read");
        let mem_req: VfRead = serde_json::from_value(mem_read.call.params.clone()).unwrap();
        assert_eq!(mem_req.domain, VfDomain::Memory);
        assert_eq!(gui.section.pending_read_domain, Some(VfDomain::Memory));

        gui.section.change_domain(VfDomain::Graphics);
        gui.fail(mem_read, -32004, "memory V/F domain unsupported");
        let _ = gui.frame(vec![]);
        assert!(gui.section.unsupported_lockout.is_none());
        assert!(gui.section.read_error.is_none());

        // Graphics immediately issues its own clean read and keeps simulated staging unlocked.
        let gfx_read = gui.take("vf.read");
        let gfx_req: VfRead = serde_json::from_value(gfx_read.call.params.clone()).unwrap();
        assert_eq!(gfx_req.domain, VfDomain::Graphics);
        assert_eq!(gui.section.pending_read_domain, Some(VfDomain::Graphics));
        gui.reply(
            gfx_read,
            vf_reply(&binding, true, VfTable::Current, None, 12_000, 0.0),
        );
        let frame = gui.snapshot();
        assert!(gui.section.unsupported_lockout.is_none());
        assert!(gui.section.read_error.is_none());
        assert!(has_text(&frame, "sim.nvidia.graphics.current"));
        assert!(has_text(&frame, "Apply sparse write (vf.write)"));

        // Likewise, a stale previous-domain vf.write error must not lock out the new domain.
        gui.section.staged.insert(7, 15);
        gui.click("Apply sparse write (vf.write)");
        let gfx_write = gui.take("vf.write");
        assert_eq!(gui.section.pending_write_domain, Some(VfDomain::Graphics));
        gui.section.change_domain(VfDomain::Video);
        gui.fail(gfx_write, -32004, "stale write unsupported");
        let _ = gui.frame(vec![]);
        assert!(gui.section.unsupported_lockout.is_none());
        assert!(gui.section.write_feedback.is_none());
        assert!(gui.section.pending_write_domain.is_none());
    }

    #[test]
    fn reset_all_to_base_stages_zero_offsets_and_copy_json_copies_vf_result() {
        let mut gui = Harness::new(true, EffectiveRole::Administrator, false);
        let binding = gui.binding.clone();
        gui.deliver_inventory(binding.clone());
        let _ = gui.frame(vec![]);
        let initial = gui.take("vf.read");
        let reply = vf_reply(&binding, true, VfTable::Current, None, 33_000, 45.0);
        gui.reply(initial, &reply);
        let _ = gui.snapshot();

        assert!(!gui.section.has_staged());
        gui.click("Reset all to Base (0 MHz)");
        assert!(gui.section.has_staged());
        assert_eq!(gui.section.staged.len(), MAX_VF_POINTS);
        assert!(gui.section.staged.values().all(|&offset| offset == 0));

        gui.click("Apply sparse write (vf.write)");
        let write = gui.take("vf.write");
        let req: VfWrite = serde_json::from_value(write.call.params.clone()).unwrap();
        assert!(req.validate().is_ok());
        assert_eq!(req.points.len(), MAX_VF_POINTS);
        assert!(req.points.iter().all(|p| p.offset_mhz == 0));

        let reset_reply = vf_reply(&binding, true, VfTable::Current, None, 34_000, 0.0);
        gui.reply(write, &reset_reply);
        let _ = gui.snapshot();
        assert!(!gui.section.has_staged());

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
        let parsed: VfResult = serde_json::from_str(copied).unwrap();
        assert_eq!(parsed, reset_reply);
        let after = gui.snapshot();
        assert!(has_text(
            &after,
            "Copied Graphics / Current V/F JSON to clipboard."
        ));
    }
}
