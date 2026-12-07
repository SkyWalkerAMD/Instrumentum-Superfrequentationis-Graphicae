use crate::service::{filter_telemetry, Service};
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

pub(crate) enum Work {
    Request(Box<Command>, oneshot::Sender<IsgResult<Value>>),
    Poll(oneshot::Sender<()>),
    Sleep(bool, oneshot::Sender<IsgResult<()>>),
    Plugin(PluginEvent),
    Reload(oneshot::Sender<IsgResult<()>>),
    Shutdown(oneshot::Sender<IsgResult<bool>>),
}

pub(crate) type Control = mpsc::Sender<Work>;
pub(crate) type State = watch::Receiver<(u64, bool)>;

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
    while let Some(msg) = rx.blocking_recv() {
        match msg {
            Work::Request(cmd, reply) => {
                let result = service.dispatch(*cmd);
                let _ = reply.send(result);
            }
            Work::Poll(reply) => {
                if service.sleeping {
                    let _ = reply.send(());
                    continue;
                }
                if let Err(e) = service.poll() {
                    if last_poll_error.as_ref() != Some(&e) {
                        tracing::warn!(error=%e,"device polling");
                        last_poll_error = Some(e);
                    }
                } else {
                    last_poll_error = None;
                }
                let _ = reply.send(());
            }
            Work::Sleep(s, reply) => {
                let _ = reply.send(service.transition(s));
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
            Work::Reload(reply) => {
                let _ = reply.send(service.reload());
            }
            Work::Shutdown(reply) => {
                let _ = reply.send(service.cleanup());
                return;
            }
        }
        let value = (service.bus.epoch(), service.sleeping);
        if *state.borrow() != value {
            state.send_replace(value);
        }
        if let Ok(frame) = service.snapshot() {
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

fn decode(bytes: &[u8]) -> Result<(u64, Command), (Option<u64>, RpcError)> {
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
    Ok((id, cmd))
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
        let watch = if let Command::Watch(w) = &cmd {
            Some(w.clone())
        } else {
            None
        };
        let (a, b) = oneshot::channel();
        tx.send(Work::Request(Box::new(cmd), a))
            .await
            .map_err(io::Error::other)?;
        match b.await.map_err(io::Error::other)? {
            Ok(result) => {
                let response = Response::ok(id, result);
                if serde_json::to_vec(&response)
                    .map_err(io::Error::other)?
                    .len()
                    > MAX_FRAME
                {
                    send(
                        &mut stream,
                        &Response::error(
                            Some(id),
                            RpcError::new(-32603, "result exceeds frame limit; select a device"),
                        ),
                    )
                    .await?;
                    continue;
                }
                send(&mut stream, &response).await?;
                if let Some(w) = watch {
                    return watch_stream(stream, frames, w).await;
                }
            }
            Err(e) => send(&mut stream, &Response::error(Some(id), e.into())).await?,
        }
    }
}
