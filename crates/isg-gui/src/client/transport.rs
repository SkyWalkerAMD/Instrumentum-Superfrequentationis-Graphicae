use super::{Event, Events};
use crate::state::{
    classify, fits_frame, write_role, DraftKey, GpuDispatch, GpuRequest, GpuRoute, Poll, Queued,
    Route,
};
use isg_protocol::{
    parse_json, read_frame, write_frame, EffectiveRole, ProbeResult, Request, Response, RpcError,
    WhoAmI,
};
use serde_json::{json, Value};
use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

const READ_WAIT: Duration = Duration::from_secs(4);
const WRITE_WAIT: Duration = Duration::from_secs(15);
const QUEUE_WAIT: Duration = Duration::from_secs(5);
type Reply = Result<Value, RpcError>;

#[cfg(unix)]
type Socket = tokio::net::UnixStream;
#[cfg(not(unix))]
type Socket = tokio::io::DuplexStream;

#[cfg(unix)]
async fn connect(path: &Path) -> io::Result<Socket> {
    tokio::net::UnixStream::connect(path).await
}

#[cfg(not(unix))]
async fn connect(_: &Path) -> io::Result<Socket> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Desktop IPC requires a Unix domain socket.",
    ))
}

#[cfg(unix)]
fn daemon_id(socket: &Socket) -> Option<(u32, u32, i32)> {
    let cred = socket.peer_cred().ok()?;
    Some((cred.uid(), cred.gid(), cred.pid()?))
}

#[cfg(not(unix))]
fn daemon_id(_: &Socket) -> Option<(u32, u32, i32)> {
    None
}

pub(super) async fn run(path: &Path, mut input: mpsc::Receiver<Queued>, events: &Events) {
    let mut epoch = 0_u64;
    let mut delay = Duration::from_millis(250);
    loop {
        let connected = timeout(READ_WAIT, connect(path)).await;
        let reason = match connected {
            Ok(Ok(stream)) => {
                epoch += 1;
                let started = Instant::now();
                let daemon = daemon_id(&stream);
                let dial = || {
                    let path = path.to_owned();
                    async move {
                        let socket = connect(&path).await?;
                        if daemon.is_none() || daemon_id(&socket) != daemon {
                            return Err(invalid(
                                "The scenario socket belongs to a different or unverified daemon.",
                            ));
                        }
                        Ok(socket)
                    }
                };
                match session(stream, epoch, &mut input, events, dial).await {
                    Ok(()) => return,
                    Err(error) => {
                        if started.elapsed() >= READ_WAIT {
                            delay = Duration::from_millis(250);
                        }
                        format!("Disconnected from {}. {error}", path.display())
                    }
                }
            }
            Ok(Err(e)) => format!("Waiting for {}. {e}", path.display()),
            Err(_) => format!("Connecting to {} timed out.", path.display()),
        };
        if events.send(Event::Offline(epoch, reason)).await.is_err() {
            return;
        }
        sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(4));
    }
}

