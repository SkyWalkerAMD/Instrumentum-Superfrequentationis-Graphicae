use crate::delta::{DeltaSnapshot, DeltaWindow};
use crate::scenario::ScenarioRun;
use crate::service::{conflict, encode, filter_telemetry, Service};
use isg_protocol::*;
use isg_telemetry_bus::PluginEvent;
use serde_json::Value;
use std::{io, sync::Arc, time::Duration};
use tokio::{
    net::UnixStream,
    sync::{mpsc, oneshot, watch},
    time::timeout,
};

#[derive(Clone)]
pub(crate) struct Publication {
    pub(crate) frame: TelemetryFrame,
    devices: Vec<(DeviceIdentity, std::collections::BTreeSet<StreamKey>)>,
    pub(crate) virtual_clock: bool,
}

pub(crate) enum Method {
    Existing(Command),
    Desktop(DesktopCommand),
    V03(V03Command),
    V04(V04Command),
}

impl Method {
    fn requires_write(&self) -> bool {
        match self {
            Self::Existing(c) => c.requires_write(),
            Self::Desktop(c) => c.requires_write(),
            Self::V03(c) => c.requires_write(),
            Self::V04(c) => c.requires_write(),
        }
    }
}

pub(crate) enum Answer {
    Json(Value),
    Snapshot(DeltaSnapshot),
}

pub(crate) type Reply = oneshot::Sender<IsgResult<Answer>>;

pub(crate) enum Work {
    Request(Box<Method>, bool, Reply),
    Poll(oneshot::Sender<()>),
    ScanStep(oneshot::Sender<()>),
    Sleep(bool, oneshot::Sender<IsgResult<()>>),
    Plugin(PluginEvent),
    Reload(crate::plugins::Registry, oneshot::Sender<IsgResult<()>>),
    Shutdown(oneshot::Sender<IsgResult<bool>>),
}

pub(crate) type Control = mpsc::Sender<Work>;
pub(crate) type State = watch::Receiver<(u64, bool)>;

struct ScenarioJob {
    run: ScenarioRun,
    reply: Reply,
}

impl ScenarioJob {
    fn finish(self, service: &mut Service, result: IsgResult<ScenarioResult>) {
        let cleanup = self.run.finish(service, result.is_err());
        let result = match (result, cleanup) {
            (Err(failure), Err(cleanup)) => {
                Err(conflict(format!("{failure}. Scenario recovery: {cleanup}")))
            }
            (result, Ok(())) => result,
            (_, Err(cleanup)) => Err(cleanup),
        };
        let _ = self.reply.send(result.and_then(encode).map(Answer::Json));
    }
}

fn request(
    service: &mut Service,
    job: &mut Option<ScenarioJob>,
    method: Method,
    admin: bool,
    reply: Reply,
) -> bool {
    if method.requires_write() {
        if !admin {
            let _ = reply.send(Err(IsgError::new(
                ErrorKind::Permission,
                "root or isg-admin membership required",
            )));
            return false;
        }
        if job.is_some() {
            match &method {
                Method::Existing(
                    Command::Reset(_)
                    | Command::Profile(ProfileRequest::Maintenance { enabled: true, .. }),
                ) => {
                    if let Some(job) = job.take() {
                        job.finish(service, Err(conflict("scenario interrupted by operator")));
                    }
                }
                Method::Desktop(DesktopCommand::SafeguardAck(_))
                | Method::V04(V04Command::StressCancel(_))
                | Method::V03(
                    V03Command::RecordStart(_)
                    | V03Command::RecordStop(_)
                    | V03Command::PluginRegister(_),
                ) => {}
                _ => {
                    let _ = reply.send(Err(conflict("a simulated scenario is already running")));
                    return false;
                }
            }
        }
    }
    let result = match method {
        Method::Existing(c) => service.dispatch(c),
        Method::V04(c) => service.dispatch_v04(c),
        Method::V03(c) => match c {
            V03Command::ScanStart(p) => service.scan_start(p).and_then(encode),
            V03Command::ScanStatus(p) => service.scan_status(&p.device).and_then(encode),
            V03Command::ScanCancel(p) => service.scan_cancel(p).and_then(encode),
            V03Command::ScanApplyResult(p) => service.scan_apply(p),
            V03Command::PluginList(_) => service.plugin_health().and_then(encode),
            V03Command::PluginStatus(p) => service.plugin_status(&p.provider).and_then(encode),
            V03Command::PluginRegister(p) => service.plugin_register(&p.provider).and_then(encode),
            c => {
                match &c {
                    V03Command::RecordStart(p) if p.version == RECORDING_VERSION_V2 => {
                        service.note_v2_record_start();
                    }
                    V03Command::RecordStop(_) => {
                        service.flush_v2_recording();
                    }
                    _ => {}
                }
                service.recording.submit(c, reply);
                return false;
            }
        },
        Method::Desktop(c) => match c {
            DesktopCommand::Whoami(_) => encode(service.whoami(admin)),
            DesktopCommand::VfPreview(p) => service.vf_preview(p).and_then(encode),
            DesktopCommand::WatchdogStatus(p) => service.watchdog_status(p.device).and_then(encode),
            DesktopCommand::SafeguardDetail(p) => service.guard_detail(p.device).and_then(encode),
            DesktopCommand::SafeguardAck(p) => service.acknowledge_guard(p.device).and_then(encode),
            DesktopCommand::BootguardStatus(p) => {
                service.bootguard_status(p.device).and_then(encode)
            }
            DesktopCommand::TelemetryDelta(p) => {
                let _ = reply.send(service.delta_snapshot(p.device).map(Answer::Snapshot));
                return false;
            }
            DesktopCommand::SimScenario(p) => match ScenarioRun::start(service, p) {
                Ok(run) => {
                    *job = Some(ScenarioJob { run, reply });
                    return false;
                }
                Err(e) => Err(e),
            },
        },
    };
    let ok = result.is_ok();
    let _ = reply.send(result.map(Answer::Json));
    ok
}

