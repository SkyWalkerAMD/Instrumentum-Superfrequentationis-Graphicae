use super::vf_exact::VfExactSection;
use crate::{
    state::{DraftKey, Store},
    widgets::transaction_id,
};
use egui::{Color32, PointerButton, Pos2, RichText, Ui, Vec2};
use egui_plot::{
    Line, LineStyle, MarkerShape, Plot, PlotBounds, PlotPoint, PlotTransform, PlotUi, Points,
    Polygon,
};
use isg_protocol::{
    automatic_clock_pstate, ApplyOutcome, ApplyReport, ClockDomain, DeviceCaps, DragMode,
    OffsetApi, VfCurve, VfEdit, VfLock, VfPoint, VfPreview, VfPreviewParams, VfRequest,
};
use isg_vf_engine::{edit, MAX_POINTS};
use std::collections::{BTreeMap, BTreeSet};

const PREVIEW: &str = "vf-preview";
const TRIAL: &str = "vf-apply";
const MAX_CLOCK: f64 = i32::MAX as f64;

fn target(p: &VfPoint) -> f64 {
    p.base_mhz + p.offset_mhz
}

struct Draft {
    curve: VfCurve,
    scanner_job: Option<u64>,
    selected: BTreeSet<usize>,
    active: Option<usize>,
    view: PlotBounds,
    revision: u64,
    submitted: u64,
}

impl Default for Draft {
    fn default() -> Self {
        let points = (0..MAX_POINTS)
            .map(|i| VfPoint {
                mv: 600.0 + 2.0 * i as f64,
                base_mhz: 750.0 + 7.0 * i as f64,
                offset_mhz: 0.0,
            })
            .collect();
        Self {
            curve: VfCurve {
                points,
                lock: VfLock::None,
            },
            scanner_job: None,
            selected: BTreeSet::from([127]),
            active: Some(127),
            view: PlotBounds::from_min_max([578.0, 600.0], [1132.0, 2690.0]),
            revision: 0,
            submitted: 0,
        }
    }
}

impl Draft {
    fn select_point(&mut self, index: usize, interval: bool) {
        let anchor = if interval {
            self.active.unwrap_or(index)
        } else {
            index
        };
        self.selected = (anchor.min(index)..=anchor.max(index)).collect();
        self.active = Some(index);
    }

    fn select_box(&mut self, from: PlotPoint, to: PlotPoint) {
        let x = from.x.min(to.x)..=from.x.max(to.x);
        let y = from.y.min(to.y)..=from.y.max(to.y);
        self.selected = self
            .curve
            .points
            .iter()
            .enumerate()
            .filter_map(|(i, point)| {
                (x.contains(&point.mv) && y.contains(&target(point))).then_some(i)
            })
            .collect();
        self.active = self
            .active
            .filter(|i| self.selected.contains(i))
            .or_else(|| self.selected.first().copied());
    }

    // A 2-D box may select disjoint voltage intervals. Run the shared edit operation
    // on precisely those rows and copy the offsets back without reindexing the lock.
    fn edit_selected(&mut self, operation: impl FnOnce(usize, [f64; 2]) -> VfEdit) {
        let Some(active) = self.active else { return };
        let Some(local_index) = self.selected.iter().position(|&i| i == active) else {
            return;
        };
        let mut part = VfCurve {
            points: self
                .selected
                .iter()
                .map(|&i| self.curve.points[i])
                .collect(),
            lock: VfLock::None,
        };
        let interval = [part.points[0].mv, part.points[part.points.len() - 1].mv];
        if edit(&mut part, &operation(local_index, interval)).is_err() {
            return;
        }
        let mut changed = false;
        for (&i, point) in self.selected.iter().zip(part.points) {
            let offset = &mut self.curve.points[i].offset_mhz;
            changed |= *offset != point.offset_mhz;
            *offset = point.offset_mhz;
        }
        if changed {
            self.revision += 1;
        }
    }

    fn move_to(&mut self, mhz: f64) {
        let Some(i) = self.active else { return };
        let active_mhz = target(&self.curve.points[i]);
        let (low, high) = self
            .selected
            .iter()
            .fold((active_mhz, active_mhz), |(lo, hi), &row| {
                let value = target(&self.curve.points[row]);
                (lo.min(value), hi.max(value))
            });
        // At a frequency boundary, constrain the entire translation by the same amount.
        let bounds_mhz = [active_mhz - low, MAX_CLOCK - (high - active_mhz)];
        self.edit_selected(|index, _| VfEdit::Drag {
            index,
            target_mhz: mhz,
            selection_mv: None,
            bounds_mhz,
            mode: DragMode::Relative,
        });
    }

    fn flatten(&mut self) {
        let Some(i) = self.active else { return };
        let target_mhz = target(&self.curve.points[i]);
        self.edit_selected(|_, selection_mv| VfEdit::Flatten {
            selection_mv,
            target_mhz,
        });
    }

    fn toggle_lock(&mut self) {
        let Some(active) = self.active else { return };
        let index = (self.curve.lock != VfLock::Node { index: active }).then_some(active);
        if edit(&mut self.curve, &VfEdit::ToggleLock { index }).is_ok() {
            self.revision += 1;
        }
    }

    fn fit(&mut self, preview: Option<&VfPreview>) {
        let mut bounds = PlotBounds::NOTHING;
        for p in &self.curve.points {
            bounds.extend_with(&PlotPoint::new(p.mv, target(p)));
        }
        if let Some(result) = preview {
            for &mhz in &result.plan.predicted_mhz {
                bounds.extend_with_y(mhz);
            }
        }
        bounds.expand_x((bounds.width() * 0.04).max(2.0));
        bounds.expand_y((bounds.height() * 0.08).max(10.0));
        self.view = bounds;
    }

    fn zoom(&mut self, factor: f32, center: PlotPoint) {
        let mut next = self.view;
        next.zoom(Vec2::splat(factor), center);
        if next.is_valid() && (0.25..=1.0e9).contains(&next.width()) && next.height() >= 0.5 {
            self.view = next;
        }
    }
}

#[derive(Default)]
enum Preview {
    #[default]
    Idle,
    Waiting(u64),
    Ready(u64, Box<VfPreview>),
    Failed(u64, String),
}

impl Preview {
    fn current(&self, revision: u64) -> Option<&VfPreview> {
        match self {
            Self::Ready(rev, value) if *rev == revision => Some(value),
            _ => None,
        }
    }
}

