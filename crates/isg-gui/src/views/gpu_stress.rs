use super::gpu_observations::{show_observation, update_clock_bounds};
use super::gpu_stress_run::{StressPhase, StressRun, StressTicket};
use crate::state::{GpuDispatch, GpuMethod, GpuRequest, GpuResponse, Store};
use egui::{Button, ComboBox, DragValue, Grid, RichText, ScrollArea, Ui};
use isg_protocol::{
    BandwidthTimeBasis, ComputeBackend, GpuBinding, GpuObservation, GpuVendor, RpcError, StreamKey,
    StressPlan, StressWorkload, TerminationReason, MAX_EXPECTED_WORK, MAX_STRESS_TIMEOUT_MS,
};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[cfg(test)]
mod goldens;

const INVENTORY_INTERVAL: Duration = Duration::from_secs(3);
const TELEMETRY_INTERVAL: Duration = Duration::from_millis(750);
const STATUS_INTERVAL: Duration = Duration::from_millis(250);
const RUN_ID_DIGITS: usize = 20;

struct SampleTime {
    bus_epoch: u64,
    provider_epoch: String,
    sequence: Option<u64>,
    collected_ns: Option<u64>,
    first_seen: Instant,
}

pub struct GpuPanel {
    connection: Option<(u64, bool)>,
    devices: Vec<GpuBinding>,
    selected: Option<GpuBinding>,
    initial_selection: bool,
    verified: bool,
    observation: Option<(GpuObservation, Instant)>,
    sample_times: BTreeMap<StreamKey, SampleTime>,
    clock_bounds: BTreeMap<u64, u64>,
    inventory_error: Option<String>,
    observation_error: Option<String>,
    inventory_due: Option<Instant>,
    observation_due: Option<Instant>,
    status_due: Option<Instant>,
    run: StressRun,
    tickets: BTreeMap<GpuMethod, (StressTicket, GpuDispatch)>,
    workload: StressWorkload,
    minimum: u64,
    timeout_ms: u64,
    seed: u32,
    lookup_id: String,
    copied_run_id: Option<u64>,
    displayed: Option<(u64, GpuBinding, Option<u64>)>,
}

impl Default for GpuPanel {
    fn default() -> Self {
        Self {
            connection: None,
            devices: Vec::new(),
            selected: None,
            initial_selection: true,
            verified: false,
            observation: None,
            sample_times: BTreeMap::new(),
            clock_bounds: BTreeMap::new(),
            inventory_error: None,
            observation_error: None,
            inventory_due: None,
            observation_due: None,
            status_due: None,
            run: StressRun::default(),
            tickets: BTreeMap::new(),
            workload: StressWorkload::Vram,
            minimum: 1_048_576,
            timeout_ms: 30_000,
            seed: 0,
            lookup_id: String::new(),
            copied_run_id: None,
            displayed: None,
        }
    }
}

fn vendor(binding: &GpuBinding) -> &'static str {
    match binding.vendor {
        GpuVendor::Nvidia => "NVIDIA",
        GpuVendor::Amd => "AMD",
    }
}

fn workload_name(workload: StressWorkload) -> &'static str {
    match workload {
        StressWorkload::Vram => "VRAM",
        StressWorkload::Interconnect => "Interconnect",
    }
}

fn reason_name(reason: TerminationReason) -> &'static str {
    match reason {
        TerminationReason::Completed => "Completed",
        TerminationReason::Cancelled => "Cancelled",
        TerminationReason::TimedOut => "Timed out",
        TerminationReason::GpuHang => "GPU hang",
        TerminationReason::DeviceLost => "Device lost",
        TerminationReason::DriverReset => "Driver reset",
        TerminationReason::OutOfMemory => "Out of memory",
        TerminationReason::DataMismatch => "Data mismatch",
        TerminationReason::WorkerExit => "Worker exited",
        TerminationReason::ProtocolError => "Worker protocol error",
        TerminationReason::Unsupported => "Unsupported",
        TerminationReason::InsufficientWork => "Insufficient verified work",
    }
}

fn rpc_message(error: RpcError) -> String {
    if error.code == -32601 {
        "This daemon does not provide v0.4 GPU telemetry and stress.".into()
    } else {
        error.message
    }
}