pub(crate) fn worker(
    mut service: Service,
    mut rx: mpsc::Receiver<Work>,
    frames: watch::Sender<Option<Arc<Publication>>>,
    state: watch::Sender<(u64, bool)>,
    ready: oneshot::Sender<()>,
) {
    if let Err(e) = service.connect().and_then(|()| service.activate()) {
        tracing::warn!(error=%e,"GPU initialization");
        if let Err(err) = service.cleanup() {
            tracing::warn!(error=%err,"initial recovery");
        }
    }
    state.send_replace((service.bus.epoch(), service.sleeping));
    let _ = ready.send(());
    let mut last_poll_error = None;
    let mut scenario: Option<ScenarioJob> = None;
    while let Some(msg) = rx.blocking_recv() {
        let mut acquired_frame = matches!(&msg, Work::Poll(_) | Work::Plugin(_) | Work::Sleep(..));
        let mut record_v2_poll = matches!(&msg, Work::Poll(_));
        let mut poll_reply = None;
        match msg {
            Work::Request(cmd, admin, reply) => {
                let is_sim_inject = matches!(cmd.as_ref(), Method::Existing(Command::SimInject(_)));
                let ok = request(&mut service, &mut scenario, *cmd, admin, reply);
                if is_sim_inject && ok {
                    acquired_frame = true;
                    record_v2_poll = true;
                }
            }
            Work::ScanStep(reply) => {
                service.step_scans();
                let _ = reply.send(());
                // Scanner changes have their own status and recording events.
                // Regular telemetry and safeguards retain their polling cadence.
                continue;
            }
            Work::Poll(reply) => {
                if service.sleeping {
                    let _ = reply.send(());
                    continue;
                }
                if let Some(mut job) = scenario.take() {
                    match job.run.advance(&mut service) {
                        Ok(None) => scenario = Some(job),
                        Ok(Some(result)) => job.finish(&mut service, Ok(result)),
                        Err(e) => job.finish(&mut service, Err(e)),
                    }
                } else if let Err(e) = service.poll() {
                    if last_poll_error.as_ref() != Some(&e) {
                        tracing::warn!(error=%e,"device polling");
                        last_poll_error = Some(e);
                    }
                } else {
                    last_poll_error = None;
                }
                poll_reply = Some(reply);
            }
            Work::Sleep(s, reply) => {
                if s {
                    if let Some(job) = scenario.take() {
                        job.finish(&mut service, Err(conflict("scenario interrupted by sleep")));
                    }
                }
                let result = service.transition(s);
                if s {
                    service.record_v2_stress();
                }
                let _ = reply.send(result);
            }
            Work::Plugin(event) => {
                if !service.sleeping {
                    let result = if service.opts.sim {
                        service
                            .now()
                            .and_then(|now| event.apply_unmapped(&mut service.bus, now))
                    } else {
                        event.apply(&mut service.bus)
                    };
                    if let Err(e) = result {
                        tracing::debug!(error=%e,"plugin sample");
                    }
                }
            }
            Work::Reload(registry, reply) => {
                if let Some(job) = scenario.take() {
                    job.finish(
                        &mut service,
                        Err(conflict("scenario interrupted by reload")),
                    );
                }
                let result = service.reload();
                service.record_v2_stress();
                if result.is_ok() {
                    service.plugins = registry;
                }
                let _ = reply.send(result);
            }
            Work::Shutdown(reply) => {
                if let Some(job) = scenario.take() {
                    job.finish(
                        &mut service,
                        Err(conflict("scenario interrupted by shutdown")),
                    );
                }
                let result = service.cleanup();
                service.flush_v2_recording_for_shutdown();
                let _ = reply.send(result);
                return;
            }
        }
        let value = (service.bus.epoch(), service.sleeping);
        if *state.borrow() != value {
            state.send_replace(value);
        }
        if let Ok(frame) = service.snapshot() {
            if acquired_frame {
                service.publish_recorded_frame(&frame);
            }
            let devices = service
                .caps
                .iter()
                .map(|c| (c.identity.clone(), service.source_keys(&c.identity.bdf)))
                .collect();
            frames.send_replace(Some(Arc::new(Publication {
                frame,
                devices,
                virtual_clock: service.opts.sim,
            })));
        }
        if record_v2_poll {
            service.record_v2_tick();
        }
        if let Some(reply) = poll_reply {
            let _ = reply.send(());
        }
    }
    if let Err(e) = service.cleanup() {
        tracing::warn!(error=%e,"recovering ownership after control channel closed");
    }
}

