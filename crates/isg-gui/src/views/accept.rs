use super::accept_runner::{
    AcceptConfig, AcceptNextCall, AcceptPhase, AcceptReply, AcceptRunner, AcceptWorkflow,
    DEFAULT_REVERSIBLE_TRIAL_SECS, DEFAULT_STRESS_TIMEOUT_MS, DEFAULT_STRESS_WORK,
};
use crate::state::{GpuMethod, GpuRequest, GpuResponse, GpuScope, Store};
use crate::widgets::transaction_id;
use egui::{Button, ComboBox, DragValue, Grid, RichText, ScrollArea, Ui};
use isg_protocol::{
    parse_json, AcceptanceMode, AcceptanceProfile, AcceptanceReport, GpuBinding, GpuVendor, PciBdf,
    RpcError, StepOutcome, MAX_EXPECTED_WORK, MAX_STRESS_TIMEOUT_MS,
};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

const ACCEPT_RPC_KEY: &str = "accept.rpc";
const INVENTORY_INTERVAL: Duration = Duration::from_secs(3);
const PATH_LIMIT: usize = 4096;
const MAX_REPORT_BYTES: u64 = 1024 * 1024;
const MAX_REPORT_STEPS: usize = 64;
const MAX_TRIAL_SECS: u32 = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
struct TargetOption {
    bdf: PciBdf,
    vendor: GpuVendor,
}

impl TargetOption {
    fn from_binding(binding: &GpuBinding) -> Self {
        Self {
            bdf: binding.bdf.clone(),
            vendor: binding.vendor,
        }
    }

    fn label(&self) -> String {
        format!("{} · {}", vendor_label(self.vendor), self.bdf)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReportSource {
    Live,
    ImportedFile(String),
    ImportedJson,
}

#[derive(Clone, Debug)]
struct LoadedReport {
    source: ReportSource,
    report: AcceptanceReport,
    pretty_json: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InFlight {
    None,
    Gpu { method: GpuMethod },
    Legacy { selection_epoch: u64 },
    Waiting { until: Instant },
}

pub struct AcceptPanel {
    connection: Option<(u64, bool)>,
    displayed: bool,
    devices: Vec<TargetOption>,
    selected: Option<PciBdf>,
    initial_selection: bool,
    inventory_error: Option<String>,
    inventory_due: Option<Instant>,
    v04_inventory_unsupported: bool,
    workflow: AcceptWorkflow,
    reversible_trial_secs: u32,
    stress_work: u64,
    stress_timeout_ms: u64,
    runner: Option<AcceptRunner>,
    in_flight: InFlight,
    report: Option<LoadedReport>,
    import_path: String,
    paste_json: String,
    import_error: Option<String>,
    copy_notice: Option<String>,
}

impl Default for AcceptPanel {
    fn default() -> Self {
        Self {
            connection: None,
            displayed: false,
            devices: Vec::new(),
            selected: None,
            initial_selection: true,
            inventory_error: None,
            inventory_due: None,
            v04_inventory_unsupported: false,
            workflow: AcceptWorkflow::Readonly,
            reversible_trial_secs: DEFAULT_REVERSIBLE_TRIAL_SECS,
            stress_work: DEFAULT_STRESS_WORK,
            stress_timeout_ms: DEFAULT_STRESS_TIMEOUT_MS,
            runner: None,
            in_flight: InFlight::None,
            report: None,
            import_path: String::new(),
            paste_json: String::new(),
            import_error: None,
            copy_notice: None,
        }
    }
}

fn vendor_label(vendor: GpuVendor) -> &'static str {
    match vendor {
        GpuVendor::Nvidia => "NVIDIA",
        GpuVendor::Amd => "AMD",
    }
}

fn mode_label(mode: AcceptanceMode) -> &'static str {
    match mode {
        AcceptanceMode::Sim => "Simulator",
        AcceptanceMode::Hardware => "Hardware",
    }
}

fn profile_label(profile: Option<AcceptanceProfile>) -> &'static str {
    match profile {
        Some(AcceptanceProfile::V04Readonly) => "v04_readonly",
        Some(AcceptanceProfile::AmdV04) => "amd_v04",
        None => "NVIDIA 6-step (legacy)",
    }
}

fn outcome_label(outcome: StepOutcome) -> &'static str {
    match outcome {
        StepOutcome::Passed => "Passed",
        StepOutcome::Failed => "Failed",
        StepOutcome::Unsupported => "Unsupported",
        StepOutcome::Skipped => "Skipped",
    }
}

fn gpu_method_of(request: &GpuRequest) -> GpuMethod {
    match request {
        GpuRequest::Inventory => GpuMethod::Inventory,
        GpuRequest::Observation(_) => GpuMethod::Observation,
        GpuRequest::Start(_) => GpuMethod::Start,
        GpuRequest::Status(_) => GpuMethod::Status,
        GpuRequest::Cancel(_) => GpuMethod::Cancel,
        GpuRequest::AmdTuningRead(_) => GpuMethod::AmdTuningRead,
        GpuRequest::AmdTuningWrite(_) => GpuMethod::AmdTuningWrite,
        GpuRequest::VfRead(_) => GpuMethod::VfRead,
        GpuRequest::VfWrite(_) => GpuMethod::VfWrite,
    }
}

fn parse_and_validate_report(bytes: &[u8]) -> Result<(AcceptanceReport, String), String> {
    if bytes.is_empty() {
        return Err("Acceptance report JSON is empty.".into());
    }
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return Err("Acceptance report exceeds the 1 MiB size limit.".into());
    }
    let value =
        parse_json(bytes, 16).map_err(|e| format!("Invalid acceptance report JSON: {e}"))?;
    let report: AcceptanceReport = serde_json::from_value(value)
        .map_err(|e| format!("Unsupported acceptance report schema: {e}"))?;
    validate_report(&report)?;
    let pretty = serde_json::to_string_pretty(&report)
        .map_err(|e| format!("Could not format acceptance report JSON: {e}"))?;
    Ok((report, pretty))
}

fn validate_report(report: &AcceptanceReport) -> Result<(), String> {
    if report.version != 1 {
        return Err(format!(
            "Unsupported acceptance report version {}.",
            report.version
        ));
    }
    if report.steps.is_empty() || report.steps.len() > MAX_REPORT_STEPS {
        return Err(format!(
            "Acceptance report must contain 1–{MAX_REPORT_STEPS} steps."
        ));
    }
    for step in &report.steps {
        if step.step.trim().is_empty()
            || step.step.len() > 128
            || step.step.chars().any(char::is_control)
        {
            return Err("Acceptance report contains an invalid step name.".into());
        }
        if step.reason.trim().is_empty()
            || step.reason.len() > 128
            || step.reason.chars().any(char::is_control)
        {
            return Err("Acceptance report contains an invalid step reason.".into());
        }
    }
    let expected_passed = report
        .steps
        .iter()
        .all(|s| s.outcome == StepOutcome::Passed);
    if report.passed != expected_passed {
        return Err("Acceptance report passed flag disagrees with its step outcomes.".into());
    }
    Ok(())
}

