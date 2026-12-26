use super::gpu_observations::update_clock_bounds;
use super::plugins::{page, reading, PAGE_SIZE};
use egui::{Button, Context, Grid, Slider, Ui};
use isg_protocol::{
    BandwidthTimeBasis, ComputeBackend, GpuBinding, GpuObservation, GpuVendor, Reading,
    RecordedObservations, RecordingEvent, ReplayControl, ReplayedStressRun, SampleStatus,
    ScanPhase, StressStatus, StressWorkload, TelemetryFrame, TerminationReason, TimeBasis,
    RECORDING_VERSION_V2,
};
use isg_telemetry_bus::Replay as Recording;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const PATH_LIMIT: usize = 4096;
const TIMELINE_BINS: usize = 128;

#[derive(Default)]
pub struct Replay {
    path: String,
    loading: Option<Receiver<Result<Playback, String>>>,
    next_file: Option<PathBuf>,
    playback: Option<Playback>,
    error: Option<String>,
}

struct Playback {
    file: Recording,
    name: String,
    start_ns: u64,
    events: Vec<usize>,
    safeguards: Vec<usize>,
    stress_positions: Vec<u64>,
    gaps: Vec<usize>,
    guard_marks: [Option<u64>; TIMELINE_BINS],
    stress_marks: [Option<u64>; TIMELINE_BINS],
    control: ReplayControl,
    last_tick: Option<Instant>,
    event_page: usize,
    stress_page: usize,
    reading_page: usize,
    obs_reading_pages: BTreeMap<GpuBinding, usize>,
    frame_position: Option<u64>,
    frame: Option<TelemetryFrame>,
    observations: Option<RecordedObservations>,
    stress_runs: Vec<ReplayedStressRun>,
}

fn seconds(ns: u64) -> String {
    format!("{}.{:09} s", ns / 1_000_000_000, ns % 1_000_000_000)
}

fn vendor_name(vendor: GpuVendor) -> &'static str {
    match vendor {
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

fn phase_name(phase: ScanPhase) -> &'static str {
    match phase {
        ScanPhase::Idle => "idle",
        ScanPhase::MeasureQuantum => "measuring frequency step",
        ScanPhase::Probe => "probing anchors",
        ScanPhase::Stress => "stress test",
        ScanPhase::Restoring => "restoring",
        ScanPhase::Completed => "completed",
        ScanPhase::Cancelled => "cancelled",
        ScanPhase::Aborted => "aborted",
        ScanPhase::RestoreFailed => "restore failed",
    }
}

fn stress_summary(status: &StressStatus) -> String {
    let outcome = match status.termination_reason {
        Some(reason) => format!(
            "{} · {}",
            reason_name(reason),
            if status.passed() {
                "Passed"
            } else {
                "Did not pass"
            }
        ),
        None => format!(
            "running ({} / {})",
            status.completed_work, status.expected_min_work
        ),
    };
    format!(
        "Stress · run {} · {} · {} · {outcome}",
        status.run_id,
        status.binding.bdf,
        workload_name(status.workload)
    )
}

fn event_text(event: &RecordingEvent) -> String {
    match event {
        RecordingEvent::Safeguard {
            device,
            connector,
            ceiling_mw,
        } => {
            let ceiling = ceiling_mw.map_or_else(
                || "no ceiling reported".into(),
                |v| format!("ceiling {v} mW"),
            );
            format!("Safeguard+ · {device} / {connector} · {ceiling}")
        }
        RecordingEvent::Scanner { progress } => {
            format!(
                "Scanner · {} · {}",
                progress.device,
                phase_name(progress.phase)
            )
        }
        RecordingEvent::Gap { dropped } => format!("Recording gap · {dropped} entries dropped"),
        RecordingEvent::Frame { frame_seq, .. } => format!("Telemetry frame {frame_seq}"),
        RecordingEvent::GpuObservations { observations } => {
            format!(
                "GPU observations · {} device(s)",
                observations.devices.len()
            )
        }
        RecordingEvent::StressStatus { status } => stress_summary(status),
    }
}

fn timed_collection(reading: &Reading) -> Option<u64> {
    if reading.time_basis == TimeBasis::Unknown || reading.status == SampleStatus::UnknownTime {
        return None;
    }
    reading.collected_at_mono_ns
}

fn recorded_reading_age(
    reading: &Reading,
    simulated: bool,
    captured_at_mono_ns: u64,
    cursor_mono_ns: u64,
    clock_bounds: &BTreeMap<u64, u64>,
) -> Option<Duration> {
    let collected = timed_collection(reading)?;
    let elapsed_since_capture = cursor_mono_ns.saturating_sub(captured_at_mono_ns);
    let source_age = clock_bounds
        .get(&reading.bus_epoch)
        .and_then(|bound| bound.checked_sub(collected))
        .unwrap_or(0);
    let bounded_age = source_age.saturating_add(elapsed_since_capture);
    let age_ns = if simulated {
        bounded_age
    } else {
        cursor_mono_ns
            .checked_sub(collected)
            .map_or(bounded_age, |direct| direct.max(bounded_age))
    };
    Some(Duration::from_nanos(age_ns))
}

fn show_recorded_gpu_reading(ui: &mut Ui, reading: &Reading, minimum_age: Option<Duration>) {
    let key = &reading.key;
    let stale = minimum_age.is_some_and(|age| age >= Duration::from_nanos(reading.ttl_ns));
    let status = match reading.status {
        SampleStatus::Ok => "OK",
        SampleStatus::Pending => "Pending",
        SampleStatus::Timeout => "Timeout",
        SampleStatus::Unavailable => "Unavailable",
        SampleStatus::Unsupported => "Unsupported",
        SampleStatus::PermissionDenied => "Permission denied",
        SampleStatus::UnknownTime => "Unknown collection time",
    };
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("{} / {}", key.channel_id, key.metric));
        let value = match reading.value {
            Some(v) if stale || reading.status != SampleStatus::Ok => {
                format!("Last reported {v} {}", key.unit)
            }
            Some(v) => format!("{v} {}", key.unit),
            None => format!("No value ({})", key.unit),
        };
        ui.monospace(value);
        ui.label(status);
        if stale {
            ui.colored_label(ui.visuals().warn_fg_color, "Stale");
        }
    });
    let basis = match reading.time_basis {
        TimeBasis::DirectRead => "Direct read",
        TimeBasis::SourceSample => "Provider acquisition time",
        TimeBasis::Unknown => "Time basis unknown",
    };
    let collected = reading
        .collected_at_mono_ns
        .map_or_else(|| "unknown".into(), |at| format!("{at} ns"));
    let age = minimum_age.map_or_else(
        || "Age unknown".into(),
        |age| format!("Age ≥ {} ns", age.as_nanos()),
    );
    ui.small(format!("Source {} / {}", key.provider, key.device_id));
    ui.small(format!(
        "{basis} · Collected {collected} · {age} · TTL {} ns",
        reading.ttl_ns
    ))
    .on_hover_ui(|ui| {
        ui.label(format!(
            "Bus epoch {} · Provider epoch {}",
            reading.bus_epoch, reading.provider_epoch
        ));
        if let Some(seq) = reading.sample_seq {
            ui.label(format!("Sample sequence {seq}"));
        }
    });
}