pub(crate) async fn scan_polling(tx: Control, mut active: watch::Receiver<bool>) {
    loop {
        if !*active.borrow_and_update() {
            if active.changed().await.is_err() {
                return;
            }
            continue;
        }
        // One outstanding step. Requests, safeguard polling and cancellation can
        // all reach the controller between two backend operations.
        let (sent, done) = oneshot::channel();
        if tx.send(Work::ScanStep(sent)).await.is_err() || done.await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub(crate) async fn polling(tx: Control) {
    let mut clock = tokio::time::interval(Duration::from_millis(100));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        clock.tick().await;
        let (a, b) = oneshot::channel();
        if tx.send(Work::Poll(a)).await.is_err() || b.await.is_err() {
            break;
        }
    }
}

fn decode(bytes: &[u8]) -> Result<(u64, Method), (Option<u64>, RpcError)> {
    let json = parse_json(bytes, 20).map_err(|e| (None, RpcError::new(-32600, e.to_string())))?;
    let id = json.get("id").and_then(Value::as_u64).filter(|id| *id > 0);
    if json.get("params").is_some_and(|v| !v.is_object()) {
        return Err((id, RpcError::new(-32602, "expected named parameters")));
    }
    let raw = json
        .get("params")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let request = serde_json::from_value::<Request>(json)
        .map_err(|e| (id, RpcError::new(-32600, e.to_string())))?;
    let id = request.id;
    if let Some(decoded) = V04Command::decode(&request) {
        return decoded
            .map(|cmd| (id, Method::V04(cmd)))
            .map_err(|e| (Some(id).filter(|n| *n > 0), e));
    }
    if let Some(decoded) = V03Command::decode(&request) {
        return decoded
            .map(|cmd| (id, Method::V03(cmd)))
            .map_err(|e| (Some(id).filter(|n| *n > 0), e));
    }
    if let Some(decoded) = DesktopCommand::decode(&request) {
        // All new parameter objects (including nested curves and cursors) reject unknown fields.
        return decoded
            .map(|cmd| (id, Method::Desktop(cmd)))
            .map_err(|e| (Some(id).filter(|n| *n > 0), e));
    }
    let cmd = Command::decode(request).map_err(|e| (Some(id).filter(|n| *n > 0), e))?;
    let shape = match &cmd {
        Command::ProbeCaps(p) | Command::Status(p) => serde_json::to_value(p),
        Command::Watch(p) => serde_json::to_value(p),
        Command::Apply(p) => serde_json::to_value(p),
        Command::Confirm(p) => serde_json::to_value(p),
        Command::Reset(p) => serde_json::to_value(p),
        Command::Vf(p) => serde_json::to_value(p),
        Command::Fan(p) => serde_json::to_value(p),
        Command::Safeguard(p) => serde_json::to_value(p),
        Command::Profile(p) => serde_json::to_value(p),
        Command::SimInject(p) => serde_json::to_value(p),
    }
    .map_err(|e| (Some(id), RpcError::new(-32603, e.to_string())))?;
    if !known_keys(&raw, &shape) {
        return Err((
            Some(id),
            RpcError::new(-32602, "unknown nested request member"),
        ));
    }
    Ok((id, Method::Existing(cmd)))
}

fn known_keys(input: &Value, typed: &Value) -> bool {
    match input {
        Value::Object(a) => a
            .iter()
            .all(|(k, v)| typed.get(k).is_some_and(|t| known_keys(v, t))),
        Value::Array(a) => typed
            .as_array()
            .is_some_and(|t| a.len() == t.len() && a.iter().zip(t).all(|(v, t)| known_keys(v, t))),
        _ => true,
    }
}
async fn send<T: serde::Serialize>(s: &mut UnixStream, v: &T) -> io::Result<()> {
    timeout(Duration::from_secs(3), write_frame(s, v))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "slow recipient"))?
}