fn read_bounded_report_file(path: &Path) -> Result<Vec<u8>, String> {
    let raw_len = path.as_os_str().len();
    if raw_len == 0 || raw_len > PATH_LIMIT {
        return Err(format!("Enter a report file path of 1–{PATH_LIMIT} bytes."));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        const O_NONBLOCK: i32 = 0o4000;
        const O_CLOEXEC: i32 = 0o2000000;
        options.custom_flags(O_NONBLOCK | O_CLOEXEC);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("Could not open acceptance report: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("Could not inspect acceptance report: {e}"))?;
    if !meta.is_file() {
        return Err("Acceptance report path must refer to a regular file.".into());
    }
    if meta.len() > MAX_REPORT_BYTES {
        return Err("Acceptance report exceeds the 1 MiB size limit.".into());
    }
    let mut limited = file.take(MAX_REPORT_BYTES + 1);
    let mut buf = Vec::new();
    limited
        .read_to_end(&mut buf)
        .map_err(|e| format!("Could not read acceptance report: {e}"))?;
    if buf.len() as u64 > MAX_REPORT_BYTES {
        return Err("Acceptance report exceeds the 1 MiB size limit.".into());
    }
    Ok(buf)
}

fn check_export_target(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                return Err("Refusing to export acceptance report through a symlink.".into());
            }
            if file_type.is_dir() {
                return Err("Export path refers to a directory, not a file.".into());
            }
            if !file_type.is_file() {
                return Err("Export path must refer to a regular file.".into());
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Could not inspect export path: {e}")),
    }
}

fn write_bounded_report_file(path: &Path, report: &AcceptanceReport) -> Result<(), String> {
    let raw_len = path.as_os_str().len();
    if raw_len == 0 || raw_len > PATH_LIMIT {
        return Err(format!(
            "Enter an export file path of 1–{PATH_LIMIT} bytes."
        ));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Export path must not contain '..' components.".into());
    }
    let raw_lossy = path.to_string_lossy();
    if raw_lossy.ends_with('/') || raw_lossy.ends_with('\\') {
        return Err("Export path must name a file, not a directory.".into());
    }
    let Some(file_name) = path.file_name() else {
        return Err("Export path must end with a regular file name.".into());
    };
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return Err("Export path must end with a regular file name.".into());
    }
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let parent_meta = fs::symlink_metadata(parent)
        .map_err(|e| format!("Could not inspect export parent directory: {e}"))?;
    if parent_meta.file_type().is_symlink() {
        return Err("Export parent directory must not be a symlink.".into());
    }
    if !parent_meta.file_type().is_dir() {
        return Err("Export parent path is not a directory.".into());
    }
    check_export_target(path)?;

    validate_report(report)?;
    let mut data = serde_json::to_vec_pretty(report)
        .map_err(|e| format!("Could not serialize acceptance report JSON: {e}"))?;
    data.push(b'\n');
    if data.len() as u64 > MAX_REPORT_BYTES {
        return Err("Acceptance report exceeds the 1 MiB size limit.".into());
    }

    let temp = parent.join(format!(".{}.tmp", transaction_id("accept-export")));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| format!("Could not create temporary export file: {e}"))?;
    let write_res = file.write_all(&data).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&temp);
        return Err(format!("Could not write temporary export file: {e}"));
    }
    if let Err(err) = check_export_target(path) {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    if let Err(e) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("Could not finalize acceptance report export: {e}"));
    }
    Ok(())
}

impl AcceptPanel {
    pub fn hidden(&mut self, store: &mut Store) {
        if !self.displayed {
            return;
        }
        self.displayed = false;
        if self.runner.is_none() {
            self.inventory_due = None;
            self.devices.clear();
            if store.gpu_in_flight_in(GpuScope::Accept) {
                store.reset_gpu_in(GpuScope::Accept);
            }
        }
    }

    pub(crate) fn load_report_json(&mut self, raw: &str) -> Result<(), String> {
        let (report, pretty_json) = parse_and_validate_report(raw.as_bytes())?;
        self.report = Some(LoadedReport {
            source: ReportSource::ImportedJson,
            report,
            pretty_json,
        });
        self.import_error = None;
        self.copy_notice = None;
        Ok(())
    }

    pub(crate) fn load_report_file(&mut self, path: &Path) -> Result<(), String> {
        let bytes = read_bounded_report_file(path)?;
        let (report, pretty_json) = parse_and_validate_report(&bytes)?;
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        self.report = Some(LoadedReport {
            source: ReportSource::ImportedFile(name),
            report,
            pretty_json,
        });
        self.import_error = None;
        self.copy_notice = None;
        Ok(())
    }

    pub(crate) fn export_report_file(&self, path: &Path) -> Result<(), String> {
        let Some(loaded) = &self.report else {
            return Err("No acceptance report loaded to export.".into());
        };
        write_bounded_report_file(path, &loaded.report)
    }

    fn record_finished_runner(&mut self) {
        if self.runner.as_ref().is_some_and(AcceptRunner::is_finished) {
            let runner = self.runner.take().expect("finished runner");
            let report = runner.into_report();
            let pretty_json = serde_json::to_string_pretty(&report).unwrap_or_default();
            self.report = Some(LoadedReport {
                source: ReportSource::Live,
                report,
                pretty_json,
            });
            self.in_flight = InFlight::None;
            self.inventory_due = None;
            self.copy_notice = None;
        }
    }

    fn lose_connection(&mut self) {
        if let Some(runner) = &mut self.runner {
            runner.abort_connection_lost();
        }
        self.record_finished_runner();
        self.in_flight = InFlight::None;
        self.devices.clear();
        self.selected = None;
        self.initial_selection = true;
        self.inventory_error = None;
        self.inventory_due = None;
        self.v04_inventory_unsupported = false;
    }

    fn sync_connection(&mut self, store: &mut Store) -> Option<(u64, bool)> {
        let connection = store
            .identity
            .as_ref()
            .filter(|_| store.connected && store.connection_epoch() > 0)
            .map(|_| (store.connection_epoch(), store.sim_mode()));
        if self.connection != connection {
            self.lose_connection();
            self.connection = connection;
        }
        connection
    }

    fn sync_idle_inventory(&mut self, store: &mut Store, now: Instant) {
        if self.runner.is_some() {
            return;
        }
        if let Some(reply) = store.take_gpu_reply_in(GpuScope::Accept, GpuMethod::Inventory) {
            match reply {
                Ok(GpuResponse::Observations(inventory, _)) => {
                    self.v04_inventory_unsupported = false;
                    self.inventory_error = None;
                    self.devices = inventory
                        .devices
                        .iter()
                        .map(|obs| TargetOption::from_binding(&obs.binding))
                        .collect();
                    self.reconcile_selected();
                }
                Err(error) if error.code == -32601 => {
                    self.v04_inventory_unsupported = true;
                    self.inventory_error = Some(
                        "Daemon does not expose v0.4 gpu.inventory; showing v0.3 NVIDIA GPUs."
                            .into(),
                    );
                }
                Err(error) => {
                    self.inventory_error = Some(error.message);
                }
                _ => {}
            }
        }
        if self.v04_inventory_unsupported {
            self.devices = store
                .devices
                .iter()
                .map(|cap| TargetOption {
                    bdf: cap.identity.bdf.clone(),
                    vendor: GpuVendor::Nvidia,
                })
                .collect();
            self.reconcile_selected();
            return;
        }
        if self.inventory_due.is_none_or(|t| now >= t)
            && !store.gpu_pending_in(GpuScope::Accept, GpuMethod::Inventory)
        {
            self.inventory_due = Some(now + INVENTORY_INTERVAL);
            if let Err(error) = store.request_gpu_in(GpuScope::Accept, GpuRequest::Inventory) {
                self.inventory_error = Some(error.message);
            }
        }
    }

    fn reconcile_selected(&mut self) {
        if let Some(bdf) = &self.selected {
            if self.devices.iter().any(|d| &d.bdf == bdf) {
                self.initial_selection = false;
                return;
            }
            self.selected = self.devices.first().map(|d| d.bdf.clone());
            self.initial_selection = self.selected.is_none();
            return;
        }
        if self.initial_selection {
            self.selected = self.devices.first().map(|d| d.bdf.clone());
            if self.selected.is_some() {
                self.initial_selection = false;
            }
        }
    }

