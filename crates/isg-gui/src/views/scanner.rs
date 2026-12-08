use super::vf_curve::VfEditor;
use crate::state::{DraftKey, Store};
use egui::{Button, Color32, DragValue, Grid, ProgressBar, ScrollArea, Ui};
use egui_plot::{Legend, Line, LineStyle, Plot, Points};
use isg_protocol::{
    RpcError, SampleStatus, ScanJobParams, ScanLimits, ScanPhase, ScanProgress, ScanStartParams,
    VfCurve,
};
use isg_vf_engine::{validate, MAX_POINTS};
use serde_json::json;
use std::collections::VecDeque;

const START: &str = "scan-start";
const CANCEL: &str = "scan-cancel";
const ANCHORS: usize = 4;
const HISTORY_LIMIT: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Readback {
    anchor: u8,
    voltage_mv: u32,
    frequency_mhz: i32,
}

struct Comparison {
    key: DraftKey,
    selection: u64,
    job: u64,
    editor: VfCurve,
    candidate: VfCurve,
}

#[derive(Default)]
pub struct ScannerView {
    scope: Option<(u64, DraftKey)>,
    job: Option<u64>,
    limits: ScanLimits,
    // Samples come from daemon progress changes. A GUI repaint contributes no observations.
    history: VecDeque<(u64, Readback)>,
    observation: u64,
    comparison: Option<Comparison>,
    cancel_for: Option<u64>,
    feedback: Option<String>,
}

#[derive(Clone, Copy, Default)]
enum Action {
    #[default]
    None,
    Start,
    Cancel(u64),
    Compare,
    Confirm,
    Close,
}

fn probing(phase: ScanPhase) -> bool {
    matches!(
        phase,
        ScanPhase::MeasureQuantum | ScanPhase::Probe | ScanPhase::Stress
    )
}

fn phase_label(phase: ScanPhase) -> &'static str {
    match phase {
        ScanPhase::Idle => "Idle",
        ScanPhase::MeasureQuantum => "Measuring frequency quantum",
        ScanPhase::Probe => "Probing voltage anchors",
        ScanPhase::Stress => "Validating the candidate under load",
        ScanPhase::Restoring => "Restoring baseline",
        ScanPhase::Completed => "Completed",
        ScanPhase::Cancelled => "Cancelled",
        ScanPhase::Aborted => "Aborted",
        ScanPhase::RestoreFailed => "Baseline restoration failed",
    }
}

fn error_text(operation: &str, error: &RpcError) -> String {
    let state = match error.code {
        -32601 | -32004 => "unsupported",
        _ => "unavailable",
    };
    format!("{operation} {state} · {}", error.message)
}

fn selected_progress(store: &Store) -> Option<&ScanProgress> {
    store.scan.as_ref().filter(|p| {
        store.connected && store.scan_error.is_none() && store.selected.as_ref() == Some(&p.device)
    })
}

pub(super) fn candidate(p: &ScanProgress) -> Result<&VfCurve, &'static str> {
    if p.phase != ScanPhase::Completed || !p.restored || p.job_id.is_none() {
        return Err("A completed job and verified baseline restoration are required.");
    }
    let curve = p
        .curve
        .as_ref()
        .ok_or("The daemon did not return a candidate curve.")?;
    if curve.points.len() != MAX_POINTS {
        return Err("The V/F editor requires a 256-point candidate.");
    }
    let clock = 0.0..=f64::from(i32::MAX);
    if validate(curve).is_err()
        || curve.points.windows(2).any(|pair| pair[0].mv >= pair[1].mv)
        || curve.points.iter().any(|node| {
            !(0.0 < node.mv && node.mv <= f64::from(u32::MAX))
                || !clock.contains(&node.base_mhz)
                || !clock.contains(&(node.base_mhz + node.offset_mhz))
        })
    {
        return Err("The candidate contains invalid nodes or a lock outside the curve.");
    }
    Ok(curve)
}

fn measured(value: Option<impl std::fmt::Display>, unit: &str) -> String {
    value.map_or_else(|| "Unknown".into(), |v| format!("{v} {unit}"))
}

