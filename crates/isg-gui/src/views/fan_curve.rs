use crate::state::{DraftKey, Store};
use egui::{Color32, PointerButton, Pos2, Sense, Stroke};
use egui_plot::{HLine, Line, LineStyle, Plot, PlotPoint, PlotTransform, Points, Polygon, VLine};
use isg_fan_engine::{fan_release_action, FanController, FanRelease, DEFAULT_INTERVAL_MS};
use isg_protocol::{
    DeviceIdentity, FanCaps, FanMode, FanOwner, FanPoint, FanPolicy, PciBdf, Setting,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const STATUS_KEY: &str = "fan.editor.status";
const POLL_PERIOD: Duration = Duration::from_secs(1);
const STATUS_MAX_AGE: Duration = Duration::from_secs(3);
const MAX_NODES: usize = 8;

#[derive(Deserialize)]
struct IndexedPolicy {
    index: u32,
    policy: FanPolicy,
}

// An explicit null is the daemon's automatic-mode readback. A missing field is
// a malformed reply and must never grant authority to acquire the channel.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Observed {
    Fan {
        index: u32,
        #[serde(deserialize_with = "Option::deserialize")]
        percent: Option<u8>,
    },
}

#[derive(Deserialize)]
struct FanStatus {
    device: PciBdf,
    settings: Vec<Observed>,
    owners: Vec<FanOwner>,
    active: Vec<IndexedPolicy>,
    saved: Vec<(u32, FanPolicy)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ownership {
    Unknown,
    Firmware,
    Isg(u8),
    External(u8),
}

impl Ownership {
    fn label(self) -> String {
        match self {
            Self::Unknown => "Ownership unavailable".into(),
            Self::Firmware => "Firmware automatic".into(),
            Self::Isg(p) => format!("ISG manual · {p}%"),
            Self::External(p) => format!("External manual · {p}%"),
        }
    }
}

impl FanStatus {
    fn ownership(&self, device: &DeviceIdentity, index: u32) -> Ownership {
        if self.device != device.bdf {
            return Ownership::Unknown;
        }
        let mut readings = self.settings.iter().filter_map(|reading| match *reading {
            Observed::Fan { index: i, percent } if i == index => Some(percent),
            _ => None,
        });
        let Some(percent) = readings.next() else {
            return Ownership::Unknown;
        };
        if readings.next().is_some() || percent.is_some_and(|v| v > 100) {
            return Ownership::Unknown;
        }
        let Some(p) = percent else {
            return Ownership::Firmware;
        };
        let mut records = self.owners.iter().filter(|owner| owner.index == index);
        let Some(owner) = records.next() else {
            return Ownership::External(p);
        };
        if records.next().is_some() || owner.identity.generation != device.generation {
            return Ownership::Unknown;
        }
        match fan_release_action(owner, device, &Setting::Fan { index, percent }) {
            Ok(FanRelease::Restore(_)) => Ownership::Isg(p),
            Ok(FanRelease::External) => Ownership::External(p),
            _ => Ownership::Unknown,
        }
    }

    fn active(&self, index: u32) -> Option<&FanPolicy> {
        self.active
            .iter()
            .find(|p| p.index == index)
            .map(|p| &p.policy)
    }

    fn policy(&self, index: u32) -> Option<&FanPolicy> {
        self.active(index)
            .or_else(|| self.saved.iter().find(|(i, _)| *i == index).map(|(_, p)| p))
    }
}

fn point(temp_c: f64, percent: f64) -> FanPoint {
    FanPoint { temp_c, percent }
}

fn starter(caps: &FanCaps) -> FanPolicy {
    let max = f64::from(upper_limit(caps).min(100));
    FanPolicy {
        nodes: vec![point(40.0, 0.0), point(65.0, max * 0.5), point(85.0, max)],
        mode: FanMode::Linear,
        hysteresis_c: 3.0,
        interval_ms: DEFAULT_INTERVAL_MS,
        force_refresh: false,
        zero_auto: true,
    }
}

fn upper_limit(caps: &FanCaps) -> u8 {
    if caps.max_percent == 0 {
        100
    } else {
        caps.max_percent
    }
}

fn preview_controller(
    policy: &FanPolicy,
    caps: &FanCaps,
) -> isg_protocol::IsgResult<FanController> {
    // The raw mathematical curve can also be inspected on a read-only fan.
    FanController::new(
        policy.clone(),
        FanCaps {
            manual: true,
            restore_auto: true,
            ..caps.clone()
        },
    )
}

struct ChannelDraft {
    policy: FanPolicy,
    dirty: bool,
    selected: Option<usize>,
    drag: Option<(usize, PlotPoint)>,
    message: String,
}

impl ChannelDraft {
    fn new(caps: &FanCaps) -> Self {
        Self {
            policy: starter(caps),
            dirty: false,
            selected: Some(0),
            drag: None,
            message: String::new(),
        }
    }

    fn load(&mut self, caps: &FanCaps, status: &FanStatus) {
        let mut policy = status
            .policy(caps.index)
            .cloned()
            .unwrap_or_else(|| starter(caps));
        if let Err(error) = preview_controller(&policy, caps) {
            self.message = format!("Invalid reported fan policy ({})", error.message);
            return;
        }
        // The daemon stably sorts by temperature before evaluating; preserve the
        // order of equal-temperature points when a CLI-supplied policy is loaded.
        policy
            .nodes
            .sort_by(|a, b| a.temp_c.partial_cmp(&b.temp_c).unwrap());
        if self.policy != policy {
            self.policy = policy;
            self.drag = None;
            self.selected = self
                .policy
                .nodes
                .len()
                .checked_sub(1)
                .map(|last| self.selected.unwrap_or(0).min(last));
        }
        self.dirty = false;
    }

    fn move_node(&mut self, index: usize, to: FanPoint) {
        let nodes = &mut self.policy.nodes;
        if index >= nodes.len() || !to.temp_c.is_finite() || !to.percent.is_finite() {
            return;
        }
        let left = index
            .checked_sub(1)
            .map(|i| nodes[i])
            .unwrap_or(point(-f64::MAX, 0.0));
        let right = nodes
            .get(index + 1)
            .copied()
            .unwrap_or(point(f64::MAX, 100.0));
        let bounded = point(
            to.temp_c.clamp(left.temp_c, right.temp_c),
            to.percent.clamp(left.percent, right.percent),
        );
        if nodes[index] != bounded {
            nodes[index] = bounded;
            self.dirty = true;
        }
    }

    fn insert(&mut self, to: FanPoint) {
        let nodes = &mut self.policy.nodes;
        if nodes.len() >= MAX_NODES || !to.temp_c.is_finite() || !to.percent.is_finite() {
            return;
        }
        let index = nodes.partition_point(|p| p.temp_c <= to.temp_c);
        let low = index.checked_sub(1).map_or(0.0, |i| nodes[i].percent);
        let high = nodes.get(index).map_or(100.0, |p| p.percent);
        nodes.insert(index, point(to.temp_c, to.percent.clamp(low, high)));
        self.selected = Some(index);
        self.drag = None;
        self.dirty = true;
    }