fn show_recorded_observation(
    ui: &mut Ui,
    observation: &GpuObservation,
    simulated: bool,
    captured_at_mono_ns: u64,
    cursor_mono_ns: u64,
    page_index: &mut usize,
) {
    ui.push_id(("replay-gpu-obs", &observation.binding), |ui| {
        ui.separator();
        ui.strong(format!(
            "{} · {}",
            vendor_name(observation.binding.vendor),
            observation.binding.bdf
        ));
        ui.small(format!(
            "Generation {} · UUID {} · Provider {}",
            observation.binding.generation,
            observation.binding.uuid.as_deref().unwrap_or("unavailable"),
            observation.provider
        ));
        if observation.readings.is_empty() {
            ui.weak("The provider reported no readings for this GPU.");
            return;
        }
        let mut clock_bounds = BTreeMap::new();
        update_clock_bounds(&mut clock_bounds, &observation.readings);
        let visible = page(ui, "GPU readings", page_index, observation.readings.len());
        for reading in &observation.readings[visible] {
            let minimum_age = recorded_reading_age(
                reading,
                simulated,
                captured_at_mono_ns,
                cursor_mono_ns,
                &clock_bounds,
            );
            show_recorded_gpu_reading(ui, reading, minimum_age);
        }
    });
}

fn show_replayed_stress_run(
    ui: &mut Ui,
    run: &ReplayedStressRun,
    cursor_position_ns: u64,
) -> Option<u64> {
    let mut seek = None;
    let status = &run.status;
    ui.push_id(("replay-stress-run", status.run_id), |ui| {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!(
                "Run {} · {} · {}",
                status.run_id,
                status.binding.bdf,
                workload_name(status.workload)
            ));
            if ui
                .selectable_label(run.position_ns == cursor_position_ns, seconds(run.position_ns))
                .on_hover_text(format!(
                    "Seek to stress event at source time {} ns",
                    run.at_mono_ns
                ))
                .clicked()
            {
                seek = Some(run.position_ns);
            }
        });
        ui.small(format!(
            "{} · {} · Generation {} · UUID {}",
            if status.simulated {
                "Simulated GPU"
            } else {
                "Hardware GPU"
            },
            vendor_name(status.binding.vendor),
            status.binding.generation,
            status.binding.uuid.as_deref().unwrap_or("unavailable")
        ));
        let compared = status.completed_work.min(status.expected_min_work);
        let fraction = compared as f64 / status.expected_min_work.max(1) as f64;
        ui.add(egui::ProgressBar::new(fraction as f32).desired_width(260.0))
            .on_hover_text("Verified u32 comparisons toward the requested minimum");
        Grid::new(("replay-stress-evidence", status.run_id))
            .num_columns(2)
            .show(ui, |ui| {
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
        if let Some(reason) = status.termination_reason {
            ui.strong(format!(
                "{} · {}",
                reason_name(reason),
                if status.passed() {
                    "Passed"
                } else {
                    "Did not pass"
                }
            ));
        } else {
            ui.label("In progress at cursor");
        }
        if run.gap_after {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Recording gap occurred after this status · later progress or final verdict may be missing",
            );
        }
    });
    seek
}

impl Playback {
    /// Parsing and indexing run on the file worker. Only page-sized slices are rendered.
    fn open(path: &Path) -> Result<Self, String> {
        let file = Recording::open(path).map_err(|e| e.to_string())?;
        let entries = file.entries();
        let start_ns = file.start_mono_ns().ok_or("The recording is empty.")?;
        let duration = file.duration_ns();
        let mut events = Vec::new();
        let mut safeguards = Vec::new();
        let mut gaps = Vec::new();
        let mut guard_marks = [None; TIMELINE_BINS];
        for (index, line) in entries.iter().enumerate() {
            match line.event {
                RecordingEvent::Frame { .. } | RecordingEvent::GpuObservations { .. } => continue,
                RecordingEvent::Safeguard { .. } => {
                    safeguards.push(index);
                    let position = line.at_mono_ns - start_ns;
                    let bin = (u128::from(position) * (TIMELINE_BINS - 1) as u128
                        / u128::from(duration.max(1))) as usize;
                    guard_marks[bin].get_or_insert(position);
                }
                RecordingEvent::Gap { .. } => gaps.push(index),
                RecordingEvent::Scanner { .. } | RecordingEvent::StressStatus { .. } => {}
            }
            events.push(index);
        }
        let stress_positions = file.stress_event_positions();
        let mut stress_marks = [None; TIMELINE_BINS];
        for &position in &stress_positions {
            let bin = (u128::from(position) * (TIMELINE_BINS - 1) as u128
                / u128::from(duration.max(1))) as usize;
            stress_marks[bin].get_or_insert(position);
        }
        Ok(Self {
            file,
            name: path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
            start_ns,
            events,
            safeguards,
            stress_positions,
            gaps,
            guard_marks,
            stress_marks,
            control: ReplayControl {
                position_ns: 0,
                paused: true,
            },
            last_tick: None,
            event_page: 0,
            stress_page: 0,
            reading_page: 0,
            obs_reading_pages: BTreeMap::new(),
            frame_position: None,
            frame: None,
            observations: None,
            stress_runs: Vec::new(),
        })
    }

    fn is_v2(&self) -> bool {
        self.file.version() >= RECORDING_VERSION_V2
    }

    fn source_time(&self) -> u64 {
        self.file
            .cursor_mono_ns(self.control.position_ns)
            .unwrap_or(self.start_ns)
    }

    fn jump(&mut self, position: u64) {
        self.control.position_ns = position.min(self.file.duration_ns());
        self.control.paused = true;
        self.last_tick = None;
        let elapsed_events = self
            .events
            .partition_point(|&i| self.file.entries()[i].at_mono_ns <= self.source_time());
        self.event_page = elapsed_events.saturating_sub(1) / PAGE_SIZE;
    }

    fn play(&mut self, now: Instant) {
        if self.control.position_ns == self.file.duration_ns() {
            self.jump(0);
        }
        if self.file.duration_ns() > 0 {
            self.control.paused = false;
            self.last_tick = Some(now);
        }
    }

    fn advance(&mut self, now: Instant) {
        let Some(last) = self.last_tick else { return };
        let ns = u64::try_from(now.saturating_duration_since(last).as_nanos()).unwrap_or(u64::MAX);
        let position = self.control.position_ns.saturating_add(ns);
        if position >= self.file.duration_ns() {
            self.jump(self.file.duration_ns());
        } else {
            self.control.position_ns = position;
            self.last_tick = Some(now);
        }
    }

    fn sync_frame(&mut self) {
        let position = self.control.position_ns;
        if self.frame_position != Some(position) {
            self.frame = self.file.frame_at(position);
            if self.is_v2() {
                self.observations = self.file.observations_at(position);
                self.stress_runs = self.file.stress_runs_at(position);
            } else {
                self.observations = None;
                self.stress_runs.clear();
            }
            self.frame_position = Some(position);
        }
    }

