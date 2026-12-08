use super::wire::{decode, Fault, Wire};
use super::{valid_period, AllowedSource, Identity, PluginBinding, MAX_SOURCES, MS_NS, SECOND};
use crate::boottime_ns;
use isg_protocol::{
    ErrorKind, IsgError, IsgResult, PluginPollV2, PluginSample, PluginSampleV2, PluginSamples,
    PluginStatus, Reading, SampleStatus, SourceDescriptor, SourcePage, StreamKey, TimeBasis,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::time::Instant;

const PAGE_SIZE: usize = 32;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Debug, Clone, PartialEq)]
struct Source {
    key: StreamKey,
    offered_period_ms: u64,
    offered_ttl_ms: u64,
    period: Duration,
    ttl_ns: u64,
    min: f64,
    max: f64,
}

impl Source {
    fn bind(provider: &str, desc: &SourceDescriptor, grant: &AllowedSource) -> IsgResult<Self> {
        if desc.device != grant.device
            || desc.channel != grant.channel
            || desc.metric != grant.metric
            || desc.unit != grant.unit
        {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "device, channel, metric or unit outside grant",
            ));
        }
        if !valid_period(desc.ttl_ms) || !valid_period(desc.min_period_ms) {
            return Err(IsgError::invalid("source period or TTL out of range"));
        }
        let key = StreamKey {
            provider: provider.to_owned(),
            device_id: grant.device.clone(),
            channel_id: grant.channel.clone(),
            metric: grant.metric.clone(),
            unit: grant.unit.clone(),
        };
        Ok(Self {
            key,
            offered_period_ms: desc.min_period_ms,
            offered_ttl_ms: desc.ttl_ms,
            period: Duration::from_millis(grant.min_period_ms.max(desc.min_period_ms)),
            ttl_ns: grant.ttl_ms.min(desc.ttl_ms) * MS_NS,
            min: grant.min_value,
            max: grant.max_value,
        })
    }
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Directory {
    revision: u32,
    sources: BTreeMap<String, Source>,
}

async fn pages(
    wire: &mut Wire,
    binding: &PluginBinding,
    who: &Identity,
    previous_revision: u32,
) -> Result<Directory, Fault> {
    let mut directory = Directory::default();
    loop {
        let offset = directory.sources.len();
        let reply = wire
            .call(
                if who.v2() {
                    "plugin.sources"
                } else {
                    "sources.list"
                },
                &json!({"provider_epoch":who.epoch,"offset":offset}),
                SECOND,
            )
            .await?;
        if reply.get("next").is_none() {
            return Err(IsgError::invalid("page omits next").into());
        }
        let page: SourcePage = decode(reply)?;
        if !(1..=i32::MAX as u32).contains(&page.revision) || page.revision < previous_revision {
            return Err(IsgError::invalid("invalid or regressing source revision").into());
        }
        if directory.revision != 0 && directory.revision != page.revision {
            return Err(Fault::Changed);
        }
        directory.revision = page.revision;
        if page.sources.len() > PAGE_SIZE || offset + page.sources.len() > MAX_SOURCES {
            return Err(IsgError::invalid("source directory exceeds page or total limit").into());
        }
        for desc in page.sources {
            let grant = binding
                .sources
                .iter()
                .find(|g| g.id == desc.id)
                .ok_or_else(|| IsgError::new(ErrorKind::Permission, "source ID outside grant"))?;
            let source = Source::bind(&binding.provider, &desc, grant)?;
            if directory.sources.insert(desc.id, source).is_some() {
                return Err(IsgError::invalid("repeated source ID").into());
            }
        }
        match page.next {
            None => return Ok(directory),
            Some(next) if next as usize == directory.sources.len() && next as usize > offset => {}
            _ => return Err(IsgError::invalid("invalid source directory offset").into()),
        }
    }
}

pub(super) async fn discover(
    wire: &mut Wire,
    binding: &PluginBinding,
    who: &Identity,
    catalog: &Catalog,
    mut retried: bool,
) -> IsgResult<Option<Directory>> {
    loop {
        match pages(wire, binding, who, catalog.directory.revision).await {
            Ok(directory) => return Ok(Some(directory)),
            Err(Fault::Changed) if !retried => retried = true,
            Err(Fault::Changed) => return Ok(None),
            Err(e) => return Err(e.into_error()),
        }
    }
}

#[derive(Clone, PartialEq)]
struct Stamp {
    seq: u64,
    collected: u64,
    value: f64,
    basis: TimeBasis,
}

#[derive(Default)]
struct History {
    last: Option<Stamp>,
    last_valid_ns: Option<u64>,
}