#[cfg(test)]
#[test]
fn repeated_receipts_preserve_the_first_seen_time_of_an_unchanged_source_sample() {
    let mut snapshot: GpuObservation = serde_json::from_value(serde_json::json!({
        "binding": {"bdf":"0000:08:00.0","uuid":null,"vendor":"amd","generation":2},
        "provider":"amdgpu",
        "readings":[{
            "key":{"provider":"amdgpu","device_id":"0000:08:00.0","channel_id":"gfx","metric":"clock","unit":"MHz"},
            "bus_epoch":3,"provider_epoch":"driver-4","sample_seq":7,"value":0.0,
            "collected_at_mono_ns":100,"time_basis":"source_sample","status":"ok","ttl_ns":200
        }]
    })).unwrap();
    let mut panel = GpuPanel::default();
    let first = Instant::now();
    let later = first + Duration::from_secs(5);
    let key = snapshot.readings[0].key.clone();
    panel.observe(snapshot.clone(), first).unwrap();
    panel.observe(snapshot.clone(), later).unwrap();
    assert_eq!(panel.sample_times[&key].first_seen, first);
    snapshot.readings[0].sample_seq = Some(6);
    assert!(panel.observe(snapshot.clone(), later).is_err());
    assert_eq!(panel.sample_times[&key].sequence, Some(7));
    snapshot.readings[0].sample_seq = Some(8);
    snapshot.readings[0].collected_at_mono_ns = Some(110);
    panel.observe(snapshot, later).unwrap();
    assert_eq!(panel.sample_times[&key].first_seen, later);
}

impl GpuPanel {
    pub fn hidden(&mut self) {
        if self.displayed.take().is_some() {
            self.inventory_due = None;
            self.observation_due = None;
            self.devices.clear();
            self.verified = false;
        }
    }

    fn change_selection(&mut self, store: &mut Store, next: Option<GpuBinding>) {
        if next != self.selected {
            self.run.select(next.as_ref(), store.sim_mode());
            self.tickets.clear();
            self.observation = None;
            self.sample_times.clear();
            self.clock_bounds.clear();
            self.observation_error = None;
            self.observation_due = None;
            self.status_due = None;
            self.displayed = None;
            self.lookup_id.clear();
            self.copied_run_id = None;
        }
        self.selected = next;
        self.verified = self.selected.is_some();
        store.select_gpu(self.selected.as_ref());
    }

    fn retains_run(&self, simulated: bool) -> bool {
        self.selected.as_ref().is_some_and(|selected| {
            matches!(
                self.run.phase(),
                StressPhase::Running | StressPhase::CancelPending | StressPhase::Terminal
            ) && self
                .run
                .latest()
                .is_some_and(|status| status.simulated == simulated && &status.binding == selected)
        })
    }

    fn lose_connection(&mut self) {
        for (_, (ticket, dispatch)) in std::mem::take(&mut self.tickets) {
            if dispatch.attempted() {
                let _ = self.run.fail(
                    ticket,
                    &RpcError::new(-32013, "The daemon connection changed."),
                );
            } else {
                let _ = self
                    .run
                    .not_sent(ticket, "The connection changed before transmission.");
            }
        }
        self.devices.clear();
        self.verified = false;
        self.observation = None;
        self.sample_times.clear();
        self.clock_bounds.clear();
        self.observation_error = None;
        self.inventory_error = None;
        self.inventory_due = None;
        self.observation_due = None;
        self.status_due = None;
        self.copied_run_id = None;
        self.displayed = None;
    }

    fn observe(&mut self, observation: GpuObservation, now: Instant) -> Result<(), String> {
        let mut times = BTreeMap::new();
        for reading in &observation.readings {
            let previous = self.sample_times.get(&reading.key).filter(|sample| {
                sample.bus_epoch == reading.bus_epoch
                    && sample.provider_epoch == reading.provider_epoch
            });
            if previous.is_some_and(|sample| {
                sample
                    .sequence
                    .zip(reading.sample_seq)
                    .is_some_and(|(a, b)| b < a)
                    || sample
                        .collected_ns
                        .zip(reading.collected_at_mono_ns)
                        .is_some_and(|(a, b)| b < a)
            }) {
                return Err(format!(
                    "Out-of-order GPU observation for {}.",
                    reading.key.metric
                ));
            }
            let first_seen = previous
                .filter(|sample| {
                    sample.sequence == reading.sample_seq
                        && sample.collected_ns == reading.collected_at_mono_ns
                })
                .map_or(now, |sample| sample.first_seen);
            times.insert(
                reading.key.clone(),
                SampleTime {
                    bus_epoch: reading.bus_epoch,
                    provider_epoch: reading.provider_epoch.clone(),
                    sequence: reading.sample_seq,
                    collected_ns: reading.collected_at_mono_ns,
                    first_seen,
                },
            );
        }
        self.sample_times = times;
        update_clock_bounds(&mut self.clock_bounds, &observation.readings);
        self.observation = Some((observation, now));
        Ok(())
    }