fn check_preview(
    value: serde_json::Value,
    key: &DraftKey,
    draft: &Draft,
) -> Result<VfPreview, String> {
    if let Some(message) = value.pointer("/error/message").and_then(|v| v.as_str()) {
        return Err(message.to_owned());
    }
    let result: VfPreview = serde_json::from_value(value).map_err(|e| e.to_string())?;
    let plan = &result.plan;
    if result.device != key.bdf
        || plan.point_count != MAX_POINTS
        || [
            &result.voltage_mv,
            &result.target_mhz,
            &plan.predicted_mhz,
            &plan.error_mhz,
        ]
        .iter()
        .any(|series| series.len() != MAX_POINTS || !series.iter().all(|v| v.is_finite()))
        || ![
            plan.rms_error_mhz,
            plan.max_abs_error_mhz,
            plan.sum_squared_error_mhz2,
        ]
        .iter()
        .all(|v| v.is_finite() && *v >= 0.0)
    {
        return Err("The daemon returned an incomplete or mismatched V/F preview.".into());
    }
    // Allow decimal JSON round trips without accepting a different voltage grid or target.
    let close =
        |a: f64, b: f64| (a - b).abs() <= 1.0e-8 + 4.0 * f64::EPSILON * a.abs().max(b.abs());
    if draft
        .curve
        .points
        .iter()
        .enumerate()
        .any(|(i, p)| !close(result.voltage_mv[i], p.mv) || !close(result.target_mhz[i], target(p)))
    {
        return Err("The daemon preview does not match the edited target.".into());
    }
    Ok(result)
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Tool {
    #[default]
    Move,
    Box,
    Pan,
}

#[derive(Clone, Copy)]
enum Gesture {
    Move { from_y: f64, original_mhz: f64 },
    Box { from: PlotPoint, to: PlotPoint },
}

struct PendingTrial {
    revision: u64,
    transaction: String,
}

#[derive(Default)]
struct Session {
    preview: Preview,
    trial: Option<PendingTrial>,
    trial_feedback: String,
    accept_cap_for: Option<u64>,
    tool: Tool,
    gesture: Option<Gesture>,
}

impl Session {
    fn receive(&mut self, store: &mut Store, key: &DraftKey, draft: &mut Draft) {
        if let Preview::Waiting(revision) = self.preview {
            if let Some(value) = store.take_reply(PREVIEW) {
                self.preview = if revision != draft.revision {
                    Preview::Idle
                } else {
                    match check_preview(value, key, draft) {
                        Ok(v) => Preview::Ready(revision, Box::new(v)),
                        Err(message) => Preview::Failed(revision, message),
                    }
                };
            } else if !store.pending(PREVIEW) {
                self.preview = Preview::Failed(
                    revision,
                    "Preview interrupted. Request a new preview.".into(),
                );
            }
        }
        if self.trial.is_some() {
            if let Some(reply) = store.take_reply(TRIAL) {
                let pending = self.trial.take().unwrap();
                self.finish_trial(reply, pending, key, draft);
            } else if !store.pending(TRIAL) {
                self.trial = None;
                self.trial_feedback =
                    "Trial outcome unavailable. Check the device watchdog.".into();
            }
        }
    }

    fn finish_trial(
        &mut self,
        value: serde_json::Value,
        pending: PendingTrial,
        key: &DraftKey,
        draft: &mut Draft,
    ) {
        if let Some(reason) = value.pointer("/error/message").and_then(|v| v.as_str()) {
            self.trial_feedback = format!("Trial request failed · {reason}");
            return;
        }
        let Ok(report) = serde_json::from_value::<ApplyReport>(value) else {
            self.trial_feedback = "Unreadable trial response. Check the device watchdog.".into();
            return;
        };
        if report.bdf != key.bdf || report.transaction != pending.transaction {
            self.trial_feedback =
                "Trial response identity mismatch. Check the device watchdog.".into();
            return;
        }
        if report.outcome == ApplyOutcome::Applied && report.pending_confirmation {
            draft.submitted = pending.revision;
            self.trial_feedback = format!("Daemon accepted watchdog trial {}.", report.transaction);
        } else {
            let detail = report
                .steps
                .iter()
                .filter(|step| !step.detail.is_empty())
                .map(|step| step.detail.as_str())
                .collect::<Vec<_>>()
                .join(" · ");
            self.trial_feedback = format!(
                "Trial {} · {:?}  {}",
                report.transaction, report.outcome, detail
            );
        }
    }

    fn request_preview(&mut self, store: &mut Store, key: &DraftKey, draft: &Draft) {
        if !store.connected || self.gesture.is_some() || store.pending(PREVIEW) {
            return;
        }
        match self.preview {
            Preview::Waiting(_) => return,
            Preview::Ready(rev, _) | Preview::Failed(rev, _) if rev == draft.revision => return,
            _ => {}
        }
        let params = VfPreviewParams {
            device: key.bdf.clone(),
            curve: draft.curve.clone(),
            pstate: automatic_clock_pstate(),
        };
        if store.request(PREVIEW, "vf-preview", serde_json::json!(params), false) {
            self.preview = Preview::Waiting(draft.revision);
            self.accept_cap_for = None;
        }
    }

    fn trial_block(
        &self,
        store: &Store,
        key: Option<&DraftKey>,
        draft: &Draft,
    ) -> Option<&'static str> {
        let Some(key) = key else {
            return Some("Select a connected device to start a trial.");
        };
        if store.draft_key().as_ref() != Some(key) {
            return Some("Select the GPU that owns this draft.");
        }
        if !store.can_write() {
            return Some("An authorized writable connection is required.");
        }
        if self.trial.is_some() || store.pending(TRIAL) {
            return Some("Waiting for the trial response.");
        }
        if self.gesture.is_some() {
            return Some("Finish editing the selection.");
        }
        if draft.revision == 0 {
            return Some("Edit a target or lock a point to prepare a trial.");
        }
        let Some(preview) = self.preview.current(draft.revision) else {
            return Some("A matching daemon preview is required.");
        };
        let Some(watch) = store.watchdog.as_ref().filter(|w| w.device == key.bdf) else {
            return Some("Waiting for the device watchdog.");
        };
        if watch.transaction.is_some()
            || watch.phase.is_some()
            || store
                .status
                .as_ref()
                .is_some_and(|s| s.identity.bdf == key.bdf && s.pending_transaction.is_some())
        {
            return Some("Resolve the current device trial before starting another.");
        }
        if preview.plan.cap.is_some()
            && store
                .selected_caps()
                .is_some_and(|c| !c.locked_clock_readback)
            && self.accept_cap_for != Some(draft.revision)
        {
            return Some("Choose whether to accept driver-default recovery for this cap.");
        }
        None
    }

    fn start_trial(&mut self, store: &mut Store, key: Option<&DraftKey>, draft: &Draft) {
        if let Some(reason) = self.trial_block(store, key, draft) {
            self.trial_feedback = reason.into();
            return;
        }
        let (Some(key), Some(preview)) = (key, self.preview.current(draft.revision)) else {
            return;
        };
        let transaction = transaction_id("vf");
        let request = VfRequest::Apply {
            device: key.bdf.clone(),
            curve: draft.curve.clone(),
            pstate: preview.plan.pstate,
            transaction: transaction.clone(),
            accept_driver_ack_and_default_reset: preview.plan.cap.is_some()
                && self.accept_cap_for == Some(draft.revision)
                && store
                    .selected_caps()
                    .is_some_and(|c| !c.locked_clock_readback),
        };
        if store.request(TRIAL, "vf", serde_json::json!(request), true) {
            self.trial = Some(PendingTrial {
                revision: draft.revision,
                transaction,
            });
            self.trial_feedback = "Trial requested.".into();
            self.accept_cap_for = None;
        } else {
            self.trial_feedback =
                "Trial could not be queued. Check the connection and try again.".into();
        }
    }
}