    fn drive_runner(&mut self, ctx: &egui::Context, store: &mut Store, now: Instant) {
        // 1. Deliver any completed in-flight reply or elapsed timer.
        if let Some(runner) = &mut self.runner {
            match self.in_flight {
                InFlight::None => {}
                InFlight::Gpu { method } => {
                    if let Some(reply) = store.take_gpu_reply_in(GpuScope::Accept, method) {
                        self.in_flight = InFlight::None;
                        runner.on_reply(AcceptReply::Gpu(reply), now);
                    } else if !store.gpu_pending_in(GpuScope::Accept, method) {
                        self.in_flight = InFlight::None;
                        runner.on_reply(
                            AcceptReply::Gpu(Err(RpcError::new(
                                -32010,
                                "The acceptance GPU request lane was reset.",
                            ))),
                            now,
                        );
                    }
                }
                InFlight::Legacy { selection_epoch } => {
                    if let Some(value) = store.take_reply(ACCEPT_RPC_KEY) {
                        self.in_flight = InFlight::None;
                        let reply = if let Some(err_val) = value.get("error") {
                            match serde_json::from_value::<RpcError>(err_val.clone()) {
                                Ok(err) => Err(err),
                                Err(_) => Err(RpcError::new(-32603, "Invalid daemon error reply.")),
                            }
                        } else {
                            Ok(value)
                        };
                        runner.on_reply(AcceptReply::Legacy(reply), now);
                    } else if !store.pending(ACCEPT_RPC_KEY) {
                        self.in_flight = InFlight::None;
                        let err = if store.selection_epoch() != selection_epoch {
                            RpcError::new(-32005, "GPU selection or device identity changed.")
                        } else {
                            RpcError::new(-32013, "Acceptance RPC ended without a reply.")
                        };
                        runner.on_reply(AcceptReply::Legacy(Err(err)), now);
                    }
                }
                InFlight::Waiting { until } => {
                    if !matches!(runner.next_call(), Some(AcceptNextCall::Wait(_))) {
                        // Cancellation transitioned the runner immediately (e.g. to stress.cancel).
                        self.in_flight = InFlight::None;
                    } else if now >= until {
                        self.in_flight = InFlight::None;
                        runner.on_reply(AcceptReply::TimerElapsed, now);
                    } else {
                        ctx.request_repaint_after(until.saturating_duration_since(now));
                    }
                }
            }
        }
        self.record_finished_runner();

        // 2. Dispatch next call (bounded loop handles immediate local rejections cleanly).
        for _ in 0..8 {
            if self.in_flight != InFlight::None {
                break;
            }
            let Some(next_call) = self.runner.as_ref().and_then(|r| r.next_call().cloned()) else {
                break;
            };
            match next_call {
                AcceptNextCall::Wait(until) => {
                    if now >= until {
                        if let Some(runner) = &mut self.runner {
                            runner.on_reply(AcceptReply::TimerElapsed, now);
                        }
                    } else {
                        self.in_flight = InFlight::Waiting { until };
                        ctx.request_repaint_after(until.saturating_duration_since(now));
                    }
                }
                AcceptNextCall::Gpu { binding, request } => {
                    store.select_gpu_in(GpuScope::Accept, binding.as_ref());
                    let method = gpu_method_of(&request);
                    match store.request_gpu_in(GpuScope::Accept, request) {
                        Ok(_) => {
                            self.in_flight = InFlight::Gpu { method };
                        }
                        Err(err) => {
                            if let Some(runner) = &mut self.runner {
                                runner.on_reply(AcceptReply::Gpu(Err(err)), now);
                            }
                        }
                    }
                }
                AcceptNextCall::Legacy {
                    select_device,
                    method,
                    params,
                    write,
                } => {
                    if let Some(bdf) = select_device {
                        if store.selected.as_ref() != Some(&bdf) {
                            store.select(&bdf);
                        }
                        if store.selected.as_ref() != Some(&bdf) {
                            if let Some(runner) = &mut self.runner {
                                runner.on_reply(
                                    AcceptReply::Legacy(Err(RpcError::new(
                                        -32010,
                                        "Selected GPU is not in the v0.3 NVML inventory.",
                                    ))),
                                    now,
                                );
                            }
                            self.record_finished_runner();
                            continue;
                        }
                    }
                    let selection_epoch = store.selection_epoch();
                    if store.request(ACCEPT_RPC_KEY, method, params, write) {
                        self.in_flight = InFlight::Legacy { selection_epoch };
                    } else {
                        let code = if !store.connected {
                            -32013
                        } else if write && !store.can_write() {
                            -32003
                        } else {
                            -32009
                        };
                        if let Some(runner) = &mut self.runner {
                            runner.on_reply(
                                AcceptReply::Legacy(Err(RpcError::new(
                                    code,
                                    "Could not queue acceptance RPC.",
                                ))),
                                now,
                            );
                        }
                    }
                }
            }
            self.record_finished_runner();
        }
    }

    fn start_live_run(&mut self, store: &mut Store) {
        let Some((_, sim_mode)) = self.connection else {
            return;
        };
        if self.runner.is_some() {
            return;
        }
        // Drain any idle inventory refresh on the Accept lane before starting the run.
        store.reset_gpu_in(GpuScope::Accept);
        let _ = store.take_reply(ACCEPT_RPC_KEY);
        let mode = if sim_mode {
            AcceptanceMode::Sim
        } else {
            AcceptanceMode::Hardware
        };
        let client_readonly = store.readonly
            || (!store.can_write()
                && store.identity.as_ref().is_some_and(|id| {
                    id.can_write && id.effective_role == isg_protocol::EffectiveRole::Administrator
                }));
        let mut config =
            AcceptConfig::new(self.workflow, mode, self.selected.clone(), client_readonly);
        config.reversible_trial_secs = self.reversible_trial_secs.clamp(1, MAX_TRIAL_SECS);
        config.stress_work = self.stress_work.clamp(1, MAX_EXPECTED_WORK);
        config.stress_timeout_ms = self.stress_timeout_ms.clamp(1_000, MAX_STRESS_TIMEOUT_MS);
        self.runner = Some(AcceptRunner::start(config));
        self.in_flight = InFlight::None;
        self.copy_notice = None;
    }

    pub fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        self.displayed = true;
        let now = Instant::now();
        let ctx = ui.ctx().clone();
        let connection = self.sync_connection(store);
        if connection.is_some() {
            self.sync_idle_inventory(store, now);
            self.drive_runner(&ctx, store, now);
        }

        // Accept dropped JSON report files (bounded path & 1 MiB file read).
        if ctx.current_pass_index() == 0 {
            let dropped = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
            if let Some(path) = dropped {
                if path.as_os_str().len() <= PATH_LIMIT {
                    self.import_path = path.to_string_lossy().into_owned();
                }
                if let Err(err) = self.load_report_file(&path) {
                    self.import_error = Some(err);
                }
            }
        }