fn telemetry_value(
    store: &Store,
    provider: &str,
    channel: &str,
    metric: &str,
    unit: &str,
) -> String {
    let reading = store.selected_caps().and_then(|caps| {
        store.telemetry.as_ref()?.samples.iter().find(|s| {
            s.key.device_id == caps.identity.uuid
                && s.key.provider == provider
                && s.key.channel_id == channel
                && s.key.metric == metric
                && s.key.unit == unit
        })
    });
    match reading {
        Some(s) if store.sample_is_fresh(s) => measured(s.value, unit),
        Some(s) if s.last_status == SampleStatus::Unsupported => "Unsupported".into(),
        Some(s) if s.last_status == SampleStatus::PermissionDenied => "Permission denied".into(),
        Some(s) if s.stale && s.value.is_some() => "Stale".into(),
        Some(s)
            if s.collected_at_mono_ns
                .zip(store.server_now_ns())
                .and_then(|(collected, now)| now.checked_sub(collected))
                .is_some_and(|age| age >= s.ttl_ns) =>
        {
            "Stale".into()
        }
        _ => "Unknown".into(),
    }
}

fn anchor_colors(dark: bool) -> [Color32; ANCHORS] {
    let rgb = Color32::from_rgb;
    if dark {
        [
            rgb(99, 217, 207),
            rgb(255, 183, 103),
            rgb(139, 188, 255),
            rgb(227, 167, 235),
        ]
    } else {
        [
            rgb(0, 109, 109),
            rgb(158, 73, 13),
            rgb(45, 88, 163),
            rgb(132, 61, 142),
        ]
    }
}

fn plot<'a>(name: &'a str, x: &'a str, y: &'a str) -> Plot<'a> {
    Plot::new(name)
        .height(175.0)
        .allow_scroll(false)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_boxed_zoom(false)
        .x_axis_label(x)
        .y_axis_label(y)
}

fn limit_input(ui: &mut Ui, label: &str, raw: &mut u32, divisor: f64, suffix: &str) {
    let label = ui.label(label);
    let mut display_value = f64::from(*raw) / divisor;
    let response = ui
        .add(
            DragValue::new(&mut display_value)
                .range((1.0 / divisor)..=(f64::from(u32::MAX) / divisor))
                .max_decimals(if divisor == 1.0 { 0 } else { 3 })
                .speed(1.0)
                .suffix(suffix),
        )
        .labelled_by(label.id);
    if response.changed() {
        *raw = (display_value * divisor).round() as u32;
    }
}

fn limits_summary(ui: &mut Ui, limits: ScanLimits) {
    ui.label(format!(
        "Abort at or above {} °C  ·  {} W  ·  {} mV",
        f64::from(limits.max_temp_mc) / 1000.0,
        f64::from(limits.max_power_mw) / 1000.0,
        limits.max_voltage_mv,
    ));
}

impl ScannerView {
    fn observe(&mut self, p: &ScanProgress) {
        if self.job != p.job_id {
            self.job = p.job_id;
            self.history.clear();
            self.observation = 0;
            self.comparison = None;
        }
        if p.phase != ScanPhase::Probe || p.job_id.is_none() {
            return;
        }
        let (Some(anchor), Some(voltage_mv), Some(frequency_mhz)) =
            (p.anchor, p.voltage_mv, p.frequency_mhz)
        else {
            return;
        };
        let sample = Readback {
            anchor,
            voltage_mv,
            frequency_mhz,
        };
        if usize::from(anchor) >= ANCHORS
            || self.history.back().is_some_and(|(_, last)| *last == sample)
        {
            return;
        }
        self.observation = self.observation.saturating_add(1);
        if self.history.len() == HISTORY_LIMIT {
            self.history.pop_front();
        }
        self.history.push_back((self.observation, sample));
    }

    fn receive(&mut self, store: &mut Store, key: &DraftKey) {
        for method in [START, CANCEL] {
            let Some(reply) = store.take_reply(method) else {
                continue;
            };
            let expected_job = if method == CANCEL {
                self.cancel_for.take()
            } else {
                None
            };
            if let Some(err) = reply
                .get("error")
                .and_then(|e| serde_json::from_value::<RpcError>(e.clone()).ok())
            {
                self.feedback = Some(error_text(method, &err));
                continue;
            }
            let valid = serde_json::from_value::<ScanProgress>(reply).is_ok_and(|p| {
                p.device == key.bdf
                    && p.job_id.is_some()
                    && (method != CANCEL || p.job_id == expected_job)
            });
            self.feedback = (!valid)
                .then(|| format!("Unexpected {method} reply. Check the current job status."));
        }
    }

    fn begin_comparison(&mut self, store: &mut Store, editor: &mut VfEditor, key: &DraftKey) {
        let Some(p) = selected_progress(store) else {
            return;
        };
        let (Some(job), Ok(curve)) = (p.job_id, candidate(p)) else {
            return;
        };
        let candidate = curve.clone();
        let selection = store.selection_epoch();
        if let Some(current) = editor.scanner_draft(store) {
            self.comparison = Some(Comparison {
                key: key.clone(),
                selection,
                job,
                editor: current.clone(),
                candidate,
            });
            self.feedback = None;
        }
    }

