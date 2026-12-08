use super::{GpuBinding, GpuVendor};
use crate::{IsgError, IsgResult, VfCurve};
use serde::{Deserialize, Serialize};

pub const MAX_VF_POINTS: usize = 256;

#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum VfDomain {
    #[default]
    Graphics,
    Memory,
    Crossbar,
    System,
    Video,
}

#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum VfTable {
    #[default]
    Current,
    Base,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VfRead {
    pub binding: GpuBinding,
    #[serde(default)]
    pub domain: VfDomain,
    #[serde(default)]
    pub table: VfTable,
    #[serde(default)]
    pub require_sim: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VfAdjustment {
    pub index: u16,
    pub offset_mhz: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VfWrite {
    pub binding: GpuBinding,
    pub domain: VfDomain,
    pub points: Vec<VfAdjustment>,
    #[serde(default)]
    pub require_sim: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VfResult {
    pub binding: GpuBinding,
    pub simulated: bool,
    pub domain: VfDomain,
    pub table: VfTable,
    pub curve: VfCurve,
    pub sampled_at_ns: u64,
    pub cache_age_ms: u64,
    pub cached: bool,
    pub source: String,
}

fn vendor_binding(binding: &GpuBinding, vendor: GpuVendor) -> IsgResult<()> {
    binding.validate()?;
    if binding.vendor != vendor {
        return Err(IsgError::invalid(
            "control does not belong to this GPU vendor",
        ));
    }
    Ok(())
}

impl VfRead {
    pub fn validate(&self) -> IsgResult<()> {
        vendor_binding(&self.binding, GpuVendor::Nvidia)
    }
}

impl VfWrite {
    pub fn validate(&self) -> IsgResult<()> {
        vendor_binding(&self.binding, GpuVendor::Nvidia)?;
        if !(1..=MAX_VF_POINTS).contains(&self.points.len()) {
            return Err(IsgError::invalid("expected 1 to 256 V/F adjustments"));
        }
        let mut indices = [false; MAX_VF_POINTS];
        for point in &self.points {
            let used = indices
                .get_mut(usize::from(point.index))
                .ok_or_else(|| IsgError::invalid("V/F point index exceeds 255"))?;
            if *used {
                return Err(IsgError::invalid("duplicate V/F point index"));
            }
            *used = true;
        }
        Ok(())
    }
}

/// Firmware-declared inclusive range. A known step uses its declared origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmdRange {
    pub min: i32,
    pub max: i32,
    pub step: Option<u32>,
    pub step_origin: Option<i32>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmdTuningCaps {
    pub core_min_mhz: Option<AmdRange>,
    pub core_max_mhz: Option<AmdRange>,
    pub voltage_offset_mv: Option<AmdRange>,
    pub fan_temperature_c: Option<AmdRange>,
    pub fan_duty_percent: Option<AmdRange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmdFanAnchor {
    pub temperature_c: i32,
    pub duty_percent: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmdTuning {
    pub core_min_mhz: u32,
    pub core_max_mhz: u32,
    pub voltage_offset_mv: i32,
    pub fan_curve: [AmdFanAnchor; 5],
}

impl AmdTuning {
    /// Check candidate ordering before any device-specific adjustment.
    pub fn validate_order(&self) -> IsgResult<()> {
        if self.core_min_mhz > self.core_max_mhz {
            return Err(IsgError::invalid(
                "minimum core clock exceeds maximum core clock",
            ));
        }
        if self.fan_curve.windows(2).any(|pair| {
            pair[0].temperature_c >= pair[1].temperature_c
                || pair[0].duty_percent > pair[1].duty_percent
        }) {
            return Err(IsgError::invalid(
                "fan temperatures must increase and duty must be nondecreasing",
            ));
        }
        Ok(())
    }

    /// Check the complete strict candidate, including the absolute fan duty limit.
    pub fn validate(&self) -> IsgResult<()> {
        self.validate_order()?;
        if self.fan_curve.iter().any(|point| point.duty_percent > 100) {
            return Err(IsgError::invalid("fan duty exceeds 100 percent"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmdTuningRead {
    pub binding: GpuBinding,
    #[serde(default)]
    pub require_sim: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmdTuningWrite {
    pub binding: GpuBinding,
    #[serde(default)]
    pub require_sim: bool,
    pub tuning: AmdTuning,
    /// Ask the simulator to fit the ordered candidate to this device's declared limits.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clamp: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmdTuningState {
    pub binding: GpuBinding,
    pub simulated: bool,
    pub capabilities: AmdTuningCaps,
    pub tuning: AmdTuning,
}

impl AmdTuningRead {
    pub fn validate(&self) -> IsgResult<()> {
        vendor_binding(&self.binding, GpuVendor::Amd)
    }
}

impl AmdTuningWrite {
    pub fn validate(&self) -> IsgResult<()> {
        vendor_binding(&self.binding, GpuVendor::Amd)?;
        if self.clamp {
            self.tuning.validate_order()
        } else {
            self.tuning.validate()
        }
    }
}