struct Wire<S> {
    stream: S,
    next_id: u64,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Wire<S> {
    async fn identity(&mut self) -> io::Result<Result<WhoAmI, String>> {
        Ok(self
            .rpc("whoami", json!({}), READ_WAIT)
            .await?
            .map_err(|e| e.message)
            .and_then(|value| serde_json::from_value::<WhoAmI>(value).map_err(|e| e.to_string()))
            .and_then(|id| {
                if id.can_write == (id.effective_role == EffectiveRole::Administrator) {
                    Ok(id)
                } else {
                    Err("Inconsistent daemon role.".into())
                }
            }))
    }

    async fn rpc(&mut self, method: &str, params: Value, wait: Duration) -> io::Result<Reply> {
        self.rpc_tracked(method, params, wait, None).await
    }

    async fn rpc_tracked(
        &mut self,
        method: &str,
        params: Value,
        wait: Duration,
        dispatch: Option<&GpuDispatch>,
    ) -> io::Result<Reply> {
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("RPC IDs exhausted"))?;
        let request = Request {
            jsonrpc: "2.0".into(),
            id,
            method: method.into(),
            params,
        };
        if !fits_frame(&request) {
            return Ok(Err(RpcError::new(
                -32602,
                "Request exceeds the RPC frame limit.",
            )));
        }
        timeout(wait, async {
            if let Some(dispatch) = dispatch {
                dispatch.mark_sending();
            }
            write_frame(&mut self.stream, &request).await?;
            let data = read_frame(&mut self.stream).await?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "Daemon closed the socket.")
            })?;
            let json = parse_json(&data, 32).map_err(invalid)?;
            match serde_json::from_value::<Response>(json).map_err(invalid)? {
                Response::Success(v) if v.id == id && v.jsonrpc == "2.0" => Ok(Ok(v.result)),
                Response::Failure(v) if v.id == Some(id) && v.jsonrpc == "2.0" => Ok(Err(v.error)),
                _ => Err(invalid("Unexpected response ID or JSON-RPC version.")),
            }
        })
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("Timed out waiting for {method}."),
            )
        })?
    }

    async fn verify_card(
        &mut self,
        expected: Option<&DraftKey>,
    ) -> io::Result<Result<(), RpcError>> {
        let Some(expected) = expected else {
            return Ok(Err(RpcError::new(-32010, "No verified GPU identity.")));
        };
        let inventory = self
            .rpc("probe-caps", json!({"device": expected.bdf}), READ_WAIT)
            .await?;
        Ok(inventory.and_then(|value| {
            let probe: ProbeResult = serde_json::from_value(value)
                .map_err(|e| RpcError::new(-32603, format!("Invalid GPU inventory: {e}")))?;
            if probe.devices.len() == 1 && DraftKey::from(&probe.devices[0].identity) == *expected {
                Ok(())
            } else {
                Err(RpcError::new(
                    -32005,
                    "The selected GPU UUID or generation has changed.",
                ))
            }
        }))
    }

    async fn dispatch(&mut self, work: &Queued, peer: Option<&WhoAmI>) -> io::Result<Reply> {
        if let Route::Gpu(route) = &work.route {
            if let Err(error) = route.authorize(&work.call, peer, work.readonly) {
                return Ok(Err(error));
            }
            if work.call.write {
                let Some(binding) = route.operation.binding() else {
                    return Ok(Err(RpcError::new(
                        -32010,
                        "A GPU write requires a GPU binding.",
                    )));
                };
                let check = GpuRoute {
                    scope: route.scope,
                    operation: GpuRequest::Observation(binding.clone()),
                    simulated: route.simulated,
                    dispatch: GpuDispatch::default(),
                };
                let observation = check.call();
                let reply = self
                    .rpc(&observation.method, observation.params, READ_WAIT)
                    .await?;
                if let Err(error) = reply.and_then(|value| check.decode(value, Instant::now())) {
                    return Ok(Err(error));
                }
            }
            // Selection can change while the socket is reading the binding preflight.
            if work.cancelled.load(Ordering::Acquire) || work.queued_at.elapsed() >= QUEUE_WAIT {
                return Ok(Err(RpcError::new(
                    -32011,
                    "GPU request expired before dispatch.",
                )));
            }
            let wait = if work.call.write {
                WRITE_WAIT
            } else {
                READ_WAIT
            };
            return self
                .rpc_tracked(
                    &work.call.method,
                    work.call.params.clone(),
                    wait,
                    Some(&route.dispatch),
                )
                .await;
        }
        let policy = match classify(&work.call, work.device.as_ref()) {
            Ok(policy) => policy,
            Err(error) => return Ok(Err(error)),
        };
        let write = work.call.write || policy.write;
        if (write && (work.readonly || !peer.is_some_and(write_role)))
            || (policy.sim_only && !peer.is_some_and(|id| id.sim_mode))
        {
            return Ok(Err(RpcError::new(
                -32003,
                "This socket session cannot perform the requested operation.",
            )));
        }
        if write && !policy.global && !policy.amd_sim_inject {
            if let Err(error) = self.verify_card(work.device.as_ref()).await? {
                return Ok(Err(error));
            }
        }
        if work.cancelled.load(Ordering::Acquire) || work.queued_at.elapsed() >= QUEUE_WAIT {
            return Ok(Err(RpcError::new(
                -32011,
                "Request expired before dispatch.",
            )));
        }
        let wait = if write { WRITE_WAIT } else { READ_WAIT };
        let reply = self
            .rpc(&work.call.method, work.call.params.clone(), wait)
            .await?;
        if matches!(work.route, Route::Poll(Poll::Telemetry, Some(_)))
            && reply.as_ref().is_ok_and(|v| v["reset"] == true)
        {
            // An unanticipated full snapshot can mean a replacement at the same PCI address.
            if let Err(error) = self.verify_card(work.device.as_ref()).await? {
                return Ok(Err(error));
            }
        }
        if policy.global || policy.amd_sim_inject {
            Ok(reply)
        } else {
            Ok(reply.and_then(|result| work.check_result(result)))
        }
    }
}