    fn timeline(&mut self, ui: &mut Ui) {
        let position = self.control.position_ns;
        let duration = self.file.duration_ns();
        ui.horizontal_wrapped(|ui| {
            let label = if self.control.paused { "Play" } else { "Pause" };
            if ui.add_enabled(duration > 0, Button::new(label)).clicked() {
                if self.control.paused {
                    self.play(Instant::now());
                } else {
                    self.jump(position);
                }
            }
            ui.monospace(format!(
                "{} / {}",
                seconds(self.control.position_ns),
                seconds(duration)
            ));
        });
        let label = ui.label("Position");
        let mut seek = self.control.position_ns;
        let slider_hint = if self.is_v2() {
            "Drag to pause and inspect. Marks show Safeguard+ and standalone stress events."
        } else {
            "Drag to pause and inspect. Marks show Safeguard+ events."
        };
        let response = ui
            .scope(|ui| {
                ui.spacing_mut().slider_width = ui.available_width().max(1.0);
                ui.add_enabled(
                    duration > 0,
                    Slider::new(&mut seek, 0..=duration)
                        .show_value(false)
                        .smart_aim(false),
                )
            })
            .inner
            .labelled_by(label.id)
            .on_hover_text(slider_hint);
        if response.changed() {
            self.jump(seek);
        }
        let rect = response.rect;
        let inset = (rect.height() / 2.0).min(rect.width() / 2.0);
        for &time in self.guard_marks.iter().flatten() {
            let fraction = time as f64 / duration.max(1) as f64;
            let x = egui::lerp(
                (rect.left() + inset)..=(rect.right() - inset),
                fraction as f32,
            );
            ui.painter().vline(
                x,
                rect.top()..=rect.top() + 4.0,
                (2.0, ui.visuals().warn_fg_color),
            );
        }
        if self.is_v2() {
            for &time in self.stress_marks.iter().flatten() {
                let fraction = time as f64 / duration.max(1) as f64;
                let x = egui::lerp(
                    (rect.left() + inset)..=(rect.right() - inset),
                    fraction as f32,
                );
                ui.painter().vline(
                    x,
                    rect.bottom() - 4.0..=rect.bottom(),
                    (2.0, ui.visuals().hyperlink_color),
                );
            }
        }
        if !self.safeguards.is_empty() || (self.is_v2() && !self.stress_positions.is_empty()) {
            let at = self.source_time();
            let entries = self.file.entries();
            let guard_previous = if self.safeguards.is_empty() {
                None
            } else {
                let before = self
                    .safeguards
                    .partition_point(|&i| entries[i].at_mono_ns < at);
                before
                    .checked_sub(1)
                    .map(|i| entries[self.safeguards[i]].at_mono_ns - self.start_ns)
            };
            let guard_next = if self.safeguards.is_empty() {
                None
            } else {
                let through = self
                    .safeguards
                    .partition_point(|&i| entries[i].at_mono_ns <= at);
                self.safeguards
                    .get(through)
                    .map(|&i| entries[i].at_mono_ns - self.start_ns)
            };
            let current_pos = self.control.position_ns;
            let stress_previous = if self.is_v2() && !self.stress_positions.is_empty() {
                let before = self.stress_positions.partition_point(|&p| p < current_pos);
                before.checked_sub(1).map(|i| self.stress_positions[i])
            } else {
                None
            };
            let stress_next = if self.is_v2() && !self.stress_positions.is_empty() {
                let through = self.stress_positions.partition_point(|&p| p <= current_pos);
                self.stress_positions.get(through).copied()
            } else {
                None
            };
            ui.horizontal_wrapped(|ui| {
                if !self.safeguards.is_empty() {
                    if ui
                        .add_enabled(guard_previous.is_some(), Button::new("Previous Safeguard+"))
                        .clicked()
                    {
                        if let Some(t) = guard_previous {
                            self.jump(t);
                        }
                    }
                    if ui
                        .add_enabled(guard_next.is_some(), Button::new("Next Safeguard+"))
                        .clicked()
                    {
                        if let Some(t) = guard_next {
                            self.jump(t);
                        }
                    }
                }
                if self.is_v2() && !self.stress_positions.is_empty() {
                    if ui
                        .add_enabled(
                            stress_previous.is_some(),
                            Button::new("Previous stress event"),
                        )
                        .clicked()
                    {
                        if let Some(t) = stress_previous {
                            self.jump(t);
                        }
                    }
                    if ui
                        .add_enabled(stress_next.is_some(), Button::new("Next stress event"))
                        .clicked()
                    {
                        if let Some(t) = stress_next {
                            self.jump(t);
                        }
                    }
                }
            });
        }
    }