    fn confirm(&mut self, store: &mut Store, editor: &mut VfEditor) -> bool {
        let Some(preview) = self.comparison.take() else {
            return false;
        };
        let current = store.draft_key().as_ref() == Some(&preview.key)
            && store.selection_epoch() == preview.selection
            && selected_progress(store).is_some_and(|p| {
                p.job_id == Some(preview.job) && candidate(p).ok() == Some(&preview.candidate)
            });
        if !current || editor.scanner_draft(store) != Some(&preview.editor) {
            self.feedback = Some(
                "The device, scan result, or editor draft changed. Open a new comparison.".into(),
            );
            return false;
        }
        let imported = editor.import_scanner_curve(store, &preview.key, preview.candidate);
        if !imported {
            self.feedback = Some(
                "The V/F editor is busy. Open a new comparison after its transaction settles."
                    .into(),
            );
        }
        imported
    }

    /// Returns true only after an explicit, local import into the selected device's draft.
    pub fn show(&mut self, ui: &mut Ui, store: &mut Store, editor: &mut VfEditor) -> bool {
        let key = store
            .draft_key()
            .filter(|_| store.connected && store.identity.is_some());
        let scope = key.clone().map(|key| (store.selection_epoch(), key));
        if self.scope != scope {
            *self = Self {
                scope,
                ..Self::default()
            };
        }
        let Some(key) = key else {
            ui.heading("OC Scanner");
            ui.weak("Connect to the daemon and select a GPU to view scan status.");
            return false;
        };
        self.receive(store, &key);
        let progress = selected_progress(store);
        if let Some(p) = progress {
            self.observe(p);
        }
        if self.comparison.as_ref().is_some_and(|c| {
            progress
                .is_none_or(|p| p.job_id != Some(c.job) || candidate(p).ok() != Some(&c.candidate))
        }) {
            self.comparison = None;
        }
        let scope = (store.selection_epoch(), progress.and_then(|p| p.job_id));
        let action = ui
            .push_id(scope, |ui| {
                ScrollArea::vertical()
                    .id_salt("scanner-scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.panel(ui, store, progress))
                    .inner
            })
            .inner;
        match action {
            Action::Start => {
                if store.request(
                    START,
                    START,
                    json!(ScanStartParams {
                        device: key.bdf,
                        limits: self.limits
                    }),
                    true,
                ) {
                    self.comparison = None;
                    self.feedback = None;
                }
            }
            Action::Cancel(job_id) => {
                if store.request(
                    CANCEL,
                    CANCEL,
                    json!(ScanJobParams {
                        device: key.bdf,
                        job_id
                    }),
                    true,
                ) {
                    self.cancel_for = Some(job_id);
                    self.feedback = None;
                }
            }
            Action::Compare => self.begin_comparison(store, editor, &key),
            Action::Close => self.comparison = None,
            Action::Confirm => return self.confirm(store, editor),
            Action::None => {}
        }
        false
    }

    fn panel(&mut self, ui: &mut Ui, store: &Store, progress: Option<&ScanProgress>) -> Action {
        ui.heading("OC Scanner");
        ui.horizontal_wrapped(|ui| {
            ui.label(if store.sim_mode() {
                "Simulated device"
            } else {
                "Hardware session"
            });
            if let Some(p) = progress {
                if let Some(job) = p.job_id {
                    ui.label(format!("Job {job}"));
                }
                if let Some(anchor) = p
                    .anchor
                    .filter(|i| p.phase == ScanPhase::Probe && usize::from(*i) < ANCHORS)
                {
                    ui.strong(format!("Probing anchor {} of {ANCHORS}", anchor + 1));
                } else {
                    ui.strong(phase_label(p.phase));
                }
            }
        });
        if let Some(error) = &store.scan_error {
            ui.colored_label(ui.visuals().warn_fg_color, error_text("Scan status", error));
            return Action::None;
        }
        let unsupported = store
            .selected_caps()
            .and_then(|c| c.capabilities.get("isg.scanner"))
            .is_some_and(|cap| cap == "unsupported")
            || progress.is_some_and(|p| {
                p.phase == ScanPhase::Idle && p.reason.as_deref() == Some("unsupported")
            });
        if unsupported {
            ui.weak("Scanner unsupported on this device.");
        }
        if let Some(message) = &self.feedback {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
        let Some(p) = progress else {
            if !unsupported {
                ui.weak("Waiting for scan status.");
            }
            return Action::None;
        };
        if let Some(reason) = &p.reason {
            if !unsupported || reason != "unsupported" {
                ui.label(format!("Daemon reason · {reason}"));
            }
        }
        let busy = store.pending(START) || store.pending(CANCEL);
        let mut action = self.controls(ui, store, p, unsupported, busy);
        if p.phase == ScanPhase::Idle {
            return action;
        }
        if p.phase == ScanPhase::Completed {
            if let Some(result) = self.result_controls(ui, p, busy) {
                action = result;
            }
        }
        ui.separator();
        let (clock, voltage) = if store.sim_mode() {
            ("sim.nvml", "sim.scanner")
        } else {
            ("nvml", "nvml")
        };
        ui.horizontal_wrapped(|ui| {
            for (label, value) in [
                ("V/F node voltage", measured(p.voltage_mv, "mV")),
                ("V/F readback", measured(p.frequency_mhz, "MHz")),
                ("Measured quantum", measured(p.quantum_mhz, "MHz")),
                (
                    "GPU voltage telemetry",
                    telemetry_value(store, voltage, "gpu", "voltage", "mV"),
                ),
                (
                    "GPU clock telemetry",
                    telemetry_value(store, clock, "graphics", "clock", "MHz"),
                ),
            ] {
                ui.label(format!("{label} · {value}"));
            }
        });
        if let Some(confidence) = p.confidence_pct.filter(|v| *v <= 90) {
            ui.add(
                ProgressBar::new(f32::from(confidence) / 100.0)
                    .desired_width(260.0)
                    .text(format!("Stress confidence · {confidence}%")),
            );
        } else {
            ui.label("Stress confidence · Unknown");
        }
        ui.separator();
        ui.strong(format!(
            "Voltage anchors · {} of {ANCHORS} retained",
            p.anchors.len()
        ));
        self.anchor_plot(ui, p);
        anchor_table(ui, p);
        action
    }

    fn controls(
        &mut self,
        ui: &mut Ui,
        store: &Store,
        p: &ScanProgress,
        unsupported: bool,
        busy: bool,
    ) -> Action {
        if p.job_id.is_some() {
            limits_summary(ui, p.limits);
            let state = if p.restored {
                "Verified"
            } else if matches!(
                p.phase,
                ScanPhase::RestoreFailed
                    | ScanPhase::Completed
                    | ScanPhase::Cancelled
                    | ScanPhase::Aborted
            ) {
                "Unverified"
            } else {
                "Pending"
            };
            ui.label(format!("Baseline readback · {state}"));
        }
        let writable = store.can_write() && !busy;
        let mut action = Action::None;
        if probing(p.phase) || p.phase == ScanPhase::Restoring {
            if let Some(job) = p.job_id {
                if ui
                    .add_enabled(writable && probing(p.phase), Button::new("Cancel scan"))
                    .clicked()
                {
                    action = Action::Cancel(job);
                }
            }
        } else if !unsupported && p.phase != ScanPhase::RestoreFailed {
            let inputs = |ui: &mut Ui| {
                ui.horizontal_wrapped(|ui| {
                    limit_input(
                        ui,
                        "Temperature",
                        &mut self.limits.max_temp_mc,
                        1000.0,
                        " °C",
                    );
                    limit_input(
                        ui,
                        "Board power",
                        &mut self.limits.max_power_mw,
                        1000.0,
                        " W",
                    );
                    limit_input(ui, "Voltage", &mut self.limits.max_voltage_mv, 1.0, " mV");
                });
            };
            ui.add_enabled_ui(writable, |ui| {
                egui::CollapsingHeader::new("Abort thresholds for next scan")
                    .default_open(p.phase == ScanPhase::Idle)
                    .show(ui, inputs);
                if ui.button("Start scan").clicked() {
                    action = Action::Start;
                }
            });
        }
        if !store.can_write() && !unsupported {
            ui.weak("Scan controls require write access.");
        }
        if store.pending(START) {
            ui.weak("Start requested…");
        }
        if store.pending(CANCEL) {
            ui.weak("Cancellation requested…");
        }
        action
    }

    fn result_controls(&self, ui: &mut Ui, p: &ScanProgress, busy: bool) -> Option<Action> {
        ui.separator();
        if let Some(preview) = &self.comparison {
            ui.strong("Compare with V/F draft");
            compare_plot(ui, preview);
            ui.label(
                "Confirming replaces this GPU’s local editor draft with the 256-point candidate.",
            );
            return ui
                .horizontal_wrapped(|ui| {
                    let confirm = ui
                        .add_enabled(!busy, Button::new("Confirm import"))
                        .clicked();
                    let close = ui.button("Close comparison").clicked();
                    if confirm {
                        Some(Action::Confirm)
                    } else {
                        close.then_some(Action::Close)
                    }
                })
                .inner;
        }
        if let Err(reason) = candidate(p) {
            ui.weak(reason);
            return None;
        }
        ui.add_enabled(!busy, Button::new("Compare with V/F draft"))
            .clicked()
            .then_some(Action::Compare)
    }

    fn anchor_plot(&self, ui: &mut Ui, p: &ScanProgress) {
        if self.history.is_empty() {
            if p.anchors.is_empty() {
                ui.weak(if probing(p.phase) {
                    "Waiting for an anchor readback."
                } else {
                    "No anchor readbacks observed."
                });
                return;
            }
            let retained: Vec<_> = p
                .anchors
                .iter()
                .take(ANCHORS)
                .map(|a| [f64::from(a.voltage_mv), f64::from(a.offset_mhz)])
                .collect();
            let color = ui.visuals().hyperlink_color;
            plot(
                "retained-offsets",
                "Anchor voltage (mV)",
                "Retained offset (MHz)",
            )
            .show(ui, |plot| {
                plot.line(Line::new("Retained offset", retained.clone()).color(color));
                plot.points(
                    Points::new("Measured anchors", retained)
                        .color(color)
                        .radius(4.0_f32),
                );
            });
            return;
        }
        let colors = anchor_colors(ui.visuals().dark_mode);
        plot(
            "probe-readbacks",
            "Observed readback change",
            "V/F readback (MHz)",
        )
        .show(ui, |plot| {
            for (anchor, color) in colors.into_iter().enumerate() {
                let points: Vec<_> = self
                    .history
                    .iter()
                    .filter(|(_, r)| usize::from(r.anchor) == anchor)
                    .map(|(index, r)| [*index as f64, f64::from(r.frequency_mhz)])
                    .collect();
                if points.is_empty() {
                    continue;
                }
                let name = format!("Anchor {}", anchor + 1);
                plot.line(Line::new(&name, points.clone()).color(color));
                plot.points(
                    Points::new(format!("{name} readbacks"), points)
                        .color(color)
                        .radius(3.0_f32),
                );
            }
        });
    }
}

fn anchor_table(ui: &mut Ui, p: &ScanProgress) {
    let colors = anchor_colors(ui.visuals().dark_mode);
    Grid::new("anchor-table").striped(true).show(ui, |ui| {
        for header in ["Anchor", "State", "V/F node", "Voltage", "Offset"] {
            ui.strong(header);
        }
        ui.end_row();
        for (i, color) in colors.into_iter().enumerate() {
            ui.colored_label(color, (i + 1).to_string());
            if let Some(a) = p.anchors.get(i) {
                ui.label("Retained");
                ui.label((usize::from(a.index) + 1).to_string());
                ui.label(format!("{} mV", a.voltage_mv));
                ui.label(format!("{:+} MHz", a.offset_mhz));
            } else {
                let active = p.phase == ScanPhase::Probe && p.anchor.map(usize::from) == Some(i);
                ui.label(if active {
                    "Probing"
                } else if probing(p.phase) {
                    "Pending"
                } else {
                    "Unobserved"
                });
                ui.weak("—");
                if active {
                    ui.label(measured(p.voltage_mv, "mV"));
                } else {
                    ui.weak("—");
                }
                ui.weak("—");
            }
            ui.end_row();
        }
    });
}

fn compare_plot(ui: &mut Ui, preview: &Comparison) {
    let [candidate_color, draft_color, ..] = anchor_colors(ui.visuals().dark_mode);
    let targets = |curve: &VfCurve| -> Vec<[f64; 2]> {
        curve
            .points
            .iter()
            .map(|p| [p.mv, p.base_mhz + p.offset_mhz])
            .collect()
    };
    plot(
        "candidate-comparison",
        "Voltage (mV)",
        "Target frequency (MHz)",
    )
    .legend(Legend::default())
    .show(ui, |plot| {
        plot.line(
            Line::new("Scan candidate", targets(&preview.candidate))
                .color(candidate_color)
                .width(2.5_f32),
        );
        plot.line(
            Line::new("Current editor draft", targets(&preview.editor))
                .color(draft_color)
                .style(LineStyle::dashed_dense()),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{
        CentralPanel, Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect,
    };
    use isg_protocol::{
        DeviceCaps, DeviceIdentity, EffectiveRole, ScanAnchor, VfLock, VfPoint, WhoAmI,
    };
    use std::time::Instant;

    const GPU_A: &str = "0000:01:00.0";
    const GPU_B: &str = "0000:02:00.0";

    fn device(address: &str) -> DeviceCaps {
        DeviceCaps {
            identity: DeviceIdentity {
                bdf: address.parse().unwrap(),
                uuid: format!("SIM-{address}"),
                name: "Simulated GPU".into(),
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

    fn curve() -> VfCurve {
        VfCurve {
            points: (0..MAX_POINTS)
                .map(|i| VfPoint {
                    mv: 600.0 + 2.0 * i as f64,
                    base_mhz: 800.0 + 5.0 * i as f64,
                    offset_mhz: 35.0,
                })
                .collect(),
            lock: VfLock::None,
        }
    }

    fn progress(phase: ScanPhase) -> ScanProgress {
        let completed = phase == ScanPhase::Completed;
        ScanProgress {
            device: GPU_A.parse().unwrap(),
            job_id: (phase != ScanPhase::Idle).then_some(42),
            phase,
            limits: ScanLimits::default(),
            anchor: (phase == ScanPhase::Probe).then_some(1),
            voltage_mv: (phase == ScanPhase::Probe).then_some(760),
            frequency_mhz: (phase == ScanPhase::Probe).then_some(1240),
            quantum_mhz: (phase != ScanPhase::Idle).then_some(5),
            anchors: if completed {
                [2, 80, 158, 236]
                    .map(|index| ScanAnchor {
                        index,
                        voltage_mv: 600 + u32::from(index) * 2,
                        offset_mhz: 35,
                    })
                    .to_vec()
            } else {
                vec![]
            },
            confidence_pct: completed.then_some(90),
            restored: completed,
            reason: None,
            curve: completed.then(curve),
        }
    }

    struct Desktop {
        ctx: Context,
        view: ScannerView,
        editor: VfEditor,
        store: Store,
        time: f64,
    }

    impl Desktop {
        fn new(phase: ScanPhase, readonly: bool) -> Self {
            let mut store = Store::new(readonly);
            store.online(
                1,
                Ok(WhoAmI {
                    effective_role: EffectiveRole::Administrator,
                    can_write: true,
                    sim_mode: true,
                }),
            );
            store.devices = vec![device(GPU_A), device(GPU_B)];
            store.select(&GPU_A.parse().unwrap());
            store.scan = Some(progress(phase));
            Self {
                ctx: Context::default(),
                view: ScannerView::default(),
                editor: VfEditor::default(),
                store,
                time: 0.0,
            }
        }

        fn frame(&mut self, events: Vec<Event>) -> (FullOutput, bool) {
            self.time += 0.1;
            let mut imported = false;
            let output = self.ctx.run(
                RawInput {
                    events,
                    time: Some(self.time),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1120.0, 1080.0))),
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        imported |= self.view.show(ui, &mut self.store, &mut self.editor);
                    });
                },
            );
            (output, imported)
        }

        fn click(&mut self, text: &str) -> bool {
            let frame = self.frame(vec![]).0;
            let position = label(&frame, text).unwrap_or_else(|| panic!("missing button {text}"));
            let button = |pressed| Event::PointerButton {
                pos: position,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(position), button(true)]);
            self.frame(vec![Event::PointerMoved(position), button(false)])
                .1
        }
    }

    fn label(frame: &FullOutput, text: &str) -> Option<Pos2> {
        frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.size() * 0.5),
            _ => None,
        })
    }

    #[test]
    fn compare_and_confirm_import_the_daemon_curve_without_queuing_a_write() {
        let mut ui = Desktop::new(ScanPhase::Completed, true);
        let original = ui.editor.scanner_draft(&mut ui.store).unwrap().clone();
        assert_ne!(original, curve());
        assert!(!ui.click("Compare with V/F draft"));
        assert_eq!(ui.editor.scanner_draft(&mut ui.store), Some(&original));
        assert!(!ui.store.dirty("vf"));
        let frame = ui.frame(vec![]).0;
        assert!(label(&frame, "Current editor draft").is_some());
        assert!(label(&frame, "Scan candidate").is_some());
        assert!(ui.click("Confirm import"));
        assert_eq!(ui.editor.scanner_draft(&mut ui.store), Some(&curve()));
        assert!(ui.store.dirty("vf"));
        assert!(!ui.store.can_write());
        assert!(!ui.store.pending("vf-apply"));
        assert!(!ui.store.pending("scan-apply-result"));
    }

    #[test]
    fn changing_selection_job_or_editor_invalidates_the_review() {
        let mut ui = Desktop::new(ScanPhase::Completed, false);
        let key = ui.store.draft_key().unwrap();
        ui.view
            .begin_comparison(&mut ui.store, &mut ui.editor, &key);
        ui.editor.toggle_lock(&mut ui.store);
        assert!(!ui.view.confirm(&mut ui.store, &mut ui.editor));
        ui.view
            .begin_comparison(&mut ui.store, &mut ui.editor, &key);
        ui.store.scan.as_mut().unwrap().job_id = Some(43);
        assert!(!ui.view.confirm(&mut ui.store, &mut ui.editor));
        ui.view
            .begin_comparison(&mut ui.store, &mut ui.editor, &key);
        ui.store.select(&GPU_B.parse().unwrap());
        ui.store.select(&GPU_A.parse().unwrap());
        ui.store.scan = Some(progress(ScanPhase::Completed));
        ui.store.scan.as_mut().unwrap().job_id = Some(43);
        assert!(!ui.view.confirm(&mut ui.store, &mut ui.editor));
    }

    #[test]
    fn start_and_cancel_enqueue_typed_device_scoped_requests_from_buttons() {
        let mut ui = Desktop::new(ScanPhase::Idle, false);
        ui.frame(vec![]);
        let limits = ScanLimits {
            max_temp_mc: 71_125,
            max_power_mw: 214_500,
            max_voltage_mv: 1010,
        };
        ui.view.limits = limits;
        ui.click("Start scan");
        let work = ui.store.next_call(Instant::now()).unwrap();
        assert_eq!(work.call.method, START);
        assert!(work.call.write);
        let request: ScanStartParams = serde_json::from_value(work.call.params.clone()).unwrap();
        assert_eq!(request.device.as_str(), GPU_A);
        assert_eq!(request.limits, limits);
        ui.store
            .complete(work, Ok(json!(progress(ScanPhase::Probe))), Instant::now());
        ui.click("Cancel scan");
        let work = ui.store.next_call(Instant::now()).unwrap();
        assert_eq!(work.call.method, CANCEL);
        assert!(work.call.write);
        let request: ScanJobParams = serde_json::from_value(work.call.params.clone()).unwrap();
        assert_eq!(request.device.as_str(), GPU_A);
        assert_eq!(request.job_id, 42);
        ui.store.complete(
            work,
            Ok(json!(progress(ScanPhase::Restoring))),
            Instant::now(),
        );
        let frame = ui.frame(vec![]).0;
        assert!(label(&frame, "Restoring baseline").is_some());
        assert!(label(&frame, "Baseline readback · Pending").is_some());
        assert!(label(&frame, "Compare with V/F draft").is_none());
    }

    #[test]
    fn graph_records_only_distinct_observed_probe_steps_in_the_current_job() {
        let mut view = ScannerView::default();
        let mut p = progress(ScanPhase::Probe);
        view.observe(&p);
        view.observe(&p);
        assert_eq!(view.history.len(), 1);
        p.frequency_mhz = None;
        view.observe(&p);
        p.frequency_mhz = Some(1600);
        p.anchor = Some(4);
        view.observe(&p);
        p.anchor = Some(2);
        p.phase = ScanPhase::Stress;
        view.observe(&p);
        assert_eq!(view.history.len(), 1);
        p.phase = ScanPhase::Probe;
        for n in 0..HISTORY_LIMIT {
            p.frequency_mhz = Some(1000 + n as i32);
            view.observe(&p);
        }
        assert_eq!(view.history.len(), HISTORY_LIMIT);
        assert_eq!(view.history.front().unwrap().0, 2);
        p.job_id = Some(43);
        view.observe(&p);
        assert_eq!(view.history.len(), 1);
        assert_eq!(view.history.front().unwrap().0, 1);
    }

    #[test]
    fn unsupported_missing_and_zero_readings_have_distinct_presentations() {
        let mut ui = Desktop::new(ScanPhase::Probe, true);
        ui.store.scan.as_mut().unwrap().frequency_mhz = Some(0);
        let frame = ui.frame(vec![]).0;
        assert!(label(&frame, "V/F readback · 0 MHz").is_some());
        assert!(label(&frame, "GPU clock telemetry · Unknown").is_some());
        assert!(label(&frame, "Stress confidence · Unknown").is_some());
        ui.store.scan_error = Some(RpcError::new(-32004, "Per-point readback unavailable"));
        let frame = ui.frame(vec![]).0;
        assert!(label(
            &frame,
            "Scan status unsupported · Per-point readback unavailable"
        )
        .is_some());
        assert!(label(&frame, "V/F readback · 0 MHz").is_none());
        ui.store.scan_error = Some(RpcError::new(-32001, "Driver timeout"));
        let frame = ui.frame(vec![]).0;
        assert!(label(&frame, "Scan status unavailable · Driver timeout").is_some());
    }

    #[test]
    fn probe_readback_is_distinct_from_the_selected_gpus_fresh_clock_and_voltage() {
        use isg_protocol::{Sample, StreamKey, TelemetryCursor, TelemetryDelta, TimeBasis};
        let mut ui = Desktop::new(ScanPhase::Probe, false);
        let now = Instant::now();
        let inventory = ui.store.next_call(now).unwrap();
        assert_eq!(inventory.call.method, "probe-caps");
        let subscription = ui.store.next_call(now).unwrap();
        assert_eq!(subscription.call.method, "telemetry-delta");
        let sample = |provider: &str, channel: &str, metric: &str, unit: &str, value| Sample {
            key: StreamKey {
                provider: provider.into(),
                device_id: format!("SIM-{GPU_A}"),
                channel_id: channel.into(),
                metric: metric.into(),
                unit: unit.into(),
            },
            bus_epoch: 1,
            provider_epoch: "fixture".into(),
            sample_seq: Some(1),
            value: Some(value),
            collected_at_mono_ns: Some(100),
            time_basis: TimeBasis::DirectRead,
            last_attempt_mono_ns: Some(100),
            last_status: SampleStatus::Ok,
            ttl_ns: 50,
            stale: false,
        };
        let frame = TelemetryDelta {
            cursor: TelemetryCursor {
                bus_epoch: 1,
                frame_seq: 1,
            },
            published_at_mono_ns: 110,
            reset: true,
            removed: vec![],
            samples: vec![
                sample("sim.nvml", "graphics", "clock", "MHz", 1202.0),
                sample("plugin.clock", "graphics", "clock", "MHz", 6000.0),
                sample("sim.scanner", "gpu", "voltage", "mV", 751.0),
            ],
        };
        ui.store.complete(subscription, Ok(json!(frame)), now);
        let output = ui.frame(vec![]).0;
        for expected in [
            "V/F node voltage · 760 mV",
            "V/F readback · 1240 MHz",
            "GPU voltage telemetry · 751 mV",
            "GPU clock telemetry · 1202 MHz",
        ] {
            assert!(label(&output, expected).is_some(), "{expected}");
        }
        let clock = ui
            .store
            .telemetry
            .as_mut()
            .unwrap()
            .samples
            .iter_mut()
            .find(|s| s.key.provider == "sim.nvml")
            .unwrap();
        clock.stale = true;
        let output = ui.frame(vec![]).0;
        assert!(label(&output, "GPU clock telemetry · Stale").is_some());
    }

    #[test]
    fn only_a_verified_completed_candidate_with_256_strictly_ordered_nodes_is_importable() {
        let mut p = progress(ScanPhase::Completed);
        assert!(candidate(&p).is_ok());
        p.restored = false;
        assert!(candidate(&p).is_err());
        p.restored = true;
        p.phase = ScanPhase::Cancelled;
        assert!(candidate(&p).is_err());
        p.phase = ScanPhase::Completed;
        p.job_id = None;
        assert!(candidate(&p).is_err());
        p.job_id = Some(42);
        p.curve.as_mut().unwrap().lock = VfLock::Node { index: MAX_POINTS };
        assert!(candidate(&p).is_err());
        p.curve.as_mut().unwrap().lock = VfLock::None;
        p.curve.as_mut().unwrap().points[0].mv = -1.0;
        assert!(candidate(&p).is_err());
        p.curve.as_mut().unwrap().points[0].mv = 600.0;
        p.curve.as_mut().unwrap().points[0].offset_mhz = f64::MAX;
        assert!(candidate(&p).is_err());
        p.curve.as_mut().unwrap().points[0].offset_mhz = 35.0;
        p.curve.as_mut().unwrap().points[1].mv = 600.0;
        assert!(candidate(&p).is_err());
        p.curve.as_mut().unwrap().points.remove(1);
        assert!(candidate(&p).is_err());
    }
}