        ScrollArea::vertical()
            .id_salt("accept-panel-scroll")
            .show(ui, |ui| {
                ui.heading("GPU acceptance");
                ui.weak(
                    "Live acceptance runs exclusively through isgd RPCs and starts only when you click Run acceptance.",
                );
                ui.separator();
                self.show_live_section(ui, store, connection, now);
                ui.separator();
                self.show_report_section(ui);
            });
    }

    fn show_live_section(
        &mut self,
        ui: &mut Ui,
        store: &mut Store,
        connection: Option<(u64, bool)>,
        now: Instant,
    ) {
        ui.strong("Live acceptance");
        let running = self.runner.is_some();
        if let Some((_, sim_mode)) = connection {
            ui.horizontal_wrapped(|ui| {
                ui.label(if sim_mode {
                    "Mode: Simulator"
                } else {
                    "Mode: Hardware"
                });
                ui.separator();
                ui.label(if store.can_write() {
                    "Access: Administrator"
                } else if store.readonly {
                    "Access: Read-only session"
                } else {
                    "Access: Monitor (read-only)"
                });
            });
        } else {
            ui.weak(if store.connected {
                "Waiting for a verified daemon identity before starting live acceptance."
            } else {
                "Offline · Connect to isgd to run live acceptance, or inspect a saved JSON report below."
            });
        }

        ui.add_enabled_ui(!running, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Workflow");
                for wf in AcceptWorkflow::ALL {
                    ui.selectable_value(&mut self.workflow, wf, wf.label());
                }
            });
            ui.small(self.workflow.description());

            ui.horizontal_wrapped(|ui| {
                let label = ui.label("Target GPU");
                let selected_text = self
                    .selected
                    .as_ref()
                    .and_then(|bdf| self.devices.iter().find(|d| &d.bdf == bdf))
                    .map(TargetOption::label)
                    .or_else(|| self.selected.as_ref().map(ToString::to_string))
                    .unwrap_or_else(|| "Auto-select".into());
                ComboBox::from_id_salt("accept-target-gpu")
                    .selected_text(selected_text)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(self.selected.is_none(), "Auto-select")
                            .clicked()
                        {
                            self.selected = None;
                            self.initial_selection = false;
                        }
                        for dev in &self.devices {
                            if ui
                                .selectable_label(
                                    self.selected.as_ref() == Some(&dev.bdf),
                                    dev.label(),
                                )
                                .clicked()
                            {
                                self.selected = Some(dev.bdf.clone());
                                self.initial_selection = false;
                            }
                        }
                    })
                    .response
                    .labelled_by(label.id);
                if connection.is_some()
                    && store.gpu_pending_in(GpuScope::Accept, GpuMethod::Inventory)
                {
                    ui.weak("Refreshing inventory…");
                }
            });

            match self.workflow {
                AcceptWorkflow::Readonly => {}
                AcceptWorkflow::AmdV04 => {
                    ui.horizontal_wrapped(|ui| {
                        let work_lbl = ui.label("Stress work (u32)");
                        ui.add(DragValue::new(&mut self.stress_work).range(1..=MAX_EXPECTED_WORK))
                            .labelled_by(work_lbl.id);
                        let timeout_lbl = ui.label("Stress timeout (ms)");
                        ui.add(
                            DragValue::new(&mut self.stress_timeout_ms)
                                .range(1_000..=MAX_STRESS_TIMEOUT_MS),
                        )
                        .labelled_by(timeout_lbl.id);
                    });
                }
                AcceptWorkflow::NvidiaFull => {
                    ui.horizontal_wrapped(|ui| {
                        let secs_lbl = ui.label("Reversible trial (s)");
                        ui.add(
                            DragValue::new(&mut self.reversible_trial_secs)
                                .range(1..=MAX_TRIAL_SECS),
                        )
                        .labelled_by(secs_lbl.id);
                    });
                }
            }
        });

        if let Some(err) = &self.inventory_error {
            ui.colored_label(ui.visuals().warn_fg_color, err);
        }
        if store.connected && self.workflow.requires_write() && !store.can_write() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Write steps require an Administrator session without --readonly; write steps will be refused with 0 mutations.",
            );
        }

        let mut start_clicked = false;
        let mut cancel_clicked = false;
        ui.horizontal_wrapped(|ui| {
            start_clicked = ui
                .add_enabled(
                    connection.is_some() && !running,
                    Button::new("Run acceptance"),
                )
                .clicked();
            let can_cancel = self
                .runner
                .as_ref()
                .is_some_and(|r| r.phase() == AcceptPhase::Running);
            cancel_clicked = ui.add_enabled(can_cancel, Button::new("Cancel")).clicked();
        });
        if start_clicked {
            self.start_live_run(store);
            let ctx = ui.ctx().clone();
            self.drive_runner(&ctx, store, now);
        }
        if cancel_clicked {
            if let Some(runner) = &mut self.runner {
                runner.request_cancel();
            }
            let ctx = ui.ctx().clone();
            self.drive_runner(&ctx, store, now);
        }

        if let Some(runner) = &self.runner {
            ui.add_space(4.0);
            let rep = runner.report();
            let done = rep
                .steps
                .iter()
                .filter(|s| s.outcome != StepOutcome::Skipped)
                .count();
            let total = rep.steps.len().max(1);
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                let status_text = match runner.phase() {
                    AcceptPhase::Running => "Running acceptance",
                    AcceptPhase::Cancelling => "Cancelling acceptance…",
                    AcceptPhase::Finished => "Finished",
                };
                ui.strong(status_text);
                if let Some(step) = runner.active_step_name() {
                    ui.monospace(step);
                }
                ui.weak(format!("{done} / {total} steps completed"));
            });
            ui.add(egui::ProgressBar::new(done as f32 / total as f32).desired_width(280.0));
            show_steps_table(ui, "accept-live-steps", rep);
        }
    }

    fn show_report_section(&mut self, ui: &mut Ui) {
        ui.strong("Acceptance report summary & JSON");
        let label = ui.label("Report JSON file");
        let path_resp = ui
            .add(
                egui::TextEdit::singleline(&mut self.import_path)
                    .char_limit(PATH_LIMIT)
                    .desired_width(f32::INFINITY)
                    .hint_text("Path to isgctl --json accept output (max 1 MiB)"),
            )
            .labelled_by(label.id);
        let enter = path_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let mut load_file = false;
        let mut export_file = false;
        ui.horizontal_wrapped(|ui| {
            load_file = ui
                .add_enabled(!self.import_path.is_empty(), Button::new("Load JSON"))
                .clicked();
            if let Some(loaded) = &self.report {
                if ui.button("Copy JSON").clicked() {
                    ui.ctx().copy_text(loaded.pretty_json.clone());
                    self.import_error = None;
                    self.copy_notice = Some("Copied privacy-safe report JSON to clipboard.".into());
                }
            } else {
                ui.add_enabled(false, Button::new("Copy JSON"));
            }
            export_file = ui
                .add_enabled(
                    self.report.is_some() && !self.import_path.is_empty(),
                    Button::new("Export JSON"),
                )
                .on_hover_text(
                    "Atomically export privacy-safe acceptance report JSON to the path above",
                )
                .clicked();
            ui.weak("Or drop a report JSON file here.");
        });
        if load_file || (enter && !self.import_path.is_empty()) {
            let path = PathBuf::from(&self.import_path);
            if let Err(err) = self.load_report_file(&path) {
                self.import_error = Some(err);
            }
        }
        if export_file {
            let path = PathBuf::from(&self.import_path);
            match self.export_report_file(&path) {
                Ok(()) => {
                    self.import_error = None;
                    self.copy_notice = Some(format!(
                        "Exported privacy-safe report JSON to {}.",
                        path.display()
                    ));
                }
                Err(err) => {
                    self.copy_notice = None;
                    self.import_error = Some(err);
                }
            }
        }

        egui::CollapsingHeader::new("Import pasted JSON")
            .id_salt("accept-paste-json")
            .default_open(false)
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.paste_json)
                        .code_editor()
                        .char_limit(MAX_REPORT_BYTES as usize)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY)
                        .hint_text("Paste isgctl --json accept output"),
                );
                if ui
                    .add_enabled(
                        !self.paste_json.trim().is_empty(),
                        Button::new("Parse JSON"),
                    )
                    .clicked()
                {
                    let raw = self.paste_json.clone();
                    if let Err(err) = self.load_report_json(&raw) {
                        self.import_error = Some(err);
                    }
                }
            });

        if let Some(err) = &self.import_error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        if let Some(notice) = &self.copy_notice {
            ui.colored_label(ui.visuals().hyperlink_color, notice);
        }

        let Some(loaded) = &self.report else {
            ui.weak("No acceptance report loaded yet.");
            return;
        };
        ui.add_space(4.0);
        let rep = &loaded.report;
        let passed_count = rep
            .steps
            .iter()
            .filter(|s| s.outcome == StepOutcome::Passed)
            .count();
        ui.horizontal_wrapped(|ui| {
            let (badge, color) = if rep.passed {
                ("PASSED", ui.visuals().hyperlink_color)
            } else {
                ("DID NOT PASS", ui.visuals().error_fg_color)
            };
            ui.label(RichText::new(badge).strong().color(color));
            ui.separator();
            ui.label(format!("Mode: {}", mode_label(rep.mode)));
            ui.separator();
            ui.label(format!("Profile: {}", profile_label(rep.profile)));
            ui.separator();
            ui.label(format!("Trial: {} s", rep.reversible_trial_secs));
            ui.separator();
            ui.label(format!("{passed_count}/{} passed", rep.steps.len()));
            ui.separator();
            let source_text = match &loaded.source {
                ReportSource::Live => "Source: live run".into(),
                ReportSource::ImportedFile(name) => format!("Source: {name}"),
                ReportSource::ImportedJson => "Source: pasted JSON".into(),
            };
            ui.weak(source_text);
        });
        show_steps_table(ui, "accept-report-steps", rep);
        egui::CollapsingHeader::new("Pretty JSON (privacy-safe)")
            .id_salt("accept-pretty-json")
            .default_open(false)
            .show(ui, |ui| {
                let mut text = loaded.pretty_json.as_str();
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .code_editor()
                        .desired_width(f32::INFINITY),
                );
            });
    }
}

