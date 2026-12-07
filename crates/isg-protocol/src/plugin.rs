use crate::TimeBasis;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginRole {
    Telemetry,
    Display,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginHello {
    pub provider: String,
    pub provider_epoch: String,
    pub versions: Vec<u32>,
    pub roles: Vec<PluginRole>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginWelcome {
    pub provider: String,
    pub provider_epoch: String,
    pub version: u32,
    pub roles: Vec<PluginRole>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceDescriptor {
    pub id: String,
    pub device: String,
    pub channel: String,
    pub metric: String,
    pub unit: String,
    pub min_period_ms: u64,
    pub ttl_ms: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcePage {
    pub provider_epoch: String,
    pub revision: u32,
    pub sources: Vec<SourceDescriptor>,
    pub next: Option<u32>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginStatus {
    Ok,
    Pending,
    Unavailable,
    PermissionDenied,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSample {
    pub id: String,
    pub status: PluginStatus,
    pub value: Option<f64>,
    pub sample_seq: Option<u64>,
    pub collected_at_ms: Option<u64>,
    pub time_basis: TimeBasis,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSamples {
    pub provider_epoch: String,
    pub revision: u32,
    pub samples: Vec<PluginSample>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayLine {
    pub label: String,
    pub text: String,
}
