//! Host side of the version 1 peripheral protocol. The process supervisor supplies
//! a listener and the PID it launched under the manifest's dedicated UID.
mod catalog;
mod peer;
mod wire;

use self::catalog::{discover, Catalog};
use self::wire::{Fault, Wire};
use super::{boottime_ns, stale, Stream, TelemetryBus};
use isg_protocol::{
    DisplayLine, ErrorKind, IsgError, IsgResult, PluginHello, PluginRole, PluginWelcome, Reading,
    SampleStatus, StreamKey,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep_until, timeout_at, Instant};

const SECOND: Duration = Duration::from_secs(1);
const DISCOVERY: Duration = Duration::from_secs(10);
const IDLE_PING: Duration = Duration::from_secs(5);
const MAX_SOURCES: usize = 256;
const MS_NS: u64 = 1_000_000;

fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

fn valid_period(ms: u64) -> bool {
    (100..=3_600_000).contains(&ms)
}

fn unique_roles(roles: &[PluginRole]) -> bool {
    (1..=2).contains(&roles.len()) && (roles.len() == 1 || roles[0] != roles[1])
}

/// A single administrator-approved physical measurement and its operating bounds.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowedSource {
    pub id: String,
    pub device: String,
    pub channel: String,
    pub metric: String,
    pub unit: String,
    pub min_period_ms: u64,
    pub ttl_ms: u64,
    pub min_value: f64,
    pub max_value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginBinding {
    pub provider: String,
    pub uid: u32,
    pub roles: Vec<PluginRole>,
    pub sources: Vec<AllowedSource>,
}

impl PluginBinding {
    pub fn validate(&self) -> IsgResult<()> {
        if !identifier(&self.provider) || !unique_roles(&self.roles) || self.uid == 0 {
            return Err(IsgError::invalid("invalid plugin identity, UID or roles"));
        }
        if matches!(
            self.provider.as_str(),
            "nvml" | "hid-psu" | "sim.nvml" | "sim.hid-psu" | "sim.tachometer"
        ) {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "provider name belongs to a host adapter",
            ));
        }
        if self.sources.len() > MAX_SOURCES
            || (!self.roles.contains(&PluginRole::Telemetry) && !self.sources.is_empty())
        {
            return Err(IsgError::invalid(
                "invalid number of telemetry grants for role",
            ));
        }
        let mut ids = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for s in &self.sources {
            if ![&s.id, &s.device, &s.channel, &s.metric]
                .iter()
                .all(|v| identifier(v))
                || !(1..=64).contains(&s.unit.len())
                || s.unit.chars().any(char::is_control)
                || !valid_period(s.min_period_ms)
                || !valid_period(s.ttl_ms)
                || !s.min_value.is_finite()
                || !s.max_value.is_finite()
                || s.min_value > s.max_value
                || !ids.insert(&s.id)
                || !keys.insert((&s.device, &s.channel, &s.metric, &s.unit))
            {
                return Err(IsgError::invalid("invalid or repeated source grant"));
            }
        }
        Ok(())
    }
}