    fn insert_near_selection(&mut self) {
        let nodes = &self.policy.nodes;
        let new = match nodes.as_slice() {
            [] => point(55.0, 40.0),
            [p] => point(p.temp_c + 10.0, p.percent),
            _ => {
                let i = self.selected.unwrap_or(0).min(nodes.len() - 2);
                let (a, b) = (nodes[i], nodes[i + 1]);
                point(a.temp_c.midpoint(b.temp_c), a.percent.midpoint(b.percent))
            }
        };
        self.insert(new);
    }

    fn remove(&mut self) {
        if let Some(i) = self.selected.filter(|&i| i < self.policy.nodes.len()) {
            self.policy.nodes.remove(i);
            self.selected = self
                .policy
                .nodes
                .len()
                .checked_sub(1)
                .map(|last| i.min(last));
            self.drag = None;
            self.dirty = true;
        }
    }
}

#[derive(Default)]
struct DeviceDraft {
    channel: Option<u32>,
    fans: BTreeMap<u32, ChannelDraft>,
}

#[derive(Default)]
struct Remote {
    scope: Option<(u64, u64, DraftKey)>,
    status: Option<(Instant, FanStatus)>,
    device_modes_at_read: BTreeMap<u32, Option<u8>>,
    read_sent: Option<Instant>,
    last_poll: Option<Instant>,
    discard_read: bool,
    writes: BTreeMap<u32, Action>,
    error: String,
}

impl Remote {
    fn fresh(&self) -> Option<&FanStatus> {
        self.status
            .as_ref()
            .filter(|(t, _)| t.elapsed() <= STATUS_MAX_AGE)
            .map(|(_, s)| s)
    }

    fn invalidate(&mut self) {
        self.status = None;
        self.device_modes_at_read.clear();
        self.last_poll = None;
        self.discard_read = self.read_sent.is_some();
    }

    fn ownership(&self, store: &Store, device: &DeviceIdentity, index: u32) -> Ownership {
        let Some(fans) = self.fresh() else {
            return Ownership::Unknown;
        };
        let owner = fans.ownership(device, index);
        let observed = match owner {
            Ownership::Firmware => Some(None),
            Ownership::Isg(p) | Ownership::External(p) => Some(Some(p)),
            Ownership::Unknown => return Ownership::Unknown,
        };
        let current = store
            .status
            .as_ref()
            .filter(|s| s.identity == *device)
            .and_then(|s| {
                s.settings.iter().find_map(|v| match v {
                    Setting::Fan { index: i, percent } if *i == index => Some(*percent),
                    _ => None,
                })
            });
        // A general poll delivered after the joint fan/owner read can reveal an
        // external takeover. An older, unchanged general duty can legitimately
        // differ on a rapidly moving software curve.
        if current != self.device_modes_at_read.get(&index).copied() && current != observed {
            return Ownership::Unknown;
        }
        owner
    }

    fn decode_status(&mut self, device: &PciBdf, reply: Value) -> Option<(Instant, FanStatus)> {
        let sent = self.read_sent.take()?;
        if std::mem::take(&mut self.discard_read) {
            return None;
        }
        let result = match rpc_error(&reply) {
            Some(error) => Err(error.to_owned()),
            None => serde_json::from_value::<FanStatus>(reply)
                .map_err(|e| format!("Invalid fan status ({e})")),
        };
        match result {
            Ok(status) if status.device == *device && sent.elapsed() <= STATUS_MAX_AGE => {
                self.error.clear();
                Some((sent, status))
            }
            other => {
                self.status = None;
                self.error = other
                    .err()
                    .unwrap_or_else(|| "Fan status expired or belongs to another GPU.".into());
                None
            }
        }
    }
}

enum Action {
    Configure(FanPolicy),
    Release,
}

fn write_key(index: u32) -> String {
    format!("fan.editor.write.{index}")
}

fn rpc_error(reply: &Value) -> Option<&str> {
    reply
        .get("error")
        .map(|e| e["message"].as_str().unwrap_or("Fan request failed"))
}

#[derive(Default)]
pub struct FanEditor {
    devices: BTreeMap<DraftKey, DeviceDraft>,
    remote: Remote,
}

impl FanEditor {
    fn synchronize(&mut self, store: &mut Store) -> Option<DraftKey> {
        let key = store.draft_key();
        let scope = key
            .clone()
            .filter(|_| store.connected)
            .map(|k| (store.connection_epoch(), store.selection_epoch(), k));
        if self.remote.scope != scope {
            if let Some((_, _, previous)) = &self.remote.scope {
                if let Some(board) = self.devices.get_mut(previous) {
                    for fan in board.fans.values_mut() {
                        fan.drag = None;
                    }
                }
            }
            self.remote = Remote {
                scope,
                ..Remote::default()
            };
        }
        let key = key?;
        let caps = store.selected_caps()?.fans.clone();
        self.devices
            .retain(|other, _| other.bdf != key.bdf || *other == key);
        let board = self.devices.entry(key.clone()).or_default();
        if !caps.iter().any(|f| Some(f.index) == board.channel) {
            board.channel = caps.first().map(|f| f.index);
        }
        for cap in &caps {
            board
                .fans
                .entry(cap.index)
                .or_insert_with(|| ChannelDraft::new(cap));
        }
        if store.connected {
            let completed: Vec<_> = self
                .remote
                .writes
                .keys()
                .copied()
                .filter_map(|i| store.take_reply(&write_key(i)).map(|reply| (i, reply)))
                .collect();
            for (index, reply) in completed {
                if let (Some(action), Some(draft)) = (
                    self.remote.writes.remove(&index),
                    board.fans.get_mut(&index),
                ) {
                    acknowledge(draft, action, &key.bdf, index, &reply);
                }
                // A status read already in flight could precede this write.
                self.remote.invalidate();
            }
            if let Some((sent, status)) = store
                .take_reply(STATUS_KEY)
                .and_then(|reply| self.remote.decode_status(&key.bdf, reply))
            {
                for cap in &caps {
                    let draft = board.fans.get_mut(&cap.index).unwrap();
                    if !draft.dirty
                        && draft.drag.is_none()
                        && !self.remote.writes.contains_key(&cap.index)
                    {
                        draft.load(cap, &status);
                    }
                }
                self.remote.status = Some((sent, status));
                self.remote.device_modes_at_read = store
                    .status
                    .iter()
                    .filter(|s| DraftKey::from(&s.identity) == key)
                    .flat_map(|s| &s.settings)
                    .filter_map(|v| match v {
                        Setting::Fan { index, percent } => Some((*index, *percent)),
                        _ => None,
                    })
                    .collect();
            }
            if self.remote.read_sent.is_none()
                && self
                    .remote
                    .last_poll
                    .is_none_or(|t| t.elapsed() >= POLL_PERIOD)
                && store.request(
                    STATUS_KEY,
                    "fan",
                    json!({"op":"status","device":key.bdf}),
                    false,
                )
            {
                let now = Instant::now();
                self.remote.read_sent = Some(now);
                self.remote.last_poll = Some(now);
            }
        }
        store.set_dirty("fan", board.fans.values().any(|f| f.dirty));
        Some(key)
    }

