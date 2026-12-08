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
                        "A stress write requires a GPU binding.",
                    )));
                };
                let check = GpuRoute {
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
        if write {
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
        Ok(reply.and_then(|result| work.check_result(result)))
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
