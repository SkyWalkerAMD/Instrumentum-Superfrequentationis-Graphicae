//! Device-independent measured-quantum scanner and verified restoration.
use isg_protocol::{IsgResult, VfCurve};
use serde::{Deserialize, Serialize};

mod curve;
mod job;

pub use job::ScanJob;

/// A probe and an independent stress round each receive this minimum load budget.
pub const LOAD_BUDGET_MS: u32 = 5_000;
pub const STRESS_ROUNDS: u32 = 10;

/// The denominator only includes finished rounds. A perfect stress run displays 90%.
pub fn confidence_pct(passed: u32, rounds: u32) -> Option<u8> {
    if rounds == 0 || passed > rounds {
        return None;
    }
    Some((100 * u64::from(passed) / u64::from(rounds)).min(90) as u8)
}

/// Baseline read directly from the backend before the first trial write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanBaseline {
    pub curve: VfCurve,
    pub base_index: usize,
    pub upper_lock_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanObservation {
    pub temp_mc: u32,
    pub power_mw: u32,
    pub voltage_mv: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadOutcome {
    Stable,
    ComputationError,
    DriverReset,
    Disconnected,
    Throttled,
}

/// Each operation is bounded. The scheduler can cancel between observations.
pub trait ScanBackend {
    /// A fresh read of the complete curve and lock on the originally bound device.
    fn baseline(&mut self) -> IsgResult<ScanBaseline>;
    fn zero_offsets(&mut self) -> IsgResult<()>;
    /// Select the trial point, write its offset and return the effective curve offset
    /// in MHz from device readback. Live workload clocks come from telemetry.
    fn request_offset(&mut self, index: usize, offset_mhz: i32) -> IsgResult<i32>;
    /// Return an error when any required bound telemetry is missing or stale.
    fn observation(&mut self) -> IsgResult<ScanObservation>;
    /// Exercise the selected point, or the full table after set_curve. In full-table
    /// mode the index is a starting point. The workload must enforce the safety
    /// bounds during its budget, or expose no hardware scanner capability.
    fn load_round(&mut self, index: usize, budget_ms: u32) -> IsgResult<LoadOutcome>;
    /// Install the complete candidate, release trial locks and select full-curve stress.
    fn set_curve(&mut self, curve: &VfCurve) -> IsgResult<()>;
    /// Releases any trial lock and restores the baseline curve. The GPU power cap is
    /// owned by the daemon and must survive restoration after a safeguard event.
    fn restore(&mut self, baseline: &ScanBaseline) -> IsgResult<()>;
}