    // Recheck at dispatch, including when the shell invokes the Apply shortcut.
    fn actions(&self, store: &Store, key: &DraftKey, cap: &FanCaps) -> (bool, bool) {
        if !store.can_write()
            || key.uuid.is_empty()
            || store.draft_key().as_ref() != Some(key)
            || self.remote.scope.as_ref()
                != Some(&(
                    store.connection_epoch(),
                    store.selection_epoch(),
                    key.clone(),
                ))
            || self.remote.writes.contains_key(&cap.index)
        {
            return (false, false);
        }
        let (Some(device), Some(readback), Some(fans), Some(board)) = (
            store.selected_caps(),
            store.status.as_ref(),
            self.remote.fresh(),
            self.devices.get(key),
        ) else {
            return (false, false);
        };
        let Some(draft) = board.fans.get(&cap.index) else {
            return (false, false);
        };
        if device.identity != readback.identity
            || readback.maintenance
            || !device.fans.contains(cap)
            || !cap.restore_auto
        {
            return (false, false);
        }
        let owner = self.remote.ownership(store, &device.identity, cap.index);
        if matches!(owner, Ownership::External(_) | Ownership::Unknown) {
            return (false, false);
        }
        let active = fans.active(cap.index).is_some();
        let apply = cap.manual
            && !draft.policy.nodes.is_empty()
            && (draft.dirty || !active)
            && FanController::new(draft.policy.clone(), cap.clone()).is_ok();
        (apply, active || matches!(owner, Ownership::Isg(_)))
    }

    fn send(&mut self, store: &mut Store, key: &DraftKey, release: bool) {
        let Some(index) = self.devices.get(key).and_then(|d| d.channel) else {
            return;
        };
        let Some(cap) = store
            .selected_caps()
            .and_then(|d| d.fans.iter().find(|f| f.index == index))
        else {
            return;
        };
        let (can_apply, can_release) = self.actions(store, key, cap);
        let (action, params) = if release && can_release {
            (
                Action::Release,
                json!({"op":"auto","device":key.bdf,"index":index}),
            )
        } else if !release && can_apply {
            let policy = self.devices[key].fans[&index].policy.clone();
            let params = json!({"op":"configure","device":key.bdf,"index":index,"policy":policy});
            (Action::Configure(policy), params)
        } else {
            return;
        };
        if store.request(&write_key(index), "fan", params, true) {
            self.remote.writes.insert(index, action);
        }
    }

    pub fn apply(&mut self, store: &mut Store) {
        if let Some(key) = self.synchronize(store) {
            self.send(store, &key, false);
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, store: &mut Store) {
        ui.heading("Fan curves");
        let Some(key) = self.synchronize(store) else {
            ui.label("Select a GPU to edit its fan channels.");
            return;
        };
        let Some(device) = store.selected_caps() else {
            return;
        };
        if device.fans.is_empty() {
            ui.label("This GPU reports no fan channels.");
            return;
        }
        ui.ctx().request_repaint_after(POLL_PERIOD);
        let mut release = None;
        egui::ScrollArea::vertical()
            .id_salt("fan-editor-scroll")
            .show(ui, |ui| {
                let board = self.devices.get_mut(&key).unwrap();
                ui.horizontal_wrapped(|ui| {
                    ui.strong("Output channel");
                    for cap in &device.fans {
                        let label = if board.fans[&cap.index].dirty {
                            format!("Fan {} *", cap.index)
                        } else {
                            format!("Fan {}", cap.index)
                        };
                        ui.selectable_value(&mut board.channel, Some(cap.index), label);
                    }
                });
                let Some(cap) = device.fans.iter().find(|f| Some(f.index) == board.channel) else {
                    return;
                };
                let status = self.remote.fresh();
                let ownership = self.remote.ownership(store, &device.identity, cap.index);
                ui.horizontal_wrapped(|ui| {
                    ui.strong(ownership.label());
                    if let Some(s) = status {
                        ui.separator();
                        ui.label(if let Some(policy) = s.active(cap.index) {
                            if policy.nodes.is_empty() {
                                "Active policy has no nodes"
                            } else {
                                "Software policy running"
                            }
                        } else if s.policy(cap.index).is_some() {
                            "Saved policy · inactive"
                        } else if board.fans[&cap.index].dirty {
                            "Unapplied local draft"
                        } else {
                            "Local starter curve"
                        });
                    }
                });
                if !self.remote.error.is_empty() {
                    ui.label(&self.remote.error);
                }
                ui.small(format!(
                    "{} · GPU core temperature → hardware fan {}",
                    key.bdf, cap.index
                ));
                show_fan_speed(ui, store, &key, cap.index);
                let temperature = core_temperature(store, &key);
                let draft = board.fans.get_mut(&cap.index).unwrap();
                ui.push_id((&key.bdf, &key.uuid, key.generation, cap.index), |ui| {
                    let (heat, cool) = colors(ui);
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(heat, "━ Heating demand");
                        if cooling_offset(&draft.policy) > 0.0 {
                            ui.colored_label(cool, "┄ Cooling hold limit");
                        }
                        if let Some(temp) = temperature {
                            ui.label(format!("GPU core {temp:.1} °C"));
                        }
                    });
                    curve_plot(ui, draft, cap, temperature);
                    node_controls(ui, draft);
                    ui.separator();
                    policy_controls(ui, draft, cap);
                    if draft.dirty
                        && ui
                            .add_enabled(status.is_some(), egui::Button::new("Discard edits"))
                            .clicked()
                    {
                        draft.load(cap, status.unwrap());
                        draft.message.clear();
                    }
                });
                if !draft.message.is_empty() {
                    ui.label(&draft.message);
                }
                let (can_apply, can_release) = self.actions(store, &key, cap);
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(can_apply, egui::Button::new("Apply fan curve"))
                        .clicked()
                    {
                        release = Some(false);
                    }
                    if ui
                        .add_enabled(can_release, egui::Button::new("Return to firmware"))
                        .clicked()
                    {
                        release = Some(true);
                    }
                    if self.remote.writes.contains_key(&cap.index) {
                        ui.spinner();
                        ui.label("Waiting for daemon");
                    }
                });
            });
        if let Some(release) = release {
            self.send(store, &key, release);
        }
        store.set_dirty("fan", self.devices[&key].fans.values().any(|fan| fan.dirty));
    }
}

fn acknowledge(draft: &mut ChannelDraft, action: Action, bdf: &PciBdf, index: u32, reply: &Value) {
    if let Some(error) = rpc_error(reply) {
        draft.message = error.into();
        return;
    }
    if reply["device"].as_str() == Some(bdf.as_str())
        && reply["index"].as_u64() == Some(u64::from(index))
    {
        match action {
            Action::Configure(policy) if reply["active"] == true => {
                if draft.policy == policy {
                    draft.dirty = false;
                }
                draft.message = "Daemon accepted the curve.".into();
                return;
            }
            Action::Release
                if reply["released"] == true
                    && reply["automatic_verified"] == true
                    && reply["actual"] == json!({"kind":"fan","index":index,"percent":null}) =>
            {
                draft.message = "Daemon verified firmware control.".into();
                return;
            }
            _ => {}
        }
    }
    draft.message = "Daemon confirmation unavailable for this change.".into();
}