fn nearest_node(plot: &PlotUi<'_>, draft: &Draft, pos: Pos2) -> Option<usize> {
    draft
        .curve
        .points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let screen = plot.screen_from_plot(PlotPoint::new(p.mv, target(p)));
            (i, screen.distance_sq(pos))
        })
        .filter(|(_, dist)| *dist <= 9.0 * 9.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

impl Session {
    fn chart_input(&mut self, plot: &PlotUi<'_>, draft: &mut Draft) {
        let response = plot.response();
        let (pointer, origin, shift, primary_down) = plot.ctx().input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.press_origin(),
                i.modifiers.shift,
                i.pointer.button_down(PointerButton::Primary),
            )
        });
        let Some(pos) = pointer else {
            self.gesture = None;
            return;
        };
        let here = plot.plot_from_screen(pos);
        if response.hovered() && self.gesture.is_none() {
            let factor = plot.ctx().input_mut(|i| {
                let wheel = std::mem::take(&mut i.smooth_scroll_delta.y);
                i.zoom_delta() * (wheel * 0.008).clamp(-2.0, 2.0).exp()
            });
            if factor != 1.0 {
                draft.zoom(factor, here);
            }
        }
        if (self.tool == Tool::Pan && response.dragged_by(PointerButton::Primary))
            || response.dragged_by(PointerButton::Secondary)
            || response.dragged_by(PointerButton::Middle)
        {
            let delta = response.drag_delta();
            let previous = plot.plot_from_screen(pos - delta);
            draft
                .view
                .translate((previous.x - here.x, previous.y - here.y));
            self.gesture = None;
            return;
        }
        if response.drag_started_by(PointerButton::Primary) {
            if let Some(start_pos) = origin {
                let start = plot.plot_from_screen(start_pos);
                let hit = nearest_node(plot, draft, start_pos);
                self.gesture = match (self.tool, shift, hit) {
                    (Tool::Pan, _, _) => None,
                    (Tool::Move, false, Some(i)) => {
                        if !draft.selected.contains(&i) {
                            draft.select_point(i, false);
                        }
                        draft.active = Some(i);
                        Some(Gesture::Move {
                            from_y: start.y,
                            original_mhz: target(&draft.curve.points[i]),
                        })
                    }
                    _ => Some(Gesture::Box {
                        from: start,
                        to: here,
                    }),
                };
            }
        }
        if response.dragged_by(PointerButton::Primary)
            || response.drag_stopped_by(PointerButton::Primary)
        {
            match self.gesture {
                Some(Gesture::Move {
                    from_y,
                    original_mhz,
                }) => {
                    let clipped = plot.transform().frame().clamp(pos);
                    let delta_mhz = (plot.plot_from_screen(clipped).y - from_y).round();
                    draft.move_to(original_mhz + delta_mhz);
                }
                Some(Gesture::Box { from, .. }) => {
                    self.gesture = Some(Gesture::Box { from, to: here });
                    draft.select_box(from, here);
                }
                None => {}
            }
        } else if self.tool != Tool::Pan && response.clicked_by(PointerButton::Primary) {
            if let Some(i) = nearest_node(plot, draft, pos) {
                draft.select_point(i, shift);
            } else if !shift {
                draft.selected.clear();
                draft.active = None;
            }
        }
        if !primary_down {
            self.gesture = None;
        }
    }

    fn plot(
        &mut self,
        ui: &mut Ui,
        draft: &mut Draft,
        height: f32,
        colors: [Color32; 2],
    ) -> PlotTransform {
        let [target_color, predicted_color] = colors;
        let marker = ui.visuals().strong_text_color();
        let view = draft.view;
        Plot::new("vf-workspace")
            .height(height)
            .min_size(egui::vec2(100.0, 140.0))
            .default_x_bounds(view.min()[0], view.max()[0])
            .default_y_bounds(view.min()[1], view.max()[1])
            .x_axis_label("Voltage (mV)")
            .y_axis_label("Graphics clock (MHz)")
            .allow_drag(false)
            .allow_zoom(false)
            .allow_scroll(false)
            .allow_boxed_zoom(false)
            .allow_axis_zoom_drag(false)
            .allow_double_click_reset(false)
            .label_formatter(|name, p| format!("{name}\n{:.1} mV  ·  {:.1} MHz", p.x, p.y))
            .show(ui, |plot| {
                self.chart_input(plot, draft);
                plot.set_plot_bounds(draft.view);
                if let Some(Gesture::Box { from, to }) = self.gesture {
                    plot.polygon(
                        Polygon::new(
                            "Selection box",
                            vec![
                                [from.x, from.y],
                                [from.x, to.y],
                                [to.x, to.y],
                                [to.x, from.y],
                            ],
                        )
                        .stroke((1.0, target_color))
                        .fill_color(target_color.gamma_multiply(0.12))
                        .allow_hover(false),
                    );
                }
                let targets: Vec<_> = draft
                    .curve
                    .points
                    .iter()
                    .map(|p| [p.mv, target(p)])
                    .collect();
                plot.line(
                    Line::new("Edited target", targets.clone())
                        .color(target_color)
                        .width(2.5_f32),
                );
                plot.points(
                    Points::new("Target nodes", targets)
                        .color(target_color)
                        .radius(1.8_f32)
                        .allow_hover(false),
                );
                if let Some(preview) = self.preview.current(draft.revision) {
                    let effective: Vec<_> = preview
                        .voltage_mv
                        .iter()
                        .zip(&preview.plan.predicted_mhz)
                        .map(|(&x, &y)| [x, y])
                        .collect();
                    plot.line(
                        Line::new("Daemon NVML estimate", effective)
                            .color(predicted_color)
                            .width(2.0_f32)
                            .style(LineStyle::dashed_loose()),
                    );
                }
                let selection: Vec<_> = draft
                    .selected
                    .iter()
                    .map(|&i| {
                        let p = &draft.curve.points[i];
                        [p.mv, target(p)]
                    })
                    .collect();
                plot.points(
                    Points::new("Selected nodes", selection)
                        .color(marker)
                        .radius(3.0_f32)
                        .allow_hover(false),
                );
                if let Some(i) = draft.active {
                    let p = &draft.curve.points[i];
                    plot.points(
                        Points::new("Active node", vec![[p.mv, target(p)]])
                            .color(marker)
                            .radius(5.0_f32)
                            .filled(false)
                            .allow_hover(false),
                    );
                }
                if let VfLock::Node { index } = draft.curve.lock {
                    let p = &draft.curve.points[index];
                    plot.points(
                        Points::new("Locked target", vec![[p.mv, target(p)]])
                            .shape(MarkerShape::Diamond)
                            .filled(false)
                            .radius(8.0_f32)
                            .color(marker),
                    );
                }
            })
            .transform
    }

    fn navigation(&mut self, ui: &mut Ui, draft: &mut Draft) {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.tool, Tool::Move, "Move points");
            ui.selectable_value(&mut self.tool, Tool::Box, "Box select");
            ui.selectable_value(&mut self.tool, Tool::Pan, "Pan");
            ui.separator();
            for (label, factor) in [("Zoom in", 1.5), ("Zoom out", 1.0 / 1.5)] {
                if ui.button(label).clicked() {
                    draft.zoom(factor, draft.view.center());
                }
            }
            if ui
                .button("Fit")
                .on_hover_text("Show the entire target and available prediction")
                .clicked()
            {
                draft.fit(self.preview.current(draft.revision));
            }
        });
    }

    fn inspector(&self, ui: &mut Ui, draft: &mut Draft) {
        ui.horizontal_wrapped(|ui| {
            let point_label = ui.label("Point");
            let mut index = draft.active.unwrap_or(0) + 1;
            if ui
                .add(
                    egui::DragValue::new(&mut index)
                        .range(1..=MAX_POINTS)
                        .speed(0.25),
                )
                .labelled_by(point_label.id)
                .on_hover_text("Select a point by number")
                .changed()
            {
                draft.select_point(index - 1, false);
            }
            let Some(i) = draft.active else {
                ui.weak("No points selected");
                return;
            };
            let p = draft.curve.points[i];
            ui.label(format!("{:.0} mV", p.mv));
            ui.separator();
            let target_label = ui.label("Target");
            let mut mhz = target(&p);
            if ui
                .add(
                    egui::DragValue::new(&mut mhz)
                        .range(0.0..=MAX_CLOCK)
                        .speed(1.0)
                        .max_decimals(2)
                        .suffix(" MHz"),
                )
                .labelled_by(target_label.id)
                .on_hover_text("Moves all selected targets by the same frequency difference")
                .changed()
            {
                draft.move_to(mhz);
            }
            ui.label(format!(
                "{:+.1} MHz offset",
                draft.curve.points[i].offset_mhz
            ));
            ui.separator();
            ui.label(format!("{} selected", draft.selected.len()));
            if ui
                .add_enabled(draft.selected.len() > 1, egui::Button::new("Flatten"))
                .on_hover_text("Set every selected target to the active point's frequency")
                .clicked()
            {
                draft.flatten();
            }
            let lock = if draft.curve.lock == (VfLock::Node { index: i }) {
                "Unlock point (L)"
            } else {
                "Lock point (L)"
            };
            if ui
                .button(lock)
                .on_hover_text("Use the selected target as the planner's clock ceiling")
                .clicked()
            {
                draft.toggle_lock();
            }
        });
    }

    fn render_plan(&mut self, ui: &mut Ui, draft: &Draft, store: &Store, key: Option<&DraftKey>) {
        ui.strong("Daemon plan");
        if let Some(preview) = self.preview.current(draft.revision) {
            let plan = &preview.plan;
            let scope = match plan.offset_api {
                OffsetApi::ClockOffsets => format!("graphics P{}", plan.pstate),
                OffsetApi::LegacyVfOffset => "legacy graphics domain".into(),
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("Offset {:+} MHz · {scope}", plan.offset_mhz));
                ui.separator();
                ui.label(match &plan.cap {
                    Some(cap) => {
                        format!(
                            "Clock cap {} MHz (range min {} MHz)",
                            cap.max_mhz, cap.min_mhz
                        )
                    }
                    None => "Clock cap unused".into(),
                });
                ui.separator();
                ui.label(format!("Max error {:.2} MHz", plan.max_abs_error_mhz));
                ui.label(format!("RMS error {:.2} MHz", plan.rms_error_mhz));
            });
            if let Some(i) = draft.active {
                ui.small(format!(
                    "Point {} · estimated {:.1} MHz · error {:+.1} MHz",
                    i + 1,
                    plan.predicted_mhz[i],
                    plan.error_mhz[i]
                ));
            }
            for note in &preview.clamp_notes {
                ui.colored_label(ui.visuals().warn_fg_color, format!("Clamp · {note}"));
            }
            ui.collapsing("Planner source and limitations", |ui| {
                let source = match &store.identity {
                    Some(id) if id.sim_mode => "simulated GPU capabilities",
                    Some(_) => "device-reported NVML capabilities",
                    None => "daemon capabilities, mode unverified",
                };
                let baseline = if draft.scanner_job.is_some() { "scanner candidate" } else { "synthetic baseline" };
                ui.label(format!("isgd vf-preview · {source} · {baseline}"));
                let offset = store.selected_caps().and_then(|caps| {
                    caps.offsets.iter().find(|offset| {
                        offset.domain == ClockDomain::Graphics
                            && offset.api == plan.offset_api
                            && offset.pstate == plan.pstate
                    })
                });
                if let Some(offset) = offset {
                    ui.label(format!(
                        "Capability readback · {scope} · current offset {:+} MHz · range {} to {} MHz",
                        offset.current_mhz, offset.min_mhz, offset.max_mhz
                    ));
                }
                for note in &plan.limitations {
                    ui.label(note);
                }
            });
            if plan.cap.is_some()
                && store
                    .selected_caps()
                    .is_some_and(|caps| !caps.locked_clock_readback)
            {
                let mut accept = self.accept_cap_for == Some(draft.revision);
                let consent = egui::Checkbox::new(
                    &mut accept,
                    "Accept driver acknowledgement for this cap and driver-default clocks on rollback",
                );
                if ui
                    .add_enabled(store.can_write(), consent)
                    .on_hover_text(
                        "Exact cap readback is unavailable. This choice applies to one trial.",
                    )
                    .changed()
                {
                    self.accept_cap_for = accept.then_some(draft.revision);
                }
            }
        } else {
            match &self.preview {
                Preview::Failed(rev, message) if *rev == draft.revision => {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Preview unavailable · {message}"),
                    );
                    if ui.button("Retry preview").clicked() {
                        self.preview = Preview::Idle;
                    }
                }
                _ if key.is_none() || !store.connected => {
                    ui.weak("Connect and select a GPU to calculate its NVML estimate.");
                }
                _ => {
                    ui.weak("Waiting for the server prediction for this target.");
                }
            }
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum VfMode {
    #[default]
    Scalar,
    Exact,
}