fn show_steps_table(ui: &mut Ui, id_salt: &str, report: &AcceptanceReport) {
    Grid::new(id_salt)
        .striped(true)
        .num_columns(4)
        .show(ui, |ui| {
            ui.strong("#");
            ui.strong("Step");
            ui.strong("Outcome");
            ui.strong("Reason");
            ui.end_row();
            for (idx, step) in report.steps.iter().enumerate() {
                ui.monospace((idx + 1).to_string());
                ui.monospace(&step.step);
                let color = match step.outcome {
                    StepOutcome::Passed => ui.visuals().hyperlink_color,
                    StepOutcome::Failed => ui.visuals().error_fg_color,
                    StepOutcome::Unsupported => ui.visuals().warn_fg_color,
                    StepOutcome::Skipped => ui.visuals().weak_text_color(),
                };
                ui.label(
                    RichText::new(outcome_label(step.outcome))
                        .strong()
                        .color(color),
                );
                ui.monospace(&step.reason);
                ui.end_row();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Route;
    use egui::{
        CentralPanel, Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect,
    };
    use isg_protocol::{
        AcceptanceStep, AmdFanAnchor, AmdTuning, AmdTuningCaps, AmdTuningState, ComputeBackend,
        DeviceCaps, DeviceIdentity, EffectiveRole, FanCaps, PowerCaps, StressStatus,
        StressWorkload, WhoAmI,
    };
    use serde_json::{json, Value};
    use std::collections::BTreeMap;

    const NV_BDF: &str = "0000:21:00.0";
    const NV_UUID: &str = "GPU-00000000-0000-4000-8000-00000000000a";
    const AMD_BDF: &str = "0000:03:00.0";

    fn render(
        ctx: &Context,
        panel: &mut AcceptPanel,
        store: &mut Store,
        events: Vec<Event>,
    ) -> FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 900.0))),
                events,
                ..Default::default()
            },
            |ctx| {
                CentralPanel::default().show(ctx, |ui| panel.show(ui, store));
            },
        )
    }

    fn painted_texts(frame: &FullOutput) -> Vec<String> {
        frame
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text)
                    if shape.clip_rect.intersects(text.visual_bounding_rect()) =>
                {
                    Some(text.galley.text().to_owned())
                }
                _ => None,
            })
            .collect()
    }

    fn click_label(ctx: &Context, panel: &mut AcceptPanel, store: &mut Store, name: &str) {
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

    fn online_store(sim_mode: bool, admin: bool, readonly: bool) -> Store {
        let mut store = Store::new(readonly);
        store.online(
            1,
            Ok(WhoAmI {
                sim_mode,
                can_write: admin,
                effective_role: if admin {
                    EffectiveRole::Administrator
                } else {
                    EffectiveRole::Monitor
                },
            }),
        );
        store
    }

    fn sample_nv_caps() -> DeviceCaps {
        let mut capabilities = BTreeMap::new();
        capabilities.insert("power.write".into(), "untested".into());
        DeviceCaps {
            identity: DeviceIdentity {
                bdf: NV_BDF.parse().unwrap(),
                uuid: NV_UUID.into(),
                name: "Fixture NVIDIA".into(),
                generation: 8,
            },
            driver: "570.86.16".into(),
            offsets: vec![],
            power: Some(PowerCaps {
                min_mw: 100_000,
                max_mw: 210_000,
                default_mw: 180_000,
                step_mw: Some(1_000),
            }),
            locked_clocks: None,
            fans: vec![FanCaps {
                index: 1,
                min_percent: 20,
                max_percent: 100,
                manual: true,
                restore_auto: true,
            }],
            temperature_limit_c: None,
            locked_clock_step_mhz: None,
            locked_clock_readback: false,
            capabilities,
        }
    }

    fn amd_inventory_value(with_readings: bool) -> Value {
        let readings = if with_readings {
            json!([{
                "key": {
                    "provider": "amdgpu-sysfs",
                    "device_id": AMD_BDF,
                    "channel_id": "hwmon/hwmon1/temp1_input",
                    "metric": "gpu_temperature",
                    "unit": "C"
                },
                "bus_epoch": 1,
                "provider_epoch": "4",
                "sample_seq": 1,
                "value": 44.0,
                "collected_at_mono_ns": 1000,
                "time_basis": "direct_read",
                "status": "ok",
                "ttl_ns": 1_000_000_000u64
            }])
        } else {
            json!([])
        };
        json!({
            "simulated": false,
            "devices": [{
                "binding": {
                    "bdf": AMD_BDF,
                    "uuid": null,
                    "generation": 4,
                    "vendor": "amd"
                },
                "provider": "amdgpu-sysfs",
                "readings": readings
            }]
        })
    }

    fn amd_tuning_value() -> Value {
        serde_json::to_value(AmdTuningState {
            binding: GpuBinding {
                bdf: AMD_BDF.parse().unwrap(),
                uuid: None,
                generation: 4,
                vendor: GpuVendor::Amd,
            },
            simulated: false,
            capabilities: AmdTuningCaps::default(),
            tuning: AmdTuning {
                core_min_mhz: 500,
                core_max_mhz: 2400,
                voltage_offset_mv: 0,
                fan_curve: [(35, 20), (50, 35), (65, 55), (80, 75), (95, 90)].map(
                    |(temperature_c, duty_percent)| AmdFanAnchor {
                        temperature_c,
                        duty_percent,
                    },
                ),
            },
        })
        .unwrap()
    }

    #[test]
    fn opening_panel_never_auto_runs_acceptance_and_performs_zero_writes() {
        let ctx = Context::default();
        let mut store = online_store(false, true, false);
        let mut panel = AcceptPanel::default();
        let out = render(&ctx, &mut panel, &mut store, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.iter().any(|t| t == "GPU acceptance"));
        assert!(texts.iter().any(|t| t == "Run acceptance"));
        assert!(panel.runner.is_none());
        let mut saw_inventory = false;
        while let Some(call) = store.next_call(Instant::now()) {
            assert!(
                !call.call.write,
                "unexpected write on panel open: {:?}",
                call.call
            );
            if matches!(&call.route, Route::Gpu(route) if route.scope == GpuScope::Accept) {
                assert_eq!(call.call.method, "gpu.inventory");
                saw_inventory = true;
            }
            if call.call.method == "gpu.inventory" {
                store.complete(call, Ok(amd_inventory_value(false)), Instant::now());
            } else {
                // Ignore background polls after verifying they are non-writes.
                break;
            }
        }
        assert!(saw_inventory);
        assert!(panel.runner.is_none());
    }

    #[test]
    fn live_amd_readonly_monitor_run_through_store_preserves_zero_writes() {
        let ctx = Context::default();
        let mut store = online_store(false, false, false);
        let mut panel = AcceptPanel::default();
        // Initial frame queues idle gpu.inventory.
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let inv_call = store.next_call(Instant::now()).unwrap();
        assert_eq!(inv_call.call.method, "gpu.inventory");
        store.complete(inv_call, Ok(amd_inventory_value(false)), Instant::now());
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        assert_eq!(panel.selected, Some(AMD_BDF.parse().unwrap()));

        click_label(&ctx, &mut panel, &mut store, "Run acceptance");
        assert!(panel.runner.is_some());

        let mut writes = 0_u32;
        for _ in 0..24 {
            while let Some(call) = store.next_call(Instant::now()) {
                if matches!(&call.route, Route::Poll(_, _)) {
                    continue;
                }
                if call.call.write {
                    writes += 1;
                }
                let reply = match call.call.method.as_str() {
                    "whoami" => Ok(json!({
                        "sim_mode": false,
                        "can_write": false,
                        "effective_role": "monitor"
                    })),
                    "gpu.inventory" => Ok(amd_inventory_value(false)),
                    "gpu.observations" => Ok(amd_inventory_value(true)),
                    "amd.tuning.read" => Ok(amd_tuning_value()),
                    other => panic!("unexpected method in monitor readonly run: {other}"),
                };
                store.complete(call, reply, Instant::now());
            }
            let _ = render(&ctx, &mut panel, &mut store, vec![]);
            if panel.runner.is_none() {
                break;
            }
        }
        assert!(panel.runner.is_none());
        assert_eq!(writes, 0);
        let loaded = panel.report.as_ref().expect("finished report");
        assert_eq!(loaded.report.profile, Some(AcceptanceProfile::V04Readonly));
        assert_eq!(loaded.report.steps.len(), 5);
        assert_eq!(loaded.report.steps[4].outcome, StepOutcome::Unsupported);
        assert_eq!(loaded.report.steps[4].reason, "client_readonly_write_guard");
        assert!(!loaded.pretty_json.contains(AMD_BDF));
        assert!(!loaded.pretty_json.contains("amdgpu-sysfs"));

        let out = render(&ctx, &mut panel, &mut store, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.iter().any(|t| t == "DID NOT PASS"));
        assert!(texts.iter().any(|t| t == "Unsupported"));
        assert!(texts.iter().any(|t| t == "client_readonly_write_guard"));
    }

    #[test]
    fn live_amd_v04_cancel_dispatches_stress_cancel_through_accept_scope() {
        let ctx = Context::default();
        let mut store = online_store(false, true, false);
        let mut panel = AcceptPanel::default();
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let inv = store.next_call(Instant::now()).unwrap();
        store.complete(inv, Ok(amd_inventory_value(false)), Instant::now());
        let _ = render(&ctx, &mut panel, &mut store, vec![]);

        click_label(&ctx, &mut panel, &mut store, "AMD v0.4 (amd_v04)");
        click_label(&ctx, &mut panel, &mut store, "Run acceptance");

        let mut stress_started = false;
        let mut cancel_seen = false;
        let mut clicked_cancel = false;
        let stress_plan = isg_protocol::StressPlan {
            binding: GpuBinding {
                bdf: AMD_BDF.parse().unwrap(),
                uuid: None,
                generation: 4,
                vendor: GpuVendor::Amd,
            },
            workload: StressWorkload::Vram,
            expected_min_work: DEFAULT_STRESS_WORK,
            timeout_ms: DEFAULT_STRESS_TIMEOUT_MS,
            seed: 17,
            require_sim: false,
        };
        for _ in 0..40 {
            while let Some(call) = store.next_call(Instant::now()) {
                if matches!(&call.route, Route::Poll(_, _)) {
                    continue;
                }
                let reply = match call.call.method.as_str() {
                    "whoami" => Ok(json!({
                        "sim_mode": false,
                        "can_write": true,
                        "effective_role": "administrator"
                    })),
                    "gpu.inventory" => Ok(amd_inventory_value(false)),
                    "gpu.observations" => Ok(amd_inventory_value(true)),
                    "amd.tuning.read" => Ok(amd_tuning_value()),
                    "amd.tuning.write" => Err(RpcError::new(-32004, "physical write unsupported")),
                    "stress.start" => {
                        stress_started = true;
                        let plan: isg_protocol::StressPlan =
                            serde_json::from_value(call.call.params.clone()).unwrap();
                        let mut status = StressStatus::new(501, &plan, false);
                        status.backend = Some(ComputeBackend::VulkanHardware);
                        Ok(json!(status))
                    }
                    "stress.status" => {
                        let mut status = StressStatus::new(501, &stress_plan, false);
                        status.backend = Some(ComputeBackend::VulkanHardware);
                        Ok(json!(status))
                    }
                    "stress.cancel" => {
                        cancel_seen = true;
                        assert_eq!(call.call.params["run_id"], 501);
                        let mut status = StressStatus::new(501, &stress_plan, false);
                        status.backend = Some(ComputeBackend::VulkanHardware);
                        status.termination_reason =
                            Some(isg_protocol::TerminationReason::Cancelled);
                        Ok(json!(status))
                    }
                    other => panic!("unexpected method {other}"),
                };
                store.complete(call, reply, Instant::now());
            }
            let _ = render(&ctx, &mut panel, &mut store, vec![]);
            if stress_started && !clicked_cancel && panel.runner.is_some() {
                clicked_cancel = true;
                click_label(&ctx, &mut panel, &mut store, "Cancel");
            }
            if panel.runner.is_none() {
                break;
            }
        }
        assert!(cancel_seen);
        let report = &panel.report.as_ref().unwrap().report;
        assert_eq!(report.steps[5].outcome, StepOutcome::Failed);
        assert_eq!(report.steps[5].reason, "stress_cancelled");
        assert_eq!(report.steps[6].outcome, StepOutcome::Skipped);
    }

    #[test]
    fn live_nvidia_six_step_sim_run_through_store_passes_and_exports_privacy_safe_json() {
        let ctx = Context::default();
        let mut store = online_store(true, true, false);
        let caps = sample_nv_caps();
        store.devices.push(caps.clone());
        store.select(&caps.identity.bdf);

        let mut panel = AcceptPanel::default();
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let inv = store.next_call(Instant::now()).unwrap();
        assert_eq!(inv.call.method, "gpu.inventory");
        store.complete(
            inv,
            Ok(json!({
                "simulated": true,
                "devices": [{
                    "binding": {
                        "bdf": NV_BDF,
                        "uuid": NV_UUID,
                        "generation": 1,
                        "vendor": "nvidia"
                    },
                    "provider": "sim.nvml",
                    "readings": []
                }]
            })),
            Instant::now(),
        );
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        click_label(&ctx, &mut panel, &mut store, "NVIDIA 6-step");
        click_label(&ctx, &mut panel, &mut store, "Run acceptance");
        assert!(panel.runner.is_some());

        let mut clock_ns = 9_000_000_u64;
        let mut deadline = 0_u64;
        let mut power = 177_000_u32;
        let mut fan: Option<u8> = None;
        let mut tx: Option<String> = None;
        for _ in 0..80 {
            while let Some(call) = store.next_call(Instant::now()) {
                if matches!(&call.route, Route::Poll(_, _)) {
                    continue;
                }
                let p = &call.call.params;
                let reply = match call.call.method.as_str() {
                    "whoami" => Ok(json!({
                        "sim_mode": true,
                        "can_write": true,
                        "effective_role": "administrator"
                    })),
                    "probe-caps" => Ok(json!({"mode": "sim", "devices": [caps]})),
                    "status" => Ok(json!({
                        "mode": "sim",
                        "sleeping": false,
                        "devices": [{
                            "identity": caps.identity,
                            "settings": [
                                {"kind": "power_limit", "mw": power},
                                {"kind": "fan", "index": 1, "percent": fan}
                            ],
                            "pending_transaction": tx,
                            "maintenance": false,
                            "diagnostics": []
                        }],
                        "telemetry": {"bus_epoch": 1, "frame_seq": 1, "published_at_mono_ns": clock_ns, "samples": []}
                    })),
                    "bootguard-status" => Ok(json!({
                        "device": NV_BDF,
                        "startup_profile": null,
                        "maintenance": false,
                        "pending_transaction": null,
                        "inhibited": false
                    })),
                    "safeguard-detail" => Ok(json!({
                        "device": NV_BDF,
                        "connectors": [],
                        "device_min_mw": 100_000,
                        "default_mw": 180_000,
                        "protection_ceiling_mw": null,
                        "acknowledged": false,
                        "events": []
                    })),
                    "watchdog-status" => {
                        let active = tx.is_some();
                        Ok(json!({
                            "device": NV_BDF,
                            "observed_mono_ns": clock_ns,
                            "transaction": tx,
                            "phase": active.then_some("pending"),
                            "deadline_mono_ns": active.then_some(deadline),
                            "remaining_ms": active.then_some(deadline.saturating_sub(clock_ns).div_ceil(1_000_000))
                        }))
                    }
                    "scan-status" => Ok(json!({
                        "device": NV_BDF,
                        "job_id": null,
                        "phase": "idle",
                        "limits": isg_protocol::ScanLimits::default(),
                        "anchor": null,
                        "voltage_mv": null,
                        "frequency_mhz": null,
                        "quantum_mhz": null,
                        "anchors": [],
                        "confidence_pct": null,
                        "restored": false,
                        "reason": null,
                        "curve": null
                    })),
                    "apply" => {
                        let new_tx = p["transaction"].as_str().unwrap().to_owned();
                        tx = Some(new_tx.clone());
                        deadline = clock_ns + 15_000_000_000;
                        power = 176_000;
                        Ok(json!({
                            "transaction": new_tx,
                            "bdf": NV_BDF,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": p["settings"][0],
                                "before": {"kind": "power_limit", "mw": 177_000},
                                "readback": p["settings"][0],
                                "restored": false,
                                "attempted": true,
                                "detail": "applied"
                            }]
                        }))
                    }
                    "sim-inject" => {
                        let fault: isg_protocol::SimFault =
                            serde_json::from_value(p["fault"].clone()).unwrap();
                        match fault {
                            isg_protocol::SimFault::Advance { ms } => {
                                clock_ns += ms * 1_000_000;
                                if clock_ns >= deadline {
                                    tx = None;
                                    power = 177_000;
                                }
                            }
                            isg_protocol::SimFault::ExternalWrite {
                                setting: isg_protocol::Setting::Fan { index: 1, percent },
                            } => fan = percent,
                            other => panic!("unexpected sim fault {other:?}"),
                        }
                        Ok(json!({"injected": true}))
                    }
                    "fan" if p["op"] == "status" => Ok(json!({
                        "device": NV_BDF,
                        "settings": [{"kind": "fan", "index": 1, "percent": fan}],
                        "active": [],
                        "saved": [],
                        "owners": []
                    })),
                    "fan" if p["op"] == "auto" => Err(RpcError::new(
                        -32009,
                        "fan is under external manual control",
                    )),
                    other => panic!("unexpected method {other}"),
                };
                store.complete(call, reply, Instant::now());
            }
            let _ = render(&ctx, &mut panel, &mut store, vec![]);
            if panel.runner.is_none() {
                break;
            }
        }
        assert!(panel.runner.is_none());
        let loaded = panel.report.as_ref().expect("finished NVIDIA report");
        assert!(loaded.report.passed, "{:?}", loaded.report);
        assert!(loaded.report.profile.is_none());
        assert_eq!(loaded.report.steps.len(), 6);
        assert_eq!(power, 177_000);
        assert_eq!(fan, None);
        assert!(!loaded.pretty_json.contains(NV_BDF));
        assert!(!loaded.pretty_json.contains(NV_UUID));

        click_label(&ctx, &mut panel, &mut store, "Copy JSON");
        let out = render(&ctx, &mut panel, &mut store, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.iter().any(|t| t == "PASSED"));
        assert!(texts
            .iter()
            .any(|t| t == "Copied privacy-safe report JSON to clipboard."));
    }

    #[test]
    fn offline_report_import_bounds_validation_and_rendering_work_disconnected() {
        let dir = tempfile::tempdir().unwrap();
        let valid_path = dir.path().join("report.json");
        let valid = AcceptanceReport {
            version: 1,
            mode: AcceptanceMode::Hardware,
            profile: Some(AcceptanceProfile::AmdV04),
            reversible_trial_secs: 0,
            passed: false,
            steps: vec![
                AcceptanceStep {
                    step: "connection".into(),
                    outcome: StepOutcome::Passed,
                    reason: "mode_verified".into(),
                },
                AcceptanceStep {
                    step: "amd_tuning_read".into(),
                    outcome: StepOutcome::Unsupported,
                    reason: "amd_tuning_read_unsupported".into(),
                },
                AcceptanceStep {
                    step: "stress_vram".into(),
                    outcome: StepOutcome::Failed,
                    reason: "bandwidth_unit_mismatch".into(),
                },
                AcceptanceStep {
                    step: "stress_interconnect".into(),
                    outcome: StepOutcome::Skipped,
                    reason: "prerequisite_unmet".into(),
                },
            ],
        };
        std::fs::write(&valid_path, serde_json::to_vec_pretty(&valid).unwrap()).unwrap();

        let ctx = Context::default();
        let mut store = Store::new(true); // Disconnected offline store!
        let mut panel = AcceptPanel {
            import_path: valid_path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        click_label(&ctx, &mut panel, &mut store, "Load JSON");
        assert!(panel.import_error.is_none());
        let out = render(&ctx, &mut panel, &mut store, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.iter().any(|t| t == "DID NOT PASS"));
        assert!(texts.iter().any(|t| t == "Passed"));
        assert!(texts.iter().any(|t| t == "Unsupported"));
        assert!(texts.iter().any(|t| t == "Failed"));
        assert!(texts.iter().any(|t| t == "Skipped"));
        assert!(texts.iter().any(|t| t == "bandwidth_unit_mismatch"));

        // Oversized path (> 4096 bytes) rejected.
        let long_path = PathBuf::from("x".repeat(PATH_LIMIT + 1));
        assert!(panel.load_report_file(&long_path).is_err());

        // Oversized file (> 1 MiB) rejected.
        let huge_path = dir.path().join("huge.json");
        std::fs::write(&huge_path, vec![b' '; (MAX_REPORT_BYTES + 8) as usize]).unwrap();
        assert!(panel
            .load_report_file(&huge_path)
            .unwrap_err()
            .contains("1 MiB"));

        // Forged passed:true with a Failed step rejected.
        let mut forged = valid;
        forged.passed = true;
        let forged_json = serde_json::to_string(&forged).unwrap();
        assert!(panel.load_report_json(&forged_json).is_err());

        // Hidden() is idempotent, resets idle Accept lane, and leaves Stress lane untouched.
        let mut online = online_store(false, false, false);
        online.devices.push(sample_nv_caps());
        let stress_binding = GpuBinding {
            bdf: AMD_BDF.parse().unwrap(),
            uuid: None,
            generation: 4,
            vendor: GpuVendor::Amd,
        };
        online.select_gpu(Some(&stress_binding));
        online
            .request_gpu(GpuRequest::Observation(stress_binding))
            .unwrap();
        online
            .request_gpu_in(GpuScope::Accept, GpuRequest::Inventory)
            .unwrap();
        assert!(online.gpu_pending(GpuMethod::Observation));
        assert!(online.gpu_in_flight_in(GpuScope::Accept));
        panel.displayed = true;
        panel.hidden(&mut online);
        panel.hidden(&mut online);
        assert!(!panel.displayed);
        assert!(!online.gpu_in_flight_in(GpuScope::Accept));
        assert!(online.gpu_pending(GpuMethod::Observation));
    }

    #[test]
    fn auto_select_persists_across_inventory_refreshes_and_v03_fallback() {
        let ctx = Context::default();
        let mut store = online_store(false, false, false);
        store.devices.push(sample_nv_caps());
        let mut panel = AcceptPanel::default();

        // Initial v0.4 inventory auto-selects the first card once.
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let inv = store.next_call(Instant::now()).unwrap();
        assert_eq!(inv.call.method, "gpu.inventory");
        store.complete(inv, Ok(amd_inventory_value(false)), Instant::now());
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        assert_eq!(panel.selected, Some(AMD_BDF.parse().unwrap()));
        assert!(!panel.initial_selection);

        // Explicitly choosing "Auto-select" persists across subsequent 3s refreshes.
        click_label(&ctx, &mut panel, &mut store, &format!("AMD · {AMD_BDF}"));
        click_label(&ctx, &mut panel, &mut store, "Auto-select");
        assert!(panel.selected.is_none());
        assert!(!panel.initial_selection);

        panel.inventory_due = None;
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let refresh = store.next_call(Instant::now()).unwrap();
        assert_eq!(refresh.call.method, "gpu.inventory");
        store.complete(refresh, Ok(amd_inventory_value(false)), Instant::now());
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        assert!(panel.selected.is_none());

        // Falling back to v0.3 inventory across frames also preserves explicit "Auto-select".
        panel.inventory_due = None;
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let fallback = store.next_call(Instant::now()).unwrap();
        assert_eq!(fallback.call.method, "gpu.inventory");
        store.complete(
            fallback,
            Err(RpcError::new(-32601, "unknown method")),
            Instant::now(),
        );
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        assert!(panel.v04_inventory_unsupported);
        assert!(panel.selected.is_none());

        // Selecting a removed BDF reconciles cleanly to the remaining device.
        panel.selected = Some(AMD_BDF.parse().unwrap());
        let _ = render(&ctx, &mut panel, &mut store, vec![]);
        assert_eq!(panel.selected, Some(NV_BDF.parse().unwrap()));
    }

    #[test]
    fn export_json_writes_atomically_and_rejects_symlinks_and_bad_paths() {
        let dir = tempfile::tempdir().unwrap();
        let report = AcceptanceReport {
            version: 1,
            mode: AcceptanceMode::Sim,
            profile: Some(AcceptanceProfile::AmdV04),
            reversible_trial_secs: 0,
            passed: true,
            steps: vec![AcceptanceStep {
                step: "connection".into(),
                outcome: StepOutcome::Passed,
                reason: "mode_verified".into(),
            }],
        };

        let ctx = Context::default();
        let mut store = Store::new(true);
        let mut panel = AcceptPanel::default();
        panel
            .load_report_json(&serde_json::to_string(&report).unwrap())
            .unwrap();

        // Valid atomic export via UI button creates file cleanly with zero leftover temp files.
        let out_path = dir.path().join("exported-report.json");
        panel.import_path = out_path.to_string_lossy().into_owned();
        click_label(&ctx, &mut panel, &mut store, "Export JSON");
        assert!(panel.import_error.is_none(), "{:?}", panel.import_error);
        let notice = panel.copy_notice.as_deref().unwrap_or("");
        assert!(notice.contains("Exported privacy-safe report JSON to"));
        let written = fs::read_to_string(&out_path).unwrap();
        assert!(written.ends_with('\n'));
        assert_eq!(
            serde_json::from_str::<AcceptanceReport>(&written).unwrap(),
            report
        );
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);

        // Atomic overwrite of existing regular file succeeds and round-trips through load_report_file.
        fs::write(&out_path, b"stale").unwrap();
        panel.export_report_file(&out_path).unwrap();
        let mut reloaded = AcceptPanel::default();
        reloaded.load_report_file(&out_path).unwrap();
        assert_eq!(reloaded.report.as_ref().unwrap().report, report);

        // Bad paths rejected: empty, oversized (>4096), '..', directory, trailing slash, missing parent.
        assert!(panel.export_report_file(Path::new("")).is_err());
        let too_long = PathBuf::from("a".repeat(PATH_LIMIT + 1));
        assert!(panel.export_report_file(&too_long).is_err());
        let traversal = dir.path().join("..").join("escape.json");
        assert!(panel
            .export_report_file(&traversal)
            .unwrap_err()
            .contains(".."));
        assert!(panel
            .export_report_file(dir.path())
            .unwrap_err()
            .contains("directory"));
        let trailing_slash = PathBuf::from(format!("{}/", dir.path().join("sub").display()));
        assert!(panel.export_report_file(&trailing_slash).is_err());
        let missing_parent = dir.path().join("does-not-exist").join("report.json");
        assert!(panel.export_report_file(&missing_parent).is_err());

        // Symlink rejection (file symlink, dangling symlink, and symlinked parent directory).
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let victim = dir.path().join("victim.json");
            fs::write(&victim, b"keep-me").unwrap();
            let file_link = dir.path().join("link.json");
            symlink(&victim, &file_link).unwrap();
            assert!(panel
                .export_report_file(&file_link)
                .unwrap_err()
                .contains("symlink"));
            assert_eq!(fs::read(&victim).unwrap(), b"keep-me");

            let dangling_link = dir.path().join("dangling.json");
            symlink(dir.path().join("nonexistent-target.json"), &dangling_link).unwrap();
            assert!(panel
                .export_report_file(&dangling_link)
                .unwrap_err()
                .contains("symlink"));

            let real_dir = dir.path().join("real_dir");
            fs::create_dir(&real_dir).unwrap();
            let dir_link = dir.path().join("dir_link");
            symlink(&real_dir, &dir_link).unwrap();
            assert!(panel
                .export_report_file(&dir_link.join("out.json"))
                .unwrap_err()
                .contains("symlink"));
        }
    }
}