fn core_temperature(store: &Store, key: &DraftKey) -> Option<f64> {
    let mut samples = store.telemetry.as_ref()?.samples.iter().filter(|s| {
        (s.key.device_id == key.uuid || s.key.device_id == key.bdf.as_str())
            && s.key.channel_id == "gpu"
            && s.key.metric == "gpu_temperature"
            && s.key.unit == "C"
            && store.sample_is_fresh(s)
    });
    let reading = samples.next()?;
    samples.next().is_none().then_some(reading.value).flatten()
}

fn show_fan_speed(ui: &mut egui::Ui, store: &Store, key: &DraftKey, index: u32) {
    let channel = format!("fan{index}");
    ui.horizontal_wrapped(|ui| {
        let mut measured = false;
        for sample in store.telemetry.iter().flat_map(|f| &f.samples).filter(|s| {
            (s.key.device_id == key.uuid || s.key.device_id == key.bdf.as_str())
                && s.key.channel_id == channel
                && s.key.unit == "RPM"
        }) {
            let label = match sample.key.metric.as_str() {
                "mechanical_rpm" | "tachometer_rpm" => {
                    measured = true;
                    "Tachometer"
                }
                "expected_rpm" => "Driver estimate",
                _ => continue,
            };
            let value = match sample.value {
                Some(rpm) if store.sample_is_fresh(sample) => format!("{rpm:.0} RPM"),
                Some(_) => "stale".into(),
                None => "unavailable".into(),
            };
            ui.small(format!("{label} · {value}"))
                .on_hover_text(&sample.key.provider);
        }
        if !measured {
            ui.small("Tachometer unavailable");
        }
    });
}

fn colors(ui: &egui::Ui) -> (Color32, Color32) {
    if ui.visuals().dark_mode {
        (
            Color32::from_rgb(255, 181, 102),
            Color32::from_rgb(100, 211, 217),
        )
    } else {
        (
            Color32::from_rgb(156, 69, 13),
            Color32::from_rgb(0, 105, 111),
        )
    }
}

fn cooling_offset(policy: &FanPolicy) -> f64 {
    if policy.force_refresh {
        0.0
    } else {
        policy.hysteresis_c
    }
}

fn chart_window(policy: &FanPolicy) -> [f64; 2] {
    let first = policy
        .nodes
        .first()
        .map_or(0.0, |n| n.temp_c - cooling_offset(policy) - 5.0);
    let last = policy.nodes.last().map_or(110.0, |n| n.temp_c + 5.0);
    let window = [first.min(0.0), last.max(110.0)];
    // Egui draws in f32 screen coordinates. Keep very wide CLI curves editable
    // numerically and clip their rendering to the usual temperature window.
    if ((window[1] - window[0]) as f32).is_finite() {
        window
    } else {
        [0.0, 110.0]
    }
}

fn curve_path(policy: &FanPolicy, caps: &FanCaps, lo: f64, hi: f64) -> Vec<[f64; 2]> {
    let Ok(controller) = preview_controller(policy, caps) else {
        return Vec::new();
    };
    let Some(first) = controller.raw_percent(lo).ok().flatten() else {
        return Vec::new();
    };
    let mut path = vec![[lo, first]];
    let mut previous = first;
    for p in policy
        .nodes
        .iter()
        .filter(|p| lo < p.temp_c && p.temp_c <= hi)
    {
        if policy.mode == FanMode::Step {
            path.push([p.temp_c, previous]);
        }
        path.push([p.temp_c, p.percent]);
        previous = p.percent;
    }
    if let Ok(Some(last)) = controller.raw_percent(hi) {
        path.push([hi, last]);
    }
    path
}