#[derive(Default)]
pub struct VfEditor {
    mode: VfMode,
    exact: VfExactSection,
    drafts: BTreeMap<DraftKey, Draft>,
    detached: Draft,
    scope: Option<(Option<DraftKey>, u64)>,
    capabilities: Option<DeviceCaps>,
    session: Session,
}

impl VfEditor {
    pub fn is_exact_mode(&self) -> bool {
        self.mode == VfMode::Exact
    }

    fn sync_exact_dirty(&self, store: &mut Store) {
        let exact_dirty = store.sim_mode() && self.exact.has_staged();
        if store.dirty("vf_exact") != exact_dirty {
            store.set_dirty("vf_exact", exact_dirty);
        }
    }

    pub fn hidden(&mut self, store: &mut Store) {
        self.exact.hidden(store);
        self.sync_exact_dirty(store);
    }

    pub fn scanner_draft(&mut self, store: &mut Store) -> Option<&VfCurve> {
        let key = self.sync(store)?;
        self.drafts.get(&key).map(|draft| &draft.curve)
    }

    pub fn import_scanner_curve(
        &mut self,
        store: &mut Store,
        key: &DraftKey,
        curve: VfCurve,
    ) -> bool {
        if self.sync(store).as_ref() != Some(key)
            || self.session.trial.is_some()
            || store.pending(TRIAL)
        {
            return false;
        }
        let Some(job) = store
            .scan
            .as_ref()
            .filter(|p| p.device == key.bdf && super::scanner::candidate(p).ok() == Some(&curve))
            .and_then(|p| p.job_id)
        else {
            return false;
        };
        let draft = self
            .drafts
            .get_mut(key)
            .expect("selected draft was initialized");
        draft.curve = curve;
        draft.scanner_job = Some(job);
        draft.revision += 1;
        draft.fit(None);
        self.mode = VfMode::Scalar;
        self.exact.hidden(store);
        self.sync_exact_dirty(store);
        self.session = Session::default();
        store.set_dirty("vf", true);
        true
    }