    fn sync(&mut self, store: &mut Store, now: Instant) {
        // Accept verified replies before resetting a disconnected selection. Both
        // the reply and the disconnect can arrive during the same event pump.
        while let Some(receipt) = store.take_stress_reply() {
            let Some((ticket, sent)) = self.tickets.get(&receipt.method) else {
                continue;
            };
            if !sent.same_request(&receipt.dispatch) {
                continue;
            }
            let ticket = *ticket;
            self.tickets.remove(&receipt.method);
            match receipt.result {
                Ok(GpuResponse::Stress(status)) => {
                    let _ = self.run.accept(ticket, status);
                }
                Err(error) if !receipt.dispatch.attempted() => {
                    let _ = self.run.not_sent(ticket, error.message);
                }
                Err(error) => {
                    let _ = self.run.fail(ticket, &error);
                }
                _ => unreachable!(),
            }
        }
        let connection = store
            .identity
            .as_ref()
            .filter(|_| store.connected)
            .map(|id| (store.connection_epoch(), id.sim_mode));
        if self.connection != connection {
            self.lose_connection();
            self.connection = connection;
            if let Some((_, simulated)) = connection {
                if self.retains_run(simulated) {
                    store.select_gpu(self.selected.as_ref());
                }
            }
        }
        let Some((_, simulated)) = connection else {
            return;
        };
        if let Some(reply) = store.take_gpu_reply(GpuMethod::Inventory) {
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
                        .collect();
                    let next = if self.initial_selection {
                        self.devices.first().cloned()
                    } else {
                        self.selected
                            .as_ref()
                            .filter(|b| self.devices.contains(b))
                            .cloned()
                    };
                    if next.is_none() && self.retains_run(simulated) {
                        self.verified = false;
                        self.observation = None;
                        self.sample_times.clear();
                        self.clock_bounds.clear();
                        self.observation_due = None;
                        self.displayed = None;
                    } else {
                        if next.is_some() {
                            self.initial_selection = false;
                        }
                        // An exact binding can still move from a simulated to a hardware connection.
                        self.run.select(next.as_ref(), simulated);
                        self.change_selection(store, next);
                    }
                }
                Err(error) => {
                    self.verified = false;
                    self.devices.clear();
                    self.displayed = None;
                    self.observation = None;
                    self.inventory_error = Some(rpc_message(error));
                }
                _ => unreachable!(),
            }
        }
        if let Some(reply) = store.take_gpu_reply(GpuMethod::Observation) {
            match reply {
                Ok(GpuResponse::Observations(mut result, received)) => {
                    if let Some(obs) = result.devices.pop() {
                        self.observation_error = self.observe(obs, received).err();
                        if self.observation_error.is_some() {
                            self.observation = None;
                        }
                    }
                }
                Err(error) => {
                    self.observation = None;
                    self.observation_error = Some(rpc_message(error));
                    self.verified = false;
                    self.inventory_due = None;
                }
                _ => unreachable!(),
            }
        }
        if self.inventory_due.is_none_or(|t| now >= t) && !store.gpu_pending(GpuMethod::Inventory) {
            self.inventory_due = Some(now + INVENTORY_INTERVAL);
            if let Err(error) = store.request_gpu(GpuRequest::Inventory) {
                self.inventory_error = Some(rpc_message(error));
                self.verified = false;
            }
        }
        if let Some(binding) = self.selected.as_ref().filter(|_| self.verified) {
            if self.observation_due.is_none_or(|t| now >= t)
                && !store.gpu_pending(GpuMethod::Observation)
            {
                self.observation_due = Some(now + TELEMETRY_INTERVAL);
                if let Err(error) = store.request_gpu(GpuRequest::Observation(binding.clone())) {
                    self.observation_error = Some(rpc_message(error));
                    self.observation = None;
                }
            }
        }
        if self.run.can_poll()
            && self
                .run
                .latest()
                .is_some_and(|status| status.simulated == simulated)
            && self.status_due.is_none_or(|t| now >= t)
            && !store.gpu_pending(GpuMethod::Status)
        {
            self.status_due = Some(now + STATUS_INTERVAL);
            if let Ok((ticket, lookup)) = self.run.begin_status() {
                self.submit(store, GpuMethod::Status, ticket, GpuRequest::Status(lookup));
            }
        }
    }

    fn submit(
        &mut self,
        store: &mut Store,
        method: GpuMethod,
        ticket: StressTicket,
        request: GpuRequest,
    ) {
        match store.request_gpu(request) {
            Ok(dispatch) => {
                self.tickets.insert(method, (ticket, dispatch));
            }
            Err(error) => {
                let _ = self.run.not_sent(ticket, error.message);
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        let now = Instant::now();
        self.sync(store, now);
        ui.heading("GPU telemetry and stress");
        if self.connection.is_none() {
            ui.label(if store.connected {
                "Waiting for a verified daemon identity."
            } else {
                "Connect to isgd to read GPU observations and stress status."
            });
            if self.run.phase() != StressPhase::Idle || self.run.error().is_some() {
                ui.weak("Last known stress state before disconnect");
                self.show_result(ui);
            }
            return;
        }
        let mut choice = None;
        ui.horizontal_wrapped(|ui| {
            let label = ui.strong("GPU");
            ComboBox::from_id_salt("gpu-observation-device")
                .selected_text(
                    self.selected
                        .as_ref()
                        .filter(|_| self.verified)
                        .map_or_else(
                            || "Select GPU".into(),
                            |b| format!("{} · {}", vendor(b), b.bdf),
                        ),
                )
                .show_ui(ui, |ui| {
                    for binding in &self.devices {
                        if ui
                            .selectable_label(
                                self.selected.as_ref() == Some(binding),
                                format!("{} · {}", vendor(binding), binding.bdf),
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
                "Simulated GPU"
            } else {
                "Hardware GPU"
            });
        });
        if let Some(binding) = choice.filter(|_| self.inventory_error.is_none()) {
            self.change_selection(store, Some(binding));
        }
        if let Some(error) = &self.inventory_error {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
        let Some(binding) = self.selected.clone().filter(|_| self.verified) else {
            if self.inventory_error.is_none() {
                ui.label(if store.gpu_pending(GpuMethod::Inventory) {
                    "Reading GPU inventory…"
                } else if self.devices.is_empty() {
                    "The daemon reported no GPUs."
                } else {
                    "Select a GPU from the current inventory."
                });
            }
            if let Some(error) = &self.observation_error {
                ui.colored_label(ui.visuals().warn_fg_color, error);
            }
            if self.run.phase() != StressPhase::Idle || self.run.error().is_some() {
                ui.separator();
                ui.heading("Standalone stress");
                self.show_result(ui);
            }
            return;
        };
        let target = (
            store.connection_epoch(),
            binding.clone(),
            self.run.latest().map(|run| run.run_id),
        );
        let seen = self.displayed.as_ref() == Some(&target);
        ui.small(format!(
            "Generation {} · UUID {}",
            binding.generation,
            binding.uuid.as_deref().unwrap_or("unavailable")
        ));
        ScrollArea::vertical()
            .id_salt("gpu-stress-scroll")
            .show(ui, |ui| {
                ui.push_id(
                    (
                        store.connection_epoch(),
                        binding.bdf.as_str(),
                        binding.generation,
                        binding.uuid.as_deref(),
                        vendor(&binding),
                        target.2,
                    ),
                    |ui| {
                        ui.separator();
                        ui.heading("Standalone stress");
                        self.controls(ui, store, &binding, seen);
                        self.show_result(ui);
                        ui.separator();
                        ui.heading("GPU observations");
                        if let Some(error) = &self.observation_error {
                            ui.colored_label(ui.visuals().warn_fg_color, error);
                        } else if let Some((observation, received)) = &self.observation {
                            show_observation(
                                ui,
                                observation,
                                store.sim_mode(),
                                &self.clock_bounds,
                                now.saturating_duration_since(*received),
                                |reading| {
                                    self.sample_times.get(&reading.key).map_or(
                                        now.saturating_duration_since(*received),
                                        |sample| now.saturating_duration_since(sample.first_seen),
                                    )
                                },
                            );
                        } else {
                            ui.weak("Waiting for observations from the selected GPU…");
                        }
                    },
                );
            });
        self.displayed = Some(target);
    }

    fn controls(&mut self, ui: &mut Ui, store: &mut Store, binding: &GpuBinding, seen: bool) {
        ui.add_enabled_ui(self.run.can_start() && store.can_write(), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Workload");
                ui.selectable_value(&mut self.workload, StressWorkload::Vram, "VRAM");
                ui.selectable_value(
                    &mut self.workload,
                    StressWorkload::Interconnect,
                    "Interconnect",
                );
            });
            ui.horizontal_wrapped(|ui| {
                let min = ui.label("Minimum verified u32 values");
                ui.add(DragValue::new(&mut self.minimum).range(1..=MAX_EXPECTED_WORK))
                    .labelled_by(min.id);
                let timeout = ui.label("Timeout (ms)");
                ui.add(DragValue::new(&mut self.timeout_ms).range(1..=MAX_STRESS_TIMEOUT_MS))
                    .labelled_by(timeout.id);
                let seed = ui.label("Seed");
                ui.add(DragValue::new(&mut self.seed)).labelled_by(seed.id);
            });
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .push_id("start", |ui| {
                    ui.add_enabled(
                        seen && store.can_write() && self.run.can_start(),
                        Button::new("Start stress"),
                    )
                })
                .inner
                .clicked()
            {
                let plan = StressPlan {
                    binding: binding.clone(),
                    workload: self.workload,
                    expected_min_work: self.minimum,
                    timeout_ms: self.timeout_ms,
                    seed: self.seed,
                    require_sim: store.sim_mode(),
                };
                if let Ok(ticket) = self.run.begin_start(&plan) {
                    self.submit(store, GpuMethod::Start, ticket, GpuRequest::Start(plan));
                    self.status_due = None;
                }
            }
            if ui
                .push_id("cancel", |ui| {
                    ui.add_enabled(
                        seen && store.can_write() && self.run.can_cancel(),
                        Button::new("Cancel run"),
                    )
                })
                .inner
                .clicked()
            {
                if let Ok((ticket, lookup)) = self.run.begin_cancel() {
                    self.submit(store, GpuMethod::Cancel, ticket, GpuRequest::Cancel(lookup));
                    self.status_due = None;
                }
            }
        });
        ui.add_enabled_ui(seen && self.run.can_lookup(), |ui| {
            ui.horizontal_wrapped(|ui| {
                let label = ui.label("Run ID");
                let input = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.lookup_id)
                            // Preserve an overflow character so a long paste cannot select its prefix.
                            .char_limit(RUN_ID_DIGITS + 1)
                            .desired_width(155.0),
                    )
                    .labelled_by(label.id);
                let submit_enter =
                    input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let run_id = self
                    .lookup_id
                    .parse::<u64>()
                    .ok()
                    .filter(|id| *id != 0 && self.lookup_id.len() <= RUN_ID_DIGITS);
                let monitor_clicked = ui
                    .add_enabled(run_id.is_some(), Button::new("Monitor run"))
                    .clicked();
                if let Some(id) = run_id
                    .filter(|_| (monitor_clicked || submit_enter) && seen && self.run.can_lookup())
                {
                    if let Ok((ticket, lookup)) = self.run.begin_lookup(id) {
                        self.submit(store, GpuMethod::Status, ticket, GpuRequest::Status(lookup));
                        self.status_due = None;
                    }
                }
            });
        });
    }

    fn show_result(&mut self, ui: &mut Ui) {
        let phase = match self.run.phase() {
            StressPhase::Idle => "No run selected",
            StressPhase::Starting => "Start pending",
            StressPhase::LookingUp => "Looking up run",
            StressPhase::StartUnconfirmed => "Start outcome unconfirmed",
            StressPhase::Running => "Running",
            StressPhase::CancelPending => "Cancellation requested · awaiting terminal status",
            StressPhase::Terminal => "Final status",
        };
        ui.label(RichText::new(phase).strong());
        if let Some(error) = self.run.error() {
            ui.colored_label(ui.visuals().warn_fg_color, error.to_string());
        }
        let Some(status) = self.run.latest() else {
            return;
        };
        if self.connection.is_none() || !self.verified {
            ui.small(format!(
                "{} · {} · Generation {} · UUID {}",
                if status.simulated {
                    "Simulated GPU"
                } else {
                    "Hardware GPU"
                },
                vendor(&status.binding),
                status.binding.generation,
                status.binding.uuid.as_deref().unwrap_or("unavailable")
            ));
        }
        let run_id = status.run_id;
        let already_copied = self.copied_run_id == Some(run_id);
        let mut just_copied = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "Run {} · {} · {}",
                run_id,
                status.binding.bdf,
                workload_name(status.workload)
            ));
            if ui
                .button("Copy Run ID")
                .on_hover_text("Copy exact 64-bit decimal run ID to clipboard")
                .clicked()
            {
                ui.ctx().copy_text(run_id.to_string());
                just_copied = true;
            }
            if already_copied || just_copied {
                ui.small("Copied");
            }
        });
        let compared = status.completed_work.min(status.expected_min_work);
        let fraction = compared as f64 / status.expected_min_work as f64;
        ui.add(egui::ProgressBar::new(fraction as f32).desired_width(260.0))
            .on_hover_text("Verified u32 comparisons toward the requested minimum");
        Grid::new("stress-evidence").num_columns(2).show(ui, |ui| {
            for (name, value) in [
                (
                    "Verified u32 values",
                    format!("{} / {}", status.completed_work, status.expected_min_work),
                ),
                ("Data errors", status.data_errors.to_string()),
            ] {
                ui.label(name);
                ui.monospace(value);
                ui.end_row();
            }
            let (name, rate) = match status.workload {
                StressWorkload::Vram => ("VRAM bandwidth (GiB/s)", status.vram_gib_s),
                StressWorkload::Interconnect => {
                    ("Interconnect bandwidth (GB/s)", status.interconnect_gb_s)
                }
            };
            ui.label(name);
            ui.monospace(rate.map_or_else(|| "Unavailable".into(), |v| v.to_string()));
            ui.end_row();
            ui.label("Execution backend");
            ui.label(match status.backend {
                Some(ComputeBackend::Simulator) => "Simulator",
                Some(ComputeBackend::VulkanHardware) => "Vulkan hardware",
                Some(ComputeBackend::VulkanSoftware) => "Software Vulkan",
                None => "Unreported",
            });
            ui.end_row();
            if let Some(sample) = &status.measurement {
                ui.label("Measurement");
                let basis = match sample.time_basis {
                    BandwidthTimeBasis::DeviceTimestamp => "device timestamps",
                    BandwidthTimeBasis::HostRoundTrip => "host round trip",
                };
                ui.label(format!(
                    "{} bytes / {} ns · {basis}",
                    sample.bytes, sample.elapsed_ns
                ));
                ui.end_row();
            }
        });
        if let (Some(reason), Some(passed)) = (status.termination_reason, self.run.passed()) {
            ui.strong(format!(
                "{} · {}",
                reason_name(reason),
                if passed { "Passed" } else { "Did not pass" }
            ));
        }
        if just_copied {
            self.copied_run_id = Some(run_id);
        }
    }
}

