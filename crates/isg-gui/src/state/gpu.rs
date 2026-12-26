use super::{write_role, Queued, Route, RpcCall, Store};
use isg_protocol::{
    AmdRange, AmdTuningRead, AmdTuningState, AmdTuningWrite, GpuBinding, GpuObservations, GpuQuery,
    RpcError, StressLookup, StressPlan, StressStatus, V04Command, VfDomain, VfLock, VfRead,
    VfResult, VfTable, VfWrite, WhoAmI,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum GpuScope {
    Stress = 0,
    AmdTuning = 1,
    VfExact = 2,
    Accept = 3,
}

impl GpuScope {
    pub(crate) const ALL: [Self; 4] = [Self::Stress, Self::AmdTuning, Self::VfExact, Self::Accept];

    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum GpuMethod {
    Inventory,
    Observation,
    Start,
    Status,
    Cancel,
    AmdTuningRead,
    AmdTuningWrite,
    VfRead,
    VfWrite,
}

impl GpuMethod {
    fn is_stress(self) -> bool {
        matches!(self, Self::Start | Self::Status | Self::Cancel)
    }

    fn is_write(self) -> bool {
        matches!(
            self,
            Self::Start | Self::Cancel | Self::AmdTuningWrite | Self::VfWrite
        )
    }
}

/// Local transport evidence. The socket marks this just before attempting its first write.
#[derive(Debug, Clone, Default)]
pub(crate) struct GpuDispatch(Arc<AtomicBool>);

impl GpuDispatch {
    pub(crate) fn mark_sending(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub(crate) fn attempted(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    pub(crate) fn same_request(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Debug, Clone)]
pub(crate) enum GpuRequest {
    Inventory,
    Observation(GpuBinding),
    Start(StressPlan),
    Status(StressLookup),
    Cancel(StressLookup),
    AmdTuningRead(AmdTuningRead),
    AmdTuningWrite(AmdTuningWrite),
    VfRead(VfRead),
    VfWrite(VfWrite),
}

impl GpuRequest {
    fn method(&self) -> GpuMethod {
        match self {
            Self::Inventory => GpuMethod::Inventory,
            Self::Observation(_) => GpuMethod::Observation,
            Self::Start(_) => GpuMethod::Start,
            Self::Status(_) => GpuMethod::Status,
            Self::Cancel(_) => GpuMethod::Cancel,
            Self::AmdTuningRead(_) => GpuMethod::AmdTuningRead,
            Self::AmdTuningWrite(_) => GpuMethod::AmdTuningWrite,
            Self::VfRead(_) => GpuMethod::VfRead,
            Self::VfWrite(_) => GpuMethod::VfWrite,
        }
    }

    pub(crate) fn binding(&self) -> Option<&GpuBinding> {
        match self {
            Self::Inventory => None,
            Self::Observation(binding) => Some(binding),
            Self::Start(plan) => Some(&plan.binding),
            Self::Status(lookup) | Self::Cancel(lookup) => Some(&lookup.binding),
            Self::AmdTuningRead(read) => Some(&read.binding),
            Self::AmdTuningWrite(write) => Some(&write.binding),
            Self::VfRead(read) => Some(&read.binding),
            Self::VfWrite(write) => Some(&write.binding),
        }
    }
}

#[derive(Debug)]
pub(crate) struct GpuRoute {
    pub(crate) scope: GpuScope,
    pub(crate) operation: GpuRequest,
    pub(crate) simulated: bool,
    pub(crate) dispatch: GpuDispatch,
}

#[derive(Debug)]
pub(crate) enum GpuResponse {
    Observations(GpuObservations, Instant),
    Stress(StressStatus),
    AmdTuning(Box<AmdTuningState>),
    Vf(Box<VfResult>),
}

fn invalid(error: impl ToString) -> RpcError {
    RpcError::new(-32603, error.to_string())
}

fn stale() -> RpcError {
    RpcError::new(-32010, "The GPU binding, mode or stress run has changed.")
}

fn readback(error: impl ToString) -> RpcError {
    RpcError::new(-32012, error.to_string())
}

fn validate_amd_range(field: &str, value: i64, range: Option<&AmdRange>) -> Result<(), RpcError> {
    let Some(range) = range else {
        return Ok(());
    };
    let min = i64::from(range.min);
    let max = i64::from(range.max);
    if min > max {
        return Err(readback(format!(
            "AMD {field} range has reversed bounds ({min}..={max})."
        )));
    }
    if !(min..=max).contains(&value) {
        return Err(readback(format!(
            "AMD {field} value {value} is outside {min}..={max}."
        )));
    }
    match (range.step, range.step_origin) {
        (None, None) => Ok(()),
        (Some(0), _) => Err(readback(format!("AMD {field} range has a zero step."))),
        (Some(step), Some(origin)) => {
            let step = i64::from(step);
            let origin = i64::from(origin);
            let first = min + (origin - min).rem_euclid(step);
            if first > max {
                return Err(readback(format!(
                    "AMD {field} range contains no value at step {step}."
                )));
            }
            if (value - origin).rem_euclid(step) != 0 {
                return Err(readback(format!(
                    "AMD {field} value {value} does not align with step {step} from {origin}."
                )));
            }
            Ok(())
        }
        _ => Err(readback(format!(
            "AMD {field} range has incomplete step metadata."
        ))),
    }
}

fn validate_amd_state(
    state: &AmdTuningState,
    expected: &GpuBinding,
    simulated: bool,
) -> Result<(), RpcError> {
    state.binding.validate().map_err(invalid)?;
    if &state.binding != expected || state.simulated != simulated {
        return Err(stale());
    }
    state.tuning.validate().map_err(invalid)?;
    validate_amd_range(
        "core_min_mhz",
        i64::from(state.tuning.core_min_mhz),
        state.capabilities.core_min_mhz.as_ref(),
    )?;
    validate_amd_range(
        "core_max_mhz",
        i64::from(state.tuning.core_max_mhz),
        state.capabilities.core_max_mhz.as_ref(),
    )?;
    validate_amd_range(
        "voltage_offset_mv",
        i64::from(state.tuning.voltage_offset_mv),
        state.capabilities.voltage_offset_mv.as_ref(),
    )?;
    for anchor in &state.tuning.fan_curve {
        validate_amd_range(
            "fan_temperature_c",
            i64::from(anchor.temperature_c),
            state.capabilities.fan_temperature_c.as_ref(),
        )?;
        validate_amd_range(
            "fan_duty_percent",
            i64::from(anchor.duty_percent),
            state.capabilities.fan_duty_percent.as_ref(),
        )?;
    }
    Ok(())
}

fn validate_vf_result(
    result: &VfResult,
    expected_binding: &GpuBinding,
    simulated: bool,
    expected_domain: VfDomain,
    expected_table: VfTable,
) -> Result<(), RpcError> {
    result.binding.validate().map_err(invalid)?;
    if &result.binding != expected_binding
        || result.simulated != simulated
        || result.domain != expected_domain
        || result.table != expected_table
    {
        return Err(stale());
    }
    if result.source.trim().is_empty() {
        return Err(invalid("V/F response lacks a source."));
    }
    if result.curve.points.is_empty() {
        return Err(invalid("V/F response contains no curve points."));
    }
    isg_vf_engine::validate(&result.curve).map_err(invalid)?;
    if matches!(result.curve.lock, VfLock::Frequency { mhz } if mhz <= 0) {
        return Err(invalid("V/F lock frequency must be positive."));
    }
    for (index, point) in result.curve.points.iter().enumerate() {
        if point.mv <= 0.0 || point.base_mhz <= 0.0 {
            return Err(invalid(format!(
                "V/F point {index} has non-positive voltage or base clock."
            )));
        }
        let target = point.base_mhz + point.offset_mhz;
        if !target.is_finite() || target <= 0.0 || target > f64::from(i32::MAX) {
            return Err(invalid(format!(
                "V/F point {index} has an out-of-range effective clock."
            )));
        }
    }
    Ok(())
}

impl GpuRoute {
    fn query(&self) -> GpuQuery {
        GpuQuery {
            device: self.operation.binding().map(|b| b.bdf.clone()),
            require_sim: self.simulated,
        }
    }

    pub(crate) fn call(&self) -> RpcCall {
        let (method, params, write) = match &self.operation {
            GpuRequest::Inventory => ("gpu.inventory", json!(self.query()), false),
            GpuRequest::Observation(_) => ("gpu.observations", json!(self.query()), false),
            GpuRequest::Start(plan) => ("stress.start", json!(plan), true),
            GpuRequest::Status(lookup) => ("stress.status", json!(lookup), false),
            GpuRequest::Cancel(lookup) => ("stress.cancel", json!(lookup), true),
            GpuRequest::AmdTuningRead(read) => ("amd.tuning.read", json!(read), false),
            GpuRequest::AmdTuningWrite(write) => ("amd.tuning.write", json!(write), true),
            GpuRequest::VfRead(read) => ("vf.read", json!(read), false),
            GpuRequest::VfWrite(write) => ("vf.write", json!(write), true),
        };
        RpcCall {
            key: method.into(),
            method: method.into(),
            params,
            write,
        }
    }

    /// Recheck the actual encoded command at the queue and again on the connected socket.
    pub(crate) fn authorize(
        &self,
        call: &RpcCall,
        peer: Option<&WhoAmI>,
        readonly: bool,
    ) -> Result<(), RpcError> {
        let expected = self.call();
        if expected.method != call.method
            || expected.params != call.params
            || expected.write != call.write
        {
            return Err(stale());
        }
        let command = V04Command::decode(&call.request(1))
            .ok_or_else(|| invalid("Unknown GPU command."))??;
        let peer = peer
            .filter(|id| id.sim_mode == self.simulated)
            .ok_or_else(stale)?;
        if command.requires_write() && (readonly || !write_role(peer)) {
            return Err(RpcError::new(
                -32003,
                "This session has read-only GPU access.",
            ));
        }
        if call.params.get("require_sim").and_then(Value::as_bool) != Some(self.simulated) {
            return Err(stale());
        }
        Ok(())
    }

    pub(crate) fn decode(&self, value: Value, received: Instant) -> Result<GpuResponse, RpcError> {
        match &self.operation {
            GpuRequest::Inventory | GpuRequest::Observation(_) => {
                let observations: GpuObservations =
                    serde_json::from_value(value).map_err(invalid)?;
                let query = self.query();
                if matches!(self.operation, GpuRequest::Inventory) {
                    query
                        .validate_inventory_response(&observations)
                        .map_err(invalid)?;
                } else {
                    query.validate_response(&observations).map_err(invalid)?;
                }
                if observations.simulated != self.simulated
                    || self.operation.binding().is_some_and(|binding| {
                        !matches!(observations.devices.as_slice(), [one] if &one.binding == binding)
                    })
                {
                    return Err(stale());
                }
                Ok(GpuResponse::Observations(observations, received))
            }
            GpuRequest::Start(_) | GpuRequest::Status(_) | GpuRequest::Cancel(_) => {
                let status: StressStatus = serde_json::from_value(value).map_err(invalid)?;
                let matches_request = match &self.operation {
                    GpuRequest::Start(plan) => {
                        status.workload == plan.workload
                            && status.expected_min_work == plan.expected_min_work
                    }
                    GpuRequest::Status(lookup) | GpuRequest::Cancel(lookup) => {
                        status.run_id == lookup.run_id
                    }
                    _ => unreachable!(),
                };
                if self.operation.binding() != Some(&status.binding)
                    || status.simulated != self.simulated
                    || !matches_request
                {
                    return Err(stale());
                }
                Ok(GpuResponse::Stress(status))
            }
            GpuRequest::AmdTuningRead(read) => {
                let state: AmdTuningState = serde_json::from_value(value).map_err(invalid)?;
                validate_amd_state(&state, &read.binding, self.simulated)?;
                Ok(GpuResponse::AmdTuning(Box::new(state)))
            }
            GpuRequest::AmdTuningWrite(write) => {
                let state: AmdTuningState = serde_json::from_value(value).map_err(invalid)?;
                validate_amd_state(&state, &write.binding, self.simulated)?;
                if !write.clamp && state.tuning != write.tuning {
                    return Err(readback(
                        "AMD tuning readback disagrees with the strict write request.",
                    ));
                }
                Ok(GpuResponse::AmdTuning(Box::new(state)))
            }
            GpuRequest::VfRead(read) => {
                let result: VfResult = serde_json::from_value(value).map_err(invalid)?;
                validate_vf_result(
                    &result,
                    &read.binding,
                    self.simulated,
                    read.domain,
                    read.table,
                )?;
                Ok(GpuResponse::Vf(Box::new(result)))
            }
            GpuRequest::VfWrite(write) => {
                let result: VfResult = serde_json::from_value(value).map_err(invalid)?;
                validate_vf_result(
                    &result,
                    &write.binding,
                    self.simulated,
                    write.domain,
                    VfTable::Current,
                )?;
                if result.cached {
                    return Err(readback("V/F write returned a cached curve."));
                }
                for adjustment in &write.points {
                    let Some(point) = result.curve.points.get(usize::from(adjustment.index)) else {
                        return Err(readback(format!(
                            "V/F readback is missing point index {}.",
                            adjustment.index
                        )));
                    };
                    if point.offset_mhz != f64::from(adjustment.offset_mhz) {
                        return Err(readback(format!(
                            "V/F readback disagrees at point index {}.",
                            adjustment.index
                        )));
                    }
                }
                Ok(GpuResponse::Vf(Box::new(result)))
            }
        }
    }
}

/// The v0.4 inventory includes cards without a v0.3 tuning identity. Keep outstanding
/// requests scoped to each panel's selection, including the daemon-issued incarnation.
#[derive(Default)]
pub(super) struct GpuIo {
    pub(super) binding: Option<GpuBinding>,
    epoch: u64,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    pub(super) outgoing: VecDeque<Queued>,
    pending: BTreeMap<GpuMethod, GpuDispatch>,
    replies: VecDeque<GpuReceipt>,
}

#[derive(Debug)]
pub(crate) struct GpuReceipt {
    pub(crate) method: GpuMethod,
    pub(crate) dispatch: GpuDispatch,
    pub(crate) result: Result<GpuResponse, RpcError>,
}

impl GpuIo {
    pub(super) fn reset(&mut self, binding: Option<GpuBinding>) {
        self.cancelled.store(true, Ordering::Release);
        *self = Self {
            binding,
            epoch: self.epoch.wrapping_add(1),
            ..Self::default()
        };
    }

    pub(super) fn reset_connection(&mut self) {
        // A reply event and a disconnect can reach the event pump before the next repaint.
        // Deliver already-received run IDs and first terminals to their original tickets.
        let mut receipts = std::mem::take(&mut self.replies);
        receipts.retain(|r| r.method.is_stress());
        self.reset(None);
        self.replies = receipts;
    }

    pub(super) fn has_sent_write(&self) -> bool {
        self.pending
            .iter()
            .any(|(method, dispatch)| method.is_write() && dispatch.attempted())
    }

    pub(super) fn complete(
        &mut self,
        epoch: u64,
        route: GpuRoute,
        result: Result<Value, RpcError>,
        at: Instant,
    ) {
        let method = route.operation.method();
        if self.epoch != epoch
            || !self
                .pending
                .get(&method)
                .is_some_and(|pending| pending.same_request(&route.dispatch))
        {
            return;
        }
        self.pending.remove(&method);
        if result.is_ok() {
            route.dispatch.mark_sending();
        }
        self.replies.push_back(GpuReceipt {
            method,
            dispatch: route.dispatch.clone(),
            result: result.and_then(|value| route.decode(value, at)),
        });
    }
}

impl Store {
    fn gpu_lane(&self, scope: GpuScope) -> &GpuIo {
        &self.gpu_lanes[scope.index()]
    }

    fn gpu_lane_mut(&mut self, scope: GpuScope) -> &mut GpuIo {
        &mut self.gpu_lanes[scope.index()]
    }

    pub(crate) fn select_gpu_in(&mut self, scope: GpuScope, binding: Option<&GpuBinding>) {
        let lane = self.gpu_lane_mut(scope);
        if lane.binding.as_ref() != binding {
            lane.reset(binding.cloned());
        }
    }

    pub(crate) fn reset_gpu_in(&mut self, scope: GpuScope) {
        self.gpu_lane_mut(scope).reset(None);
    }

    pub(crate) fn gpu_pending_in(&self, scope: GpuScope, method: GpuMethod) -> bool {
        self.gpu_lane(scope).pending.contains_key(&method)
    }

    pub(crate) fn gpu_in_flight_in(&self, scope: GpuScope) -> bool {
        let lane = self.gpu_lane(scope);
        !lane.pending.is_empty() || !lane.replies.is_empty()
    }

    pub(crate) fn take_gpu_reply_in(
        &mut self,
        scope: GpuScope,
        method: GpuMethod,
    ) -> Option<Result<GpuResponse, RpcError>> {
        let lane = self.gpu_lane_mut(scope);
        let index = lane
            .replies
            .iter()
            .position(|receipt| receipt.method == method)?;
        lane.replies.remove(index).map(|receipt| receipt.result)
    }

    pub(crate) fn take_stress_reply_in(&mut self, scope: GpuScope) -> Option<GpuReceipt> {
        let lane = self.gpu_lane_mut(scope);
        let index = lane
            .replies
            .iter()
            .position(|receipt| receipt.method.is_stress())?;
        lane.replies.remove(index)
    }

    pub(crate) fn request_gpu_in(
        &mut self,
        scope: GpuScope,
        operation: GpuRequest,
    ) -> Result<GpuDispatch, RpcError> {
        if !self.connected || self.identity.is_none() || self.identity != self.peer {
            return Err(RpcError::new(-32001, "Daemon identity unavailable."));
        }
        let method = operation.method();
        if self.gpu_lane(scope).pending.contains_key(&method) {
            return Err(RpcError::new(-32009, "The GPU request is already pending."));
        }
        if operation.binding().is_some()
            && operation.binding() != self.gpu_lane(scope).binding.as_ref()
        {
            return Err(stale());
        }
        let route = GpuRoute {
            scope,
            operation,
            simulated: self.sim_mode(),
            dispatch: GpuDispatch::default(),
        };
        let call = route.call();
        let readonly = self.readonly || self.readonly_at_start;
        route.authorize(&call, self.peer.as_ref(), readonly)?;
        let dispatch = route.dispatch.clone();
        let connection = self.connection;
        let lane = self.gpu_lane_mut(scope);
        lane.pending.insert(method, dispatch.clone());
        lane.replies.retain(|receipt| receipt.method != method);
        lane.outgoing.push_back(Queued {
            call,
            route: Route::Gpu(Box::new(route)),
            connection,
            selection: lane.epoch,
            device: None,
            cancelled: lane.cancelled.clone(),
            readonly,
            queued_at: Instant::now(),
        });
        Ok(dispatch)
    }

    pub(crate) fn select_gpu(&mut self, binding: Option<&GpuBinding>) {
        self.select_gpu_in(GpuScope::Stress, binding);
    }

    pub(crate) fn gpu_pending(&self, method: GpuMethod) -> bool {
        self.gpu_pending_in(GpuScope::Stress, method)
    }

    pub(crate) fn take_gpu_reply(
        &mut self,
        method: GpuMethod,
    ) -> Option<Result<GpuResponse, RpcError>> {
        self.take_gpu_reply_in(GpuScope::Stress, method)
    }

    pub(crate) fn take_stress_reply(&mut self) -> Option<GpuReceipt> {
        self.take_stress_reply_in(GpuScope::Stress)
    }

    pub(crate) fn request_gpu(&mut self, operation: GpuRequest) -> Result<GpuDispatch, RpcError> {
        self.request_gpu_in(GpuScope::Stress, operation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::{
        AmdFanAnchor, AmdTuning, AmdTuningCaps, EffectiveRole, GpuVendor, VfAdjustment, VfCurve,
        VfPoint,
    };

    fn session() -> Store {
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: false,
                effective_role: EffectiveRole::Monitor,
                sim_mode: false,
            }),
        );
        store
    }

    fn admin_session(sim_mode: bool) -> Store {
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: true,
                effective_role: EffectiveRole::Administrator,
                sim_mode,
            }),
        );
        store
    }

    fn card(generation: u64) -> GpuBinding {
        GpuBinding {
            bdf: "0000:20:00.0".parse().unwrap(),
            uuid: None,
            vendor: GpuVendor::Amd,
            generation,
        }
    }

    fn nvidia_card(generation: u64) -> GpuBinding {
        GpuBinding {
            bdf: "0000:21:00.0".parse().unwrap(),
            uuid: Some("GPU-NV-1".into()),
            vendor: GpuVendor::Nvidia,
            generation,
        }
    }

    fn readings(binding: &GpuBinding, simulated: bool) -> Value {
        json!({"simulated": simulated, "devices": [{"binding": binding, "provider": "amdgpu", "readings": []}]})
    }

    fn amd_range(min: i32, max: i32, step: u32, origin: i32) -> AmdRange {
        AmdRange {
            min,
            max,
            step: Some(step),
            step_origin: Some(origin),
        }
    }

    fn amd_state(binding: &GpuBinding, simulated: bool) -> AmdTuningState {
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

    fn vf_result(binding: &GpuBinding, simulated: bool, cached: bool, offset_10: f64) -> VfResult {
        let mut points: Vec<VfPoint> = (0..16)
            .map(|i| VfPoint {
                mv: 700.0 + 10.0 * i as f64,
                base_mhz: 1200.0 + 15.0 * i as f64,
                offset_mhz: 0.0,
            })
            .collect();
        points[10].offset_mhz = offset_10;
        VfResult {
            binding: binding.clone(),
            simulated,
            domain: VfDomain::Graphics,
            table: VfTable::Current,
            curve: VfCurve {
                points,
                lock: VfLock::None,
            },
            sampled_at_ns: 1_000,
            cache_age_ms: if cached { 25 } else { 0 },
            cached,
            source: "sim.nvidia.graphics.current".into(),
        }
    }

    #[test]
    fn switching_away_and_back_discards_earlier_replies_without_consuming_the_new_request() {
        let mut store = session();
        let (one, replacement) = (card(1), card(2));
        store.select_gpu(Some(&one));
        store
            .request_gpu(GpuRequest::Observation(one.clone()))
            .unwrap();
        let old = store.next_call(Instant::now()).unwrap();
        store.select_gpu(Some(&replacement));
        store.select_gpu(Some(&one));
        store
            .request_gpu(GpuRequest::Observation(one.clone()))
            .unwrap();
        let current = store.next_call(Instant::now()).unwrap();
        store.complete(old, Ok(readings(&one, false)), Instant::now());
        assert!(store.gpu_pending(GpuMethod::Observation));
        assert!(store.take_gpu_reply(GpuMethod::Observation).is_none());
        let received = Instant::now();
        store.complete(current, Ok(readings(&one, false)), received);
        assert!(matches!(store.take_gpu_reply(GpuMethod::Observation),
            Some(Ok(GpuResponse::Observations(obs, time))) if time == received && obs.devices[0].binding == one));
    }

    #[test]
    fn readonly_query_accepts_optional_uuid_and_rejects_replaced_binding_and_changed_mode() {
        let mut store = session();
        let selected = card(1);
        store.select_gpu(Some(&selected));
        for (observed, simulated) in [(card(2), false), (card(1), true)] {
            store
                .request_gpu(GpuRequest::Observation(selected.clone()))
                .unwrap();
            let read = store.next_call(Instant::now()).unwrap();
            assert_eq!(
                read.call.params,
                json!({"device": "0000:20:00.0", "require_sim": false})
            );
            store.complete(read, Ok(readings(&observed, simulated)), Instant::now());
            assert!(matches!(
                store.take_gpu_reply(GpuMethod::Observation),
                Some(Err(_))
            ));
        }
        let lookup = StressLookup {
            binding: selected,
            run_id: u64::MAX,
            require_sim: false,
        };
        assert_eq!(
            store
                .request_gpu(GpuRequest::Cancel(lookup.clone()))
                .unwrap_err()
                .code,
            -32003
        );
        store.request_gpu(GpuRequest::Status(lookup)).unwrap();
        assert!(store.gpu_pending(GpuMethod::Status));
        assert_eq!(
            store.next_call(Instant::now()).unwrap().call.params["run_id"].as_u64(),
            Some(u64::MAX)
        );
    }

    #[test]
    fn stress_receipts_remain_in_socket_order_across_gui_repaints() {
        let mut store = admin_session(false);
        let binding = card(3);
        store.select_gpu(Some(&binding));
        let lookup = StressLookup {
            binding: binding.clone(),
            run_id: 88,
            require_sim: false,
        };
        store
            .request_gpu(GpuRequest::Status(lookup.clone()))
            .unwrap();
        store.request_gpu(GpuRequest::Cancel(lookup)).unwrap();
        let status = store.next_call(Instant::now()).unwrap();
        let cancel = store.next_call(Instant::now()).unwrap();
        let plan = StressPlan {
            binding,
            workload: isg_protocol::StressWorkload::Vram,
            expected_min_work: 8,
            timeout_ms: 1000,
            seed: 1,
            require_sim: false,
        };
        let mut first = StressStatus::new(88, &plan, false);
        first.completed_work = 8;
        first.termination_reason = Some(isg_protocol::TerminationReason::Completed);
        let mut second = first.clone();
        second.termination_reason = Some(isg_protocol::TerminationReason::Cancelled);
        store.complete(status, Ok(json!(first)), Instant::now());
        store.complete(cancel, Ok(json!(second)), Instant::now());
        assert!(
            matches!(store.take_stress_reply(), Some(GpuReceipt {method: GpuMethod::Status, result: Ok(GpuResponse::Stress(s)), ..}) if s.passed())
        );
        assert!(
            matches!(store.take_stress_reply(), Some(GpuReceipt {method: GpuMethod::Cancel, result: Ok(GpuResponse::Stress(s)), ..}) if !s.passed())
        );
    }

    #[test]
    fn four_scopes_isolate_selection_inventory_and_stress_receipts() {
        let mut store = admin_session(true);
        let amd = card(5);
        let nv = nvidia_card(7);
        store.select_gpu(Some(&amd));
        let plan = StressPlan {
            binding: amd.clone(),
            workload: isg_protocol::StressWorkload::Vram,
            expected_min_work: 8,
            timeout_ms: 1000,
            seed: 1,
            require_sim: true,
        };
        store.request_gpu(GpuRequest::Start(plan.clone())).unwrap();
        let start = store.next_call(Instant::now()).unwrap();

        // Other scopes can independently select, queue inventory, and reset without affecting Stress.
        store.select_gpu_in(GpuScope::AmdTuning, Some(&amd));
        store
            .request_gpu_in(GpuScope::AmdTuning, GpuRequest::Inventory)
            .unwrap();
        store.select_gpu_in(GpuScope::VfExact, Some(&nv));
        store
            .request_gpu_in(GpuScope::VfExact, GpuRequest::Inventory)
            .unwrap();
        store.select_gpu_in(GpuScope::Accept, Some(&amd));
        store
            .request_gpu_in(GpuScope::Accept, GpuRequest::Inventory)
            .unwrap();
        assert!(store.gpu_in_flight_in(GpuScope::Stress));
        assert!(store.gpu_in_flight_in(GpuScope::AmdTuning));
        assert!(store.gpu_in_flight_in(GpuScope::VfExact));
        assert!(store.gpu_in_flight_in(GpuScope::Accept));

        // Resetting AmdTuning, VfExact, and Accept must never cancel or drop Stress.
        store.reset_gpu_in(GpuScope::AmdTuning);
        store.reset_gpu_in(GpuScope::VfExact);
        store.reset_gpu_in(GpuScope::Accept);
        assert!(!store.gpu_in_flight_in(GpuScope::AmdTuning));
        assert!(!store.gpu_in_flight_in(GpuScope::VfExact));
        assert!(!store.gpu_in_flight_in(GpuScope::Accept));
        assert!(store.gpu_pending(GpuMethod::Start));

        let mut terminal = StressStatus::new(42, &plan, true);
        terminal.completed_work = 8;
        terminal.termination_reason = Some(isg_protocol::TerminationReason::Completed);
        store.complete(start, Ok(json!(terminal)), Instant::now());
        assert!(matches!(
            store.take_stress_reply(),
            Some(GpuReceipt {
                method: GpuMethod::Start,
                result: Ok(GpuResponse::Stress(status)),
                ..
            }) if status.run_id == 42 && status.passed()
        ));
    }

    #[test]
    fn amd_tuning_decode_distinguishes_strict_from_clamped_and_enforces_readonly_guard() {
        let amd = card(11);
        let state = amd_state(&amd, true);

        // Monitor / readonly sessions cannot queue amd.tuning.write.
        let mut monitor = session();
        monitor.select_gpu_in(GpuScope::AmdTuning, Some(&amd));
        let err = monitor
            .request_gpu_in(
                GpuScope::AmdTuning,
                GpuRequest::AmdTuningWrite(AmdTuningWrite {
                    binding: amd.clone(),
                    require_sim: false,
                    tuning: state.tuning.clone(),
                    clamp: false,
                }),
            )
            .unwrap_err();
        assert_eq!(err.code, -32003);

        // Strict write rejects differing readback with -32012.
        let mut admin = admin_session(true);
        admin.select_gpu_in(GpuScope::AmdTuning, Some(&amd));
        let mut strict_req = state.tuning.clone();
        strict_req.voltage_offset_mv = -30;
        admin
            .request_gpu_in(
                GpuScope::AmdTuning,
                GpuRequest::AmdTuningWrite(AmdTuningWrite {
                    binding: amd.clone(),
                    require_sim: true,
                    tuning: strict_req,
                    clamp: false,
                }),
            )
            .unwrap();
        let strict_call = admin.next_call(Instant::now()).unwrap();
        assert_eq!(strict_call.call.method, "amd.tuning.write");
        assert!(strict_call.call.write);
        admin.complete(strict_call, Ok(json!(state)), Instant::now());
        assert!(matches!(
            admin.take_gpu_reply_in(GpuScope::AmdTuning, GpuMethod::AmdTuningWrite),
            Some(Err(err)) if err.code == -32012
        ));

        // Clamped write accepts legal clamped state so the UI can show requested vs applied diff.
        let mut clamped_req = state.tuning.clone();
        clamped_req.voltage_offset_mv = -153;
        clamped_req.core_max_mhz = 2413;
        admin
            .request_gpu_in(
                GpuScope::AmdTuning,
                GpuRequest::AmdTuningWrite(AmdTuningWrite {
                    binding: amd.clone(),
                    require_sim: true,
                    tuning: clamped_req,
                    clamp: true,
                }),
            )
            .unwrap();
        let clamp_call = admin.next_call(Instant::now()).unwrap();
        let mut applied = state;
        applied.tuning.voltage_offset_mv = -150;
        applied.tuning.core_max_mhz = 2425;
        admin.complete(clamp_call, Ok(json!(applied)), Instant::now());
        assert!(matches!(
            admin.take_gpu_reply_in(GpuScope::AmdTuning, GpuMethod::AmdTuningWrite),
            Some(Ok(GpuResponse::AmdTuning(returned)))
                if returned.tuning.voltage_offset_mv == -150
                    && returned.tuning.core_max_mhz == 2425
        ));
    }

    #[test]
    fn vf_write_decode_rejects_cached_or_mismatched_readback_and_tracks_sent_writes() {
        let nv = nvidia_card(14);
        let mut admin = admin_session(true);
        admin.select_gpu_in(GpuScope::VfExact, Some(&nv));

        // Monitor cannot send vf.write.
        let mut monitor = session();
        monitor.select_gpu_in(GpuScope::VfExact, Some(&nv));
        let err = monitor
            .request_gpu_in(
                GpuScope::VfExact,
                GpuRequest::VfWrite(VfWrite {
                    binding: nv.clone(),
                    domain: VfDomain::Graphics,
                    points: vec![VfAdjustment {
                        index: 10,
                        offset_mhz: 30,
                    }],
                    require_sim: false,
                }),
            )
            .unwrap_err();
        assert_eq!(err.code, -32003);

        // Cached reply on vf.write fails with -32012.
        let write = VfWrite {
            binding: nv.clone(),
            domain: VfDomain::Graphics,
            points: vec![VfAdjustment {
                index: 10,
                offset_mhz: 30,
            }],
            require_sim: true,
        };
        let dispatch = admin
            .request_gpu_in(GpuScope::VfExact, GpuRequest::VfWrite(write.clone()))
            .unwrap();
        let work = admin.next_call(Instant::now()).unwrap();
        assert_eq!(work.call.method, "vf.write");
        assert!(work.call.write);
        dispatch.mark_sending();
        assert!(admin.gpu_lanes[GpuScope::VfExact.index()].has_sent_write());
        admin.complete(
            work,
            Ok(json!(vf_result(&nv, true, true, 30.0))),
            Instant::now(),
        );
        assert!(matches!(
            admin.take_gpu_reply_in(GpuScope::VfExact, GpuMethod::VfWrite),
            Some(Err(err)) if err.code == -32012
        ));

        // Mismatched per-index offset fails with -32012.
        admin
            .request_gpu_in(GpuScope::VfExact, GpuRequest::VfWrite(write.clone()))
            .unwrap();
        let work = admin.next_call(Instant::now()).unwrap();
        admin.complete(
            work,
            Ok(json!(vf_result(&nv, true, false, 15.0))),
            Instant::now(),
        );
        assert!(matches!(
            admin.take_gpu_reply_in(GpuScope::VfExact, GpuMethod::VfWrite),
            Some(Err(err)) if err.code == -32012
        ));

        // Uncached matching readback succeeds.
        admin
            .request_gpu_in(GpuScope::VfExact, GpuRequest::VfWrite(write))
            .unwrap();
        let work = admin.next_call(Instant::now()).unwrap();
        admin.complete(
            work,
            Ok(json!(vf_result(&nv, true, false, 30.0))),
            Instant::now(),
        );
        assert!(matches!(
            admin.take_gpu_reply_in(GpuScope::VfExact, GpuMethod::VfWrite),
            Some(Ok(GpuResponse::Vf(res)))
                if !res.cached && res.curve.points[10].offset_mhz == 30.0
        ));
    }

    #[test]
    fn offline_reports_unconfirmed_writes_across_all_gpu_scopes() {
        let amd = card(21);
        let mut store = admin_session(true);
        store.select_gpu_in(GpuScope::AmdTuning, Some(&amd));
        let dispatch = store
            .request_gpu_in(
                GpuScope::AmdTuning,
                GpuRequest::AmdTuningWrite(AmdTuningWrite {
                    binding: amd.clone(),
                    require_sim: true,
                    tuning: amd_state(&amd, true).tuning,
                    clamp: false,
                }),
            )
            .unwrap();
        dispatch.mark_sending();
        store.offline(1, "socket closed".into());
        assert!(store
            .notice
            .contains("The AMD tuning request for 0000:20:00.0 has an unconfirmed outcome."));
    }

    #[test]
    fn gpu_in_flight_in_stays_true_until_completed_replies_are_drained() {
        let amd = card(31);
        let mut store = admin_session(true);
        store.select_gpu_in(GpuScope::AmdTuning, Some(&amd));
        assert!(!store.gpu_in_flight_in(GpuScope::AmdTuning));

        store
            .request_gpu_in(
                GpuScope::AmdTuning,
                GpuRequest::AmdTuningRead(AmdTuningRead {
                    binding: amd.clone(),
                    require_sim: true,
                }),
            )
            .unwrap();
        let work = store.next_call(Instant::now()).unwrap();
        assert!(store.gpu_in_flight_in(GpuScope::AmdTuning));

        // Completing the request moves it from `pending` into `replies`; the lane stays active
        // so a same-frame `hidden()` call cannot wipe the unconsumed receipt.
        let state = amd_state(&amd, true);
        store.complete(work, Ok(json!(state)), Instant::now());
        assert!(!store.gpu_pending_in(GpuScope::AmdTuning, GpuMethod::AmdTuningRead));
        assert!(store.gpu_in_flight_in(GpuScope::AmdTuning));

        assert!(matches!(
            store.take_gpu_reply_in(GpuScope::AmdTuning, GpuMethod::AmdTuningRead),
            Some(Ok(GpuResponse::AmdTuning(returned))) if returned.tuning == state.tuning
        ));
        assert!(!store.gpu_in_flight_in(GpuScope::AmdTuning));
    }
}
