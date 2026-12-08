use crate::same_binding;
use isg_protocol::v04::VfDomain;
use isg_protocol::{DeviceIdentity, ErrorKind, IsgError, IsgResult, VfCurve};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

pub const DEFAULT_VF_CACHE_MS: u64 = 2_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VfSample {
    pub curve: VfCurve,
    pub sampled_at_ns: u64,
    pub cache_age_ms: u64,
    pub cached: bool,
    pub source: String,
}

impl VfSample {
    pub fn fresh(curve: VfCurve, sampled_at_ns: u64, source: &str) -> Self {
        Self {
            curve,
            sampled_at_ns,
            cache_age_ms: 0,
            cached: false,
            source: source.into(),
        }
    }
}

struct CachedTable {
    identity: DeviceIdentity,
    revision: u64,
    sample: VfSample,
}

/// One lock per card. A driver-side revision also fences writes made by a
/// different equipment session, including scalar and scanner operations.
#[derive(Default)]
pub struct VfCurrentCache(Mutex<BTreeMap<VfDomain, CachedTable>>);

impl VfCurrentCache {
    fn lock(&self) -> IsgResult<MutexGuard<'_, BTreeMap<VfDomain, CachedTable>>> {
        self.0
            .lock()
            .map_err(|_| IsgError::new(ErrorKind::Internal, "V/F cache lock poisoned"))
    }

    pub fn read(
        &self,
        identity: &DeviceIdentity,
        domain: VfDomain,
        revision: u64,
        now_ns: u64,
        ttl_ms: u64,
        fetch: impl FnOnce() -> IsgResult<VfSample>,
    ) -> IsgResult<VfSample> {
        let mut entries = self.lock()?;
        if let Some(stored) = entries.get(&domain) {
            if same_binding(identity, &stored.identity) && stored.revision == revision {
                if let Some(age) = now_ns.checked_sub(stored.sample.sampled_at_ns) {
                    let age_ms = age / 1_000_000;
                    if age_ms < ttl_ms {
                        let mut sample = stored.sample.clone();
                        sample.cached = true;
                        sample.cache_age_ms = age_ms;
                        return Ok(sample);
                    }
                }
            }
        }
        entries.remove(&domain);
        let sample = fetch()?;
        if ttl_ms > 0 {
            entries.insert(
                domain,
                CachedTable {
                    identity: identity.clone(),
                    revision,
                    sample: sample.clone(),
                },
            );
        }
        Ok(sample)
    }

    /// Keep participating readers out until mutation and fresh verification both finish.
    pub fn write<T>(&self, operation: impl FnOnce() -> IsgResult<T>) -> IsgResult<T> {
        let mut entries = self.lock()?;
        entries.clear();
        let outcome = operation();
        drop(entries);
        outcome
    }
}