    fn sync(&mut self, store: &mut Store) -> Option<DraftKey> {
        let key = store.draft_key().filter(|_| store.connected);
        let scope = (key.clone(), store.selection_epoch());
        if self.scope.as_ref() != Some(&scope) {
            self.session = Session::default();
            if let Some(current) = &key {
                self.drafts
                    .retain(|id, _| id.bdf != current.bdf || id == current);
                self.drafts.entry(current.clone()).or_default();
            }
            self.scope = Some(scope);
        }
        let capabilities = store.selected_caps().filter(|_| key.is_some());
        if self.capabilities.as_ref() != capabilities {
            self.capabilities = capabilities.cloned();
            self.session.preview = Preview::Idle;
            self.session.accept_cap_for = None;
        }
        if let Some(id) = &key {
            let draft = self
                .drafts
                .get_mut(id)
                .expect("selected draft was initialized");
            self.session.receive(store, id, draft);
        }
        key
    }

    fn parts(&mut self, key: Option<&DraftKey>) -> (&mut Session, &mut Draft) {
        let draft = match key {
            Some(id) => self
                .drafts
                .get_mut(id)
                .expect("selected draft was initialized"),
            None => &mut self.detached,
        };
        (&mut self.session, draft)
    }

    pub fn toggle_lock(&mut self, store: &mut Store) {
        if self.mode != VfMode::Scalar {
            return;
        }
        let key = self.sync(store);
        let (_, draft) = self.parts(key.as_ref());
        draft.toggle_lock();
        if key.is_some() {
            store.set_dirty("vf", draft.revision != draft.submitted);
        }
    }

    pub fn apply(&mut self, store: &mut Store) {
        if self.mode != VfMode::Scalar {
            return;
        }
        let key = self.sync(store);
        let (session, draft) = self.parts(key.as_ref());
        session.start_trial(store, key.as_ref(), draft);
    }

