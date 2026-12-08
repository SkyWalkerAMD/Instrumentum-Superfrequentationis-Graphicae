use isg_protocol::{PluginSampleV2, SourceDescriptor};
use std::{io, path::Path};

/// Credentials of the process allowed to request telemetry. Linux obtains the
/// peer's actual credentials from the connected Unix socket.
#[derive(Debug, Clone, Copy)]
pub struct HostCredentials {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<u32>,
}

/// Provider callbacks operate on a bounded local cache or a nonblocking input.
/// Drivers doing expensive work should publish into that cache independently.
pub trait TelemetryProvider {
    fn sources(&self) -> &[SourceDescriptor];
    fn revision(&self) -> u32 {
        1
    }
    fn poll(&mut self, ids: &[String], now_mono_ns: u64) -> io::Result<Vec<PluginSampleV2>>;
    fn healthy(&self) -> bool {
        true
    }
}

/// Connect one process lifetime to its trusted host. The supervisor restarts
/// disconnected providers with backoff and supplies a new session epoch.
pub async fn serve_provider(
    socket: &Path,
    provider: &str,
    host: HostCredentials,
    backend: &mut impl TelemetryProvider,
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        crate::linux::serve(socket, provider, host, backend).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (socket, provider, host, backend);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Linux peer credentials required",
        ))
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) mod session {
    use super::*;
    use crate::{identifier, invalid};
    use isg_protocol::{
        PluginHello, PluginPollV2, PluginRole, PluginStatus, PluginWelcome, Request, SourcePage,
        TimeBasis,
    };
    use serde::Deserialize;
    use serde_json::{json, Value};
    use std::collections::{BTreeMap, BTreeSet};

    pub(crate) const MAX_ID: u64 = i32::MAX as u64;
    const BATCH: usize = 32;
    const MAX_SOURCES: usize = 256;
    const MAX_SEQUENCE: u64 = (1_u64 << 53) - 1;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Page {
        provider_epoch: String,
        offset: usize,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Poll {
        provider_epoch: String,
        revision: u32,
        ids: Vec<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Health {
        provider_epoch: String,
    }

    fn valid_epoch(s: &str) -> bool {
        s.len() == 22
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            && matches!(s.as_bytes().last(), Some(b'A' | b'Q' | b'g' | b'w'))
    }

    fn validate_sources(sources: &[SourceDescriptor]) -> io::Result<()> {
        let mut ids = BTreeSet::new();
        let mut keys = BTreeSet::new();
        if sources.len() > MAX_SOURCES
            || sources.iter().any(|s| {
                ![&s.id, &s.device, &s.channel, &s.metric]
                    .into_iter()
                    .all(|v| identifier(v))
                    || !(1..=64).contains(&s.unit.len())
                    || s.unit.chars().any(char::is_control)
                    || !(100..=3_600_000).contains(&s.min_period_ms)
                    || !(100..=3_600_000).contains(&s.ttl_ms)
                    || !ids.insert(&s.id)
                    || !keys.insert((&s.device, &s.channel, &s.metric, &s.unit))
            })
        {
            return Err(invalid("invalid or repeated provider source"));
        }
        Ok(())
    }

    pub(crate) struct Session<'a> {
        pub(crate) next_id: u64,
        provider: &'a str,
        epoch: String,
        revision: u32,
        directory: Vec<SourceDescriptor>,
        next_offset: Option<usize>,
        ready: bool,
        history: BTreeMap<String, PluginSampleV2>,
    }

    impl<'a> Session<'a> {
        pub(crate) fn new(provider: &'a str) -> io::Result<Self> {
            if !identifier(provider) {
                return Err(invalid("invalid provider identifier"));
            }
            Ok(Self {
                next_id: 1,
                provider,
                epoch: String::new(),
                revision: 0,
                directory: Vec::new(),
                next_offset: Some(0),
                ready: false,
                history: BTreeMap::new(),
            })
        }

        pub(crate) fn handle(
            &mut self,
            req: Request,
            backend: &mut impl TelemetryProvider,
            clock: impl Fn() -> io::Result<u64>,
        ) -> io::Result<Value> {
            if req.jsonrpc != "2.0"
                || req.id != self.next_id
                || req.id > MAX_ID
                || !req.params.is_object()
            {
                return Err(invalid("invalid request envelope or sequence"));
            }
            self.next_id += 1;
            let success = |result| json!({"jsonrpc":"2.0","id":req.id,"result":result});
            let error = |code: i32, msg: &str| json!({"jsonrpc":"2.0","id":req.id,"error":{"code":code,"message":msg}});
            let bad_params = || error(-32602, "invalid parameters");
            let changed = || error(-32001, "catalogue changed");
            if self.epoch.is_empty() {
                if req.method != "plugin.hello" {
                    return Err(invalid("expected plugin.hello"));
                }
                let hello: PluginHello = serde_json::from_value(req.params)?;
                if hello.provider != self.provider
                    || !valid_epoch(&hello.provider_epoch)
                    || hello.roles != [PluginRole::Telemetry]
                    || !hello.versions.contains(&crate::PLUGIN_PROTOCOL_VERSION)
                    || hello.versions.len() > 8
                    || hello.versions.contains(&0)
                    || hello.versions.iter().collect::<BTreeSet<_>>().len() != hello.versions.len()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "incompatible provider identity, role or version",
                    ));
                }
                self.epoch = hello.provider_epoch;
                return Ok(success(serde_json::to_value(PluginWelcome {
                    provider: self.provider.into(),
                    provider_epoch: self.epoch.clone(),
                    version: crate::PLUGIN_PROTOCOL_VERSION,
                    roles: vec![PluginRole::Telemetry],
                })?));
            }
            if req.params.get("provider_epoch").and_then(Value::as_str) != Some(self.epoch.as_str())
            {
                return Err(invalid("request belongs to another provider session"));
            }
            match req.method.as_str() {
                "plugin.sources" => {
                    let Ok(Page {
                        provider_epoch,
                        offset,
                    }) = serde_json::from_value(req.params)
                    else {
                        return Ok(bad_params());
                    };
                    let revision = backend.revision();
                    if revision == 0 || revision > MAX_ID as u32 || revision < self.revision {
                        return Err(invalid("invalid provider catalogue revision"));
                    }
                    if offset == 0 {
                        let sources = backend.sources();
                        validate_sources(sources)?;
                        if self.revision == revision
                            && serde_json::to_value(&self.directory)?
                                != serde_json::to_value(sources)?
                        {
                            return Err(invalid("catalogue changed without a revision"));
                        }
                        self.revision = revision;
                        self.directory = sources.to_vec();
                        self.next_offset = Some(0);
                        self.ready = false;
                    } else if revision != self.revision {
                        self.ready = false;
                        return Ok(changed());
                    }
                    if self.next_offset != Some(offset) || offset > self.directory.len() {
                        return Ok(bad_params());
                    }
                    let end = (offset + BATCH).min(self.directory.len());
                    self.next_offset = (end < self.directory.len()).then_some(end);
                    self.ready = self.next_offset.is_none();
                    Ok(success(serde_json::to_value(SourcePage {
                        provider_epoch,
                        revision,
                        sources: self.directory[offset..end].to_vec(),
                        next: self.next_offset.map(|v| v as u32),
                    })?))
                }
                "plugin.poll" => {
                    let Ok(Poll {
                        provider_epoch,
                        revision,
                        ids,
                    }) = serde_json::from_value(req.params)
                    else {
                        return Ok(bad_params());
                    };
                    if !self.ready || self.revision != revision || backend.revision() != revision {
                        return Ok(changed());
                    }
                    let requested: BTreeSet<_> = ids.iter().map(String::as_str).collect();
                    if !(1..=BATCH).contains(&ids.len())
                        || requested.len() != ids.len()
                        || ids
                            .iter()
                            .any(|id| !self.directory.iter().any(|s| &s.id == id))
                    {
                        return Ok(bad_params());
                    }
                    let mut samples = backend.poll(&ids, clock()?)?;
                    if backend.revision() != revision {
                        self.ready = false;
                        return Ok(changed());
                    }
                    let returned: BTreeSet<_> = samples.iter().map(|s| s.id.as_str()).collect();
                    if samples.len() != ids.len() || returned != requested {
                        return Err(invalid(
                            "provider must return each requested source exactly once",
                        ));
                    }
                    let now = clock()?;
                    for row in &mut samples {
                        let source = self
                            .directory
                            .iter()
                            .find(|s| s.id == row.id)
                            .ok_or_else(|| invalid("unknown sample"))?;
                        validate_sample(self.provider, source, row, now, &mut self.history)?;
                    }
                    Ok(success(serde_json::to_value(PluginPollV2 {
                        provider_epoch,
                        revision,
                        samples,
                    })?))
                }
                "plugin.health" => {
                    let Ok(Health { provider_epoch }) = serde_json::from_value(req.params) else {
                        return Ok(bad_params());
                    };
                    Ok(success(
                        json!({"provider_epoch":provider_epoch,"alive":backend.healthy()}),
                    ))
                }
                "plugin.hello" => Err(invalid("duplicate version negotiation")),
                _ => Ok(error(-32601, "unknown method")),
            }
        }
    }

    fn validate_sample(
        provider: &str,
        source: &SourceDescriptor,
        row: &mut PluginSampleV2,
        now: u64,
        history: &mut BTreeMap<String, PluginSampleV2>,
    ) -> io::Result<()> {
        if row.provider != provider || row.ttl_ms != source.ttl_ms {
            return Err(invalid("sample identity or TTL disagrees with catalogue"));
        }
        if row.status == PluginStatus::Ok && row.value.is_none_or(|v| !v.is_finite()) {
            return Err(invalid("successful sample requires a finite value"));
        }
        if row.status != PluginStatus::Ok || row.time_basis == TimeBasis::Unknown {
            if !row.stale
                || row.collected_at_mono_ns.is_some()
                || row.sample_seq.is_some()
                || row.time_basis != TimeBasis::Unknown
                || (row.status != PluginStatus::Ok && row.value.is_some())
            {
                return Err(invalid("invalid unavailable or unageable sample"));
            }
            if row.status != PluginStatus::Pending {
                if let Some(previous) = history.get_mut(&row.id) {
                    previous.stale = true;
                }
            }
            return Ok(());
        }
        let seq = row
            .sample_seq
            .filter(|v| (1..=MAX_SEQUENCE).contains(v))
            .ok_or_else(|| invalid("invalid sample sequence"))?;
        let at = row
            .collected_at_mono_ns
            .filter(|t| *t <= now)
            .ok_or_else(|| invalid("unknown or future sample time"))?;
        row.stale |= now - at >= row.ttl_ms * 1_000_000;
        if let Some(last) = history.get(&row.id) {
            if row.sample_seq < last.sample_seq
                || row.collected_at_mono_ns < last.collected_at_mono_ns
            {
                return Err(invalid("sample time or sequence regressed"));
            }
            if Some(seq) == last.sample_seq {
                if row.value != last.value
                    || row.collected_at_mono_ns != last.collected_at_mono_ns
                    || row.time_basis != last.time_basis
                {
                    return Err(invalid("same sample sequence changed contents"));
                }
                row.stale |= last.stale;
            }
            if last.stale && row.collected_at_mono_ns == last.collected_at_mono_ns {
                row.stale = true;
            }
        } else if history.len() >= MAX_SOURCES {
            return Err(invalid("session source history limit exceeded"));
        }
        history.insert(row.id.clone(), row.clone());
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        const EPOCH: &str = "ERITFBUWFxgZGhscHR4fIA";
        struct Fixture {
            catalog: Vec<SourceDescriptor>,
            revision: u32,
            row: PluginSampleV2,
        }
        impl Fixture {
            fn new(count: usize) -> Self {
                let catalog = (0..count)
                    .map(|i| SourceDescriptor {
                        id: format!("pin{i}"),
                        device: "bound".into(),
                        channel: format!("pin{i}"),
                        metric: "current".into(),
                        unit: "A".into(),
                        min_period_ms: 100,
                        ttl_ms: 1000,
                    })
                    .collect();
                Self {
                    catalog,
                    revision: 1,
                    row: PluginSampleV2 {
                        id: "pin0".into(),
                        provider: "meter".into(),
                        status: PluginStatus::Ok,
                        value: Some(0.0),
                        sample_seq: Some(1),
                        collected_at_mono_ns: Some(0),
                        time_basis: TimeBasis::DirectRead,
                        ttl_ms: 1000,
                        stale: false,
                    },
                }
            }
        }
        impl TelemetryProvider for Fixture {
            fn sources(&self) -> &[SourceDescriptor] {
                &self.catalog
            }
            fn revision(&self) -> u32 {
                self.revision
            }
            fn poll(&mut self, ids: &[String], _: u64) -> io::Result<Vec<PluginSampleV2>> {
                Ok(ids
                    .iter()
                    .map(|id| PluginSampleV2 {
                        id: id.clone(),
                        ..self.row.clone()
                    })
                    .collect())
            }
        }
        fn call(
            s: &mut Session<'_>,
            method: &str,
            params: Value,
            fixture: &mut Fixture,
            now: u64,
        ) -> io::Result<Value> {
            let req = Request {
                jsonrpc: "2.0".into(),
                id: s.next_id,
                method: method.into(),
                params,
            };
            s.handle(req, fixture, || Ok(now))
        }
        fn hello() -> Value {
            json!({"provider":"meter","provider_epoch":EPOCH,"versions":[2],"roles":["telemetry"]})
        }
        fn page(offset: usize) -> Value {
            json!({"provider_epoch":EPOCH,"offset":offset})
        }
        fn poll(ids: Value) -> Value {
            json!({"provider_epoch":EPOCH,"revision":1,"ids":ids})
        }
        fn open(fixture: &mut Fixture) -> Session<'static> {
            let mut s = Session::new("meter").unwrap();
            assert_eq!(
                call(&mut s, "plugin.hello", hello(), fixture, 0).unwrap()["result"]["version"],
                2
            );
            s
        }

        #[test]
        fn hello_requires_bound_identity_telemetry_role_and_canonical_nonce() {
            let mut f = Fixture::new(1);
            for (key, bad) in [
                ("provider", json!("other")),
                ("roles", json!(["display"])),
                ("roles", json!(["telemetry", "display"])),
                ("roles", json!(["telemetry", "telemetry"])),
                ("versions", json!([1])),
                ("versions", json!([2, 2])),
                ("provider_epoch", json!("ERITFBUWFxgZGhscHR4fIB")),
            ] {
                let mut s = Session::new("meter").unwrap();
                let mut params = hello();
                params[key] = bad;
                assert!(call(&mut s, "plugin.hello", params, &mut f, 0).is_err());
            }
            let mut s = open(&mut f);
            assert!(call(
                &mut s,
                "plugin.health",
                json!({"provider_epoch":"previous"}),
                &mut f,
                0
            )
            .is_err());
            let mut s = open(&mut f);
            assert_eq!(
                call(
                    &mut s,
                    "control.apply",
                    json!({"provider_epoch":EPOCH}),
                    &mut f,
                    0
                )
                .unwrap()["error"]["code"],
                -32601
            );
            assert_eq!(
                call(
                    &mut s,
                    "plugin.health",
                    json!({"provider_epoch":EPOCH,"path":"ignored"}),
                    &mut f,
                    0
                )
                .unwrap()["error"]["code"],
                -32602
            );
            assert!(call(&mut s, "plugin.hello", hello(), &mut f, 0).is_err());
        }

        #[test]
        fn pages_and_polls_require_one_consistent_registered_catalogue() {
            let mut f = Fixture::new(34);
            let mut s = open(&mut f);
            let first = call(&mut s, "plugin.sources", page(0), &mut f, 0).unwrap();
            assert_eq!(first["result"]["sources"].as_array().unwrap().len(), 32);
            assert_eq!(first["result"]["next"], 32);
            assert_eq!(
                call(&mut s, "plugin.sources", page(33), &mut f, 0).unwrap()["error"]["code"],
                -32602
            );
            assert_eq!(
                call(&mut s, "plugin.poll", poll(json!(["pin0"])), &mut f, 0).unwrap()["error"]
                    ["code"],
                -32001
            );
            assert_eq!(
                call(&mut s, "plugin.sources", page(32), &mut f, 0).unwrap()["result"]["next"],
                Value::Null
            );
            for ids in [
                json!([]),
                json!(["other"]),
                json!(["pin0", "pin0"]),
                json!(vec!["pin0"; 33]),
            ] {
                assert_eq!(
                    call(&mut s, "plugin.poll", poll(ids), &mut f, 0).unwrap()["error"]["code"],
                    -32602
                );
            }
            let ok = call(
                &mut s,
                "plugin.poll",
                poll(json!(["pin0", "pin1"])),
                &mut f,
                2,
            )
            .unwrap();
            assert_eq!(ok["result"]["samples"][0]["value"], 0.0);
            assert_eq!(ok["result"]["samples"][1]["id"], "pin1");
            f.revision = 2;
            assert_eq!(
                call(&mut s, "plugin.poll", poll(json!(["pin0"])), &mut f, 5).unwrap()["error"]
                    ["code"],
                -32001
            );
            call(&mut s, "plugin.sources", page(0), &mut f, 5).unwrap();
            f.catalog[0].unit = "mA".into();
            assert!(call(&mut s, "plugin.sources", page(0), &mut f, 5).is_err());
            for count in [0, 256] {
                assert!(validate_sources(&Fixture::new(count).catalog).is_ok());
            }
            assert!(validate_sources(&Fixture::new(257).catalog).is_err());
        }

        #[test]
        fn health_duplicates_and_disconnect_do_not_refresh_collection() {
            let mut f = Fixture::new(1);
            let mut s = open(&mut f);
            call(&mut s, "plugin.sources", page(0), &mut f, 0).unwrap();
            for (now, stale) in [(0, false), (999_999_999, false), (1_000_000_000, true)] {
                assert_eq!(
                    call(
                        &mut s,
                        "plugin.health",
                        json!({"provider_epoch":EPOCH}),
                        &mut f,
                        now
                    )
                    .unwrap()["result"]["alive"],
                    true
                );
                let r = call(&mut s, "plugin.poll", poll(json!(["pin0"])), &mut f, now).unwrap();
                assert_eq!(r["result"]["samples"][0]["stale"], stale);
                assert_eq!(r["result"]["samples"][0]["collected_at_mono_ns"], 0);
            }
            f.row.value = Some(2.0);
            assert!(call(
                &mut s,
                "plugin.poll",
                poll(json!(["pin0"])),
                &mut f,
                1_000_000_000
            )
            .is_err());
            f.row.sample_seq = Some(2);
            f.row.collected_at_mono_ns = Some(1_000_000_001);
            assert!(call(
                &mut s,
                "plugin.poll",
                poll(json!(["pin0"])),
                &mut f,
                1_000_000_000
            )
            .is_err());
            f.row.stale = true;
            let r = call(
                &mut s,
                "plugin.poll",
                poll(json!(["pin0"])),
                &mut f,
                1_000_000_001,
            )
            .unwrap();
            assert_eq!(r["result"]["samples"][0]["stale"], true);
            f.row.stale = false;
            let r = call(
                &mut s,
                "plugin.poll",
                poll(json!(["pin0"])),
                &mut f,
                1_000_000_002,
            )
            .unwrap();
            assert_eq!(r["result"]["samples"][0]["stale"], true);
            f.row.sample_seq = Some(3);
            f.row.collected_at_mono_ns = Some(1_000_000_002);
            let r = call(
                &mut s,
                "plugin.poll",
                poll(json!(["pin0"])),
                &mut f,
                1_000_000_002,
            )
            .unwrap();
            assert_eq!(r["result"]["samples"][0]["stale"], false);
            f.row.ttl_ms = 1234;
            assert!(call(
                &mut s,
                "plugin.poll",
                poll(json!(["pin0"])),
                &mut f,
                1_000_000_002
            )
            .is_err());
        }
    }
}