struct Observation {
    id: String,
    status: PluginStatus,
    value: Option<f64>,
    sample_seq: Option<u64>,
    collected_ns: Option<u64>,
    basis: TimeBasis,
    stale: bool,
    declared_ttl_ms: Option<u64>,
}

impl Observation {
    fn v1(row: PluginSample) -> IsgResult<Self> {
        let collected_ns = row
            .collected_at_ms
            .map(|ms| {
                ms.checked_mul(MS_NS)
                    .filter(|_| ms <= MAX_SAFE_INTEGER)
                    .ok_or_else(|| {
                        IsgError::invalid("invalid or unrepresentable plugin collection time")
                    })
            })
            .transpose()?;
        Ok(Self {
            id: row.id,
            status: row.status,
            value: row.value,
            sample_seq: row.sample_seq,
            collected_ns,
            basis: row.time_basis,
            stale: false,
            declared_ttl_ms: None,
        })
    }

    fn v2(row: PluginSampleV2, who: &Identity) -> IsgResult<Self> {
        if row.provider != who.provider {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "sample provider differs from authenticated identity",
            ));
        }
        if !row.stale && (row.status != PluginStatus::Ok || row.time_basis == TimeBasis::Unknown) {
            return Err(IsgError::invalid(
                "unageable plugin sample claims to be fresh",
            ));
        }
        Ok(Self {
            id: row.id,
            status: row.status,
            value: row.value,
            sample_seq: row.sample_seq,
            collected_ns: row.collected_at_mono_ns,
            basis: row.time_basis,
            stale: row.stale,
            declared_ttl_ms: Some(row.ttl_ms),
        })
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    directory: Directory,
    pub(super) active: bool,
    schedule: BTreeMap<String, Instant>,
    last_poll: BTreeMap<String, Instant>,
    // Survives directory changes inside one authenticated session.
    seen: BTreeMap<String, History>,
}

impl Catalog {
    pub(super) fn install(&mut self, directory: Directory) -> IsgResult<bool> {
        if directory.revision == self.directory.revision && directory != self.directory {
            return Err(IsgError::invalid(
                "source descriptors changed without a new revision",
            ));
        }
        if self.active && directory == self.directory {
            return Ok(false);
        }
        let now = Instant::now();
        self.schedule = directory
            .sources
            .iter()
            .map(|(id, source)| {
                let due = self
                    .last_poll
                    .get(id)
                    .map_or(now, |last| *last + source.period);
                (id.clone(), due)
            })
            .collect();
        self.directory = directory;
        self.active = true;
        Ok(true)
    }

    pub(super) fn ttls(&self) -> BTreeMap<StreamKey, u64> {
        self.directory
            .sources
            .values()
            .map(|s| (s.key.clone(), s.ttl_ns))
            .collect()
    }