fn invalid(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

async fn run_scenario<T: AsyncRead + AsyncWrite + Unpin>(
    dial: impl Future<Output = io::Result<T>>,
    work: &Queued,
) -> Reply {
    let stream = timeout(READ_WAIT, dial)
        .await
        .map_err(|_| RpcError::new(-32011, "Opening the simulator socket timed out."))?
        .map_err(|e| RpcError::new(-32001, e.to_string()))?;
    let mut wire = Wire { stream, next_id: 1 };
    let identity = wire
        .identity()
        .await
        .map_err(|e| RpcError::new(-32001, e.to_string()))?
        .map_err(|e| RpcError::new(-32003, e))?;
    wire.dispatch(work, Some(&identity)).await.map_err(|e| {
        RpcError::new(
            -32013,
            format!(
                "The scenario connection failed. Check the simulated device for its outcome. {e}"
            ),
        )
    })?
}

async fn session<S, F, T>(
    stream: S,
    epoch: u64,
    input: &mut mpsc::Receiver<Queued>,
    events: &Events,
    dial_scenario: impl Fn() -> F,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = io::Result<T>> + Send + 'static,
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut wire = Wire { stream, next_id: 1 };
    let peer = wire.identity().await?;
    events.send(Event::Online(epoch, peer.clone())).await?;
    let mut scenario = JoinSet::new();
    loop {
        let mut unsolicited = [0_u8; 1];
        let work = tokio::select! {
            Some(done) = scenario.join_next(), if !scenario.is_empty() => {
                let (work, result) = done.map_err(io::Error::other)?;
                events.send(Event::Reply(Box::new(work), result, Instant::now())).await?;
                continue;
            }
            ready = wire.stream.read(&mut unsolicited) => match ready? {
                0 => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Daemon closed the socket.")),
                _ => return Err(invalid("Unsolicited data on RPC connection.")),
            },
            next = input.recv() => match next { Some(work) => work, None => return Ok(()) },
        };
        // Old commands stay tagged even if a reconnect finishes before the UI processes its events.
        if work.connection != epoch || work.cancelled.load(Ordering::Acquire) {
            continue;
        }
        let result = if work.queued_at.elapsed() >= QUEUE_WAIT {
            Err(RpcError::new(
                -32011,
                "Request timed out in the desktop queue.",
            ))
        } else if work.call.method == "sim-scenario" {
            if work.readonly || !peer.as_ref().is_ok_and(|p| write_role(p) && p.sim_mode) {
                Err(RpcError::new(
                    -32003,
                    "This session cannot start a simulator scenario.",
                ))
            } else if !scenario.is_empty() {
                Err(RpcError::new(
                    -32009,
                    "A simulator scenario is already running.",
                ))
            } else {
                // Keep the selected telemetry cursor on the primary socket throughout the run.
                // Dropping this session also cancels the outstanding scenario socket task.
                let dial = dial_scenario();
                scenario.spawn(async move {
                    let outcome = run_scenario(dial, &work).await;
                    (work, outcome)
                });
                continue;
            }
        } else {
            wire.dispatch(&work, peer.as_ref().ok()).await?
        };
        events
            .send(Event::Reply(Box::new(work), result, Instant::now()))
            .await?;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod v04_write_tests {
    use super::*;
    use crate::state::{GpuMethod, GpuResponse, GpuScope, Store};
    use isg_protocol::{
        AmdFanAnchor, AmdRange, AmdTuning, AmdTuningCaps, AmdTuningState, AmdTuningWrite,
        GpuBinding, GpuVendor, VfAdjustment, VfCurve, VfDomain, VfLock, VfPoint, VfResult, VfTable,
        VfWrite,
    };

    const AMD_BDF: &str = "0000:7e:00.0";
    const NV_BDF: &str = "0000:21:00.0";

    fn admin(sim: bool) -> WhoAmI {
        WhoAmI {
            can_write: true,
            effective_role: EffectiveRole::Administrator,
            sim_mode: sim,
        }
    }

    async fn read_req<S: AsyncRead + Unpin>(peer: &mut S) -> Request {
        serde_json::from_slice(&read_frame(peer).await.unwrap().expect("request frame")).unwrap()
    }

    fn amd_tuning_state(binding: &GpuBinding) -> AmdTuningState {
        let range = |min, max, step, origin| AmdRange {
            min,
            max,
            step: Some(step),
            step_origin: Some(origin),
        };
        AmdTuningState {
            binding: binding.clone(),
            simulated: true,
            capabilities: AmdTuningCaps {
                core_min_mhz: Some(range(300, 2500, 25, 300)),
                core_max_mhz: Some(range(500, 3000, 25, 500)),
                voltage_offset_mv: Some(range(-150, 50, 5, 0)),
                fan_temperature_c: Some(range(20, 100, 1, 20)),
                fan_duty_percent: Some(range(0, 100, 1, 0)),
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

    #[tokio::test]
    async fn amd_tuning_write_runs_observation_binding_preflight_before_socket_write() {
        for observed_generation in [7, 8] {
            let mut store = Store::new(false);
            store.online(1, Ok(admin(true)));
            let binding = GpuBinding {
                bdf: AMD_BDF.parse().unwrap(),
                uuid: Some("SIM-AMD-7E00".into()),
                generation: 7,
                vendor: GpuVendor::Amd,
            };
            store.select_gpu_in(GpuScope::AmdTuning, Some(&binding));
            let state = amd_tuning_state(&binding);
            let write = AmdTuningWrite {
                binding: binding.clone(),
                require_sim: true,
                tuning: state.tuning.clone(),
                clamp: false,
            };
            let dispatch = store
                .request_gpu_in(
                    GpuScope::AmdTuning,
                    GpuRequest::AmdTuningWrite(write.clone()),
                )
                .unwrap();
            let command = store.next_call(Instant::now()).unwrap();
            let (socket, mut peer) = tokio::io::duplex(8192);
            let client = async {
                let mut wire = Wire {
                    stream: socket,
                    next_id: 1,
                };
                wire.dispatch(&command, Some(&admin(true))).await.unwrap()
            };
            let daemon = async {
                let check = read_req(&mut peer).await;
                assert_eq!(check.method, "gpu.observations");
                assert_eq!(
                    check.params,
                    json!({"device": AMD_BDF, "require_sim": true})
                );
                let observed = GpuBinding {
                    generation: observed_generation,
                    ..binding
                };
                write_frame(
                    &mut peer,
                    &Response::ok(
                        check.id,
                        json!({
                            "simulated": true,
                            "devices": [{"binding": observed, "provider": "sim-amdgpu", "readings": []}]
                        }),
                    ),
                )
                .await
                .unwrap();
                if observed_generation != 7 {
                    assert!(read_frame(&mut peer).await.unwrap().is_none());
                } else {
                    let req = read_req(&mut peer).await;
                    assert_eq!(req.method, "amd.tuning.write");
                    assert_eq!(req.params, json!(write));
                    write_frame(&mut peer, &Response::ok(req.id, json!(state)))
                        .await
                        .unwrap();
                }
            };
            let (reply, ()) = timeout(Duration::from_secs(3), async {
                tokio::join!(client, daemon)
            })
            .await
            .unwrap();
            assert_eq!(dispatch.attempted(), observed_generation == 7);
            if observed_generation == 7 {
                store.complete(command, reply, Instant::now());
                assert!(matches!(
                    store.take_gpu_reply_in(GpuScope::AmdTuning, GpuMethod::AmdTuningWrite),
                    Some(Ok(GpuResponse::AmdTuning(returned))) if returned.tuning == state.tuning
                ));
            } else {
                assert_eq!(reply.unwrap_err().code, -32010);
            }
        }
    }

    #[tokio::test]
    async fn vf_write_runs_observation_binding_preflight_before_socket_write() {
        for observed_generation in [4, 5] {
            let mut store = Store::new(false);
            store.online(1, Ok(admin(true)));
            let binding = GpuBinding {
                bdf: NV_BDF.parse().unwrap(),
                uuid: Some("GPU-NV-1".into()),
                generation: 4,
                vendor: GpuVendor::Nvidia,
            };
            store.select_gpu_in(GpuScope::VfExact, Some(&binding));
            let write = VfWrite {
                binding: binding.clone(),
                domain: VfDomain::Graphics,
                points: vec![VfAdjustment {
                    index: 2,
                    offset_mhz: 45,
                }],
                require_sim: true,
            };
            let dispatch = store
                .request_gpu_in(GpuScope::VfExact, GpuRequest::VfWrite(write.clone()))
                .unwrap();
            let command = store.next_call(Instant::now()).unwrap();
            let result = VfResult {
                binding: binding.clone(),
                simulated: true,
                domain: VfDomain::Graphics,
                table: VfTable::Current,
                curve: VfCurve {
                    points: (0..4)
                        .map(|i| VfPoint {
                            mv: 750.0 + 10.0 * i as f64,
                            base_mhz: 1200.0 + 15.0 * i as f64,
                            offset_mhz: if i == 2 { 45.0 } else { 0.0 },
                        })
                        .collect(),
                    lock: VfLock::None,
                },
                sampled_at_ns: 99,
                cache_age_ms: 0,
                cached: false,
                source: "sim.nvidia.graphics.current".into(),
            };
            let (socket, mut peer) = tokio::io::duplex(8192);
            let client = async {
                let mut wire = Wire {
                    stream: socket,
                    next_id: 1,
                };
                wire.dispatch(&command, Some(&admin(true))).await.unwrap()
            };
            let daemon = async {
                let check = read_req(&mut peer).await;
                assert_eq!(check.method, "gpu.observations");
                assert_eq!(check.params, json!({"device": NV_BDF, "require_sim": true}));
                let observed = GpuBinding {
                    generation: observed_generation,
                    ..binding
                };
                write_frame(
                    &mut peer,
                    &Response::ok(
                        check.id,
                        json!({
                            "simulated": true,
                            "devices": [{"binding": observed, "provider": "sim.nvml", "readings": []}]
                        }),
                    ),
                )
                .await
                .unwrap();
                if observed_generation != 4 {
                    assert!(read_frame(&mut peer).await.unwrap().is_none());
                } else {
                    let req = read_req(&mut peer).await;
                    assert_eq!(req.method, "vf.write");
                    assert_eq!(req.params, json!(write));
                    write_frame(&mut peer, &Response::ok(req.id, json!(result)))
                        .await
                        .unwrap();
                }
            };
            let (reply, ()) = timeout(Duration::from_secs(3), async {
                tokio::join!(client, daemon)
            })
            .await
            .unwrap();
            assert_eq!(dispatch.attempted(), observed_generation == 4);
            if observed_generation == 4 {
                store.complete(command, reply, Instant::now());
                assert!(matches!(
                    store.take_gpu_reply_in(GpuScope::VfExact, GpuMethod::VfWrite),
                    Some(Ok(GpuResponse::Vf(returned)))
                        if !returned.cached && returned.curve.points[2].offset_mhz == 45.0
                ));
            } else {
                assert_eq!(reply.unwrap_err().code, -32010);
            }
        }
    }

    fn monitor(sim: bool) -> WhoAmI {
        WhoAmI {
            can_write: false,
            effective_role: EffectiveRole::Monitor,
            sim_mode: sim,
        }
    }

    fn nv_caps(bdf: &str, uuid: &str) -> isg_protocol::DeviceCaps {
        isg_protocol::DeviceCaps {
            identity: isg_protocol::DeviceIdentity {
                bdf: bdf.parse().unwrap(),
                uuid: uuid.into(),
                name: "NV Fixture".into(),
                generation: 1,
            },
            driver: "sim".into(),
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

    #[tokio::test]
    async fn global_record_start_and_stop_succeed_without_nvml_probe_caps_and_preserve_watchdog() {
        // 1. AMD-only / zero-NVML session: record-start & record-stop skip probe-caps completely.
        let mut store = Store::new(false);
        store.online(1, Ok(admin(false)));
        assert!(store.draft_key().is_none());
        assert!(store.request(
            "record.start",
            "record-start",
            json!({"max_duration_secs": 30, "max_bytes": 1048576, "version": 2}),
            true,
        ));
        let start_cmd = store.next_call(Instant::now()).unwrap();
        let (socket, mut peer) = tokio::io::duplex(8192);
        let client = async {
            let mut wire = Wire {
                stream: socket,
                next_id: 1,
            };
            wire.dispatch(&start_cmd, Some(&admin(false)))
                .await
                .unwrap()
        };
        let daemon = async {
            let req = read_req(&mut peer).await;
            assert_eq!(req.method, "record-start");
            assert_eq!(req.params["version"], 2);
            write_frame(
                &mut peer,
                &Response::ok(
                    req.id,
                    json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0, "version": 2}),
                ),
            )
            .await
            .unwrap();
        };
        let (reply, ()) = timeout(Duration::from_secs(3), async {
            tokio::join!(client, daemon)
        })
        .await
        .unwrap();
        let ok = reply.expect("global record-start should succeed without NVML probe-caps");
        assert_eq!(ok["recording_id"], 7);
        store.complete(start_cmd, Ok(ok), Instant::now());
        assert_eq!(store.reply("record.start").unwrap()["version"], 2);

        // 2. With NVML devices & active watchdog: global record-start/stop preserve NVML watchdog
        //    on both queue and completion, and pending/completed "record.*" survive selection switch.
        let a = nv_caps(NV_BDF, "GPU-NV-A");
        let b = nv_caps("0000:42:00.0", "GPU-NV-B");
        store.devices = vec![a.clone(), b.clone()];
        store.select(&a.identity.bdf);
        assert_eq!(store.reply("record.start").unwrap()["recording_id"], 7);
        store.watchdog = Some(isg_protocol::WatchdogStatus {
            device: a.identity.bdf.clone(),
            observed_mono_ns: 1_000,
            transaction: Some("tx-nv".into()),
            phase: Some(isg_protocol::TrialPhase::Pending),
            deadline_mono_ns: Some(31_000_000_000),
            remaining_ms: Some(30_000),
        });
        assert!(store.request("record.stop", "record-stop", json!({}), true));
        assert!(
            store.watchdog.is_some(),
            "global record-stop must not drop NVML watchdog on queue"
        );
        let stop_cmd = store.next_call(Instant::now()).unwrap();
        let (socket, mut peer) = tokio::io::duplex(8192);
        let client = async {
            let mut wire = Wire {
                stream: socket,
                next_id: 1,
            };
            wire.dispatch(&stop_cmd, Some(&admin(false))).await.unwrap()
        };
        let daemon = async {
            let req = read_req(&mut peer).await;
            assert_eq!(req.method, "record-stop");
            write_frame(
                &mut peer,
                &Response::ok(
                    req.id,
                    json!({"recording_id": 7, "active": false, "bytes": 512, "dropped": 0, "version": 2}),
                ),
            )
            .await
            .unwrap();
        };
        let (reply, ()) = timeout(Duration::from_secs(3), async {
            tokio::join!(client, daemon)
        })
        .await
        .unwrap();
        store.complete(stop_cmd, reply, Instant::now());
        assert!(
            store.watchdog.is_some(),
            "global record-stop completion must not drop NVML watchdog"
        );
        assert_eq!(
            store.take_reply("record.stop").unwrap()["active"],
            json!(false)
        );

        // 3. Pending "record.*" request survives NVML selection switch and completes cleanly.
        assert!(store.request("record.status", "record-status", json!({}), false));
        let status_cmd = store.next_call(Instant::now()).unwrap();
        store.select(&b.identity.bdf);
        assert!(store.pending("record.status"));
        assert!(!status_cmd.cancelled.load(Ordering::Acquire));
        store.complete(
            status_cmd,
            Ok(json!({"recording_id": 7, "active": false, "bytes": 512, "dropped": 0, "version": 2})),
            Instant::now(),
        );
        assert_eq!(store.take_reply("record.status").unwrap()["bytes"], 512);
    }

    #[tokio::test]
    async fn global_record_start_fails_closed_on_monitor_and_readonly() {
        for (readonly, peer) in [
            (false, Some(monitor(true))),
            (true, Some(admin(true))),
            (false, None),
        ] {
            let mut store = Store::new(readonly);
            store.online(1, peer.clone().ok_or_else(|| "unverified peer".to_owned()));
            assert!(!store.request("record.start", "record-start", json!({"version": 2}), true));

            let forged = Queued {
                call: crate::state::RpcCall {
                    key: "record.start".into(),
                    method: "record-start".into(),
                    params: json!({"version": 2}),
                    write: false,
                },
                route: Route::View,
                connection: 1,
                selection: 0,
                device: None,
                cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                readonly,
                queued_at: Instant::now(),
            };
            let (socket, mut daemon_peer) = tokio::io::duplex(8192);
            let client = async {
                let mut wire = Wire {
                    stream: socket,
                    next_id: 1,
                };
                wire.dispatch(&forged, peer.as_ref()).await.unwrap()
            };
            let daemon = async {
                assert!(
                    read_frame(&mut daemon_peer).await.unwrap().is_none(),
                    "unauthorized record-start must not send any wire frame"
                );
            };
            let (reply, ()) = timeout(Duration::from_secs(3), async {
                tokio::join!(client, daemon)
            })
            .await
            .unwrap();
            assert_eq!(reply.unwrap_err().code, -32003);
        }
    }

    #[tokio::test]
    async fn amd_sim_inject_skips_nvml_probe_caps_and_enforces_sim_admin_guards() {
        // 1. Succeeds with zero NVML devices (draft_key == None) and zero probe-caps frames.
        let mut store = Store::new(false);
        store.online(1, Ok(admin(true)));
        assert!(store.draft_key().is_none());
        let params = json!({
            "device": AMD_BDF,
            "fault": {"kind": "amd_scenario", "scenario": "reset"},
        });
        assert!(store.request("sim.amd.reset", "sim-inject", params.clone(), true));
        let cmd = store.next_call(Instant::now()).unwrap();
        let (socket, mut peer) = tokio::io::duplex(8192);
        let client = async {
            let mut wire = Wire {
                stream: socket,
                next_id: 1,
            };
            wire.dispatch(&cmd, Some(&admin(true))).await.unwrap()
        };
        let daemon = async {
            let req = read_req(&mut peer).await;
            assert_eq!(req.method, "sim-inject");
            assert_eq!(req.params, params);
            write_frame(
                &mut peer,
                &Response::ok(
                    req.id,
                    json!({"injected": true, "now_ns": 42, "bus_epoch": 1}),
                ),
            )
            .await
            .unwrap();
        };
        let (reply, ()) = timeout(Duration::from_secs(3), async {
            tokio::join!(client, daemon)
        })
        .await
        .unwrap();
        let ok = reply.expect("AMD sim-inject should succeed without NVML probe-caps");
        assert_eq!(ok["injected"], json!(true));
        store.complete(cmd, Ok(ok), Instant::now());
        // Survives NVML selection changes.
        let nv = nv_caps(NV_BDF, "GPU-NV-1");
        store.devices = vec![nv.clone()];
        store.select(&nv.identity.bdf);
        assert_eq!(
            store.reply("sim.amd.reset").unwrap()["injected"],
            json!(true)
        );

        // 2. Non-AMD NVML sim-inject STILL requires NVML DraftKey and fails closed without it.
        let mut amd_only = Store::new(false);
        amd_only.online(1, Ok(admin(true)));
        assert!(!amd_only.request(
            "sim.nv.temp",
            "sim-inject",
            json!({"device": NV_BDF, "fault": {"kind": "temperature", "c": 85}}),
            true,
        ));
        assert!(amd_only.notice.contains("selected GPU"));

        // 3. AMD sim-inject fails closed on Monitor, --readonly, non-sim hardware, or unverified peer.
        for (readonly, peer) in [
            (false, Some(monitor(true))),
            (true, Some(admin(true))),
            (false, Some(admin(false))),
            (false, None),
        ] {
            let mut s = Store::new(readonly);
            s.online(1, peer.clone().ok_or_else(|| "unverified peer".to_owned()));
            assert!(!s.request("sim.amd.reset", "sim-inject", params.clone(), true));

            let forged = Queued {
                call: crate::state::RpcCall {
                    key: "sim.amd.reset".into(),
                    method: "sim-inject".into(),
                    params: params.clone(),
                    write: false,
                },
                route: Route::View,
                connection: 1,
                selection: 0,
                device: None,
                cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                readonly,
                queued_at: Instant::now(),
            };
            let (socket, mut daemon_peer) = tokio::io::duplex(8192);
            let client = async {
                let mut wire = Wire {
                    stream: socket,
                    next_id: 1,
                };
                wire.dispatch(&forged, peer.as_ref()).await.unwrap()
            };
            let daemon = async {
                assert!(
                    read_frame(&mut daemon_peer).await.unwrap().is_none(),
                    "unauthorized AMD sim-inject must not send any wire frame"
                );
            };
            let (reply, ()) = timeout(Duration::from_secs(3), async {
                tokio::join!(client, daemon)
            })
            .await
            .unwrap();
            assert_eq!(reply.unwrap_err().code, -32003);
        }
    }

    #[test]
    fn global_dirty_sections_work_without_nvml_draft_key_and_reset_on_reconnect() {
        let mut store = Store::new(false);
        store.online(1, Ok(admin(true)));
        assert!(store.draft_key().is_none());
        store.set_dirty("amd_tuning", true);
        store.set_dirty("vf_exact", true);
        assert!(store.dirty("amd_tuning"));
        assert!(store.dirty("vf_exact"));
        store.set_dirty("amd_tuning", false);
        assert!(!store.dirty("amd_tuning"));
        assert!(store.dirty("vf_exact"));
        store.offline(1, "disconnected".into());
        assert!(!store.dirty("vf_exact"));
    }
}
