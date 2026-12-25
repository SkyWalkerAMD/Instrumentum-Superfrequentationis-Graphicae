//! Host side of the versioned peripheral protocols. The process supervisor supplies
//! a listener and the PID it launched under the manifest's dedicated UID.
mod catalog;
mod peer;
mod wire;

use self::catalog::{discover, Catalog};
use self::wire::{Fault, Wire};
use super::{boottime_ns, stale, Stream, TelemetryBus, PLUGIN_PROTOCOL_VERSION};
use isg_protocol::{
    DisplayLine, ErrorKind, IsgError, IsgResult, PluginHello, PluginRole, PluginWelcome,
    ProviderHealth, Reading, SampleStatus, StreamKey,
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

/// Native host and simulator provider names that plugins may never claim.
pub const RESERVED_NATIVE_PROVIDERS: [&str; 10] = [
    "nvml",
    "hid-psu",
    "sim.nvml",
    "sim.hid-psu",
    "sim.tachometer",
    "sim.scanner",
    "sim.pcie",
    "amdgpu-sysfs",
    "sim-amdgpu",
    "drm-sysfs",
];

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
        if RESERVED_NATIVE_PROVIDERS
            .iter()
            .any(|reserved| self.provider.eq_ignore_ascii_case(reserved))
        {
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
    version: u32,
    bus_epoch: u64,
    provider: String,
    epoch: String,
    opened_ns: u64,
}

#[derive(Debug)]
pub(super) struct Registration {
    version: u32,
    epoch: String,
    opened_ns: u64,
    online: bool,
    last_poll_ns: Option<u64>,
    latency_ms: Option<u64>,
}

#[derive(Debug)]
enum Update {
    Opened,
    Directory(BTreeMap<StreamKey, u64>),
    Poll {
        readings: Vec<(Reading, bool)>,
        latency_ms: u64,
    },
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
        if let Update::Poll { readings, .. } = &mut self.update {
            for (item, _) in readings {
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
                    version: self.who.version,
                    epoch: self.who.epoch,
                    opened_ns: self.who.opened_ns,
                    online: true,
                    last_poll_ns: None,
                    latency_ms: None,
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
            Update::Poll {
                readings,
                latency_ms,
            } => {
                registration.last_poll_ns = Some(self.received_ns);
                registration.latency_ms = Some(latency_ms);
                for (item, source_stale) in readings {
                    let stream = bus
                        .streams
                        .get_mut(&item.key)
                        .ok_or_else(|| stale("source is no longer in the directory"))?;
                    match stream.ingest_with_stale(&item, self.received_ns, source_stale) {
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
    fn v2(&self) -> bool {
        self.version == PLUGIN_PROTOCOL_VERSION
    }

    async fn emit(
        &self,
        tx: &mpsc::Sender<PluginEvent>,
        received_ns: u64,
        update: Update,
    ) -> IsgResult<()> {
        let event = PluginEvent {
            who: self.clone(),
            received_ns,
            update,
        };
        if self.v2() && matches!(event.update, Update::Poll { .. }) {
            // A congested receiver closes this provider session. The ordered closing
            // event invalidates its previous values once the consumer makes room.
            tx.try_send(event).map_err(|_| {
                IsgError::new(ErrorKind::Unavailable, "plugin event queue unavailable")
            })
        } else {
            tx.send(event)
                .await
                .map_err(|_| IsgError::new(ErrorKind::Unavailable, "telemetry receiver closed"))
        }
    }
}

impl TelemetryBus {
    /// Health for authenticated sessions in the destination bus clock.
    pub fn plugin_health(&self, now_ns: u64) -> Vec<ProviderHealth> {
        let mut providers: BTreeMap<_, _> = self
            .plugin_sessions
            .iter()
            .map(|(name, session)| {
                (
                    name,
                    ProviderHealth {
                        provider: name.clone(),
                        protocol_version: session.version,
                        online: session.online,
                        stale: !session.online,
                        source_count: 0,
                        last_poll_mono_ns: session.last_poll_ns,
                        latency_ms: session.latency_ms,
                    },
                )
            })
            .collect();
        for (key, stream) in &self.streams {
            if let Some(health) = providers.get_mut(&key.provider) {
                health.source_count += 1;
                health.stale |= !super::sample_is_fresh(&stream.sample, now_ns);
            }
        }
        providers
            .into_values()
            .map(|mut p| {
                p.stale |= p.source_count == 0;
                p
            })
            .collect()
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
    stop: watch::Receiver<bool>,
    display: watch::Receiver<Vec<DisplayLine>>,
) -> IsgResult<()> {
    run_plugin_endpoint_versioned_gid(
        listener,
        binding,
        expected_pid,
        expected_gid,
        bus_epoch,
        tx,
        stop,
        display,
        1,
    )
    .await
}

/// Run one separately supervised provider, using only the manifest-selected version.
#[allow(clippy::too_many_arguments)]
pub async fn run_plugin_endpoint_versioned_gid(
    listener: UnixListener,
    binding: PluginBinding,
    expected_pid: u32,
    expected_gid: u32,
    bus_epoch: u64,
    tx: mpsc::Sender<PluginEvent>,
    mut stop: watch::Receiver<bool>,
    display: watch::Receiver<Vec<DisplayLine>>,
    protocol_version: u32,
) -> IsgResult<()> {
    binding.validate()?;
    if !matches!(protocol_version, 1 | PLUGIN_PROTOCOL_VERSION)
        || (protocol_version == PLUGIN_PROTOCOL_VERSION && binding.roles != [PluginRole::Telemetry])
    {
        return Err(IsgError::invalid("unsupported plugin version or role"));
    }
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
        version: protocol_version,
        bus_epoch,
        provider: binding.provider.clone(),
        epoch: new_epoch()?,
        opened_ns: boottime_ns()?,
    };
    let mut wire = Wire::new(socket, &who.epoch);
    let hello = PluginHello {
        provider: who.provider.clone(),
        provider_epoch: who.epoch.clone(),
        versions: vec![protocol_version],
        roles: binding.roles.clone(),
    };
    let reply = wire
        .call(
            if who.v2() {
                "plugin.hello"
            } else {
                "session.hello"
            },
            &hello,
            2 * SECOND,
        )
        .await
        .map_err(Fault::into_error)?;
    let welcome: PluginWelcome = wire::decode(reply)?;
    if welcome.provider != binding.provider
        || welcome.version != protocol_version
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
    let mut health_due = Instant::now() + IDLE_PING;
    loop {
        if *stop.borrow() || stop.has_changed().is_err() {
            if who.v2() {
                return Ok(());
            }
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
        if who.v2() && now >= health_due {
            let ack = wire
                .call(
                    "plugin.health",
                    &json!({"provider_epoch":who.epoch}),
                    SECOND,
                )
                .await
                .map_err(Fault::into_error)?;
            check_ack(ack, "alive")?;
            health_due = Instant::now() + IDLE_PING;
            continue;
        }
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
            let started = boottime_ns()?;
            match catalog.read(wire, who, &ids).await {
                Ok((_, readings)) if !who.v2() && readings.is_empty() => {}
                Ok((received, readings)) => {
                    who.emit(
                        tx,
                        received,
                        Update::Poll {
                            readings,
                            latency_ms: received.saturating_sub(started) / MS_NS,
                        },
                    )
                    .await?
                }
                Err(Fault::Changed) => {
                    catalog.active = false;
                    if who.v2() {
                        who.emit(tx, boottime_ns()?, Update::Unavailable).await?;
                    }
                    directory_changed = true;
                    discovery_due = Instant::now();
                }
                Err(error) => return Err(error.into_error()),
            }
            continue;
        }
        let ping_due = if who.v2() {
            health_due
        } else {
            wire.last_activity + IDLE_PING
        };
        if who.version == 1 && now >= ping_due {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn binding_for(provider: &str) -> PluginBinding {
        PluginBinding {
            provider: provider.to_owned(),
            uid: 1001,
            roles: vec![PluginRole::Telemetry],
            sources: Vec::new(),
        }
    }

    #[test]
    fn reserved_native_providers_are_rejected_case_insensitively() {
        let expected = [
            "nvml",
            "hid-psu",
            "sim.nvml",
            "sim.hid-psu",
            "sim.tachometer",
            "sim.scanner",
            "sim.pcie",
            "amdgpu-sysfs",
            "sim-amdgpu",
            "drm-sysfs",
        ];
        assert_eq!(RESERVED_NATIVE_PROVIDERS, expected);
        for provider in expected {
            match binding_for(provider).validate() {
                Err(err) => assert_eq!(err.kind, ErrorKind::Permission, "{provider}"),
                Ok(()) => panic!("reserved provider {provider} was accepted"),
            }
            let upper = provider.to_ascii_uppercase();
            match binding_for(&upper).validate() {
                Err(err) => assert_eq!(err.kind, ErrorKind::Permission, "{upper}"),
                Ok(()) => panic!("uppercase reserved provider {upper} was accepted"),
            }
        }
        for mixed in [
            "Nvml",
            "Hid-Psu",
            "Sim.Nvml",
            "Sim.Hid-Psu",
            "Sim.Tachometer",
            "Sim.Scanner",
            "Sim.Pcie",
            "AmdGpu-Sysfs",
            "Sim-AmdGpu",
            "Drm-Sysfs",
        ] {
            match binding_for(mixed).validate() {
                Err(err) => assert_eq!(err.kind, ErrorKind::Permission, "{mixed}"),
                Ok(()) => panic!("mixed-case reserved provider {mixed} was accepted"),
            }
        }
    }

    #[test]
    fn custom_plugin_providers_are_accepted() {
        for provider in [
            "lab-psu",
            "passive.psu",
            "bench.meter",
            "custom_nvml",
            "nvml-ext",
            "sim.custom",
        ] {
            binding_for(provider).validate().unwrap_or_else(|err| {
                panic!("custom provider {provider} unexpectedly rejected: {err}")
            });
        }
    }
}
