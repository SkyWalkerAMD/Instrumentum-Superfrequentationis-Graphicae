//! Per-GPU synthetic V/F hardware. This module supplies measurements to the scanner.
use crate::device::{Gpu, LEGACY};
use crate::machine::Machine;
use crate::sensors::{capture_gpu, scan_inputs, select_voltage, update_scan_inputs};
use isg_nvml_hal::{apply_vf_offsets, verify_vf_curve};
use isg_protocol::{
    ClockDomain, DeviceIdentity, ErrorKind, Field, IsgError, IsgResult, ScanLimits, Setting,
    VfAdjustment, VfCurve, VfDomain, VfLock, VfPoint, VfTable,
};
use isg_scanner_engine::{LoadOutcome, ScanBackend, ScanBaseline, ScanObservation};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;

const NODES: usize = 256;
const UPPER: usize = NODES - 1;
// A 1 mV node spacing gives a usable upper anchor 30 rows below the lock boundary.
const ANCHORS: [usize; 4] = [2, 76, 150, 225];
const HISTORY: usize = 128;
const MAX_OFFSET: i32 = 4096;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScanModel {
    pub quantum_mhz: u32,
    pub anchor_headroom_mhz: [i32; 4],
    pub weak_nodes: Vec<WeakNode>,
    pub max_voltage_mv: u32,
    pub faults: Vec<ScanLoadFault>,
    pub stuck_readback: bool,
    pub restore_fault: Option<RestoreFault>,
    pub restore_fault_after_round: u32,
}