    pub fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        let mut scalar_key = None;
        let chart_height = (ui.available_height() * 0.45).clamp(180.0, 510.0);
        let colors = if ui.visuals().dark_mode {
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
        egui::ScrollArea::vertical().id_salt("vf-scroll").auto_shrink([false, false]).show(ui, |ui| {
            ui.heading("Voltage / frequency");
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.mode, VfMode::Scalar, "Scalar planner (v0.3)");
                ui.selectable_value(&mut self.mode, VfMode::Exact, "Exact V/F table (v0.4)");
            });
            if self.mode == VfMode::Exact {
                self.exact.show(ui, store);
                return;
            }
            self.exact.hidden(store);
            let key = self.sync(store);
            let (session, draft) = self.parts(key.as_ref());
            ui.horizontal_wrapped(|ui| {
                if let Some(job) = draft.scanner_job {
                    ui.strong(format!("Scanner job {job} · 256 points"));
                } else {
                    ui.strong("Synthetic template · 256 points");
                    ui.separator();
                    ui.label("Measured V/F table unavailable");
                }
                if key.is_none() { ui.weak("Detached draft"); }
            });
            ui.add_space(4.0);
            session.navigation(ui, draft);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Solid · edited target").color(colors[0]));
                ui.label(RichText::new("Dashed · NVML prediction").color(colors[1]));
            });
            ui.push_id(key.as_ref().map(|k| (&k.bdf, &k.uuid, k.generation)), |ui| {
                session.plot(ui, draft, chart_height, colors);
            });
            ui.small("Drag a point to move the selection. Shift-click spans an interval. Shift-drag selects a box. Use the wheel to zoom and right-drag to pan.");
            session.inspector(ui, draft);
            if let VfLock::Node { index } = draft.curve.lock {
                ui.small(format!("Locked target · point {} · {:.0} mV · {:.1} MHz ceiling request",
                    index + 1, draft.curve.points[index].mv, target(&draft.curve.points[index])));
            }
            ui.separator();
            session.render_plan(ui, draft, store, key.as_ref());
            ui.horizontal_wrapped(|ui| {
                let reason = session.trial_block(store, key.as_ref(), draft);
                if ui.add_enabled(reason.is_none(), egui::Button::new("Start watchdog trial")).clicked() {
                    session.start_trial(store, key.as_ref(), draft);
                }
                if let Some(text) = reason { ui.weak(text); }
            });
            if !session.trial_feedback.is_empty() { ui.label(&session.trial_feedback); }
            scalar_key = key;
        });
        self.sync_exact_dirty(store);
        if let Some(id) = &scalar_key {
            let (session, draft) = self.parts(Some(id));
            let dirty = draft.revision != draft.submitted;
            if store.dirty("vf") != dirty {
                store.set_dirty("vf", dirty);
            }
            session.request_preview(store, id, draft);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Queued;
    use egui::{Event, Modifiers, RawInput, Rect};
    use isg_protocol::{
        ClockRange, DeviceIdentity, EffectiveRole, OffsetCaps, WatchdogStatus, WhoAmI, WriteSupport,
    };
    use std::time::Instant;

    fn caps(bdf: &str) -> DeviceCaps {
        DeviceCaps {
            identity: DeviceIdentity {
                bdf: bdf.parse().unwrap(),
                uuid: format!("SIM-{bdf}"),
                name: "Test GPU".into(),
                generation: 1,
            },
            driver: "test".into(),
            offsets: vec![OffsetCaps {
                domain: ClockDomain::Graphics,
                pstate: 0,
                api: OffsetApi::ClockOffsets,
                min_mhz: -180,
                max_mhz: 180,
                current_mhz: 0,
                step_mhz: Some(5),
                write_support: WriteSupport::Verified,
            }],
            locked_clocks: Some(ClockRange {
                min_mhz: 600,
                max_mhz: 2500,
            }),
            locked_clock_step_mhz: Some(15),
            locked_clock_readback: true,
            temperature_limit_c: None,
            power: None,
            fans: vec![],
            capabilities: BTreeMap::new(),
        }
    }

    fn simulator(readonly: bool) -> Store {
        let mut store = Store::new(readonly);
        store.online(
            1,
            Ok(WhoAmI {
                effective_role: EffectiveRole::Administrator,
                can_write: true,
                sim_mode: true,
            }),
        );
        store.devices = vec![caps("0000:01:00.0"), caps("0000:02:00.0")];
        let bdf = store.devices[0].identity.bdf.clone();
        store.select(&bdf);
        clear_watchdog(&mut store);
        store
    }

    fn clear_watchdog(store: &mut Store) {
        store.watchdog = Some(WatchdogStatus {
            device: store.selected.clone().unwrap(),
            observed_mono_ns: 0,
            transaction: None,
            phase: None,
            deadline_mono_ns: None,
            remaining_ms: None,
        });
    }

    fn send_preview(editor: &mut VfEditor, store: &mut Store) -> (Queued, VfPreview) {
        let key = editor.sync(store).unwrap();
        let (session, draft) = editor.parts(Some(&key));
        session.request_preview(store, &key, draft);
        let work = store.next_call(Instant::now()).unwrap();
        assert_eq!(work.call.method, "vf-preview");
        assert!(!work.call.write);
        let params: VfPreviewParams = serde_json::from_value(work.call.params.clone()).unwrap();
        let caps = store.selected_caps().unwrap();
        let plan = isg_vf_engine::approximate(&params.curve, caps, params.pstate).unwrap();
        let result = VfPreview {
            device: params.device,
            voltage_mv: params.curve.points.iter().map(|p| p.mv).collect(),
            target_mhz: params.curve.points.iter().map(target).collect(),
            plan,
            clamp_notes: vec!["Fixture clamp".into()],
        };
        (work, result)
    }

    fn finish_preview(editor: &mut VfEditor, store: &mut Store) {
        let (work, preview) = send_preview(editor, store);
        store.complete(work, Ok(serde_json::json!(preview)), Instant::now());
        editor.sync(store);
    }

    #[test]
    fn box_with_holes_preserves_relative_offsets_then_flattens_only_selected_rows() {
        let mut d = Draft::default();
        assert_eq!(d.curve.points.len(), 256);
        assert_eq!(
            (d.curve.points[0].mv, d.curve.points[255].mv),
            (600.0, 1110.0)
        );
        assert_eq!(
            (target(&d.curve.points[0]), target(&d.curve.points[255])),
            (750.0, 2535.0)
        );
        d.select_point(1, false);
        d.move_to(1200.0);
        d.select_point(2, false);
        d.move_to(768.0);
        d.select_box(PlotPoint::new(605, 780), PlotPoint::new(600, 700));
        assert_eq!(d.selected, BTreeSet::from([0, 2]));
        assert_eq!(d.active, Some(2));
        d.move_to(800.0);
        assert_eq!(d.curve.points[0].offset_mhz, 32.0);
        assert_eq!(d.curve.points[2].offset_mhz, 36.0);
        assert_eq!(target(&d.curve.points[1]), 1200.0);
        d.flatten();
        assert_eq!(target(&d.curve.points[0]), 800.0);
        assert_eq!(target(&d.curve.points[2]), 800.0);
        assert_eq!(target(&d.curve.points[1]), 1200.0);
        assert_eq!(d.curve.points[3].offset_mhz, 0.0);
        d.toggle_lock();
        assert_eq!(d.curve.lock, VfLock::Node { index: 2 });
        d.toggle_lock();
        assert_eq!(d.curve.lock, VfLock::None);
        d.select_box(PlotPoint::new(-1, -1), PlotPoint::new(1, 1));
        let revision = d.revision;
        d.move_to(3000.0);
        d.flatten();
        d.toggle_lock();
        assert_eq!(d.revision, revision);
    }

    #[test]
    fn old_lock_preview_and_changed_capabilities_cannot_authorize_a_trial() {
        let mut store = simulator(false);
        let mut editor = VfEditor::default();
        editor.toggle_lock(&mut store);
        let (old, previous) = send_preview(&mut editor, &mut store);
        editor.toggle_lock(&mut store); // Same numerical points, different planner ceiling.
        store.complete(old, Ok(serde_json::json!(previous)), Instant::now());
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        assert!(matches!(editor.session.preview, Preview::Idle));

        let (old, previous) = send_preview(&mut editor, &mut store);
        store.devices[0].offsets[0].max_mhz = 100;
        editor.sync(&mut store);
        store.complete(old, Ok(serde_json::json!(previous)), Instant::now());
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        finish_preview(&mut editor, &mut store);
        let id = store.draft_key().unwrap();
        let d = &editor.drafts[&id];
        assert!(editor.session.preview.current(d.revision).is_some());
        editor.apply(&mut store);
        assert!(store.pending(TRIAL));
    }

    #[test]
    fn malformed_or_wrong_device_preview_is_visible_as_an_error_and_blocks_apply() {
        let mut store = simulator(false);
        let mut editor = VfEditor::default();
        editor.toggle_lock(&mut store);
        let (work, mut response) = send_preview(&mut editor, &mut store);
        let key = store.draft_key().unwrap();
        let d = &editor.drafts[&key];
        let mut wrong = response.clone();
        wrong.device = store.devices[1].identity.bdf.clone();
        assert!(check_preview(serde_json::json!(wrong), &key, d).is_err());
        wrong = response.clone();
        wrong.plan.predicted_mhz.pop();
        assert!(check_preview(serde_json::json!(wrong), &key, d).is_err());
        response.target_mhz[10] += 3.0;
        store.complete(work, Ok(serde_json::json!(response)), Instant::now());
        editor.apply(&mut store);
        assert!(
            matches!(&editor.session.preview, Preview::Failed(_, msg) if msg.contains("edited target"))
        );
        assert!(!store.pending(TRIAL));
    }

    #[test]
    fn draft_survives_card_switch_but_preview_does_not_and_replacement_starts_clean() {
        let mut store = simulator(false);
        let mut editor = VfEditor::default();
        let a = store.devices[0].identity.bdf.clone();
        let b = store.devices[1].identity.bdf.clone();
        editor.toggle_lock(&mut store);
        finish_preview(&mut editor, &mut store);
        let key_a = store.draft_key().unwrap();
        store.select(&b);
        let key_b = editor.sync(&mut store).unwrap();
        assert_eq!(editor.drafts[&key_b].curve.lock, VfLock::None);
        store.select(&a);
        clear_watchdog(&mut store);
        editor.apply(&mut store);
        assert_eq!(
            editor.drafts[&key_a].curve.lock,
            VfLock::Node { index: 127 }
        );
        assert!(!store.pending(TRIAL));
        assert!(matches!(editor.session.preview, Preview::Idle));
        finish_preview(&mut editor, &mut store);
        store.devices[0].identity.generation += 1;
        store.devices[0].identity.uuid = "SIM-replacement".into();
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        assert!(!editor.drafts.contains_key(&key_a));
        assert_eq!(editor.drafts[&store.draft_key().unwrap()].revision, 0);
    }

    #[test]
    fn reconnect_preserves_device_edits_and_excludes_detached_changes_and_prior_plans() {
        let mut store = simulator(false);
        store.identity = Some(WhoAmI {
            effective_role: EffectiveRole::Monitor,
            can_write: false,
            sim_mode: true,
        });
        let original_devices = store.devices.clone();
        let key = store.draft_key().unwrap();
        let mut editor = VfEditor::default();
        editor.toggle_lock(&mut store);
        finish_preview(&mut editor, &mut store);
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        let original_curve = editor.drafts[&key].curve.clone();
        store.offline(1, "simulator disconnected".into());
        assert_eq!(editor.sync(&mut store), None);
        editor.detached.select_point(17, false);
        editor.detached.move_to(3500.0);
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        store.online(
            2,
            Ok(WhoAmI {
                effective_role: EffectiveRole::Administrator,
                can_write: true,
                sim_mode: true,
            }),
        );
        store.devices = original_devices;
        store.select(&key.bdf);
        clear_watchdog(&mut store);
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        assert_eq!(editor.drafts[&key].curve, original_curve);
        assert!(matches!(editor.session.preview, Preview::Idle));
        finish_preview(&mut editor, &mut store);
        editor.apply(&mut store);
        assert!(store.pending(TRIAL));
    }

    #[test]
    fn permissions_watchdog_and_one_trial_cap_consent_gate_the_actual_rpc() {
        let mut store = simulator(false);
        store.devices[0].locked_clock_readback = false;
        let mut editor = VfEditor::default();
        editor.toggle_lock(&mut store);
        finish_preview(&mut editor, &mut store);
        let key = store.draft_key().unwrap();
        let revision = editor.drafts[&key].revision;
        assert!(editor
            .session
            .preview
            .current(revision)
            .unwrap()
            .plan
            .cap
            .is_some());
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        editor.session.accept_cap_for = Some(revision);
        store.readonly = true;
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        store.readonly = false;
        store.watchdog = None;
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        clear_watchdog(&mut store);
        store.watchdog.as_mut().unwrap().transaction = Some("another-trial".into());
        editor.apply(&mut store);
        assert!(!store.pending(TRIAL));
        clear_watchdog(&mut store);
        editor.apply(&mut store);
        let work = store.next_call(Instant::now()).unwrap();
        assert!(work.call.write);
        assert_eq!(work.call.method, "vf");
        let request: VfRequest = serde_json::from_value(work.call.params.clone()).unwrap();
        let VfRequest::Apply {
            device,
            curve,
            pstate,
            transaction,
            accept_driver_ack_and_default_reset,
        } = request
        else {
            panic!("expected V/F trial")
        };
        assert_eq!(device, key.bdf);
        assert_eq!(pstate, 0);
        assert_eq!(curve, editor.drafts[&key].curve);
        assert!(accept_driver_ack_and_default_reset);
        assert!(editor.session.accept_cap_for.is_none());
        editor.toggle_lock(&mut store);
        store.complete(
            work,
            Ok(serde_json::json!(ApplyReport {
                transaction,
                bdf: device,
                outcome: ApplyOutcome::Applied,
                steps: vec![],
                restored: 0,
                required: 1,
                pending_confirmation: true,
            })),
            Instant::now(),
        );
        editor.sync(&mut store);
        assert_eq!(editor.drafts[&key].submitted, revision);
        assert_ne!(editor.drafts[&key].revision, revision);
        assert!(editor
            .session
            .trial_feedback
            .contains("accepted watchdog trial"));
    }

    #[test]
    fn full_view_renders_server_metrics_and_trial_button_submits_the_previewed_curve() {
        let ctx = egui::Context::default();
        let mut store = simulator(false);
        let mut editor = VfEditor::default();
        editor.toggle_lock(&mut store);
        let (work, preview) = send_preview(&mut editor, &mut store);
        let expected_rms = format!("RMS error {:.2} MHz", preview.plan.rms_error_mhz);
        let expected_max = format!("Max error {:.2} MHz", preview.plan.max_abs_error_mhz);
        store.complete(work, Ok(serde_json::json!(preview)), Instant::now());
        let mut frame = |events| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1240.0, 900.0))),
                events,
                ..Default::default()
            };
            ctx.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| editor.show(ui, &mut store));
            })
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    t.visual_bounding_rect().center(),
                )),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>()
        };
        frame(vec![]);
        let texts = frame(vec![]);
        for label in [
            "Synthetic template · 256 points",
            "Measured V/F table unavailable",
            "Dashed · NVML prediction",
            "Solid · edited target",
            "Clamp · Fixture clamp",
            &expected_rms,
            &expected_max,
        ] {
            assert!(texts.contains_key(label), "missing rendered label {label}");
        }
        let point = texts["Start watchdog trial"];
        for pressed in [true, false] {
            frame(vec![
                Event::PointerMoved(point),
                Event::PointerButton {
                    pos: point,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        assert!(store.pending(TRIAL));
        let request = store.next_call(Instant::now()).unwrap();
        let key = store.draft_key().unwrap();
        assert_eq!(
            request.call.params["curve"],
            serde_json::json!(editor.drafts[&key].curve)
        );
    }

    #[derive(Default)]
    struct Chart {
        ctx: egui::Context,
        draft: Draft,
        session: Session,
    }

    impl Chart {
        fn frame(&mut self, events: Vec<Event>, modifiers: Modifiers) -> PlotTransform {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1180.0, 600.0))),
                events,
                modifiers,
                ..Default::default()
            };
            let mut transform = None;
            let _ = self.ctx.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    transform = Some(self.session.plot(
                        ui,
                        &mut self.draft,
                        450.0,
                        [Color32::WHITE, Color32::GOLD],
                    ));
                });
            });
            transform.unwrap()
        }

        fn button(
            &mut self,
            pos: Pos2,
            button: PointerButton,
            pressed: bool,
            modifiers: Modifiers,
        ) {
            self.frame(
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers,
                    },
                ],
                modifiers,
            );
        }

        fn click(&mut self, pos: Pos2, modifiers: Modifiers) {
            self.button(pos, PointerButton::Primary, true, modifiers);
            self.button(pos, PointerButton::Primary, false, modifiers);
        }

        fn drag(&mut self, from: Pos2, to: Pos2, button: PointerButton, modifiers: Modifiers) {
            self.button(from, button, true, modifiers);
            self.frame(vec![Event::PointerMoved(to)], modifiers);
            self.button(to, button, false, modifiers);
        }
    }

    #[test]
    fn headless_plot_click_group_drag_box_wheel_and_pan_use_the_visible_axes() {
        let mut chart = Chart::default();
        let none = Modifiers::NONE;
        chart.frame(vec![], none);
        let tr = chart.frame(vec![], none);
        let at = |x, y| tr.position_from_point(&PlotPoint::new(x, y));
        let at_row = |i: u32| at(600.0 + 2.0 * f64::from(i), 750.0 + 7.0 * f64::from(i));
        chart.drag(
            at_row(33),
            at_row(33) - egui::vec2(0.0, 20.0),
            PointerButton::Primary,
            none,
        );
        assert_eq!(chart.draft.active, Some(33));
        assert!(chart.draft.curve.points[33].offset_mhz > 20.0);
        assert_eq!(chart.draft.curve.points[32].offset_mhz, 0.0);
        chart.click(at_row(50), none);
        chart.click(at_row(56), Modifiers::SHIFT);
        assert_eq!(chart.draft.selected, (50..=56).collect());
        chart.drag(
            at_row(53),
            at_row(53) - egui::vec2(0.0, 32.0),
            PointerButton::Primary,
            none,
        );
        let shift = chart.draft.curve.points[53].offset_mhz;
        assert!(shift > 20.0);
        assert!((50..=56).all(|i| chart.draft.curve.points[i].offset_mhz == shift));
        assert_eq!(chart.draft.curve.points[57].offset_mhz, 0.0);
        chart.drag(
            at(800.5, 1530.0),
            at(812.5, 1410.0),
            PointerButton::Primary,
            Modifiers::SHIFT,
        );
        assert_eq!(chart.draft.selected, (101..=106).collect());
        let before = chart.draft.view;
        let pointer = at_row(140);
        chart.frame(
            vec![
                Event::PointerMoved(pointer),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 32.0),
                    modifiers: none,
                },
            ],
            none,
        );
        assert!(chart.draft.view.width() < before.width());
        let center = chart.draft.view.center();
        chart.drag(
            pointer,
            pointer + egui::vec2(42.0, -15.0),
            PointerButton::Secondary,
            none,
        );
        assert!(chart.draft.view.center().x < center.x);
        assert_eq!(chart.draft.curve.points[53].offset_mhz, shift);
    }

    #[test]
    fn exact_mode_toggle_disables_scalar_shortcuts_and_preserves_scalar_default() {
        let ctx = egui::Context::default();
        let mut store = simulator(false);
        let mut editor = VfEditor::default();
        assert_eq!(editor.mode, VfMode::Scalar);
        let run = |editor: &mut VfEditor, store: &mut Store, events: Vec<Event>| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1240.0, 900.0))),
                events,
                ..Default::default()
            };
            ctx.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| editor.show(ui, store));
            })
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    t.visual_bounding_rect().center(),
                )),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>()
        };

        let _ = run(&mut editor, &mut store, vec![]);
        let scalar_texts = run(&mut editor, &mut store, vec![]);
        assert!(scalar_texts.contains_key("Scalar planner (v0.3)"));
        assert!(scalar_texts.contains_key("Exact V/F table (v0.4)"));
        assert!(scalar_texts.contains_key("Synthetic template · 256 points"));
        assert!(scalar_texts.contains_key("Measured V/F table unavailable"));
        assert!(scalar_texts.contains_key("Start watchdog trial"));
        // Drain any scalar vf-preview call; verify zero v0.4 VfExact calls occurred in Scalar mode.
        assert!(!store.gpu_in_flight_in(crate::state::GpuScope::VfExact));

        let exact_pos = scalar_texts["Exact V/F table (v0.4)"];
        for pressed in [true, false] {
            run(
                &mut editor,
                &mut store,
                vec![
                    Event::PointerMoved(exact_pos),
                    Event::PointerButton {
                        pos: exact_pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        assert_eq!(editor.mode, VfMode::Exact);
        assert!(store.gpu_pending_in(
            crate::state::GpuScope::VfExact,
            crate::state::GpuMethod::Inventory
        ));

        let key = store.draft_key().unwrap();
        let before_lock = editor.drafts[&key].curve.lock.clone();
        let before_rev = editor.drafts[&key].revision;
        editor.toggle_lock(&mut store);
        editor.apply(&mut store);
        assert_eq!(editor.drafts[&key].curve.lock, before_lock);
        assert_eq!(editor.drafts[&key].revision, before_rev);
        assert!(!store.pending(TRIAL));

        editor.hidden(&mut store);
        let scalar_pos = run(&mut editor, &mut store, vec![])["Scalar planner (v0.3)"];
        for pressed in [true, false] {
            run(
                &mut editor,
                &mut store,
                vec![
                    Event::PointerMoved(scalar_pos),
                    Event::PointerButton {
                        pos: scalar_pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        assert_eq!(editor.mode, VfMode::Scalar);
        assert!(!editor.is_exact_mode());
        editor.toggle_lock(&mut store);
        assert_ne!(editor.drafts[&key].curve.lock, before_lock);
    }

    #[test]
    fn exact_mode_accessor_and_dirty_flag_track_staged_edits() {
        let ctx = egui::Context::default();
        let mut store = simulator(false);
        let mut editor = VfEditor::default();
        assert!(!editor.is_exact_mode());
        assert!(!store.dirty("vf_exact"));

        let run = |editor: &mut VfEditor, store: &mut Store| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1240.0, 900.0))),
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| editor.show(ui, store));
            });
        };

        editor.mode = VfMode::Exact;
        assert!(editor.is_exact_mode());
        run(&mut editor, &mut store);
        assert!(!store.dirty("vf_exact"));

        editor.exact.stage_point_for_test(7, 30);
        assert!(editor.exact.has_staged());
        run(&mut editor, &mut store);
        assert!(store.dirty("vf_exact"));

        editor.exact.clear_staged_for_test();
        assert!(!editor.exact.has_staged());
        run(&mut editor, &mut store);
        assert!(!store.dirty("vf_exact"));

        editor.mode = VfMode::Scalar;
        assert!(!editor.is_exact_mode());
    }

    #[test]
    fn vf_exact_dirty_flag_clears_on_disconnect_hardware_reconnect_and_new_sim_epoch() {
        let ctx = egui::Context::default();
        let mut store = simulator(false);
        let mut editor = VfEditor::default();
        assert!(!editor.is_exact_mode());
        let run = |editor: &mut VfEditor, store: &mut Store| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1240.0, 900.0))),
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| editor.show(ui, store));
            });
        };

        // Stage Exact V/F edit on sim epoch 1; switching to Scalar or hiding preserves it on the same session.
        editor.mode = VfMode::Exact;
        run(&mut editor, &mut store);
        editor.exact.stage_point_for_test(7, 30);
        run(&mut editor, &mut store);
        assert!(store.dirty("vf_exact"));

        editor.mode = VfMode::Scalar;
        run(&mut editor, &mut store);
        assert!(editor.exact.has_staged());
        assert!(store.dirty("vf_exact"));

        editor.hidden(&mut store);
        assert!(editor.exact.has_staged());
        assert!(store.dirty("vf_exact"));

        // Disconnect while hidden must clear staged edits and never re-inject "vf_exact" dirty.
        store.offline(1, "disconnected".into());
        assert!(!store.dirty("vf_exact"));
        editor.hidden(&mut store);
        assert!(!editor.exact.has_staged());
        assert!(!store.dirty("vf_exact"));

        // Reconnect to hardware directly while in Scalar mode must clear sim epoch-2 staged edits.
        store.online(
            2,
            Ok(WhoAmI {
                effective_role: EffectiveRole::Administrator,
                can_write: true,
                sim_mode: true,
            }),
        );
        editor.mode = VfMode::Exact;
        run(&mut editor, &mut store);
        editor.exact.stage_point_for_test(9, -15);
        run(&mut editor, &mut store);
        assert!(store.dirty("vf_exact"));
        editor.mode = VfMode::Scalar;
        run(&mut editor, &mut store);
        assert!(store.dirty("vf_exact"));

        store.offline(2, "lost".into());
        store.online(
            3,
            Ok(WhoAmI {
                effective_role: EffectiveRole::Administrator,
                can_write: true,
                sim_mode: false,
            }),
        );
        run(&mut editor, &mut store);
        assert!(!editor.exact.has_staged());
        assert!(!store.dirty("vf_exact"));

        // Direct sim epoch-4 -> sim epoch-5 reconnect while hidden must clear stale staged edits.
        store.offline(3, "lost".into());
        store.online(
            4,
            Ok(WhoAmI {
                effective_role: EffectiveRole::Administrator,
                can_write: true,
                sim_mode: true,
            }),
        );
        editor.mode = VfMode::Exact;
        run(&mut editor, &mut store);
        editor.exact.stage_point_for_test(11, 20);
        run(&mut editor, &mut store);
        assert!(store.dirty("vf_exact"));
        editor.hidden(&mut store);
        assert!(store.dirty("vf_exact"));

        store.offline(4, "lost".into());
        store.online(
            5,
            Ok(WhoAmI {
                effective_role: EffectiveRole::Administrator,
                can_write: true,
                sim_mode: true,
            }),
        );
        editor.hidden(&mut store);
        assert!(!editor.exact.has_staged());
        assert!(!store.dirty("vf_exact"));

        // Disconnect while showing Scalar mode must also clear staged edits without re-injecting dirty.
        editor.mode = VfMode::Exact;
        run(&mut editor, &mut store);
        editor.exact.stage_point_for_test(12, 10);
        run(&mut editor, &mut store);
        assert!(store.dirty("vf_exact"));
        editor.mode = VfMode::Scalar;
        run(&mut editor, &mut store);
        assert!(store.dirty("vf_exact"));

        store.offline(5, "lost".into());
        run(&mut editor, &mut store);
        assert!(!editor.exact.has_staged());
        assert!(!store.dirty("vf_exact"));
    }
}