// While cooling, the last emitted temperature can be at most h degrees above
// the current input for its target to be held. Shifting the demand curve left
// gives an upper bound on the target the controller can retain.
fn curve_plot(
    ui: &mut egui::Ui,
    draft: &mut ChannelDraft,
    cap: &FanCaps,
    temperature: Option<f64>,
) -> PlotTransform {
    let (heat, cool) = colors(ui);
    let muted = ui.visuals().weak_text_color();
    let selected_color = ui.visuals().text_color();
    let [lo, hi] = chart_window(&draft.policy);
    let h = cooling_offset(&draft.policy);
    let demand = curve_path(&draft.policy, cap, lo, hi + h);
    let plot = Plot::new("fan-policy-plot")
        .height((ui.available_width() * 0.40).clamp(185.0, 300.0))
        .default_x_bounds(lo, hi)
        .default_y_bounds(-4.0, 104.0)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_axis_zoom_drag(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .sense(Sense::click_and_drag())
        .x_axis_label("GPU core temperature (°C)")
        .y_axis_label("Demand (%)")
        .show(ui, |plot| {
            plot.set_plot_bounds_x(lo..=hi);
            if h > 0.0 && !demand.is_empty() {
                // Each sweep is convex, including vertical jumps in step mode.
                for pair in demand.windows(2).filter(|p| p[0][1] < p[1][1]) {
                    let (a, b) = (pair[0], pair[1]);
                    plot.polygon(
                        Polygon::new("", vec![[a[0] - h, a[1]], [b[0] - h, b[1]], b, a])
                            .fill_color(cool.gamma_multiply(0.17))
                            .stroke(Stroke::NONE)
                            .allow_hover(false),
                    );
                }
                let boundary: Vec<_> = demand.iter().map(|&[x, y]| [x - h, y]).collect();
                plot.line(
                    Line::new("Cooling hold limit", boundary)
                        .color(cool)
                        .width(1.8_f32)
                        .style(LineStyle::dashed_dense()),
                );
            }
            for (bound, name) in [
                (cap.min_percent, "Manual minimum"),
                (upper_limit(cap), "Manual maximum"),
            ] {
                plot.hline(
                    HLine::new(name, f64::from(bound))
                        .color(muted)
                        .style(LineStyle::dotted_loose())
                        .allow_hover(false),
                );
            }
            if let Some(t) = temperature.filter(|t| (lo..=hi).contains(t)) {
                plot.vline(
                    VLine::new("Live core temperature", t)
                        .color(muted)
                        .style(LineStyle::dashed_loose()),
                );
            }
            if let ZeroRegion::Below(t) = zero_region(&draft.policy) {
                if (lo..=hi).contains(&t) {
                    plot.vline(
                        VLine::new("Zero-demand boundary", t)
                            .color(cool)
                            .style(LineStyle::dotted_dense()),
                    );
                }
            }
            plot.line(
                Line::new("Heating demand", demand)
                    .color(heat)
                    .width(2.4_f32),
            );
            let visible = |p: &&FanPoint| (lo..=hi).contains(&p.temp_c);
            let nodes: Vec<_> = draft
                .policy
                .nodes
                .iter()
                .filter(visible)
                .map(|p| [p.temp_c, p.percent])
                .collect();
            plot.points(Points::new("Nodes", nodes).color(heat).radius(4.0_f32));
            if let Some(p) = draft
                .selected
                .and_then(|i| draft.policy.nodes.get(i))
                .filter(visible)
            {
                plot.points(
                    Points::new("Selected node", vec![[p.temp_c, p.percent]])
                        .color(selected_color)
                        .radius(6.5_f32)
                        .filled(false),
                );
            }
        });
    let transform = plot.transform;
    let response = plot.response;
    let pointer = ui.input(|i| i.pointer.interact_pos());
    if response.drag_started_by(PointerButton::Primary) {
        if let Some(start) = ui.input(|i| i.pointer.press_origin()) {
            if let Some(i) = pick_node(&transform, &draft.policy.nodes, start) {
                let from = transform.value_from_position(start);
                let p = draft.policy.nodes[i];
                draft.selected = Some(i);
                draft.drag = Some((i, PlotPoint::new(p.temp_c - from.x, p.percent - from.y)));
            }
        }
    }
    if response.dragged_by(PointerButton::Primary)
        || response.drag_stopped_by(PointerButton::Primary)
    {
        if let (Some((i, offset)), Some(pos)) = (draft.drag, pointer) {
            let at = transform.value_from_position(transform.frame().clamp(pos));
            draft.move_node(
                i,
                point(round_tenth(at.x + offset.x), round_tenth(at.y + offset.y)),
            );
        }
    }
    if !ui.input(|i| i.pointer.primary_down()) {
        draft.drag = None;
    }
    if response.clicked_by(PointerButton::Primary) {
        if let Some(pos) = pointer.filter(|pos| transform.frame().contains(*pos)) {
            if let Some(i) = pick_node(&transform, &draft.policy.nodes, pos) {
                draft.selected = Some(i);
            } else if response.double_clicked_by(PointerButton::Primary) {
                let p = transform.value_from_position(pos);
                draft.insert(point(round_tenth(p.x), round_tenth(p.y)));
            }
        }
    }
    transform
}

fn round_tenth(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn pick_node(transform: &PlotTransform, nodes: &[FanPoint], pos: Pos2) -> Option<usize> {
    nodes
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let distance = transform
                .position_from_point(&PlotPoint::new(p.temp_c, p.percent))
                .distance_sq(pos);
            (distance <= 12.0 * 12.0).then_some((i, distance))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

fn node_controls(ui: &mut egui::Ui, draft: &mut ChannelDraft) {
    ui.small("Drag a node to edit it. Double-click empty space to insert a node.");
    ui.horizontal_wrapped(|ui| {
        egui::ComboBox::from_id_salt("fan-node")
            .selected_text(
                draft
                    .selected
                    .map_or_else(|| "Select node".into(), |i| format!("Node {}", i + 1)),
            )
            .show_ui(ui, |ui| {
                for (i, p) in draft.policy.nodes.iter().enumerate() {
                    ui.selectable_value(
                        &mut draft.selected,
                        Some(i),
                        format!("Node {} · {:.1} °C / {:.1}%", i + 1, p.temp_c, p.percent),
                    );
                }
            });
        if let Some(i) = draft.selected {
            if let Some(mut p) = draft.policy.nodes.get(i).copied() {
                let temp = ui.label("Temperature");
                let t = ui
                    .add(
                        egui::DragValue::new(&mut p.temp_c)
                            .speed(0.2)
                            .max_decimals(2)
                            .suffix(" °C"),
                    )
                    .labelled_by(temp.id);
                let demand = ui.label("Demand");
                let d = ui
                    .add(
                        egui::DragValue::new(&mut p.percent)
                            .speed(0.2)
                            .range(0.0..=100.0)
                            .max_decimals(2)
                            .suffix("%"),
                    )
                    .labelled_by(demand.id);
                if t.changed() || d.changed() {
                    draft.move_node(i, p);
                }
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                draft.policy.nodes.len() < MAX_NODES,
                egui::Button::new("Add node"),
            )
            .clicked()
        {
            draft.insert_near_selection();
        }
        if ui
            .add_enabled(draft.selected.is_some(), egui::Button::new("Remove node"))
            .clicked()
        {
            draft.remove();
        }
        ui.small(format!("{} / {MAX_NODES} nodes", draft.policy.nodes.len()));
    });
}

#[derive(Debug, PartialEq)]
enum ZeroRegion {
    Empty,
    Never,
    Below(f64),
    Always,
}

fn zero_region(policy: &FanPolicy) -> ZeroRegion {
    let Some(first) = policy.nodes.first() else {
        return ZeroRegion::Empty;
    };
    if first.percent >= 1.0 {
        return ZeroRegion::Never;
    }
    for w in policy.nodes.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b.percent >= 1.0 {
            if policy.mode == FanMode::Step || a.temp_c == b.temp_c {
                return ZeroRegion::Below(b.temp_c);
            }
            let fraction = (1.0 - a.percent) / (b.percent - a.percent);
            return ZeroRegion::Below(a.temp_c * (1.0 - fraction) + b.temp_c * fraction);
        }
    }
    ZeroRegion::Always
}

fn policy_controls(ui: &mut egui::Ui, draft: &mut ChannelDraft, cap: &FanCaps) {
    let p = &mut draft.policy;
    ui.horizontal_wrapped(|ui| {
        ui.strong("Interpolation");
        draft.dirty |= ui
            .selectable_value(&mut p.mode, FanMode::Linear, "Linear")
            .changed();
        draft.dirty |= ui
            .selectable_value(&mut p.mode, FanMode::Step, "Step")
            .changed();
    });
    ui.horizontal_wrapped(|ui| {
        let hysteresis = ui.label("Cooling hysteresis");
        draft.dirty |= ui
            .add(
                egui::DragValue::new(&mut p.hysteresis_c)
                    .speed(0.1)
                    .range(0.0..=15.0)
                    .max_decimals(2)
                    .suffix(" °C"),
            )
            .labelled_by(hysteresis.id)
            .changed();
        let interval = ui.label("Refresh period");
        draft.dirty |= ui
            .add(
                egui::DragValue::new(&mut p.interval_ms)
                    .speed(10.0)
                    .range(100..=60_000)
                    .suffix(" ms"),
            )
            .labelled_by(interval.id)
            .changed();
        draft.dirty |= ui
            .checkbox(&mut p.force_refresh, "Force every refresh")
            .changed();
    });
    if p.force_refresh {
        ui.small("Each period resends the target and bypasses the cooling hold.");
    } else if let Some(n) = draft.selected.and_then(|i| p.nodes.get(i)) {
        ui.small(format!("After a request at {:.1} °C, cooling must pass below {:.1} °C before a lower target can be sent.", n.temp_c, n.temp_c - p.hysteresis_c));
    }
    ui.horizontal_wrapped(|ui| {
        draft.dirty |= ui
            .checkbox(&mut p.zero_auto, "Return to firmware at zero demand")
            .changed();
        ui.label(format!(
            "Manual duty range {}–{}%",
            cap.min_percent,
            upper_limit(cap)
        ));
    });
    let region = match zero_region(p) {
        ZeroRegion::Empty => {
            ui.small("Add a node to define demand.");
            return;
        }
        ZeroRegion::Never => {
            ui.small("This curve stays above the zero-duty region.");
            return;
        }
        ZeroRegion::Below(t) => format!("Below {t:.2} °C"),
        ZeroRegion::Always => "At every temperature".into(),
    };
    let effect = if p.zero_auto {
        "A zero-demand request hands control to firmware, which determines whether the fan stops."
            .to_owned()
    } else {
        format!(
            "A zero-demand request sets manual duty to {}%.",
            cap.min_percent
        )
    };
    ui.small(format!("{region}, demand truncates to 0%. {effect}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{CentralPanel, Context, Event, Modifiers, RawInput, Rect};
    use isg_protocol::{DeviceCaps, DeviceStatus, EffectiveRole, WhoAmI};

    fn fan(index: u32) -> FanCaps {
        FanCaps {
            index,
            min_percent: 20,
            max_percent: 100,
            manual: true,
            restore_auto: true,
        }
    }

    fn device(bdf: &str, uuid: &str) -> DeviceCaps {
        DeviceCaps {
            identity: DeviceIdentity {
                bdf: bdf.parse().unwrap(),
                uuid: uuid.into(),
                name: "Simulated GPU".into(),
                generation: 4,
            },
            fans: vec![fan(3), fan(7)],
            driver: "sim".into(),
            offsets: vec![],
            power: None,
            locked_clocks: None,
            temperature_limit_c: None,
            locked_clock_step_mhz: None,
            locked_clock_readback: false,
            capabilities: BTreeMap::new(),
        }
    }

    fn store(readonly: bool) -> Store {
        let mut store = Store::new(readonly);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: true,
                effective_role: EffectiveRole::Administrator,
                sim_mode: true,
            }),
        );
        store.devices = vec![
            device("0000:03:00.0", "GPU-A"),
            device("0000:07:00.0", "GPU-B"),
        ];
        store.select(&store.devices[0].identity.bdf.clone());
        store
    }

    fn status_reply(store: &mut Store, duties: [Option<u8>; 2]) -> Value {
        let gpu = store.selected_caps().unwrap();
        let id = gpu.identity.clone();
        let settings: Vec<_> = gpu
            .fans
            .iter()
            .zip(duties)
            .map(|(c, percent)| Setting::Fan {
                index: c.index,
                percent,
            })
            .collect();
        let reply =
            json!({"device":id.bdf, "settings":settings, "owners":[], "active":[], "saved":[]});
        store.status = Some(DeviceStatus {
            identity: id,
            settings,
            maintenance: false,
            pending_transaction: None,
            diagnostics: vec![],
        });
        reply
    }

    fn receive_status(editor: &mut FanEditor, store: &mut Store, reply: Value) -> DraftKey {
        if editor.remote.read_sent.is_none() {
            editor.remote.last_poll = None;
        }
        let key = editor.synchronize(store).unwrap();
        let req = store.next_call(Instant::now()).unwrap();
        assert_eq!(req.call.params, json!({"op":"status","device":key.bdf}));
        assert!(!req.call.write);
        store.complete(req, Ok(reply), Instant::now());
        editor.synchronize(store).unwrap();
        assert!(editor.remote.fresh().is_some());
        key
    }

    #[test]
    fn step_segments_and_cooling_envelope_follow_the_controller_latch() {
        let cap = fan(3);
        for mode in [FanMode::Linear, FanMode::Step] {
            let mut p = starter(&cap);
            p.nodes = vec![point(40.0, 20.0), point(60.0, 60.0), point(80.0, 90.0)];
            p.mode = mode;
            let heat = curve_path(&p, &cap, 30.0, 95.0);
            assert_eq!(heat.first(), Some(&[30.0, 20.0]));
            assert_eq!(heat.last(), Some(&[95.0, 90.0]));
            assert_eq!(heat.contains(&[60.0, 20.0]), mode == FanMode::Step);
            let h = cooling_offset(&p);
            assert_eq!(h, 3.0);
            let boundary = heat.iter().find(|&&v| v == [60.0, 60.0]).unwrap()[0] - h;
            let mut ctl = FanController::new(p.clone(), cap.clone()).unwrap();
            let period = p.interval_ms * 1_000_000;
            assert_eq!(
                ctl.tick(60.0, 0, false).unwrap(),
                Some(Setting::Fan {
                    index: 3,
                    percent: Some(60)
                })
            );
            assert_eq!(ctl.tick(boundary, period, false).unwrap(), None);
            let cooled = ctl.tick(boundary - 1.0, 2 * period, false).unwrap();
            assert_eq!(
                cooled,
                Some(Setting::Fan {
                    index: 3,
                    percent: Some(if mode == FanMode::Step { 20 } else { 52 })
                })
            );
            p.force_refresh = true;
            assert_eq!(cooling_offset(&p), 0.0);
            let mut forced = FanController::new(p, cap.clone()).unwrap();
            forced.tick(60.0, 0, false).unwrap();
            assert!(forced.tick(59.0, period, false).unwrap().is_some());
        }
    }

    #[test]
    fn zero_demand_uses_the_truncated_raw_target_before_manual_bounds() {
        let mut cap = fan(3);
        cap.max_percent = 0;
        assert_eq!(upper_limit(&cap), 100);
        let mut p = starter(&cap);
        p.nodes = vec![point(40.0, 0.5), point(60.0, 2.5)];
        assert_eq!(zero_region(&p), ZeroRegion::Below(45.0));
        for (t, target) in [(44.9, None), (45.0, Some(20))] {
            let mut ctl = FanController::new(p.clone(), cap.clone()).unwrap();
            assert_eq!(
                ctl.tick(t, 0, false).unwrap(),
                Some(Setting::Fan {
                    index: 3,
                    percent: target
                })
            );
        }
        p.mode = FanMode::Step;
        assert_eq!(zero_region(&p), ZeroRegion::Below(60.0));
        p.zero_auto = false;
        let mut ctl = FanController::new(p.clone(), cap).unwrap();
        assert_eq!(
            ctl.tick(45.0, 0, false).unwrap(),
            Some(Setting::Fan {
                index: 3,
                percent: Some(20)
            })
        );
        p.nodes.truncate(1);
        assert_eq!(zero_region(&p), ZeroRegion::Always);
        p.nodes[0].percent = 1.0;
        assert_eq!(zero_region(&p), ZeroRegion::Never);
        p.nodes.clear();
        assert_eq!(zero_region(&p), ZeroRegion::Empty);
    }

    #[test]
    fn owner_label_requires_matching_evidence_and_an_explicit_mode() {
        let mut s = store(false);
        let mut reply = status_reply(&mut s, [None, Some(77)]);
        let id = &s.selected_caps().unwrap().identity;
        let owner = FanOwner {
            identity: id.clone(),
            index: 7,
            expected_percent: 41,
            previous_percent: None,
            session: "sim-session".into(),
        };
        reply["owners"] = json!([owner]);
        let owner_at = |msg: &Value, i| {
            serde_json::from_value::<FanStatus>(msg.clone())
                .unwrap()
                .ownership(id, i)
        };
        assert_eq!(owner_at(&reply, 3), Ownership::Firmware);
        assert_eq!(owner_at(&reply, 7), Ownership::External(77));
        assert_eq!(owner_at(&reply, 1), Ownership::Unknown);
        reply["settings"][1]["percent"] = json!(41);
        assert_eq!(owner_at(&reply, 7), Ownership::Isg(41));
        reply["owners"][0]["identity"]["generation"] = json!(1);
        assert_eq!(owner_at(&reply, 7), Ownership::Unknown);
        reply["settings"][0]
            .as_object_mut()
            .unwrap()
            .remove("percent");
        assert!(serde_json::from_value::<FanStatus>(reply).is_err());
    }

    struct GraphFrame {
        transform: PlotTransform,
        remove: Pos2,
    }

    fn frame(ctx: &Context, time: f64, events: Vec<Event>, draft: &mut ChannelDraft) -> GraphFrame {
        let mut transform = None;
        let output = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(780.0, 650.0))),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    transform = Some(curve_plot(ui, draft, &fan(3), None));
                    node_controls(ui, draft);
                });
            },
        );
        let remove = output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Remove node" => {
                    Some(s.shape.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap();
        GraphFrame {
            transform: transform.unwrap(),
            remove,
        }
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    fn editor_frame(
        ctx: &Context,
        time: f64,
        events: Vec<Event>,
        editor: &mut FanEditor,
        store: &mut Store,
    ) -> BTreeMap<String, Pos2> {
        let out = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(850.0, 950.0))),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ctx| {
                CentralPanel::default().show(ctx, |ui| editor.show(ui, store));
            },
        );
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    s.shape.visual_bounding_rect().center(),
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn visible_view_preserves_external_duty_and_applies_only_to_the_chosen_output() {
        let ctx = Context::default();
        let mut s = store(false);
        let mut editor = FanEditor::default();
        let mut reply = status_reply(&mut s, [Some(77), None]);
        let p = starter(&fan(7));
        reply["saved"] = json!([[7, p]]);
        let key = s.draft_key().unwrap();
        // A real daemon answers status reads while the user interacts with the editor.
        // Supply that readback on each frame, including on slow software renderers.
        let mut frame = |store: &mut Store, time, events| {
            receive_status(&mut editor, store, reply.clone());
            editor_frame(&ctx, time, events, &mut editor, store)
        };
        frame(&mut s, 0.0, vec![]);
        let rows = frame(&mut s, 0.04, vec![]);
        assert!(rows.contains_key("External manual · 77%"));
        assert!(rows.contains_key("Tachometer unavailable"));
        let disabled = rows["Apply fan curve"];
        frame(
            &mut s,
            0.1,
            vec![Event::PointerMoved(disabled), button(disabled, true)],
        );
        frame(&mut s, 0.2, vec![button(disabled, false)]);
        assert!(!s.pending(&write_key(3)));
        let channel = rows["Fan 7"];
        frame(
            &mut s,
            0.3,
            vec![Event::PointerMoved(channel), button(channel, true)],
        );
        let rows = frame(&mut s, 0.4, vec![button(channel, false)]);
        assert!(rows.contains_key("Firmware automatic"));
        assert!(rows.contains_key("Saved policy · inactive"));
        let apply = rows["Apply fan curve"];
        frame(
            &mut s,
            0.5,
            vec![Event::PointerMoved(apply), button(apply, true)],
        );
        frame(&mut s, 0.6, vec![button(apply, false)]);
        let mut req = s.next_call(Instant::now()).unwrap();
        if !req.call.write {
            assert_eq!(req.call.params, json!({"op":"status","device":key.bdf}));
            s.complete(req, Ok(reply), Instant::now());
            req = s.next_call(Instant::now()).unwrap();
        }
        assert_eq!(
            req.call.params,
            json!({"op":"configure","device":key.bdf,"index":7,"policy":p})
        );
        assert!(req.call.write);
        assert!(!s.pending(&write_key(3)));
    }

    #[test]
    fn headless_chart_drags_inserts_and_removes_an_actual_node() {
        let ctx = Context::default();
        let mut draft = ChannelDraft::new(&fan(3));
        frame(&ctx, 0.0, vec![], &mut draft);
        let graph = frame(&ctx, 0.05, vec![], &mut draft);
        let position = |t, p| graph.transform.position_from_point(&PlotPoint::new(t, p));
        let start = position(65.0, 50.0);
        let end = position(69.0, 62.0);
        frame(
            &ctx,
            0.1,
            vec![Event::PointerMoved(start), button(start, true)],
            &mut draft,
        );
        frame(&ctx, 0.2, vec![Event::PointerMoved(end)], &mut draft);
        frame(&ctx, 0.3, vec![button(end, false)], &mut draft);
        assert_eq!(draft.selected, Some(1));
        assert!((draft.policy.nodes[1].temp_c - 69.0).abs() < 0.15);
        assert!((draft.policy.nodes[1].percent - 62.0).abs() < 0.15);
        assert!(draft.dirty);
        let blank = position(52.0, 22.0);
        for (time, pressed) in [(1.0, true), (1.04, false), (1.1, true), (1.14, false)] {
            frame(
                &ctx,
                time,
                vec![Event::PointerMoved(blank), button(blank, pressed)],
                &mut draft,
            );
        }
        assert_eq!(draft.policy.nodes.len(), 4);
        assert!((draft.policy.nodes[draft.selected.unwrap()].percent - 22.0).abs() < 0.15);
        let remove = frame(&ctx, 1.5, vec![], &mut draft).remove;
        frame(
            &ctx,
            1.6,
            vec![Event::PointerMoved(remove), button(remove, true)],
            &mut draft,
        );
        frame(&ctx, 1.7, vec![button(remove, false)], &mut draft);
        assert_eq!(draft.policy.nodes.len(), 3);
        assert!((draft.policy.nodes[1].temp_c - 69.0).abs() < 0.15);
    }

    #[test]
    fn channel_edits_respect_neighbors_and_the_engine_node_limit() {
        let mut draft = ChannelDraft::new(&fan(7));
        draft.move_node(1, point(-80.0, 140.0));
        assert_eq!(draft.policy.nodes[1], point(40.0, 100.0));
        for _ in 0..MAX_NODES {
            draft.insert_near_selection();
        }
        assert_eq!(draft.policy.nodes.len(), MAX_NODES);
        assert!(FanController::new(draft.policy.clone(), fan(7)).is_ok());
        for _ in 0..MAX_NODES {
            draft.remove();
        }
        assert_eq!(draft.selected, None);
        draft.insert_near_selection();
        assert_eq!(draft.selected, Some(0));
    }

    #[test]
    fn external_channel_readonly_stale_and_missing_reads_queue_no_write() {
        for readonly in [false, true] {
            let mut s = store(readonly);
            let mut editor = FanEditor::default();
            let reply = status_reply(&mut s, [None, Some(77)]);
            let key = receive_status(&mut editor, &mut s, reply.clone());
            editor.devices.get_mut(&key).unwrap().channel = Some(7);
            editor.apply(&mut s);
            editor.send(&mut s, &key, true);
            assert!(!s.pending(&write_key(7)));
            editor.devices.get_mut(&key).unwrap().channel = Some(3);
            assert_eq!(editor.actions(&s, &key, &fan(3)).0, !readonly);
            // A newer device snapshot reports a takeover before fan polling
            // returns its next ownership journal.
            s.status.as_mut().unwrap().settings[0] = Setting::Fan {
                index: 3,
                percent: Some(77),
            };
            editor.apply(&mut s);
            assert!(!s.pending(&write_key(3)));
            status_reply(&mut s, [None, Some(77)]);
            let mut missing = reply.clone();
            missing["settings"].as_array_mut().unwrap().remove(0);
            receive_status(&mut editor, &mut s, missing);
            editor.apply(&mut s);
            assert!(!s.pending(&write_key(3)));
            receive_status(&mut editor, &mut s, reply);
            editor.remote.status.as_mut().unwrap().0 =
                Instant::now() - STATUS_MAX_AGE - POLL_PERIOD;
            editor.apply(&mut s);
            assert!(!s.pending(&write_key(3)));
        }
    }

    #[test]
    fn releasing_a_live_curve_uses_the_joint_channel_and_owner_readback() {
        let mut s = store(false);
        let mut editor = FanEditor::default();
        let mut reply = status_reply(&mut s, [Some(61), Some(77)]);
        let id = s.selected_caps().unwrap().identity.clone();
        let owner = FanOwner {
            identity: id.clone(),
            index: 3,
            expected_percent: 61,
            previous_percent: None,
            session: "sim-session".into(),
        };
        reply["owners"] = json!([owner]);
        reply["active"] = json!([{"index":3,"policy":starter(&fan(3))}]);
        // The general four-second poll still contains an earlier target.
        s.status.as_mut().unwrap().settings[0] = Setting::Fan {
            index: 3,
            percent: Some(57),
        };
        let key = receive_status(&mut editor, &mut s, reply);
        assert_eq!(editor.actions(&s, &key, &fan(3)), (false, true));
        editor.send(&mut s, &key, true);
        let call = s.next_call(Instant::now()).unwrap();
        assert_eq!(
            call.call.params,
            json!({"op":"auto","device":id.bdf,"index":3})
        );
        // Another controller took over before the daemon could finish. Its
        // target cannot be presented as successful firmware restoration.
        let result = json!({"device":id.bdf,"index":3,"released":true,"automatic_verified":false,
                            "actual":{"kind":"fan","index":3,"percent":77}});
        s.complete(call, Ok(result), Instant::now());
        editor.synchronize(&mut s);
        assert!(editor.devices[&key].fans[&3]
            .message
            .contains("confirmation unavailable"));
        let external = status_reply(&mut s, [Some(77), Some(77)]);
        receive_status(&mut editor, &mut s, external);
        editor.apply(&mut s);
        editor.send(&mut s, &key, true);
        assert!(!s.pending(&write_key(3)));
    }

    #[test]
    fn independent_async_writes_preserve_later_edits_and_validate_the_ack() {
        let mut s = store(false);
        let mut editor = FanEditor::default();
        let reply = status_reply(&mut s, [None, None]);
        let key = receive_status(&mut editor, &mut s, reply.clone());
        for (index, temperature) in [(3, 56.0), (7, 72.0)] {
            let board = editor.devices.get_mut(&key).unwrap();
            board.channel = Some(index);
            board
                .fans
                .get_mut(&index)
                .unwrap()
                .move_node(1, point(temperature, 48.0));
            editor.apply(&mut s);
            assert!(s.pending(&write_key(index)));
        }
        let first = s.next_call(Instant::now()).unwrap();
        let second = s.next_call(Instant::now()).unwrap();
        for (q, index, t) in [(&first, 3, 56.0), (&second, 7, 72.0)] {
            assert_eq!(q.call.method, "fan");
            assert_eq!(q.call.params["index"], index);
            assert_eq!(q.call.params["op"], "configure");
            assert_eq!(q.call.params["policy"]["nodes"][1]["temp_c"], t);
            assert_eq!(q.call.params["device"], key.bdf.as_str());
            assert!(q.call.write);
        }
        let edited = &mut editor.devices.get_mut(&key).unwrap().fans;
        edited.get_mut(&3).unwrap().move_node(1, point(61.0, 51.0));
        s.complete(
            first,
            Ok(json!({"device":key.bdf,"index":3,"active":true})),
            Instant::now(),
        );
        // A response identifying a different channel cannot clear this draft.
        s.complete(
            second,
            Ok(json!({"device":key.bdf,"index":3,"active":true})),
            Instant::now(),
        );
        editor.synchronize(&mut s);
        receive_status(&mut editor, &mut s, reply);
        assert_eq!(
            editor.devices[&key].fans[&3].policy.nodes[1],
            point(61.0, 51.0)
        );
        assert_eq!(
            editor.devices[&key].fans[&7].policy.nodes[1],
            point(72.0, 48.0)
        );
        assert!(
            editor.devices[&key].fans[&3].dirty
                && editor.devices[&key].fans[&7].dirty
                && s.dirty("fan")
        );
    }

    #[test]
    fn late_status_and_drafts_stay_bound_to_the_selected_physical_gpu() {
        let mut s = store(false);
        let mut editor = FanEditor::default();
        let reply = status_reply(&mut s, [None, None]);
        let a = receive_status(&mut editor, &mut s, reply.clone());
        editor
            .devices
            .get_mut(&a)
            .unwrap()
            .fans
            .get_mut(&3)
            .unwrap()
            .move_node(1, point(74.0, 57.0));
        editor.remote.last_poll = None;
        editor.synchronize(&mut s);
        let late = s.next_call(Instant::now()).unwrap();
        s.select(&s.devices[1].identity.bdf.clone());
        let b = editor.synchronize(&mut s).unwrap();
        s.complete(late, Ok(reply), Instant::now());
        editor.apply(&mut s);
        assert!(editor.remote.fresh().is_none());
        assert!(!s.pending(&write_key(3)));
        assert!(!editor.devices[&b].fans[&3].dirty);
        s.select(&a.bdf);
        editor.synchronize(&mut s);
        assert_eq!(
            editor.devices[&a].fans[&3].policy.nodes[1],
            point(74.0, 57.0)
        );
        s.devices[0].identity.generation += 1;
        let rebound = editor.synchronize(&mut s).unwrap();
        assert_ne!(a, rebound);
        assert!(!editor.devices[&rebound].fans[&3].dirty);
        assert!(!editor.devices.contains_key(&a));
        s.devices[0].identity.uuid = "GPU-replacement".into();
        let replacement = editor.synchronize(&mut s).unwrap();
        assert_ne!(rebound, replacement);
        assert_eq!(
            editor.devices[&replacement].fans[&3].policy,
            starter(&fan(3))
        );
    }

    #[test]
    fn reconnect_keeps_the_draft_and_never_replays_an_unacknowledged_write() {
        let mut s = store(false);
        let mut editor = FanEditor::default();
        let reply = status_reply(&mut s, [None, None]);
        let key = receive_status(&mut editor, &mut s, reply.clone());
        editor
            .devices
            .get_mut(&key)
            .unwrap()
            .fans
            .get_mut(&3)
            .unwrap()
            .move_node(1, point(78.0, 58.0));
        editor.apply(&mut s);
        let sent = s.next_call(Instant::now()).unwrap();
        let devices = s.devices.clone();
        s.offline(s.connection_epoch(), "test disconnect".into());
        editor.apply(&mut s);
        s.online(
            2,
            Ok(WhoAmI {
                can_write: false,
                effective_role: EffectiveRole::Monitor,
                sim_mode: true,
            }),
        );
        s.devices = devices;
        s.select(&key.bdf);
        s.complete(
            sent,
            Ok(json!({"device":key.bdf,"index":3,"active":true})),
            Instant::now(),
        );
        status_reply(&mut s, [None, None]);
        receive_status(&mut editor, &mut s, reply);
        assert!(editor.devices[&key].fans[&3].dirty);
        assert_eq!(
            editor.devices[&key].fans[&3].policy.nodes[1],
            point(78.0, 58.0)
        );
        editor.apply(&mut s);
        assert!(!s.pending(&write_key(3)));
    }
}
