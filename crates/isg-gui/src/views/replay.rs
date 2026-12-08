use super::plugins::{page, reading, PAGE_SIZE};
use egui::{Button, Context, Slider, Ui};
use isg_protocol::{RecordingEvent, ReplayControl, ScanPhase, TelemetryFrame};
use isg_telemetry_bus::Replay as Recording;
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
    gaps: Vec<usize>,
    guard_marks: [Option<u64>; TIMELINE_BINS],
    control: ReplayControl,
    last_tick: Option<Instant>,
    event_page: usize,
    reading_page: usize,
    frame_position: Option<u64>,
    frame: Option<TelemetryFrame>,
}

fn seconds(ns: u64) -> String {
    format!("{}.{:09} s", ns / 1_000_000_000, ns % 1_000_000_000)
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
    }
}

impl Playback {
    /// Parsing and indexing run on the file worker. Only page-sized slices are rendered.
    fn open(path: &Path) -> Result<Self, String> {
        let file = Recording::open(path).map_err(|e| e.to_string())?;
        let entries = file.entries();
        let start_ns = entries.first().ok_or("The recording is empty.")?.at_mono_ns;
        let duration = file.duration_ns();
        let mut events = Vec::new();
        let mut safeguards = Vec::new();
        let mut gaps = Vec::new();
        let mut guard_marks = [None; TIMELINE_BINS];
        for (index, line) in entries.iter().enumerate() {
            match line.event {
                RecordingEvent::Frame { .. } => continue,
                RecordingEvent::Safeguard { .. } => {
                    safeguards.push(index);
                    let position = line.at_mono_ns - start_ns;
                    let bin = (u128::from(position) * (TIMELINE_BINS - 1) as u128
                        / u128::from(duration.max(1))) as usize;
                    guard_marks[bin].get_or_insert(position);
                }
                RecordingEvent::Gap { .. } => gaps.push(index),
                RecordingEvent::Scanner { .. } => {}
            }
            events.push(index);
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
            gaps,
            guard_marks,
            control: ReplayControl {
                position_ns: 0,
                paused: true,
            },
            last_tick: None,
            event_page: 0,
            reading_page: 0,
            frame_position: None,
            frame: None,
        })
    }

    fn source_time(&self) -> u64 {
        self.start_ns + self.control.position_ns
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
            .on_hover_text("Drag to pause and inspect. Marks show Safeguard+ events.");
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
        if !self.safeguards.is_empty() {
            let at = self.source_time();
            let entries = self.file.entries();
            let before = self
                .safeguards
                .partition_point(|&i| entries[i].at_mono_ns < at);
            let through = self
                .safeguards
                .partition_point(|&i| entries[i].at_mono_ns <= at);
            let previous = before
                .checked_sub(1)
                .map(|i| entries[self.safeguards[i]].at_mono_ns - self.start_ns);
            let next = self
                .safeguards
                .get(through)
                .map(|&i| entries[i].at_mono_ns - self.start_ns);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(previous.is_some(), Button::new("Previous Safeguard+"))
                    .clicked()
                {
                    if let Some(t) = previous {
                        self.jump(t);
                    }
                }
                if ui
                    .add_enabled(next.is_some(), Button::new("Next Safeguard+"))
                    .clicked()
                {
                    if let Some(t) = next {
                        self.jump(t);
                    }
                }
            });
        }
    }

    fn events(&mut self, ui: &mut Ui) {
        ui.strong("Events");
        if self.events.is_empty() {
            ui.weak("No protection, scanner or gap events in this recording.");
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
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(line.at_mono_ns == at, seconds(position))
                    .on_hover_text(format!("Seek to source time {} ns", line.at_mono_ns))
                    .clicked()
                {
                    seek = Some(position);
                }
                ui.label(event_text(&line.event));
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
        ui.small("Version 1 recording · standalone stress results unavailable");
        self.timeline(ui);
        ui.separator();
        self.events(ui);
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
        RecordedSample, RecordingLine, Sample, SampleStatus, ScanLimits, ScanProgress, StreamKey,
        TimeBasis,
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
                    version: 1,
                    at_mono_ns: BASE + position,
                    event,
                },
            )
            .unwrap();
            file.write_all(b"\n").unwrap();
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

    fn frame(ctx: &Context, view: &mut Replay, events: Vec<Event>) -> FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 1000.0))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| view.show(ui));
            },
        )
    }

    fn label(out: &FullOutput, name: &str) -> Option<Pos2> {
        out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == name => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
    }

    fn button(at: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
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
}
