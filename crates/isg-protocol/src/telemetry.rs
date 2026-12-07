use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamKey {
    pub provider: String,
    pub device_id: String,
    pub channel_id: String,
    pub metric: String,
    pub unit: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleStatus {
    Ok,
    Pending,
    Timeout,
    Unavailable,
    Unsupported,
    PermissionDenied,
    UnknownTime,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeBasis {
    DirectRead,
    SourceSample,
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reading {
    pub key: StreamKey,
    pub bus_epoch: u64,
    pub provider_epoch: String,
    pub sample_seq: Option<u64>,
    pub value: Option<f64>,
    pub collected_at_mono_ns: Option<u64>,
    pub time_basis: TimeBasis,
    pub status: SampleStatus,
    pub ttl_ns: u64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    #[serde(flatten)]
    pub key: StreamKey,
    pub bus_epoch: u64,
    pub provider_epoch: String,
    pub sample_seq: Option<u64>,
    pub value: Option<f64>,
    pub collected_at_mono_ns: Option<u64>,
    pub time_basis: TimeBasis,
    pub last_attempt_mono_ns: Option<u64>,
    pub last_status: SampleStatus,
    pub ttl_ns: u64,
    pub stale: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryFrame {
    pub bus_epoch: u64,
    pub frame_seq: u64,
    pub published_at_mono_ns: u64,
    pub samples: Vec<Sample>,
}