async fn watch_stream(
    mut s: UnixStream,
    frames: watch::Receiver<Option<Arc<Publication>>>,
    w: WatchParams,
) -> io::Result<()> {
    let mut interval = tokio::time::interval(Duration::from_millis(w.interval_ms.max(100)));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_frame = None;
    loop {
        tokio::select! {
            readable=s.readable()=>{
                readable?;
                let mut ignored=[0_u8;1];
                match s.try_read(&mut ignored) {
                    Err(e) if e.kind()==io::ErrorKind::WouldBlock=>continue,
                    _=>return Ok(()),
                }
            }
            _=interval.tick()=>{
                let publication=frames.borrow().clone();
                if let Some(p)=publication {
                    let mut frame=p.frame.clone();
                    let current=(frame.bus_epoch,frame.frame_seq);
                    if last_frame==Some(current) {continue;}
                    last_frame=Some(current);
                    if !p.virtual_clock {
                        let now=isg_telemetry_bus::boottime_ns().map_err(io::Error::other)?;
                        for sample in &mut frame.samples {
                            sample.stale |= !isg_telemetry_bus::sample_is_fresh(sample,now);
                        }
                    }
                    if let Some(b)=&w.device {
                        if let Some((id,keys))=p.devices.iter().find(|(i,_)|&i.bdf==b){filter_telemetry(&mut frame,id,keys);}
                        else {frame.samples.clear();}
                    }
                    send(&mut s,&Notification{jsonrpc:"2.0".into(),method:"telemetry".into(),params:serde_json::json!(frame)}).await?;
                }
            }
        }
    }
}

pub(crate) async fn connection(
    mut stream: UnixStream,
    group: Option<libc::gid_t>,
    tx: Control,
    frames: watch::Receiver<Option<Arc<Publication>>>,
) -> io::Result<()> {
    let admin = crate::os::may_write(&stream, group)?;
    let mut deltas = DeltaWindow::default();
    loop {
        let data = timeout(Duration::from_secs(5), read_frame(&mut stream))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "slow request"))??;
        let Some(data) = data else { return Ok(()) };
        let (id, cmd) = match decode(&data) {
            Ok(r) => r,
            Err((id, e)) => {
                send(&mut stream, &Response::error(id, e)).await?;
                continue;
            }
        };
        if cmd.requires_write() && !admin {
            send(
                &mut stream,
                &Response::error(
                    Some(id),
                    RpcError::new(-32003, "root or isg-admin membership required"),
                ),
            )
            .await?;
            continue;
        }
        let cursor = match &cmd {
            Method::Desktop(DesktopCommand::TelemetryDelta(p)) => {
                deltas.select(&p.device);
                p.cursor
            }
            _ => None,
        };
        let watch = if let Method::Existing(Command::Watch(w)) = &cmd {
            Some(w.clone())
        } else {
            None
        };
        let gpu_observations = matches!(&cmd, Method::V04(V04Command::GpuObservations(_)));
        let (a, b) = oneshot::channel();
        tx.send(Work::Request(Box::new(cmd), admin, a))
            .await
            .map_err(io::Error::other)?;
        let mut issued = None;
        let result = b
            .await
            .map_err(io::Error::other)?
            .and_then(|answer| match answer {
                Answer::Snapshot(current) => {
                    let value = encode(deltas.respond(cursor, &current));
                    issued = Some(current);
                    value
                }
                Answer::Json(value) => Ok(value),
            });
        match result {
            Ok(result) => {
                let response = Response::ok(id, result);
                if serde_json::to_vec(&response)
                    .map_err(io::Error::other)?
                    .len()
                    > MAX_FRAME
                {
                    let mut error =
                        RpcError::new(-32603, "result exceeds frame limit; select a device");
                    if gpu_observations {
                        error.message = "GPU response exceeds frame limit. Use gpu.inventory and query gpu.observations by device.".into();
                        error.data =
                            Some(serde_json::json!({"kind":"gpu_observations_frame_limit"}));
                    }
                    send(&mut stream, &Response::error(Some(id), error)).await?;
                    continue;
                }
                send(&mut stream, &response).await?;
                if let Some(snapshot) = issued {
                    deltas.issued(snapshot);
                }
                if let Some(w) = watch {
                    return watch_stream(stream, frames, w).await;
                }
            }
            Err(e) => send(&mut stream, &Response::error(Some(id), e.into())).await?,
        }
    }
}