/// Check the listener owner's kernel identity from the peripheral process.
pub fn verify_plugin_host(stream: &UnixStream, host_uid: u32) -> IsgResult<()> {
    let cred = stream.peer_cred().map_err(wire::io_error)?;
    if cred.uid() != host_uid {
        return Err(IsgError::new(ErrorKind::Permission, "unexpected host UID"));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct Identity {
    bus_epoch: u64,
    provider: String,
    epoch: String,
    opened_ns: u64,
}

#[derive(Debug)]
pub(super) struct Registration {
    epoch: String,
    opened_ns: u64,
    online: bool,
}

#[derive(Debug)]
enum Update {
    Opened,
    Directory(BTreeMap<StreamKey, u64>),
    Readings(Vec<Reading>),
    Unavailable,
    Closed(SampleStatus),
}

/// An authenticated, display-only update. Apply events in receiver order.
#[derive(Debug)]
pub struct PluginEvent {
    who: Identity,
    received_ns: u64,
    update: Update,
}

impl PluginEvent {
    /// A virtual clock with no verified mapping to the host boot clock cannot
    /// supply an age for real peripheral samples. Keep session ordering in the
    /// original host clock and record attempts in the destination clock.
    pub fn apply_unmapped(mut self, bus: &mut TelemetryBus, virtual_now_ns: u64) -> IsgResult<()> {
        self.received_ns = virtual_now_ns;
        if let Update::Readings(items) = &mut self.update {
            for item in items {
                if item.status == SampleStatus::Ok {
                    item.status = SampleStatus::UnknownTime;
                    item.value = None;
                    item.sample_seq = None;
                    item.collected_at_mono_ns = None;
                    item.time_basis = isg_protocol::TimeBasis::Unknown;
                }
            }
        }
        self.apply(bus)
    }

    pub fn apply(self, bus: &mut TelemetryBus) -> IsgResult<()> {
        if self.who.bus_epoch != bus.epoch {
            return Err(stale("plugin event belongs to another bus epoch"));
        }
        let provider = &self.who.provider;
        if let Update::Opened = self.update {
            if bus.native_epochs.keys().any(|(p, _)| p == provider) {
                return Err(IsgError::new(
                    ErrorKind::Permission,
                    "provider belongs to a host adapter",
                ));
            }
            if bus
                .plugin_sessions
                .get(provider)
                .is_some_and(|s| self.who.opened_ns <= s.opened_ns)
            {
                return Err(stale("plugin session was superseded"));
            }
            bus.streams.retain(|key, _| &key.provider != provider);
            bus.plugin_sessions.insert(
                provider.clone(),
                Registration {
                    epoch: self.who.epoch,
                    opened_ns: self.who.opened_ns,
                    online: true,
                },
            );
            return Ok(());
        }
        let registration = bus
            .plugin_sessions
            .get_mut(provider)
            .filter(|s| s.online && s.epoch == self.who.epoch)
            .ok_or_else(|| stale("plugin session is no longer active"))?;
        match self.update {
            Update::Opened => unreachable!(),
            Update::Directory(sources) => {
                bus.streams
                    .retain(|k, _| &k.provider != provider || sources.contains_key(k));
                for (key, ttl) in sources {
                    let s = bus.streams.entry(key.clone()).or_insert_with(|| {
                        Stream::new(key, bus.epoch, &self.who.epoch, ttl, false)
                    });
                    s.sample.ttl_ns = ttl;
                }
            }
            Update::Readings(items) => {
                for item in items {
                    let stream = bus
                        .streams
                        .get_mut(&item.key)
                        .ok_or_else(|| stale("source is no longer in the directory"))?;
                    match stream.ingest(&item, self.received_ns) {
                        // An ageable response from before the last failure cannot restore
                        // this source; independent peer measurements still get processed.
                        Err(e) if e.kind == ErrorKind::Stale => {}
                        result => result?,
                    }
                }
            }
            Update::Unavailable | Update::Closed(_) => {
                let status = match self.update {
                    Update::Closed(status) => {
                        registration.online = false;
                        status
                    }
                    _ => SampleStatus::Unavailable,
                };
                for (key, stream) in &mut bus.streams {
                    if &key.provider == provider {
                        stream.mark(status, self.received_ns);
                    }
                }
            }
        }
        Ok(())
    }
}

impl Identity {
    async fn emit(
        &self,
        tx: &mpsc::Sender<PluginEvent>,
        received_ns: u64,
        update: Update,
    ) -> IsgResult<()> {
        tx.send(PluginEvent {
            who: self.clone(),
            received_ns,
            update,
        })
        .await
        .map_err(|_| IsgError::new(ErrorKind::Unavailable, "telemetry receiver closed"))
    }
}

fn new_epoch() -> IsgResult<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(wire::io_error)?;
    const CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut epoch = String::with_capacity(22);
    for &[a, b, c] in bytes.as_chunks::<3>().0 {
        for i in [
            a >> 2,
            (a & 3) << 4 | b >> 4,
            (b & 15) << 2 | c >> 6,
            c & 63,
        ] {
            epoch.push(CHARS[usize::from(i)] as char);
        }
    }
    epoch.push(CHARS[usize::from(bytes[15] >> 2)] as char);
    epoch.push(CHARS[usize::from((bytes[15] & 3) << 4)] as char);
    Ok(epoch)
}

/// Accept one connection from the child, then collect until disconnection.
pub async fn run_plugin_endpoint(
    listener: UnixListener,
    binding: PluginBinding,
    expected_pid: u32,
    bus_epoch: u64,
    tx: mpsc::Sender<PluginEvent>,
) -> IsgResult<()> {
    let (_keep, stop) = watch::channel(false);
    run_plugin_endpoint_until(listener, binding, expected_pid, bus_epoch, tx, stop).await
}

pub async fn run_plugin_endpoint_until(
    listener: UnixListener,
    binding: PluginBinding,
    expected_pid: u32,
    bus_epoch: u64,
    tx: mpsc::Sender<PluginEvent>,
    stop: watch::Receiver<bool>,
) -> IsgResult<()> {
    let (_keep, display) = watch::channel(Vec::new());
    run_plugin_endpoint_with_display(
        listener,
        binding,
        expected_pid,
        bus_epoch,
        tx,
        stop,
        display,
    )
    .await
}

/// The supervisor supplies only lines approved for this particular display.
pub async fn run_plugin_endpoint_with_display(
    listener: UnixListener,
    binding: PluginBinding,
    expected_pid: u32,
    bus_epoch: u64,
    tx: mpsc::Sender<PluginEvent>,
    stop: watch::Receiver<bool>,
    display: watch::Receiver<Vec<DisplayLine>>,
) -> IsgResult<()> {
    let gid = peer::account_gid(binding.uid)?;
    run_plugin_endpoint_with_display_gid(
        listener,
        binding,
        expected_pid,
        gid,
        bus_epoch,
        tx,
        stop,
        display,
    )
    .await
}

/// The trusted supervisor pins the child's primary GID. Supplementary groups,
/// if present, must all match that same GID in the socket's kernel credentials.
#[allow(clippy::too_many_arguments)]
pub async fn run_plugin_endpoint_with_display_gid(
    listener: UnixListener,
    binding: PluginBinding,
    expected_pid: u32,
    expected_gid: u32,
    bus_epoch: u64,
    tx: mpsc::Sender<PluginEvent>,
    mut stop: watch::Receiver<bool>,
    display: watch::Receiver<Vec<DisplayLine>>,
) -> IsgResult<()> {
    binding.validate()?;
    peer::validate_gid(expected_gid)?;
    let pid = i32::try_from(expected_pid)
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| IsgError::invalid("invalid supervised PID"))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let socket = loop {
        if *stop.borrow() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(IsgError::new(
                ErrorKind::Timeout,
                "plugin connection deadline",
            ));
        }
        tokio::select! {
            biased;
            changed = stop.changed() => if changed.is_err() || *stop.borrow() { return Ok(()); },
            result = timeout_at(deadline, listener.accept()) => {
                let (candidate, _) = result
                    .map_err(|_| IsgError::new(ErrorKind::Timeout, "plugin connection deadline"))?
                    .map_err(wire::io_error)?;
                if peer::matches(&candidate, binding.uid, pid, expected_gid)? { break candidate; }
            }
        }
    };
    drop(listener);
    let who = Identity {
        bus_epoch,
        provider: binding.provider.clone(),
        epoch: new_epoch()?,
        opened_ns: boottime_ns()?,
    };
    let mut wire = Wire::new(socket, &who.epoch);
    let hello = PluginHello {
        provider: who.provider.clone(),
        provider_epoch: who.epoch.clone(),
        versions: vec![1],
        roles: binding.roles.clone(),
    };
    let reply = wire
        .call("session.hello", &hello, 2 * SECOND)
        .await
        .map_err(Fault::into_error)?;
    let welcome: PluginWelcome = wire::decode(reply)?;
    if welcome.provider != binding.provider
        || welcome.version != 1
        || !unique_roles(&welcome.roles)
        || !welcome.roles.iter().all(|r| binding.roles.contains(r))
    {
        return Err(IsgError::invalid(
            "plugin negotiated an invalid identity, version or role",
        ));
    }
    who.emit(&tx, boottime_ns()?, Update::Opened).await?;
    let result = collect(&mut wire, &binding, &welcome, &who, &tx, &mut stop, display).await;
    let status = match &result {
        Err(e) if e.kind == ErrorKind::Timeout => SampleStatus::Timeout,
        _ => SampleStatus::Unavailable,
    };
    who.emit(&tx, boottime_ns()?, Update::Closed(status))
        .await?;
    result
}