    pub(super) fn due(&self, now: Instant) -> Vec<String> {
        if !self.active {
            return Vec::new();
        }
        let mut due: Vec<_> = self.schedule.iter().filter(|(_, t)| **t <= now).collect();
        due.sort_unstable_by_key(|(id, t)| (**t, *id));
        due.into_iter()
            .take(PAGE_SIZE)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(super) fn next_due(&self) -> Option<Instant> {
        self.active
            .then(|| self.schedule.values().min().copied())
            .flatten()
    }

    pub(super) async fn read(
        &mut self,
        wire: &mut Wire,
        who: &Identity,
        ids: &[String],
    ) -> Result<(u64, Vec<(Reading, bool)>), Fault> {
        let revision = self.directory.revision;
        let params = json!({"provider_epoch":who.epoch,"revision":revision,"ids":ids});
        let v2 = who.v2();
        let reply = wire
            .call(
                if v2 { "plugin.poll" } else { "samples.read" },
                &params,
                SECOND,
            )
            .await?;
        let received = boottime_ns()?;
        let time = Instant::now();
        let records = reply
            .get("samples")
            .and_then(|v| v.as_array())
            .ok_or_else(|| IsgError::invalid("plugin samples must be an array"))?;
        if records.len() != ids.len()
            || records.iter().any(|r| {
                [
                    "sample_seq",
                    if v2 {
                        "collected_at_mono_ns"
                    } else {
                        "collected_at_ms"
                    },
                    "value",
                ]
                .iter()
                .any(|key| r.get(key).is_none())
            })
        {
            return Err(IsgError::invalid("missing records or nullable sample fields").into());
        }
        let (reply_revision, observations) = if v2 {
            let poll: PluginPollV2 = decode(reply)?;
            (
                poll.revision,
                poll.samples
                    .into_iter()
                    .map(|row| Observation::v2(row, who))
                    .collect::<IsgResult<Vec<_>>>()?,
            )
        } else {
            let poll: PluginSamples = decode(reply)?;
            (
                poll.revision,
                poll.samples
                    .into_iter()
                    .map(Observation::v1)
                    .collect::<IsgResult<Vec<_>>>()?,
            )
        };
        if reply_revision != revision {
            return Err(
                IsgError::invalid("sample response did not echo the requested revision").into(),
            );
        }
        let mut remaining: BTreeSet<_> = ids.iter().map(String::as_str).collect();
        let mut readings = Vec::with_capacity(ids.len());
        for row in observations {
            if !remaining.remove(row.id.as_str()) {
                return Err(IsgError::invalid("duplicate or unsolicited sample ID").into());
            }
            let source = &self.directory.sources[&row.id];
            if row
                .declared_ttl_ms
                .is_some_and(|ms| ms != source.offered_ttl_ms)
            {
                return Err(IsgError::invalid("sample TTL differs from the catalogue").into());
            }
            let history = self.seen.entry(row.id.clone()).or_default();
            if let Some(reading) = convert(&row, source, history, who, received)? {
                let old_session_sample = v2 && row.collected_ns.is_some_and(|t| t < who.opened_ns);
                readings.push((reading, row.stale || old_session_sample));
            }
            self.last_poll.insert(row.id.clone(), time);
            self.schedule.insert(row.id, time + source.period);
        }
        Ok((received, readings))
    }
}

fn convert(
    row: &Observation,
    source: &Source,
    history: &mut History,
    who: &Identity,
    received: u64,
) -> IsgResult<Option<Reading>> {
    let mut reading = Reading {
        key: source.key.clone(),
        bus_epoch: who.bus_epoch,
        provider_epoch: who.epoch.clone(),
        sample_seq: None,
        value: None,
        collected_at_mono_ns: None,
        time_basis: TimeBasis::Unknown,
        ttl_ns: source.ttl_ns,
        status: match row.status {
            PluginStatus::Ok => SampleStatus::UnknownTime,
            PluginStatus::Pending => SampleStatus::Pending,
            PluginStatus::Unavailable => SampleStatus::Unavailable,
            PluginStatus::PermissionDenied => SampleStatus::PermissionDenied,
        },
    };
    if row.status != PluginStatus::Ok {
        if row.value.is_some()
            || row.sample_seq.is_some()
            || row.collected_ns.is_some()
            || row.basis != TimeBasis::Unknown
        {
            return Err(IsgError::invalid(
                "non-success plugin record carries sample data",
            ));
        }
        return Ok(Some(reading));
    }
    let value = row
        .value
        .filter(|v| v.is_finite() && (source.min..=source.max).contains(v))
        .ok_or_else(|| {
            IsgError::invalid("missing value or value outside the granted metric range")
        })?;
    if row.basis == TimeBasis::Unknown {
        if row.sample_seq.is_some() || row.collected_ns.is_some() {
            return Err(IsgError::invalid(
                "unageable plugin record has a sequence or time",
            ));
        }
        return Ok(Some(reading));
    }
    let seq = row
        .sample_seq
        .filter(|s| (1..=MAX_SAFE_INTEGER).contains(s))
        .ok_or_else(|| IsgError::invalid("invalid plugin sample sequence"))?;
    let collected = row
        .collected_ns
        .ok_or_else(|| IsgError::invalid("invalid or unrepresentable plugin collection time"))?;
    if who.v2() && collected > received {
        return Err(IsgError::invalid("plugin collection time is in the future"));
    }
    let stamp = Stamp {
        seq,
        collected,
        value,
        basis: row.basis,
    };
    if let Some(last) = &history.last {
        if seq < last.seq || (seq == last.seq && &stamp != last) {
            return Err(IsgError::invalid(
                "plugin sequence regressed or changed contents",
            ));
        }
        if seq == last.seq && !row.stale {
            return Ok(None);
        }
    }
    if who.version == 1 && collected < who.opened_ns && history.last_valid_ns.is_none() {
        // An upstream cache can survive reconnection. The first sample's age must
        // be provable at the plugin's original millisecond resolution.
        reading.status = SampleStatus::Pending;
        return Ok(Some(reading));
    }
    if history.last_valid_ns.is_some_and(|t| collected < t) {
        return Err(IsgError::invalid("plugin collection time went backwards"));
    }
    history.last = Some(stamp);
    if collected <= received {
        history.last_valid_ns = Some(collected);
        reading.sample_seq = Some(seq);
        reading.value = Some(value);
        reading.collected_at_mono_ns = Some(collected);
        reading.time_basis = row.basis;
        reading.status = SampleStatus::Ok;
    }
    Ok(Some(reading))
}