    fn events(&mut self, ui: &mut Ui) {
        ui.strong("Events");
        if self.events.is_empty() {
            ui.weak(if self.is_v2() {
                "No protection, scanner, stress or gap events in this recording."
            } else {
                "No protection, scanner or gap events in this recording."
            });
            return;
        }
        let at = self.source_time();
        let entries = self.file.entries();
        let through = self
            .safeguards
            .partition_point(|&i| entries[i].at_mono_ns <= at);
        match through.checked_sub(1).map(|i| &entries[self.safeguards[i]]) {
            Some(line) => {
                ui.label(format!(
                    "Last protection at {} · {}",
                    seconds(line.at_mono_ns - self.start_ns),
                    event_text(&line.event)
                ));
            }
            None => {
                ui.weak("No protection event through this position.");
            }
        }
        let range = page(ui, "Events", &mut self.event_page, self.events.len());
        let mut seek = None;
        for &i in &self.events[range] {
            let line = &entries[i];
            let position = line.at_mono_ns - self.start_ns;
            let text = event_text(&line.event);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(line.at_mono_ns == at, seconds(position))
                    .on_hover_text(format!("Seek to source time {} ns", line.at_mono_ns))
                    .clicked()
                {
                    seek = Some(position);
                }
                if matches!(line.event, RecordingEvent::StressStatus { .. }) {
                    if ui
                        .selectable_label(line.at_mono_ns == at, text)
                        .on_hover_text(format!(
                            "Seek to stress event at source time {} ns",
                            line.at_mono_ns
                        ))
                        .clicked()
                    {
                        seek = Some(position);
                    }
                } else {
                    ui.label(text);
                }
                if line.at_mono_ns > at {
                    ui.weak("Upcoming");
                } else if line.at_mono_ns == at {
                    ui.strong("At cursor");
                }
            });
        }
        if let Some(position) = seek {
            self.jump(position);
            ui.ctx().request_repaint();
        }
    }

    fn stress_runs(&mut self, ui: &mut Ui) {
        self.sync_frame();
        ui.strong("Standalone stress runs at cursor");
        if self.stress_runs.is_empty() {
            ui.weak(if self.stress_positions.is_empty() {
                "No standalone stress runs in this recording."
            } else {
                "No standalone stress runs through this position."
            });
            return;
        }
        let range = page(
            ui,
            "Stress runs",
            &mut self.stress_page,
            self.stress_runs.len(),
        );
        let cursor_position = self.control.position_ns;
        let mut seek = None;
        for run in &self.stress_runs[range] {
            if let Some(position) = show_replayed_stress_run(ui, run, cursor_position) {
                seek = Some(position);
            }
        }
        if let Some(position) = seek {
            self.jump(position);
            ui.ctx().request_repaint();
        }
    }

    fn gpu_observations(&mut self, ui: &mut Ui) {
        self.sync_frame();
        ui.strong("GPU observations at cursor");
        let cursor_mono_ns = self.source_time();
        let Some(recorded) = self.observations.as_ref() else {
            let entries = self.file.entries();
            let through = self
                .gaps
                .partition_point(|&i| entries[i].at_mono_ns <= cursor_mono_ns);
            if let Some(i) = through.checked_sub(1) {
                let gap = &entries[self.gaps[i]];
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "GPU observations unavailable · {} at {}",
                        event_text(&gap.event),
                        seconds(gap.at_mono_ns - self.start_ns)
                    ),
                );
            } else {
                ui.weak("No GPU observations at this position.");
            }
            return;
        };
        let captured_pos = recorded.captured_at_mono_ns.saturating_sub(self.start_ns);
        let origin = if recorded.observations.simulated {
            "Synthetic readings"
        } else {
            "Hardware readings"
        };
        ui.small(format!(
            "{origin} · Captured at {} (source clock {} ns)",
            seconds(captured_pos),
            recorded.captured_at_mono_ns
        ));
        if recorded.observations.devices.is_empty() {
            ui.weak("The recording reported no GPUs at this position.");
            return;
        }
        for observation in &recorded.observations.devices {
            let page_index = self
                .obs_reading_pages
                .entry(observation.binding.clone())
                .or_insert(0);
            show_recorded_observation(
                ui,
                observation,
                recorded.observations.simulated,
                recorded.captured_at_mono_ns,
                cursor_mono_ns,
                page_index,
            );
        }
    }

    fn readings(&mut self, ui: &mut Ui) {
        self.sync_frame();
        ui.strong("Readings at cursor");
        ui.small(format!("Source clock {} ns", self.source_time()));
        let Some(frame) = self.frame.as_ref() else {
            let at = self.source_time();
            let entries = self.file.entries();
            let through = self.gaps.partition_point(|&i| entries[i].at_mono_ns <= at);
            if let Some(i) = through.checked_sub(1) {
                let gap = &entries[self.gaps[i]];
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "Readings unavailable · {} at {}",
                        event_text(&gap.event),
                        seconds(gap.at_mono_ns - self.start_ns)
                    ),
                );
            } else {
                ui.weak("No telemetry frame at this position.");
            }
            return;
        };
        ui.small(format!(
            "Frame {} · bus epoch {} · published {} ns",
            frame.frame_seq, frame.bus_epoch, frame.published_at_mono_ns
        ));
        if frame.samples.is_empty() {
            ui.weak("The frame contains no readings.");
        }
        let range = page(ui, "Readings", &mut self.reading_page, frame.samples.len());
        for sample in &frame.samples[range] {
            reading(ui, sample, !sample.stale);
        }
    }

    fn show(&mut self, ui: &mut Ui) {
        self.advance(Instant::now());
        ui.separator();
        ui.strong(&self.name);
        if self.is_v2() {
            ui.small("Version 2 recording · GPU observations and standalone stress included");
        } else {
            ui.small("Version 1 recording · standalone stress results unavailable");
        }
        self.timeline(ui);
        ui.separator();
        self.events(ui);
        if self.is_v2() {
            ui.separator();
            self.stress_runs(ui);
            ui.separator();
            self.gpu_observations(ui);
        }
        ui.separator();
        self.readings(ui);
        if !self.control.paused {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
    }
}

impl Replay {
    /// Local file opening works without a daemon client. One reader runs at a time.
    pub fn open_file(&mut self, path: PathBuf, ctx: &Context) {
        if path.as_os_str().is_empty() || path.as_os_str().len() > PATH_LIMIT {
            self.error = Some("Enter a recording path of 1–4096 bytes.".into());
            return;
        }
        self.path = path.to_string_lossy().into_owned();
        self.error = None;
        if self.loading.is_some() {
            self.next_file = Some(path);
        } else {
            self.start(path, ctx);
        }
    }

    fn start(&mut self, path: PathBuf, ctx: &Context) {
        let (tx, rx) = mpsc::sync_channel(1);
        let redraw = ctx.clone();
        let previous = self.playback.take();
        match std::thread::Builder::new()
            .name("isg-recording-reader".into())
            .spawn(move || {
                drop(previous);
                let _ = tx.send(Playback::open(&path));
                redraw.request_repaint();
            }) {
            Ok(_) => self.loading = Some(rx),
            Err(e) => self.error = Some(format!("Could not start the recording reader. {e}")),
        }
    }