impl Default for ScanModel {
    fn default() -> Self {
        Self {
            quantum_mhz: 10,
            anchor_headroom_mhz: [130, 110, 100, 70],
            weak_nodes: vec![],
            max_voltage_mv: 1100,
            faults: vec![],
            stuck_readback: false,
            restore_fault: None,
            restore_fault_after_round: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WeakNode {
    pub index: u8,
    pub headroom_mhz: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanLoadFault {
    /// One-based load round since configuration, including independent stress rounds.
    pub round: u32,
    pub effect: LoadFaultEffect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadFaultEffect {
    ComputationError,
    Xid,
    ThermalThrottle,
    PowerThrottle,
    VoltageLimit,
    Disconnect,
    StaleTelemetry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreFault {
    Reject,
    ReadbackFailure,
    Mismatch,
}

impl ScanModel {
    fn validate(&self) -> IsgResult<()> {
        let valid_offset = |v: &i32| (-MAX_OFFSET..=MAX_OFFSET).contains(v);
        if !(1..=MAX_OFFSET as u32).contains(&self.quantum_mhz)
            || !(1..=5000).contains(&self.max_voltage_mv)
            || !self.anchor_headroom_mhz.iter().all(valid_offset)
            || self.weak_nodes.len() > NODES
            || self.faults.len() > NODES
        {
            return Err(IsgError::invalid("invalid synthetic V/F model limits"));
        }
        let mut rows = std::collections::BTreeSet::new();
        for weak in &self.weak_nodes {
            if !valid_offset(&weak.headroom_mhz) || !rows.insert(weak.index) {
                return Err(IsgError::invalid("invalid or duplicate weak V/F node"));
            }
        }
        let mut rounds = std::collections::BTreeSet::new();
        for fault in &self.faults {
            if fault.round == 0 || !rounds.insert(fault.round) {
                return Err(IsgError::invalid(
                    "load fault needs a distinct positive round",
                ));
            }
        }
        Ok(())
    }

    fn headroom(&self, index: usize) -> i32 {
        if let Some(node) = self
            .weak_nodes
            .iter()
            .find(|n| usize::from(n.index) == index)
        {
            return node.headroom_mhz;
        }
        let values = self.anchor_headroom_mhz;
        if index <= ANCHORS[0] {
            return values[0];
        }
        for segment in 0..3 {
            let (left, right) = (ANCHORS[segment], ANCHORS[segment + 1]);
            if index <= right {
                // A smooth cubic between critical points keeps the workload's stability
                // surface independent of the solver's linear candidate interpolation.
                let span = (right - left) as i64;
                let x = (index - left) as i64;
                let weight = x * x * (3 * span - 2 * x);
                let change = i64::from(values[segment + 1] - values[segment]);
                return values[segment] + (change * weight / span.pow(3)) as i32;
            }
        }
        values[3]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RoundStatus {
    Stable,
    ComputationError,
    DriverReset,
    Disconnected,
    Throttled,
}

impl From<RoundStatus> for LoadOutcome {
    fn from(status: RoundStatus) -> Self {
        match status {
            RoundStatus::Stable => Self::Stable,
            RoundStatus::ComputationError => Self::ComputationError,
            RoundStatus::DriverReset => Self::DriverReset,
            RoundStatus::Disconnected => Self::Disconnected,
            RoundStatus::Throttled => Self::Throttled,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LoadSample {
    round: u32,
    whole_curve: bool,
    nodes_tested: u16,
    first_error_node: Option<u8>,
    index: u8,
    budget_ms: u32,
    at_ns: u64,
    curve_frequency_mhz: i32,
    actual_frequency_mhz: Option<i32>,
    temp_mc: Option<u32>,
    power_mw: Option<u32>,
    voltage_mv: Option<u32>,
    thermal_throttle: bool,
    power_throttle: bool,
    status: RoundStatus,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ScanDevice {
    model: ScanModel,
    offsets_mhz: Vec<i32>,
    lock: VfLock,
    selected: u8,
    whole_curve: bool,
    pending_xid: bool,
    offset_requests: u64,
    last_requested_mhz: Option<i32>,
    load_rounds: u32,
    load_elapsed_ms: u64,
    load_history: VecDeque<LoadSample>,
    restore_writes: u64,
    restore_readbacks: u64,
    pending_restore_readback: bool,
}

impl ScanDevice {
    fn new(gpu: &Gpu) -> Self {
        let graphics_offset = |pstate| match gpu.stored(&Field::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate,
        }) {
            Ok(Setting::ClockOffset { mhz, .. }) => mhz,
            _ => 0,
        };
        let mut offset = graphics_offset(0);
        if offset == 0 {
            offset = graphics_offset(LEGACY);
        }
        let lock = match gpu.stored(&Field::LockedClocks) {
            Ok(Setting::LockedClocks { range: Some(range) }) => VfLock::Frequency {
                mhz: range.max_mhz as i32,
            },
            _ => VfLock::None,
        };
        Self {
            model: ScanModel::default(),
            offsets_mhz: vec![offset; NODES],
            lock,
            selected: 0,
            whole_curve: false,
            pending_xid: false,
            offset_requests: 0,
            last_requested_mhz: None,
            load_rounds: 0,
            load_elapsed_ms: 0,
            load_history: VecDeque::new(),
            restore_writes: 0,
            restore_readbacks: 0,
            pending_restore_readback: false,
        }
    }

    fn configure(&mut self, model: &ScanModel) -> IsgResult<()> {
        model.validate()?;
        self.model = model.clone();
        self.offset_requests = 0;
        self.last_requested_mhz = None;
        self.load_rounds = 0;
        self.load_elapsed_ms = 0;
        self.load_history.clear();
        self.pending_xid = false;
        self.pending_restore_readback = false;
        Ok(())
    }

    fn curve(&self, second_gpu: bool) -> VfCurve {
        modeled_curve(second_gpu, &self.offsets_mhz, self.lock.clone())
    }

    fn install_table(&mut self, curve: &VfCurve, second_gpu: bool) -> IsgResult<()> {
        validate_lock(&curve.lock)?;
        if curve.points.len() != NODES
            || curve.points.iter().enumerate().any(|(i, row)| {
                row.mv != f64::from(voltage(i))
                    || row.base_mhz != f64::from(base_clock(i, second_gpu))
                    || row.offset_mhz.fract() != 0.0
                    || row.offset_mhz.abs() > f64::from(MAX_OFFSET)
            })
        {
            return Err(IsgError::invalid(
                "curve does not match the 256 hardware nodes",
            ));
        }
        self.offsets_mhz = curve
            .points
            .iter()
            .map(|row| row.offset_mhz as i32)
            .collect();
        self.lock = curve.lock.clone();
        Ok(())
    }

    fn install(&mut self, curve: &VfCurve, second_gpu: bool, stress: bool) -> IsgResult<()> {
        if stress && curve.lock != VfLock::None {
            return Err(IsgError::invalid(
                "whole-curve stress requires an unlocked table",
            ));
        }
        self.install_table(curve, second_gpu)?;
        self.selected = if let VfLock::Node { index } = self.lock {
            index as u8
        } else {
            0
        };
        self.whole_curve = stress;
        self.pending_xid = false;
        Ok(())
    }

    fn request_offset(&mut self, index: usize, mhz: i32) -> IsgResult<i32> {
        let slot = self
            .offsets_mhz
            .get_mut(index)
            .ok_or_else(|| IsgError::invalid("unknown V/F node"))?;
        let q = self.model.quantum_mhz as i32;
        let bin = mhz
            .div_euclid(q)
            .checked_mul(q)
            .ok_or_else(|| IsgError::invalid("frequency bin overflow"))?;
        if !self.model.stuck_readback {
            if !(-MAX_OFFSET..=MAX_OFFSET).contains(&bin) {
                return Err(IsgError::invalid(
                    "offset outside the synthetic clock range",
                ));
            }
            *slot = bin;
        }
        self.selected = index as u8;
        self.lock = VfLock::Node { index };
        self.whole_curve = false;
        self.last_requested_mhz = Some(mhz);
        self.offset_requests = self.offset_requests.saturating_add(1);
        Ok(*slot)
    }

    fn restore(&mut self, curve: &VfCurve, second_gpu: bool) -> IsgResult<usize> {
        let fault = self.restore_fault();
        self.restore_writes = self.restore_writes.saturating_add(1);
        if fault == Some(RestoreFault::Reject) {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "synthetic curve restore rejected",
            ));
        }
        // The scan restores its own table and lock, preserving any concurrent power setting.
        self.install(curve, second_gpu, false)?;
        self.last_requested_mhz = None;
        self.pending_restore_readback = true;
        if fault == Some(RestoreFault::Mismatch) {
            self.offsets_mhz[0] ^= 1;
        }
        Ok(usize::from(self.selected))
    }

    fn restore_fault(&self) -> Option<RestoreFault> {
        (self.load_rounds >= self.model.restore_fault_after_round)
            .then_some(self.model.restore_fault)
            .flatten()
    }
}

fn validate_lock(lock: &VfLock) -> IsgResult<()> {
    if matches!(lock, VfLock::Node { index } if *index >= NODES)
        || matches!(lock, VfLock::Frequency { mhz } if !(1..=10_000).contains(mhz))
    {
        Err(IsgError::invalid("invalid synthetic V/F lock"))
    } else {
        Ok(())
    }
}

fn voltage(index: usize) -> u32 {
    750 + index as u32
}

fn base_clock(index: usize, second_gpu: bool) -> i32 {
    let i = index as i32;
    1200 + 7 * i - i * i / 90 + if second_gpu { 150 } else { 0 }
}

fn modeled_curve(second_gpu: bool, offsets: &[i32], lock: VfLock) -> VfCurve {
    VfCurve {
        points: offsets
            .iter()
            .enumerate()
            .map(|(i, &offset)| VfPoint {
                mv: f64::from(voltage(i)),
                base_mhz: f64::from(base_clock(i, second_gpu)),
                offset_mhz: f64::from(offset),
            })
            .collect(),
        lock,
    }
}

impl Gpu {
    pub(crate) fn scan_snapshot(&self) -> std::borrow::Cow<'_, ScanDevice> {
        self.scanner.as_ref().map_or_else(
            || std::borrow::Cow::Owned(ScanDevice::new(self)),
            std::borrow::Cow::Borrowed,
        )
    }

    fn current_vf_curve(&self) -> IsgResult<VfCurve> {
        let scan = self.scan_snapshot();
        if scan.offsets_mhz.len() != NODES {
            return Err(IsgError::new(
                ErrorKind::Readback,
                "graphics V/F readback has an incomplete hardware table",
            ));
        }
        let curve = scan.curve(self.b());
        isg_nvml_hal::validate_vf_observation(&curve)?;
        Ok(curve)
    }

    fn scan_device(&mut self) -> &mut ScanDevice {
        if self.scanner.is_none() {
            self.scanner = Some(ScanDevice::new(self));
        }
        self.scanner.as_mut().unwrap()
    }

    // A dispatched setter invalidates all clients even if equipment keeps the old value.
    fn edit_vf<T>(&mut self, edit: impl FnOnce(&mut ScanDevice) -> IsgResult<T>) -> IsgResult<T> {
        let result = edit(self.scan_device());
        if !matches!(&result, Err(error) if error.kind == ErrorKind::Invalid) {
            self.bump_vf_revision();
        }
        result
    }

    pub(crate) fn scan_configure(&mut self, model: &ScanModel) -> IsgResult<()> {
        self.scan_device().configure(model)
    }

    pub(crate) fn seed_scan_curve(&mut self, offsets: &[i32], lock: &VfLock) -> IsgResult<u32> {
        validate_lock(lock)?;
        if offsets.len() != NODES
            || offsets
                .iter()
                .any(|v| !(-MAX_OFFSET..=MAX_OFFSET).contains(v))
        {
            return Err(IsgError::invalid(
                "expected 256 valid baseline offsets in MHz",
            ));
        }
        self.edit_vf(|state| {
            offsets.clone_into(&mut state.offsets_mhz);
            state.lock = lock.clone();
            state.selected = if let VfLock::Node { index } = lock {
                *index as u8
            } else {
                0
            };
            state.last_requested_mhz = None;
            state.pending_restore_readback = false;
            state.whole_curve = false;
            Ok(voltage(usize::from(state.selected)))
        })
    }

    pub(crate) fn track_graphics_setting(&mut self, setting: &Setting) {
        match setting {
            Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0 | LEGACY,
                mhz,
            } => {
                self.scan_device().offsets_mhz.fill(*mhz);
            }
            Setting::LockedClocks { range } => {
                self.scan_device().lock =
                    range.as_ref().map_or(VfLock::None, |r| VfLock::Frequency {
                        mhz: r.max_mhz as i32,
                    });
            }
            _ => return,
        }
        self.bump_vf_revision();
    }

    pub(crate) fn scan_xid(&mut self) {
        if let Some(scan) = self.scanner.as_mut() {
            scan.pending_xid = scan.whole_curve || scan.last_requested_mhz.is_some();
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ScanOp {
    Limits,
    Baseline,
    Zero,
    Observe,
    Offset { index: usize, mhz: i32 },
    Load { index: usize, budget_ms: u32 },
    Curve { curve: VfCurve },
    Restore { curve: VfCurve },
}

impl Machine {
    fn vf_index(&self, id: &DeviceIdentity, domain: VfDomain) -> IsgResult<usize> {
        let index = self.identity_index(id)?;
        if self.sleeping {
            return Err(IsgError::new(
                ErrorKind::Unavailable,
                "virtual GPU is asleep",
            ));
        }
        if domain != VfDomain::Graphics {
            return Err(IsgError::unsupported(format!(
                "no {domain:?} V/F table on this simulated GPU"
            )));
        }
        Ok(index)
    }

    pub(crate) fn vf_revision(&self, id: &DeviceIdentity, domain: VfDomain) -> IsgResult<u64> {
        let i = self.vf_index(id, domain)?;
        Ok(self.devices[i].vf_revision)
    }

    pub(crate) fn vf_snapshot(
        &self,
        id: &DeviceIdentity,
        domain: VfDomain,
        table: VfTable,
    ) -> IsgResult<VfCurve> {
        let i = self.vf_index(id, domain)?;
        let gpu = &self.devices[i];
        match table {
            VfTable::Current => gpu.current_vf_curve(),
            VfTable::Base => Ok(modeled_curve(gpu.b(), &[0; NODES], VfLock::None)),
        }
    }

    pub(crate) fn vf_write_verified(
        &mut self,
        id: &DeviceIdentity,
        domain: VfDomain,
        points: &[VfAdjustment],
    ) -> IsgResult<VfCurve> {
        let i = self.vf_index(id, domain)?;
        if points.len() > NODES {
            return Err(IsgError::invalid("expected at most 256 V/F offset updates"));
        }
        let gpu = &mut self.devices[i];
        let before = gpu.current_vf_curve()?;
        let offsets: Vec<_> = points.iter().map(|p| (p.index, p.offset_mhz)).collect();
        // The model shares its graphics offset envelope, while native table
        // entries retain integer MHz independently of scalar quantization.
        let (min, max, _) = gpu.offset_bounds(ClockDomain::Graphics);
        let candidate = apply_vf_offsets(&before, &offsets, min, max)?;
        let second_gpu = gpu.b();
        gpu.edit_vf(|scan| {
            if scan.model.stuck_readback {
                Ok(())
            } else {
                scan.install_table(&candidate, second_gpu)
            }
        })?;
        let observed = self.vf_snapshot(id, domain, VfTable::Current)?;
        verify_vf_curve(&candidate, &observed)?;
        Ok(observed)
    }

    fn scan_limits(&mut self, i: usize) -> IsgResult<ScanLimits> {
        let d = &self.devices[i];
        if !self.symbols.contains("nvmlDeviceGetTemperatureThreshold") {
            return Err(IsgError::unsupported("temperature ceiling unavailable"));
        }
        let max_power_mw = self
            .enforced(&d.identity.bdf)?
            .ok_or_else(|| IsgError::unsupported("power ceiling unavailable"))?;
        let max_temp_mc = match d.stored(&Field::TemperatureLimit)? {
            Setting::TemperatureLimit { c } => u32::try_from(c)
                .ok()
                .and_then(|t| t.checked_mul(1000))
                .ok_or_else(|| IsgError::invalid("invalid temperature ceiling"))?,
            _ => return Err(IsgError::unsupported("temperature ceiling unavailable")),
        };
        Ok(ScanLimits {
            max_power_mw,
            max_temp_mc,
            max_voltage_mv: self.devices[i].scan_device().model.max_voltage_mv,
        })
    }

    pub(crate) fn scan(&mut self, id: &DeviceIdentity, op: ScanOp) -> IsgResult<Value> {
        let i = self.vf_index(id, VfDomain::Graphics)?;
        let second_gpu = self.devices[i].b();
        match op {
            ScanOp::Limits => Ok(json!(self.scan_limits(i)?)),
            ScanOp::Observe => {
                let d = &mut self.devices[i];
                let scan = d.scan_device();
                if scan.pending_xid {
                    return Err(IsgError::new(
                        ErrorKind::Unavailable,
                        "Xid interrupted the synthetic workload",
                    ));
                }
                let mv = voltage(usize::from(scan.selected));
                let sources = self.sensors.get_mut(&d.label).unwrap();
                let obs = scan_inputs(sources, &self.symbols, self.now_ns, mv)?;
                Ok(json!((obs.temp_mc, obs.power_mw, obs.voltage_mv)))
            }
            ScanOp::Baseline => {
                let scan = self.devices[i].scan_device();
                if scan.pending_restore_readback {
                    scan.restore_readbacks = scan.restore_readbacks.saturating_add(1);
                    scan.pending_restore_readback = false;
                    if scan.restore_fault() == Some(RestoreFault::ReadbackFailure) {
                        return Err(IsgError::new(
                            ErrorKind::Readback,
                            "restored curve readback unavailable",
                        ));
                    }
                }
                Ok(json!(ScanBaseline {
                    curve: scan.curve(second_gpu),
                    base_index: 0,
                    upper_lock_index: UPPER
                }))
            }
            ScanOp::Zero => self.devices[i].edit_vf(|scan| {
                scan.offsets_mhz.fill(0);
                scan.lock = VfLock::None;
                scan.selected = 0;
                scan.whole_curve = false;
                Ok(Value::Null)
            }),
            ScanOp::Offset { index, mhz } => {
                let effective = self.devices[i].edit_vf(|scan| scan.request_offset(index, mhz))?;
                select_voltage(
                    self.sensors.get_mut(&self.devices[i].label).unwrap(),
                    voltage(index),
                    self.now_ns,
                );
                Ok(json!(effective))
            }
            ScanOp::Curve { curve } => {
                self.devices[i].edit_vf(|scan| scan.install(&curve, second_gpu, true))?;
                Ok(Value::Null)
            }
            ScanOp::Load { index, budget_ms } => {
                self.scan_load(i, index, budget_ms).map(|s| json!(s))
            }
            ScanOp::Restore { curve } => {
                let selected = self.devices[i].edit_vf(|scan| scan.restore(&curve, second_gpu))?;
                update_scan_inputs(
                    self.sensors.get_mut(&self.devices[i].label).unwrap(),
                    self.now_ns,
                    ScanObservation {
                        temp_mc: if second_gpu { 48_000 } else { 45_000 },
                        power_mw: if second_gpu { 150_000 } else { 120_000 },
                        voltage_mv: voltage(selected),
                    },
                    if second_gpu { 1950 } else { 1800 },
                    false,
                );
                Ok(Value::Null)
            }
        }
    }

    fn scan_load(&mut self, i: usize, index: usize, budget_ms: u32) -> IsgResult<RoundStatus> {
        if index >= NODES || budget_ms < 5000 {
            return Err(IsgError::invalid(
                "load requires a valid V/F node and at least 5000 ms",
            ));
        }
        let at = self
            .now_ns
            .checked_add(u64::from(budget_ms) * 1_000_000)
            .ok_or_else(|| IsgError::invalid("virtual load clock overflow"))?;
        let limits = self.scan_limits(i)?;
        let d = &mut self.devices[i];
        let second_gpu = d.b();
        let scan = d.scan_device();
        if !scan.whole_curve && scan.lock != (VfLock::Node { index }) {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "load node is not locked for probing",
            ));
        }
        let round = scan
            .load_rounds
            .checked_add(1)
            .ok_or_else(|| IsgError::invalid("too many synthetic load rounds"))?;
        let effect = scan
            .model
            .faults
            .iter()
            .find(|f| f.round == round)
            .map(|f| f.effect);
        let tested = if scan.whole_curve {
            0..NODES
        } else {
            index..index + 1
        };
        let nodes_tested = tested.len() as u16;
        let mut first_error_node = None;
        let mut temp_mc = 0;
        let mut demand_mw = 0;
        let mut voltage_mv = 0;
        for row in tested {
            let offset = scan.offsets_mhz[row];
            if offset > scan.model.headroom(row) {
                first_error_node.get_or_insert(row as u8);
            }
            let overclock = offset.max(0) as u32;
            temp_mc = temp_mc.max(51_000 + row as u32 * 85 + overclock * 32);
            demand_mw = demand_mw
                .max(113_000 + row as u32 * 270 + overclock * 140 + u32::from(second_gpu) * 10_000);
            voltage_mv = voltage_mv.max(voltage(row));
        }
        let thermal_throttle =
            temp_mc >= limits.max_temp_mc || effect == Some(LoadFaultEffect::ThermalThrottle);
        let power_throttle =
            demand_mw >= limits.max_power_mw || effect == Some(LoadFaultEffect::PowerThrottle);
        if thermal_throttle {
            temp_mc = limits.max_temp_mc;
        }
        let power_mw = if power_throttle {
            limits.max_power_mw
        } else {
            demand_mw
        };
        if effect == Some(LoadFaultEffect::VoltageLimit) {
            voltage_mv = limits.max_voltage_mv;
        }
        let status = match effect {
            Some(LoadFaultEffect::Disconnect) => RoundStatus::Disconnected,
            Some(LoadFaultEffect::Xid) => RoundStatus::DriverReset,
            _ if scan.pending_xid => RoundStatus::DriverReset,
            _ if thermal_throttle || power_throttle => RoundStatus::Throttled,
            _ if first_error_node.is_some()
                || effect == Some(LoadFaultEffect::ComputationError) =>
            {
                RoundStatus::ComputationError
            }
            _ => RoundStatus::Stable,
        };
        let curve_frequency_mhz = base_clock(index, second_gpu) + scan.offsets_mhz[index];
        let actual_frequency_mhz = (curve_frequency_mhz
            - if thermal_throttle || power_throttle {
                90
            } else {
                5
            })
        .max(0);
        let observed = status != RoundStatus::Disconnected;
        let sample = LoadSample {
            round,
            whole_curve: scan.whole_curve,
            nodes_tested: if observed { nodes_tested } else { 0 },
            first_error_node: if observed { first_error_node } else { None },
            index: index as u8,
            budget_ms,
            at_ns: at,
            curve_frequency_mhz,
            actual_frequency_mhz: observed.then_some(actual_frequency_mhz),
            temp_mc: observed.then_some(temp_mc),
            power_mw: observed.then_some(power_mw),
            voltage_mv: observed.then_some(voltage_mv),
            thermal_throttle,
            power_throttle,
            status,
        };
        scan.load_rounds = round;
        scan.load_elapsed_ms = scan.load_elapsed_ms.saturating_add(u64::from(budget_ms));
        if scan.load_history.len() == HISTORY {
            scan.load_history.pop_front();
        }
        scan.load_history.push_back(sample);
        self.now_ns = at;
        let sources = self.sensors.get_mut(&d.label).unwrap();
        if status == RoundStatus::Disconnected {
            d.online = false;
        } else {
            update_scan_inputs(
                sources,
                at,
                ScanObservation {
                    temp_mc,
                    power_mw,
                    voltage_mv,
                },
                actual_frequency_mhz,
                thermal_throttle,
            );
            if effect == Some(LoadFaultEffect::StaleTelemetry) {
                if let Some(sensor) = sources.iter_mut().find(|s| s.metric == "gpu_temperature") {
                    sensor.status = isg_protocol::SampleStatus::Timeout;
                }
            }
            if status == RoundStatus::DriverReset {
                capture_gpu(sources, "xid", 31.0, at)?;
            }
        }
        self.deliver_due_replies();
        Ok(status)
    }
}

/// Bound cursor to the simulated equipment's physical table. The same adapter handles
/// the private equipment socket and local virtual hardware.
pub struct SimScanBackend<'a> {
    dispatch: Box<dyn FnMut(ScanOp) -> IsgResult<Value> + Send + 'a>,
}

impl<'a> SimScanBackend<'a> {
    pub(crate) fn new(dispatch: impl FnMut(ScanOp) -> IsgResult<Value> + Send + 'a) -> Self {
        Self {
            dispatch: Box::new(dispatch),
        }
    }
    fn call<T: DeserializeOwned>(&mut self, op: ScanOp) -> IsgResult<T> {
        serde_json::from_value((self.dispatch)(op)?)
            .map_err(|e| IsgError::new(ErrorKind::Readback, e.to_string()))
    }
    pub fn device_limits(&mut self) -> IsgResult<ScanLimits> {
        self.call(ScanOp::Limits)
    }
}

impl ScanBackend for SimScanBackend<'_> {
    fn baseline(&mut self) -> IsgResult<ScanBaseline> {
        self.call(ScanOp::Baseline)
    }
    fn zero_offsets(&mut self) -> IsgResult<()> {
        self.call(ScanOp::Zero)
    }
    fn request_offset(&mut self, index: usize, offset_mhz: i32) -> IsgResult<i32> {
        self.call(ScanOp::Offset {
            index,
            mhz: offset_mhz,
        })
    }
    fn observation(&mut self) -> IsgResult<ScanObservation> {
        let (temp_mc, power_mw, voltage_mv) = self.call(ScanOp::Observe)?;
        Ok(ScanObservation {
            temp_mc,
            power_mw,
            voltage_mv,
        })
    }
    fn load_round(&mut self, index: usize, budget_ms: u32) -> IsgResult<LoadOutcome> {
        self.call::<RoundStatus>(ScanOp::Load { index, budget_ms })
            .map(Into::into)
    }
    fn set_curve(&mut self, curve: &VfCurve) -> IsgResult<()> {
        self.call(ScanOp::Curve {
            curve: curve.clone(),
        })
    }
    fn restore(&mut self, baseline: &ScanBaseline) -> IsgResult<()> {
        if baseline.base_index != 0 || baseline.upper_lock_index != UPPER {
            return Err(IsgError::invalid("restore outside the hardware V/F range"));
        }
        self.call(ScanOp::Restore {
            curve: baseline.curve.clone(),
        })
    }
}

pub(crate) fn run_offline(device: &str, model: &ScanModel, limits: ScanLimits) -> IsgResult<Value> {
    let mut m = Machine::new("modern-pair", 570)?;
    let index = m
        .devices
        .iter()
        .position(|d| d.label == device || d.identity.bdf.as_str() == device)
        .ok_or_else(|| IsgError::invalid("unknown virtual scanner device"))?;
    let d = &mut m.devices[index];
    d.scan_configure(model)?;
    let id = d.identity.clone();
    let progress = {
        let mut chip = SimScanBackend::new(|op| m.scan(&id, op));
        let bounds = chip.device_limits()?;
        let mut job =
            isg_scanner_engine::ScanJob::start(id.bdf.clone(), 1, limits, bounds, &mut chip)?;
        while !job.is_terminal() {
            job.step(&mut chip);
        }
        job.progress().clone()
    };
    Ok(
        json!({"synthetic":true,"now_ns":m.now_ns,"progress":progress,"equipment":m.devices[index].scanner}),
    )
}

#[cfg(test)]
mod tests;
