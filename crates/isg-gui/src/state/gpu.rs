use super::{write_role, Queued, Route, RpcCall, Store};
use isg_protocol::{
    GpuBinding, GpuObservations, GpuQuery, RpcError, StressLookup, StressPlan, StressStatus,
    V04Command, WhoAmI,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum GpuMethod {
    Inventory,
    Observation,
    Start,
    Status,
    Cancel,
}

impl GpuMethod {
    fn is_stress(self) -> bool {
        matches!(self, Self::Start | Self::Status | Self::Cancel)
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
}

impl GpuRequest {
    fn method(&self) -> GpuMethod {
        match self {
            Self::Inventory => GpuMethod::Inventory,
            Self::Observation(_) => GpuMethod::Observation,
            Self::Start(_) => GpuMethod::Start,
            Self::Status(_) => GpuMethod::Status,
            Self::Cancel(_) => GpuMethod::Cancel,
        }
    }

    pub(crate) fn binding(&self) -> Option<&GpuBinding> {
        match self {
            Self::Inventory => None,
            Self::Observation(binding) => Some(binding),
            Self::Start(plan) => Some(&plan.binding),
            Self::Status(lookup) | Self::Cancel(lookup) => Some(&lookup.binding),
        }
    }
}

#[derive(Debug)]
pub(crate) struct GpuRoute {
    pub(crate) operation: GpuRequest,
    pub(crate) simulated: bool,
    pub(crate) dispatch: GpuDispatch,
}

pub(crate) enum GpuResponse {
    Observations(GpuObservations, Instant),
    Stress(StressStatus),
}

fn invalid(error: impl ToString) -> RpcError {
    RpcError::new(-32603, error.to_string())
}

fn stale() -> RpcError {
    RpcError::new(-32010, "The GPU binding, mode or stress run has changed.")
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
            operation => {
                let status: StressStatus = serde_json::from_value(value).map_err(invalid)?;
                let matches_request = match operation {
                    GpuRequest::Start(plan) => {
                        status.workload == plan.workload
                            && status.expected_min_work == plan.expected_min_work
                    }
                    GpuRequest::Status(lookup) | GpuRequest::Cancel(lookup) => {
                        status.run_id == lookup.run_id
                    }
                    _ => unreachable!(),
                };
                if operation.binding() != Some(&status.binding)
                    || status.simulated != self.simulated
                    || !matches_request
                {
                    return Err(stale());
                }
                Ok(GpuResponse::Stress(status))
            }
        }
    }
}

/// The v0.4 inventory includes cards without a v0.3 tuning identity. Keep outstanding
/// requests scoped to its own selection, including the daemon-issued incarnation.
#[derive(Default)]
pub(super) struct GpuIo {
    pub(super) binding: Option<GpuBinding>,
    epoch: u64,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    pub(super) outgoing: VecDeque<Queued>,
    pending: BTreeMap<GpuMethod, GpuDispatch>,
    replies: VecDeque<GpuReceipt>,
}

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
        [GpuMethod::Start, GpuMethod::Cancel]
            .iter()
            .any(|method| self.pending.get(method).is_some_and(GpuDispatch::attempted))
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
    pub(crate) fn select_gpu(&mut self, binding: Option<&GpuBinding>) {
        if self.gpu.binding.as_ref() != binding {
            self.gpu.reset(binding.cloned());
        }
    }

    pub(crate) fn gpu_pending(&self, method: GpuMethod) -> bool {
        self.gpu.pending.contains_key(&method)
    }

    pub(crate) fn take_gpu_reply(
        &mut self,
        method: GpuMethod,
    ) -> Option<Result<GpuResponse, RpcError>> {
        let index = self
            .gpu
            .replies
            .iter()
            .position(|receipt| receipt.method == method)?;
        self.gpu.replies.remove(index).map(|receipt| receipt.result)
    }

    pub(crate) fn take_stress_reply(&mut self) -> Option<GpuReceipt> {
        let index = self
            .gpu
            .replies
            .iter()
            .position(|receipt| receipt.method.is_stress())?;
        self.gpu.replies.remove(index)
    }

    pub(crate) fn request_gpu(&mut self, operation: GpuRequest) -> Result<GpuDispatch, RpcError> {
        if !self.connected || self.identity.is_none() || self.identity != self.peer {
            return Err(RpcError::new(-32001, "Daemon identity unavailable."));
        }
        let method = operation.method();
        if self.gpu.pending.contains_key(&method) {
            return Err(RpcError::new(-32009, "The GPU request is already pending."));
        }
        if operation.binding().is_some() && operation.binding() != self.gpu.binding.as_ref() {
            return Err(stale());
        }
        let route = GpuRoute {
            operation,
            simulated: self.sim_mode(),
            dispatch: GpuDispatch::default(),
        };
        let call = route.call();
        let readonly = self.readonly || self.readonly_at_start;
        route.authorize(&call, self.peer.as_ref(), readonly)?;
        let dispatch = route.dispatch.clone();
        self.gpu.pending.insert(method, dispatch.clone());
        self.gpu.replies.retain(|receipt| receipt.method != method);
        self.gpu.outgoing.push_back(Queued {
            call,
            route: Route::Gpu(Box::new(route)),
            connection: self.connection,
            selection: self.gpu.epoch,
            device: None,
            cancelled: self.gpu.cancelled.clone(),
            readonly,
            queued_at: Instant::now(),
        });
        Ok(dispatch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::{EffectiveRole, GpuVendor};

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

    fn card(generation: u64) -> GpuBinding {
        GpuBinding {
            bdf: "0000:20:00.0".parse().unwrap(),
            uuid: None,
            vendor: GpuVendor::Amd,
            generation,
        }
    }

    fn readings(binding: &GpuBinding, simulated: bool) -> Value {
        json!({"simulated": simulated, "devices": [{"binding": binding, "provider": "amdgpu", "readings": []}]})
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
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: true,
                effective_role: EffectiveRole::Administrator,
                sim_mode: false,
            }),
        );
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
}