    fn poll(&mut self, ctx: &Context) {
        let Some(loading) = &self.loading else { return };
        let result = match loading.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("The recording reader stopped.".into()),
        };
        self.loading = None;
        match result {
            Ok(playback) => self.playback = Some(playback),
            Err(message) => self.error = Some(message),
        }
        if let Some(path) = self.next_file.take() {
            self.error = None;
            self.start(path, ctx);
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        if ctx.current_pass_index() == 0 {
            let dropped = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
            if let Some(path) = dropped {
                self.open_file(path, &ctx);
            }
        }
        egui::ScrollArea::vertical()
            .id_salt("recording-page")
            .show(ui, |ui| {
                ui.heading("Offline replay");
                let label = ui.label("Recording file");
                let path = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.path)
                            .char_limit(PATH_LIMIT)
                            .desired_width(f32::INFINITY)
                            .hint_text("Local JSONL file"),
                    )
                    .labelled_by(label.id);
                let enter = path.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let mut open = false;
                ui.horizontal_wrapped(|ui| {
                    open = ui
                        .add_enabled(!self.path.is_empty(), Button::new("Open"))
                        .clicked();
                    if self.loading.is_some() {
                        ui.spinner();
                        ui.label("Reading recording…");
                    } else {
                        ui.weak("Or drop a recording here.");
                    }
                });
                if open || enter {
                    self.open_file(PathBuf::from(&self.path), &ctx);
                }
                if let Some(message) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
                if let Some(playback) = &mut self.playback {
                    playback.show(ui);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect};
    use isg_protocol::{
        BandwidthSample, GpuObservations, RecordedSample, RecordingLine, Sample, ScanLimits,
        ScanProgress, StreamKey, RECORDING_VERSION_V1,
    };
    use std::fs::File;
    use std::io::Write;

    const BASE: u64 = 8_000_000_000;
    const TRIP: u64 = 100_000_000;
    const GAP: u64 = 200_000_000;
    const END: u64 = 400_000_000;

    fn snapshot(position: u64, seq: u64, stale: bool) -> RecordingEvent {
        let sample = Sample {
            key: StreamKey {
                provider: "passive.psu".into(),
                device_id: "test-psu".into(),
                channel_id: "c1.pin1".into(),
                metric: "current".into(),
                unit: "A".into(),
            },
            bus_epoch: 3,
            provider_epoch: "test-epoch".into(),
            sample_seq: Some(seq),
            value: Some(0.0),
            collected_at_mono_ns: Some(BASE + position),
            time_basis: TimeBasis::SourceSample,
            last_attempt_mono_ns: Some(BASE + position),
            last_status: SampleStatus::Ok,
            ttl_ns: TRIP,
            stale,
        };
        RecordingEvent::Frame {
            bus_epoch: 3,
            frame_seq: seq,
            samples: vec![RecordedSample {
                sample,
                ttl_ms: 100,
            }],
        }
    }

    fn fixture(path: &Path) {
        let device: isg_protocol::PciBdf = "0000:02:00.0".parse().unwrap();
        let protection = |ceiling_mw| RecordingEvent::Safeguard {
            device: device.clone(),
            connector: "c1".into(),
            ceiling_mw,
        };
        let scan = RecordingEvent::Scanner {
            progress: Box::new(ScanProgress {
                device: device.clone(),
                job_id: Some(9),
                phase: ScanPhase::Aborted,
                limits: ScanLimits::default(),
                anchor: None,
                voltage_mv: None,
                frequency_mhz: None,
                quantum_mhz: None,
                anchors: Vec::new(),
                confidence_pct: None,
                restored: true,
                reason: None,
                curve: None,
            }),
        };
        let mut file = File::create(path).unwrap();
        for (position, event) in [
            (0, snapshot(0, 1, false)),
            (TRIP, protection(Some(140_000))),
            (GAP, RecordingEvent::Gap { dropped: 2 }),
            (GAP + 1, scan),
            (END, snapshot(END, 2, true)),
            (END, protection(None)),
        ] {
            serde_json::to_writer(
                &mut file,
                &RecordingLine {
                    version: RECORDING_VERSION_V1,
                    at_mono_ns: BASE + position,
                    event,
                },
            )
            .unwrap();
            file.write_all(b"\n").unwrap();
        }
    }

    fn write_recording(path: &Path, version: u32, rows: Vec<(u64, RecordingEvent)>) {
        let mut file = File::create(path).unwrap();
        for (position, event) in rows {
            serde_json::to_writer(
                &mut file,
                &RecordingLine {
                    version,
                    at_mono_ns: BASE + position,
                    event,
                },
            )
            .unwrap();
            file.write_all(b"\n").unwrap();
        }
    }

    fn nvidia_binding() -> GpuBinding {
        GpuBinding {
            bdf: "0000:02:00.0".parse().unwrap(),
            uuid: Some("GPU-replay-nv-01".into()),
            generation: 7,
            vendor: GpuVendor::Nvidia,
        }
    }

    fn amd_binding() -> GpuBinding {
        GpuBinding {
            bdf: "0000:7e:00.0".parse().unwrap(),
            uuid: None,
            generation: 12,
            vendor: GpuVendor::Amd,
        }
    }

    fn gpu_reading(
        provider: &str,
        device_id: &str,
        channel: &str,
        status: SampleStatus,
        time_basis: TimeBasis,
        collected_at_mono_ns: Option<u64>,
        value: Option<f64>,
    ) -> Reading {
        Reading {
            key: StreamKey {
                provider: provider.into(),
                device_id: device_id.into(),
                channel_id: channel.into(),
                metric: "power_draw".into(),
                unit: "W".into(),
            },
            bus_epoch: 1,
            provider_epoch: "epoch-a".into(),
            sample_seq: collected_at_mono_ns.map(|_| 1),
            value,
            collected_at_mono_ns,
            time_basis,
            status,
            ttl_ns: TRIP,
        }
    }

    fn wait_for_file(view: &mut Replay, ctx: &Context) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while view.loading.is_some() {
            assert!(Instant::now() < deadline, "recording worker timed out");
            view.poll(ctx);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn frame_sized(
        ctx: &Context,
        view: &mut Replay,
        events: Vec<Event>,
        size: egui::Vec2,
    ) -> FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| view.show(ui));
            },
        )
    }

    fn frame(ctx: &Context, view: &mut Replay, events: Vec<Event>) -> FullOutput {
        frame_sized(ctx, view, events, egui::vec2(900.0, 1000.0))
    }

    fn frame_tall(ctx: &Context, view: &mut Replay, events: Vec<Event>) -> FullOutput {
        frame_sized(ctx, view, events, egui::vec2(960.0, 3200.0))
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

    fn label(out: &FullOutput, name: &str) -> Option<Pos2> {
        out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == name => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
    }

    fn assert_rows(out: &FullOutput, expected: &[(&str, &str)]) {
        let texts = painted_texts(out);
        for &(name, value) in expected {
            assert!(
                texts.windows(2).any(|row| row == [name, value]),
                "missing row {name:?} / {value:?} in {texts:?}"
            );
        }
    }

    fn button(at: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    fn click_label_tall(ctx: &Context, view: &mut Replay, name: &str) {
        let _ = frame_tall(ctx, view, vec![]);
        let out = frame_tall(ctx, view, vec![]);
        let at = label(&out, name).unwrap_or_else(|| panic!("missing clickable label {name:?}"));
        frame_tall(ctx, view, vec![Event::PointerMoved(at), button(at, true)]);
        frame_tall(ctx, view, vec![button(at, false)]);
    }

    #[test]
    fn source_timestamps_ttl_gap_and_device_events_follow_backward_and_forward_seeks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("case.jsonl");
        fixture(&path);
        let mut playback = Playback::open(&path).unwrap();
        assert_eq!(playback.events, vec![1, 2, 3, 5]);
        assert_eq!(playback.safeguards, vec![1, 5]);
        assert_eq!(playback.guard_marks.iter().flatten().count(), 2);
        for (at, expected, stale) in [
            (TRIP - 1, BASE, false),
            (TRIP, BASE, true),
            (u64::MAX, BASE + END, true),
            (0, BASE, false),
        ] {
            playback.jump(at);
            playback.sync_frame();
            let sample = &playback.frame.as_ref().unwrap().samples[0];
            assert_eq!(sample.collected_at_mono_ns, Some(expected));
            assert_eq!(sample.stale, stale);
            assert_eq!(sample.value, Some(0.0));
        }
        playback.jump(GAP + 1);
        playback.sync_frame();
        assert!(playback.frame.is_none());
        assert_eq!(playback.source_time(), BASE + GAP + 1);
        let mut view = Replay {
            playback: Some(playback),
            ..Replay::default()
        };
        let ctx = Context::default();
        frame(&ctx, &mut view, vec![]);
        let out = frame(&ctx, &mut view, vec![]);
        assert!(label(
            &out,
            "Readings unavailable · Recording gap · 2 entries dropped at 0.200000000 s"
        )
        .is_some());
        assert!(label(&out, "Scanner · 0000:02:00.0 · aborted").is_some());
    }

    #[test]
    fn actual_local_open_exact_protection_jump_and_timeline_drag_work_offline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("power.jsonl");
        fixture(&path);
        let ctx = Context::default();
        let mut view = Replay::default();
        view.open_file(path, &ctx);
        wait_for_file(&mut view, &ctx);
        frame(&ctx, &mut view, vec![]);
        let out = frame(&ctx, &mut view, vec![]);
        assert!(label(&out, "No protection event through this position.").is_some());
        assert!(label(&out, "0 A").is_some());
        let next = label(&out, "Next Safeguard+").unwrap();
        frame(
            &ctx,
            &mut view,
            vec![Event::PointerMoved(next), button(next, true)],
        );
        frame(&ctx, &mut view, vec![button(next, false)]);
        assert_eq!(view.playback.as_ref().unwrap().control.position_ns, TRIP);
        let out = frame(&ctx, &mut view, vec![]);
        assert!(label(&out, "Last 0 A").is_some());
        assert!(label(&out, "Stale").is_some());
        assert!(label(
            &out,
            "Last protection at 0.100000000 s · Safeguard+ · 0000:02:00.0 / c1 · ceiling 140000 mW"
        )
        .is_some());
        let rail = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Rect(r)
                    if r.rect.width() > 500.0 && (1.0..=12.0).contains(&r.rect.height()) =>
                {
                    Some(r.rect)
                }
                _ => None,
            })
            .expect("visible horizontal slider rail");
        let knob = egui::pos2(egui::lerp(rail.x_range(), 0.25), rail.center().y);
        let right = egui::pos2(egui::lerp(rail.x_range(), 0.37), rail.center().y);
        frame(
            &ctx,
            &mut view,
            vec![Event::PointerMoved(knob), button(knob, true)],
        );
        frame(&ctx, &mut view, vec![Event::PointerMoved(right)]);
        frame(&ctx, &mut view, vec![button(right, false)]);
        let control = view.playback.as_ref().unwrap().control;
        assert!(
            (TRIP + 1..GAP).contains(&control.position_ns),
            "{control:?}"
        );
        assert!(control.paused);
    }

    #[test]
    fn worker_coalesces_opens_and_rejects_truncated_or_oversized_input() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.jsonl");
        let bad = dir.path().join("cut.jsonl");
        std::fs::write(&bad, b"{\"version\":1").unwrap();
        fixture(&good);
        let ctx = Context::default();
        let mut view = Replay::default();
        view.open_file(bad.clone(), &ctx);
        view.open_file(good.clone(), &ctx);
        wait_for_file(&mut view, &ctx);
        assert_eq!(view.playback.as_ref().unwrap().name, "good.jsonl");
        assert!(view.error.is_none());
        view.open_file(bad, &ctx);
        wait_for_file(&mut view, &ctx);
        assert!(view.playback.is_none());
        assert!(view.error.is_some());
        view.open_file(PathBuf::from("x".repeat(PATH_LIMIT + 1)), &ctx);
        assert!(view.loading.is_none());
        assert!(view.error.as_deref().unwrap().contains("4096"));
    }

    #[test]
    fn playback_clock_stops_at_end_and_can_restart_from_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clock.jsonl");
        fixture(&path);
        let mut p = Playback::open(&path).unwrap();
        let now = Instant::now();
        p.play(now);
        p.advance(now + Duration::from_nanos(TRIP));
        assert_eq!(p.control.position_ns, TRIP);
        assert!(!p.control.paused);
        p.jump(1);
        p.advance(now + Duration::from_secs(2));
        assert_eq!(p.control.position_ns, 1);
        p.play(now);
        p.advance(now + Duration::from_secs(10));
        assert_eq!(p.control.position_ns, END);
        assert!(p.control.paused);
        p.play(now);
        assert_eq!(p.control.position_ns, 0);
        assert!(!p.control.paused);
    }

    #[test]
    fn v1_recording_paints_v1_banner_and_omits_v2_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy-v1.jsonl");
        fixture(&path);
        let ctx = Context::default();
        let mut view = Replay::default();
        view.open_file(path, &ctx);
        wait_for_file(&mut view, &ctx);
        assert_eq!(
            view.playback.as_ref().unwrap().file.version(),
            RECORDING_VERSION_V1
        );
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert!(
            texts.contains(&"Version 1 recording · standalone stress results unavailable"),
            "v1 banner missing from {texts:?}"
        );
        for forbidden in [
            "Version 2 recording · GPU observations and standalone stress included",
            "Standalone stress runs at cursor",
            "GPU observations at cursor",
            "Previous stress event",
            "Next stress event",
        ] {
            assert!(
                !texts.contains(&forbidden),
                "unexpected v2 text {forbidden:?} in v1 replay"
            );
        }
    }

    #[test]
    fn v2_offline_replay_renders_multi_vendor_observations_statuses_staleness_and_gap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("observations-v2.jsonl");
        let nv = nvidia_binding();
        let amd = amd_binding();
        let initial_obs = GpuObservations {
            simulated: false,
            devices: vec![
                GpuObservation {
                    binding: nv.clone(),
                    provider: "nvml".into(),
                    readings: vec![
                        gpu_reading(
                            "nvml",
                            nv.bdf.as_str(),
                            "rail0",
                            SampleStatus::Ok,
                            TimeBasis::DirectRead,
                            Some(BASE),
                            Some(0.0),
                        ),
                        gpu_reading(
                            "nvml",
                            nv.bdf.as_str(),
                            "rail1",
                            SampleStatus::Unavailable,
                            TimeBasis::DirectRead,
                            None,
                            None,
                        ),
                        gpu_reading(
                            "nvml",
                            nv.bdf.as_str(),
                            "rail2",
                            SampleStatus::Unsupported,
                            TimeBasis::DirectRead,
                            None,
                            None,
                        ),
                    ],
                },
                GpuObservation {
                    binding: amd.clone(),
                    provider: "amdgpu-sysfs".into(),
                    readings: vec![
                        gpu_reading(
                            "amdgpu-sysfs",
                            amd.bdf.as_str(),
                            "rail3",
                            SampleStatus::Pending,
                            TimeBasis::SourceSample,
                            Some(BASE),
                            Some(15.0),
                        ),
                        gpu_reading(
                            "amdgpu-sysfs",
                            amd.bdf.as_str(),
                            "rail4",
                            SampleStatus::Timeout,
                            TimeBasis::SourceSample,
                            Some(BASE),
                            Some(22.0),
                        ),
                        gpu_reading(
                            "amdgpu-sysfs",
                            amd.bdf.as_str(),
                            "rail5",
                            SampleStatus::PermissionDenied,
                            TimeBasis::SourceSample,
                            None,
                            None,
                        ),
                        gpu_reading(
                            "amdgpu-sysfs",
                            amd.bdf.as_str(),
                            "rail6",
                            SampleStatus::UnknownTime,
                            TimeBasis::Unknown,
                            None,
                            None,
                        ),
                    ],
                },
            ],
        };
        let recovered_obs = GpuObservations {
            simulated: false,
            devices: vec![GpuObservation {
                binding: nv.clone(),
                provider: "nvml".into(),
                readings: vec![gpu_reading(
                    "nvml",
                    nv.bdf.as_str(),
                    "rail0",
                    SampleStatus::Ok,
                    TimeBasis::DirectRead,
                    Some(BASE + END),
                    Some(0.0),
                )],
            }],
        };
        write_recording(
            &path,
            RECORDING_VERSION_V2,
            vec![
                (
                    0,
                    RecordingEvent::GpuObservations {
                        observations: Box::new(initial_obs),
                    },
                ),
                (
                    TRIP,
                    RecordingEvent::Safeguard {
                        device: nv.bdf.clone(),
                        connector: "c1".into(),
                        ceiling_mw: Some(250_000),
                    },
                ),
                (GAP, RecordingEvent::Gap { dropped: 3 }),
                (
                    END,
                    RecordingEvent::GpuObservations {
                        observations: Box::new(recovered_obs),
                    },
                ),
            ],
        );

        let ctx = Context::default();
        let mut view = Replay::default();
        // Exercise the exact offline `--replay <path>` open_file startup path without a daemon.
        view.open_file(path.clone(), &ctx);
        wait_for_file(&mut view, &ctx);
        assert!(view.error.is_none());
        assert_eq!(view.path, path.to_string_lossy().as_ref());
        assert_eq!(
            view.playback.as_ref().unwrap().file.version(),
            RECORDING_VERSION_V2
        );
        // Periodic GpuObservations snapshots stay out of the sparse Events list.
        assert_eq!(view.playback.as_ref().unwrap().events, vec![1, 2]);

        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        for expected in [
            "Version 2 recording · GPU observations and standalone stress included",
            "GPU observations at cursor",
            "Hardware readings · Captured at 0.000000000 s (source clock 8000000000 ns)",
            "NVIDIA · 0000:02:00.0",
            "Generation 7 · UUID GPU-replay-nv-01 · Provider nvml",
            "AMD · 0000:7e:00.0",
            "Generation 12 · UUID unavailable · Provider amdgpu-sysfs",
            "0 W",
            "No value (W)",
            "Last reported 15 W",
            "Last reported 22 W",
            "OK",
            "Pending",
            "Timeout",
            "Unavailable",
            "Unsupported",
            "Permission denied",
            "Unknown collection time",
            "Time basis unknown · Collected unknown · Age unknown · TTL 100000000 ns",
        ] {
            assert!(
                texts.contains(&expected),
                "missing {expected:?} in {texts:?}"
            );
        }
        assert!(!texts.contains(&"Version 1 recording · standalone stress results unavailable"));
        assert!(!texts.contains(&"Stale"));

        // Seek to TTL boundary: timed readings become Stale and preserve Last reported 0 W.
        view.playback.as_mut().unwrap().jump(TRIP);
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.contains(&"Stale"));
        assert!(texts.contains(&"Last reported 0 W"));
        assert!(!texts.contains(&"0 W"));
        assert!(texts.contains(
            &"Direct read · Collected 8000000000 ns · Age ≥ 100000000 ns · TTL 100000000 ns"
        ));
        assert!(texts
            .contains(&"Time basis unknown · Collected unknown · Age unknown · TTL 100000000 ns"));

        // Seek to Gap: GPU observations are invalidated until the next post-gap snapshot.
        view.playback.as_mut().unwrap().jump(GAP);
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.contains(
            &"GPU observations unavailable · Recording gap · 3 entries dropped at 0.200000000 s"
        ));
        assert!(!texts.contains(&"NVIDIA · 0000:02:00.0"));

        // Seek past Gap to post-gap snapshot: fresh observations return.
        view.playback.as_mut().unwrap().jump(END);
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.contains(&"NVIDIA · 0000:02:00.0"));
        assert!(texts.contains(&"0 W"));
        assert!(texts.contains(&"OK"));
        assert!(!texts.contains(&"Stale"));
    }

    #[test]
    fn v2_simulated_observations_age_by_capture_elapsed_across_clock_domains() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sim-obs-v2.jsonl");
        let nv = nvidia_binding();
        let amd = amd_binding();
        let sim_obs = GpuObservations {
            simulated: true,
            devices: vec![
                GpuObservation {
                    binding: nv.clone(),
                    provider: "sim.nvml".into(),
                    readings: vec![gpu_reading(
                        "sim.nvml",
                        nv.bdf.as_str(),
                        "power",
                        SampleStatus::Ok,
                        TimeBasis::SourceSample,
                        Some(BASE),
                        Some(0.0),
                    )],
                },
                GpuObservation {
                    binding: amd.clone(),
                    provider: "sim-amdgpu".into(),
                    readings: vec![gpu_reading(
                        "sim-amdgpu",
                        amd.bdf.as_str(),
                        "power",
                        SampleStatus::Ok,
                        TimeBasis::SourceSample,
                        // Simulate CLOCK_BOOTTIME domain independent of virtual recording clock.
                        Some(900_000_000_000),
                        Some(0.0),
                    )],
                },
            ],
        };
        write_recording(
            &path,
            RECORDING_VERSION_V2,
            vec![
                (
                    0,
                    RecordingEvent::GpuObservations {
                        observations: Box::new(sim_obs),
                    },
                ),
                (
                    TRIP,
                    RecordingEvent::Safeguard {
                        device: nv.bdf,
                        connector: "c1".into(),
                        ceiling_mw: None,
                    },
                ),
            ],
        );

        let ctx = Context::default();
        let mut view = Replay::default();
        view.open_file(path, &ctx);
        wait_for_file(&mut view, &ctx);

        view.playback.as_mut().unwrap().jump(TRIP - 1);
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.contains(
            &"Synthetic readings · Captured at 0.000000000 s (source clock 8000000000 ns)"
        ));
        assert_eq!(texts.iter().filter(|&&t| t == "0 W").count(), 2);
        assert!(!texts.contains(&"Stale"));

        view.playback.as_mut().unwrap().jump(TRIP);
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert_eq!(texts.iter().filter(|&&t| t == "Stale").count(), 2);
        assert_eq!(
            texts.iter().filter(|&&t| t == "Last reported 0 W").count(),
            2
        );
    }

    #[test]
    fn v2_standalone_stress_runs_bandwidth_units_verdicts_gap_after_and_click_to_seek() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stress-v2.jsonl");
        let nv = nvidia_binding();
        let amd = amd_binding();

        let vram_sample = BandwidthSample {
            bytes: 1024 * 8,
            elapsed_ns: 1_000,
            time_basis: BandwidthTimeBasis::DeviceTimestamp,
        };
        let vram_rate = vram_sample.rate(StressWorkload::Vram).unwrap();
        let vram_done = StressStatus {
            run_id: u64::MAX,
            binding: nv,
            simulated: false,
            workload: StressWorkload::Vram,
            expected_min_work: 1024,
            completed_work: 1024,
            data_errors: 0,
            termination_reason: Some(TerminationReason::Completed),
            vram_gib_s: Some(vram_rate),
            interconnect_gb_s: None,
            backend: Some(ComputeBackend::VulkanHardware),
            measurement: Some(vram_sample),
        };

        let ic_running = StressStatus {
            run_id: 42,
            binding: amd.clone(),
            simulated: false,
            workload: StressWorkload::Interconnect,
            expected_min_work: 256,
            completed_work: 64,
            data_errors: 1,
            termination_reason: None,
            vram_gib_s: None,
            interconnect_gb_s: None,
            backend: Some(ComputeBackend::VulkanSoftware),
            measurement: None,
        };

        let ic_sample = BandwidthSample {
            bytes: 128 * 8,
            elapsed_ns: 500,
            time_basis: BandwidthTimeBasis::HostRoundTrip,
        };
        let ic_rate = ic_sample.rate(StressWorkload::Interconnect).unwrap();
        let ic_cancelled = StressStatus {
            run_id: 42,
            binding: amd.clone(),
            simulated: false,
            workload: StressWorkload::Interconnect,
            expected_min_work: 256,
            completed_work: 128,
            data_errors: 1,
            termination_reason: Some(TerminationReason::Cancelled),
            vram_gib_s: None,
            interconnect_gb_s: Some(ic_rate),
            backend: Some(ComputeBackend::VulkanSoftware),
            measurement: Some(ic_sample),
        };

        let sim_insufficient = StressStatus {
            run_id: 99,
            binding: amd,
            simulated: true,
            workload: StressWorkload::Vram,
            expected_min_work: 64,
            completed_work: 0,
            data_errors: 0,
            termination_reason: Some(TerminationReason::Completed),
            vram_gib_s: None,
            interconnect_gb_s: None,
            backend: Some(ComputeBackend::Simulator),
            measurement: None,
        };

        const T_VRAM: u64 = 50_000_000;
        const T_IC_RUN: u64 = 100_000_000;
        const T_GAP: u64 = 200_000_000;
        const T_IC_CANCEL: u64 = 300_000_000;
        const T_SIM_DONE: u64 = 400_000_000;

        write_recording(
            &path,
            RECORDING_VERSION_V2,
            vec![
                (0, snapshot(0, 1, false)),
                (
                    T_VRAM,
                    RecordingEvent::StressStatus {
                        status: Box::new(vram_done),
                    },
                ),
                (
                    T_IC_RUN,
                    RecordingEvent::StressStatus {
                        status: Box::new(ic_running),
                    },
                ),
                (T_GAP, RecordingEvent::Gap { dropped: 4 }),
                (
                    T_IC_CANCEL,
                    RecordingEvent::StressStatus {
                        status: Box::new(ic_cancelled),
                    },
                ),
                (
                    T_SIM_DONE,
                    RecordingEvent::StressStatus {
                        status: Box::new(sim_insufficient),
                    },
                ),
            ],
        );

        let ctx = Context::default();
        let mut view = Replay::default();
        view.open_file(path, &ctx);
        wait_for_file(&mut view, &ctx);
        assert!(view.error.is_none());

        // At t = 0: no stress runs through cursor yet, but stress events are clickable in Events.
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.contains(&"Standalone stress runs at cursor"));
        assert!(texts.contains(&"No standalone stress runs through this position."));

        let vram_event = format!(
            "Stress · run {} · 0000:02:00.0 · VRAM · Completed · Passed",
            u64::MAX
        );
        click_label_tall(&ctx, &mut view, &vram_event);
        assert_eq!(view.playback.as_ref().unwrap().control.position_ns, T_VRAM);
        assert!(view.playback.as_ref().unwrap().control.paused);

        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        let vram_rate_text = vram_rate.to_string();
        let vram_heading = format!("Run {} · 0000:02:00.0 · VRAM", u64::MAX);
        assert!(texts.contains(&vram_heading.as_str()));
        assert_rows(
            &out,
            &[
                ("Verified u32 values", "1024 / 1024"),
                ("Data errors", "0"),
                ("VRAM bandwidth (GiB/s)", &vram_rate_text),
                ("Execution backend", "Vulkan hardware"),
                ("Measurement", "8192 bytes / 1000 ns · device timestamps"),
            ],
        );
        assert!(texts.contains(&"Completed · Passed"));
        assert!(!texts.contains(&"Interconnect bandwidth (GB/s)"));
        assert_eq!(
            texts
                .iter()
                .filter(|&&t| t.contains(" bandwidth ("))
                .count(),
            1
        );
        assert!(!texts.contains(
            &"Recording gap occurred after this status · later progress or final verdict may be missing"
        ));

        // Next stress event button advances to the running AMD interconnect job.
        click_label_tall(&ctx, &mut view, "Next stress event");
        assert_eq!(
            view.playback.as_ref().unwrap().control.position_ns,
            T_IC_RUN
        );
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.contains(&"Run 42 · 0000:7e:00.0 · Interconnect"));
        assert_rows(
            &out,
            &[
                ("Verified u32 values", "64 / 256"),
                ("Data errors", "1"),
                ("Interconnect bandwidth (GB/s)", "Unavailable"),
                ("Execution backend", "Software Vulkan"),
            ],
        );
        assert!(texts.contains(&"In progress at cursor"));
        assert!(!texts.contains(&"Cancelled · Did not pass"));
        assert!(!texts.contains(
            &"Recording gap occurred after this status · later progress or final verdict may be missing"
        ));

        // At Gap: non-terminal run 42 flags gap_after, while terminal run u64::MAX does not.
        view.playback.as_mut().unwrap().jump(T_GAP);
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.contains(&"Completed · Passed"));
        assert_eq!(
            texts
                .iter()
                .filter(|&&t| {
                    t == "Recording gap occurred after this status · later progress or final verdict may be missing"
                })
                .count(),
            1
        );

        // Click-to-seek on the cancelled interconnect stress event clears gap_after and shows GB/s.
        click_label_tall(
            &ctx,
            &mut view,
            "Stress · run 42 · 0000:7e:00.0 · Interconnect · Cancelled · Did not pass",
        );
        assert_eq!(
            view.playback.as_ref().unwrap().control.position_ns,
            T_IC_CANCEL
        );
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        let ic_rate_text = ic_rate.to_string();
        assert_rows(
            &out,
            &[
                ("Verified u32 values", "128 / 256"),
                ("Data errors", "1"),
                ("Interconnect bandwidth (GB/s)", &ic_rate_text),
                ("Execution backend", "Software Vulkan"),
                ("Measurement", "1024 bytes / 500 ns · host round trip"),
            ],
        );
        assert_eq!(
            texts
                .iter()
                .filter(|&&t| t == "VRAM bandwidth (GiB/s)")
                .count(),
            1
        );
        assert_eq!(
            texts
                .iter()
                .filter(|&&t| t == "Interconnect bandwidth (GB/s)")
                .count(),
            1
        );
        assert!(texts.contains(&"Cancelled · Did not pass"));
        assert!(!texts.contains(
            &"Recording gap occurred after this status · later progress or final verdict may be missing"
        ));

        // Next stress event advances to the simulated 0 / 64 completed run (Did not pass).
        click_label_tall(&ctx, &mut view, "Next stress event");
        assert_eq!(
            view.playback.as_ref().unwrap().control.position_ns,
            T_SIM_DONE
        );
        frame_tall(&ctx, &mut view, vec![]);
        let out = frame_tall(&ctx, &mut view, vec![]);
        let texts = painted_texts(&out);
        assert!(texts.contains(&"Run 99 · 0000:7e:00.0 · VRAM"));
        assert_rows(
            &out,
            &[
                ("Verified u32 values", "0 / 64"),
                ("VRAM bandwidth (GiB/s)", "Unavailable"),
                ("Execution backend", "Simulator"),
            ],
        );
        assert!(texts.contains(&"Completed · Did not pass"));

        // Previous stress event jumps cleanly back to the cancelled run.
        click_label_tall(&ctx, &mut view, "Previous stress event");
        assert_eq!(
            view.playback.as_ref().unwrap().control.position_ns,
            T_IC_CANCEL
        );
    }
}