#[cfg(test)]
mod unverified_poll_tests {
    use super::*;
    use crate::state::{Queued, Route};
    use egui::{
        CentralPanel, Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect,
    };
    use isg_protocol::{EffectiveRole, GpuObservations, StressLookup, StressStatus, WhoAmI};

    const RUN_ID: u64 = 77;

    fn card(generation: u64) -> GpuBinding {
        GpuBinding {
            bdf: "0000:47:00.0".parse().unwrap(),
            uuid: None,
            generation,
            vendor: GpuVendor::Amd,
        }
    }

    fn painted_texts(frame: &FullOutput) -> Vec<&str> {
        frame
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text)
                    if shape.clip_rect.intersects(text.visual_bounding_rect()) =>
                {
                    Some(text.galley.text())
                }
                _ => None,
            })
            .collect()
    }

    fn click_label(ctx: &Context, panel: &mut GpuPanel, store: &mut Store, name: &str) {
        let _ = render(ctx, panel, store, vec![]);
        let frame = render(ctx, panel, store, vec![]);
        let pos = frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text)
                    if shape.clip_rect.intersects(text.visual_bounding_rect())
                        && text.galley.text() == name =>
                {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing label {name:?}"));
        for pressed in [true, false] {
            let _ = render(
                ctx,
                panel,
                store,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
    }

    fn render(
        ctx: &Context,
        panel: &mut GpuPanel,
        store: &mut Store,
        events: Vec<Event>,
    ) -> FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1120.0, 950.0))),
                events,
                ..Default::default()
            },
            |ctx| {
                CentralPanel::default().show(ctx, |ui| panel.show(ui, store));
            },
        )
    }

    fn take_method(store: &mut Store, method: &str) -> Queued {
        let queued = store
            .next_call(Instant::now())
            .unwrap_or_else(|| panic!("expected queued {method}"));
        assert_eq!(queued.call.method, method);
        assert!(matches!(&queued.route, Route::Gpu(_)));
        queued
    }

    fn assert_no_gpu_calls_pending(store: &Store) {
        for method in [
            GpuMethod::Inventory,
            GpuMethod::Observation,
            GpuMethod::Start,
            GpuMethod::Status,
            GpuMethod::Cancel,
        ] {
            assert!(!store.gpu_pending(method), "unexpected pending {method:?}");
        }
    }

    fn setup_active_run(simulated: bool) -> (Context, GpuPanel, Store, StressStatus) {
        let ctx = Context::default();
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: true,
                effective_role: EffectiveRole::Administrator,
                sim_mode: simulated,
            }),
        );
        let mut panel = GpuPanel::default();
        let binding = card(41);

        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let inv = take_method(&mut store, "gpu.inventory");
        store.complete(
            inv,
            Ok(serde_json::to_value(GpuObservations {
                simulated,
                devices: vec![GpuObservation {
                    binding: binding.clone(),
                    provider: "fixture-amd".into(),
                    readings: vec![],
                }],
            })
            .unwrap()),
            Instant::now(),
        );
        panel.inventory_due = Some(Instant::now() + Duration::from_secs(3600));

        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let obs = take_method(&mut store, "gpu.observations");
        store.complete(
            obs,
            Ok(serde_json::to_value(GpuObservations {
                simulated,
                devices: vec![GpuObservation {
                    binding: binding.clone(),
                    provider: "fixture-amd".into(),
                    readings: vec![],
                }],
            })
            .unwrap()),
            Instant::now(),
        );
        panel.observation_due = Some(Instant::now() + Duration::from_secs(3600));

        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        click_label(&ctx, &mut panel, &mut store, "Start stress");
        let start = take_method(&mut store, "stress.start");
        let plan: StressPlan = serde_json::from_value(start.call.params.clone()).unwrap();
        let mut status = StressStatus::new(RUN_ID, &plan, simulated);
        status.completed_work = 64;
        store.complete(
            start,
            Ok(serde_json::to_value(&status).unwrap()),
            Instant::now(),
        );
        panel.status_due = Some(Instant::now() + Duration::from_secs(3600));
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        assert!(panel.verified);
        assert_eq!(panel.run.phase(), StressPhase::Running);
        assert_no_gpu_calls_pending(&store);
        (ctx, panel, store, status)
    }

    #[test]
    fn active_run_continues_polling_after_observation_error_and_inventory_loss_until_terminal() {
        for (reason, expected_verdict, complete_work) in [
            (
                TerminationReason::DeviceLost,
                "Device lost · Did not pass",
                128,
            ),
            (
                TerminationReason::Cancelled,
                "Cancelled · Did not pass",
                128,
            ),
            (
                TerminationReason::Completed,
                "Completed · Passed",
                1_048_576,
            ),
        ] {
            let (ctx, mut panel, mut store, mut status) = setup_active_run(true);

            // Observation fails (GPU lost) -> sets verified=false and triggers inventory refresh.
            panel.observation_due = None;
            let _ = render(&ctx, &mut panel, &mut store, vec![]);
            let obs = take_method(&mut store, "gpu.observations");
            store.complete(
                obs,
                Err(RpcError::new(-32005, "GPU 0000:47:00.0 is absent")),
                Instant::now(),
            );

            // Next sync runs while !verified: queues Inventory AND retains active run polling.
            panel.status_due = None;
            let frame = render(&ctx, &mut panel, &mut store, vec![]);
            assert!(!panel.verified);
            let texts = painted_texts(&frame);
            assert!(!texts.contains(&"Start stress"));
            assert!(texts.contains(&"Running"));

            let inv = take_method(&mut store, "gpu.inventory");
            let first_poll = take_method(&mut store, "stress.status");
            assert_eq!(
                serde_json::from_value::<StressLookup>(first_poll.call.params.clone()).unwrap(),
                StressLookup {
                    binding: card(41),
                    run_id: RUN_ID,
                    require_sim: true,
                }
            );

            // Inventory reports the GPU disappeared (empty devices) before poll completes.
            store.complete(
                inv,
                Ok(serde_json::to_value(GpuObservations {
                    simulated: true,
                    devices: vec![],
                })
                .unwrap()),
                Instant::now(),
            );
            panel.inventory_due = Some(Instant::now() + Duration::from_secs(3600));
            let _ = render(&ctx, &mut panel, &mut store, vec![]);
            assert!(!panel.verified);
            assert_eq!(panel.run.phase(), StressPhase::Running);

            // Non-terminal status reply arrives; polling must keep going while !verified.
            status.completed_work = 128;
            store.complete(
                first_poll,
                Ok(serde_json::to_value(&status).unwrap()),
                Instant::now(),
            );
            panel.status_due = None;
            let _ = render(&ctx, &mut panel, &mut store, vec![]);
            let final_poll = take_method(&mut store, "stress.status");

            // Terminal receipt arrives; polling stops and verdict is rendered while !verified.
            status.completed_work = complete_work;
            status.termination_reason = Some(reason);
            store.complete(
                final_poll,
                Ok(serde_json::to_value(&status).unwrap()),
                Instant::now(),
            );
            panel.status_due = None;
            let _ = render(&ctx, &mut panel, &mut store, vec![]);
            let terminal = render(&ctx, &mut panel, &mut store, vec![]);
            assert!(!panel.run.can_poll());
            assert_eq!(panel.run.phase(), StressPhase::Terminal);
            assert_no_gpu_calls_pending(&store);
            let terminal_texts = painted_texts(&terminal);
            assert!(
                terminal_texts.contains(&"Final status"),
                "{terminal_texts:?}"
            );
            assert!(
                terminal_texts.contains(&expected_verdict),
                "{expected_verdict} not in {terminal_texts:?}"
            );
            assert!(!terminal_texts.contains(&"Start stress"));

            // Subsequent inventory refresh with a replacement GPU preserves the terminal receipt
            // until the operator explicitly selects the replacement GPU.
            let replacement = card(42);
            panel.inventory_due = None;
            let _ = render(&ctx, &mut panel, &mut store, vec![]);
            let inv2 = take_method(&mut store, "gpu.inventory");
            store.complete(
                inv2,
                Ok(serde_json::to_value(GpuObservations {
                    simulated: true,
                    devices: vec![GpuObservation {
                        binding: replacement.clone(),
                        provider: "fixture-amd".into(),
                        readings: vec![],
                    }],
                })
                .unwrap()),
                Instant::now(),
            );
            panel.inventory_due = Some(Instant::now() + Duration::from_secs(3600));
            let after_replace = render(&ctx, &mut panel, &mut store, vec![]);
            let after_texts = painted_texts(&after_replace);
            assert!(after_texts.contains(&expected_verdict), "{after_texts:?}");
            assert!(after_texts.contains(&"Select GPU"), "{after_texts:?}");
            assert_no_gpu_calls_pending(&store);

            // Selecting the replacement GPU clears the old terminal run and re-verifies selection.
            click_label(&ctx, &mut panel, &mut store, "Select GPU");
            click_label(&ctx, &mut panel, &mut store, "AMD · 0000:47:00.0");
            let selected = render(&ctx, &mut panel, &mut store, vec![]);
            assert!(panel.verified);
            assert_eq!(panel.selected, Some(replacement));
            assert_eq!(panel.run.phase(), StressPhase::Idle);
            assert!(painted_texts(&selected).contains(&"Generation 42 · UUID unavailable"));
        }
    }

    #[test]
    fn copy_run_id_copies_exact_u64_and_enter_in_lookup_submits_status() {
        let ctx = Context::default();
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: false,
                effective_role: EffectiveRole::Monitor,
                sim_mode: true,
            }),
        );
        let mut panel = GpuPanel::default();
        let binding = card(41);

        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let inv = take_method(&mut store, "gpu.inventory");
        store.complete(
            inv,
            Ok(serde_json::to_value(GpuObservations {
                simulated: true,
                devices: vec![GpuObservation {
                    binding: binding.clone(),
                    provider: "fixture-amd".into(),
                    readings: vec![],
                }],
            })
            .unwrap()),
            Instant::now(),
        );
        panel.inventory_due = Some(Instant::now() + Duration::from_secs(3600));

        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let obs = take_method(&mut store, "gpu.observations");
        store.complete(
            obs,
            Ok(serde_json::to_value(GpuObservations {
                simulated: true,
                devices: vec![GpuObservation {
                    binding: binding.clone(),
                    provider: "fixture-amd".into(),
                    readings: vec![],
                }],
            })
            .unwrap()),
            Instant::now(),
        );
        panel.observation_due = Some(Instant::now() + Duration::from_secs(3600));

        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let form = render(&ctx, &mut panel, &mut store, vec![]);
        let find_rect = |frame: &FullOutput, needle: &str| {
            frame
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text)
                        if shape.clip_rect.intersects(text.visual_bounding_rect())
                            && text.galley.text() == needle =>
                    {
                        Some(text.visual_bounding_rect())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing label {needle:?}"))
        };

        let left = find_rect(&form, "Run ID");
        let right = find_rect(&form, "Monitor run");
        let input_pos = egui::pos2((left.right() + right.left()) / 2.0, left.center().y);

        // Invalid input + Enter does not submit.
        for pressed in [true, false] {
            let _ = render(
                &ctx,
                &mut panel,
                &mut store,
                vec![
                    Event::PointerMoved(input_pos),
                    Event::PointerButton {
                        pos: input_pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        let _ = render(&ctx, &mut panel, &mut store, vec![Event::Text("0".into())]);
        let _ = render(
            &ctx,
            &mut panel,
            &mut store,
            vec![Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(!store.gpu_pending(GpuMethod::Status));

        // Valid full-width u64::MAX + Enter submits stress.status without clicking Monitor run.
        panel.lookup_id.clear();
        for pressed in [true, false] {
            let _ = render(
                &ctx,
                &mut panel,
                &mut store,
                vec![
                    Event::PointerMoved(input_pos),
                    Event::PointerButton {
                        pos: input_pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        let _ = render(
            &ctx,
            &mut panel,
            &mut store,
            vec![Event::Text(u64::MAX.to_string())],
        );
        assert_eq!(panel.lookup_id, "18446744073709551615");
        let _ = render(
            &ctx,
            &mut panel,
            &mut store,
            vec![Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        let lookup = take_method(&mut store, "stress.status");
        assert_eq!(
            serde_json::from_value::<StressLookup>(lookup.call.params.clone()).unwrap(),
            StressLookup {
                binding: binding.clone(),
                run_id: u64::MAX,
                require_sim: true,
            }
        );

        let plan = StressPlan {
            binding,
            workload: StressWorkload::Vram,
            expected_min_work: 64,
            timeout_ms: 1200,
            seed: 3,
            require_sim: true,
        };
        let mut status = StressStatus::new(u64::MAX, &plan, true);
        status.completed_work = 64;
        status.termination_reason = Some(TerminationReason::Completed);
        store.complete(
            lookup,
            Ok(serde_json::to_value(&status).unwrap()),
            Instant::now(),
        );
        panel.status_due = Some(Instant::now() + Duration::from_secs(3600));
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let done_frame = render(&ctx, &mut panel, &mut store, vec![]);
        let copy_pos = find_rect(&done_frame, "Copy Run ID").center();
        let _ = render(
            &ctx,
            &mut panel,
            &mut store,
            vec![
                Event::PointerMoved(copy_pos),
                Event::PointerButton {
                    pos: copy_pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        let copied_frame = render(
            &ctx,
            &mut panel,
            &mut store,
            vec![
                Event::PointerMoved(copy_pos),
                Event::PointerButton {
                    pos: copy_pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        let copied = copied_frame
            .platform_output
            .commands
            .iter()
            .find_map(|cmd| match cmd {
                egui::OutputCommand::CopyText(text) => Some(text.as_str()),
                _ => None,
            })
            .expect("expected CopyText command");
        assert_eq!(copied, "18446744073709551615");
    }
}