fn check_ack(reply: Value, flag: &str) -> IsgResult<()> {
    if reply.as_object().is_none_or(|o| o.len() != 2) || reply.get(flag) != Some(&Value::Bool(true))
    {
        return Err(IsgError::invalid(format!(
            "invalid plugin {flag} acknowledgment"
        )));
    }
    Ok(())
}

fn display_lines(lines: &[DisplayLine]) -> IsgResult<()> {
    if lines.len() > 16
        || lines
            .iter()
            .flat_map(|l| [&l.label, &l.text])
            .any(|s| s.len() > 128 || s.chars().any(char::is_control))
    {
        return Err(IsgError::invalid("invalid display text or line count"));
    }
    Ok(())
}

async fn collect(
    wire: &mut Wire,
    binding: &PluginBinding,
    welcome: &PluginWelcome,
    who: &Identity,
    tx: &mpsc::Sender<PluginEvent>,
    stop: &mut watch::Receiver<bool>,
    mut display: watch::Receiver<Vec<DisplayLine>>,
) -> IsgResult<()> {
    let telemetry = welcome.roles.contains(&PluginRole::Telemetry);
    let mut display_enabled = welcome.roles.contains(&PluginRole::Display);
    let mut pending_display = display_enabled && !display.borrow().is_empty();
    let mut catalog = Catalog::default();
    let mut discovery_due = Instant::now();
    let mut retry_delay = SECOND;
    let mut directory_changed = false;
    loop {
        if *stop.borrow() || stop.has_changed().is_err() {
            let ack = wire
                .call(
                    "session.close",
                    &json!({"provider_epoch":who.epoch}),
                    Duration::from_millis(500),
                )
                .await
                .map_err(Fault::into_error)?;
            return check_ack(ack, "closed");
        }
        let now = Instant::now();
        if telemetry && now >= discovery_due {
            match discover(wire, binding, who, &catalog, directory_changed).await? {
                Some(directory) => {
                    if catalog.install(directory)? {
                        who.emit(tx, boottime_ns()?, Update::Directory(catalog.ttls()))
                            .await?;
                    }
                    retry_delay = SECOND;
                    discovery_due = Instant::now() + DISCOVERY;
                }
                None => {
                    catalog.active = false;
                    who.emit(tx, boottime_ns()?, Update::Unavailable).await?;
                    discovery_due = Instant::now() + retry_delay;
                    retry_delay = (2 * retry_delay).min(Duration::from_secs(30));
                }
            }
            directory_changed = false;
            continue;
        }
        if display_enabled && (pending_display || display.has_changed().unwrap_or(false)) {
            let lines = display.borrow_and_update().clone();
            display_lines(&lines)?;
            let ack = wire
                .call(
                    "display.present",
                    &json!({"provider_epoch":who.epoch,"lines":lines}),
                    SECOND,
                )
                .await
                .map_err(Fault::into_error)?;
            check_ack(ack, "accepted")?;
            pending_display = false;
            continue;
        }
        let ids = catalog.due(now);
        if !ids.is_empty() {
            match catalog.read(wire, who, &ids).await {
                Ok((_, readings)) if readings.is_empty() => {}
                Ok((received, readings)) => {
                    who.emit(tx, received, Update::Readings(readings)).await?
                }
                Err(Fault::Changed) => {
                    catalog.active = false;
                    directory_changed = true;
                    discovery_due = Instant::now();
                }
                Err(error) => return Err(error.into_error()),
            }
            continue;
        }
        let ping_due = wire.last_activity + IDLE_PING;
        if now >= ping_due {
            let ack = wire
                .call("session.ping", &json!({"provider_epoch":who.epoch}), SECOND)
                .await
                .map_err(Fault::into_error)?;
            check_ack(ack, "alive")?;
            continue;
        }
        let mut next = ping_due;
        if telemetry {
            next = next.min(discovery_due);
        }
        if let Some(due) = catalog.next_due() {
            next = next.min(due);
        }
        tokio::select! {
            biased;
            _ = stop.changed() => {}
            result = wire.idle_input() => return Err(result),
            changed = display.changed(), if display_enabled => {
                if changed.is_ok() { pending_display = true; } else { display_enabled = false; }
            }
            _ = sleep_until(next) => {}
        }
    }
}
