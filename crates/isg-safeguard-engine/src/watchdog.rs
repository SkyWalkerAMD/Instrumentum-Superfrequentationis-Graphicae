use crate::fresh;
use isg_protocol::{DeviceIdentity, Reading, SampleStatus, TimeBasis, Trial, TrialPhase};
use serde::Serialize;

/// The caller dispatches the named core-temperature or Xid channel from its
/// trusted backend and supplies the identity obtained from the current binding.
/// Device-loss and display events concern only the trial's GPU. Sleep is global.
pub enum WatchdogEvent<'a> {
    Tick,
    DeviceLost,
    BlackScreen,
    PrepareForSleep,
    CoreTemperature {
        identity: &'a DeviceIdentity,
        bus_epoch: u64,
        reading: &'a Reading,
        limit_c: f64,
    },
    Xid {
        identity: &'a DeviceIdentity,
        bus_epoch: u64,
        reading: &'a Reading,
        abort_codes: &'a [u32],
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WithdrawReason {
    Deadline,
    DeviceLost,
    BlackScreen,
    PrepareForSleep,
    CoreTemperature { c: f64 },
    Xid { code: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogAction {
    Continue,
    InputUnavailable,
    Withdraw(WithdrawReason),
}

fn live_value(
    trial: &Trial,
    identity: &DeviceIdentity,
    bus_epoch: u64,
    r: &Reading,
    now: u64,
    metric: &str,
    unit: &str,
) -> Option<f64> {
    let same_gpu = trial.identity.uuid == identity.uuid
        && trial.identity.bdf == identity.bdf
        && trial.identity.generation == identity.generation
        && (r.key.device_id == identity.uuid || r.key.device_id == identity.bdf.as_str());
    let valid = same_gpu
        && r.bus_epoch == bus_epoch
        && !r.provider_epoch.is_empty()
        && r.key.channel_id == "gpu"
        && r.key.metric == metric
        && r.key.unit == unit
        && r.status == SampleStatus::Ok
        && r.time_basis != TimeBasis::Unknown
        && r.sample_seq.is_some_and(|seq| seq > 0)
        && fresh(r.collected_at_mono_ns?, now, r.ttl_ns);
    r.value.filter(|v| valid && v.is_finite())
}

/// The daemon feeds actual backend events here and submits `Withdraw` to its
/// per-device durable recovery coordinator. That coordinator consumes the single
/// recovery budget. Already claimed or unresolved recovery cannot start a second
/// withdrawal from a duplicate event. Deadline equality always expires a trial.
pub fn watchdog_action(trial: &Trial, now_ns: u64, event: WatchdogEvent<'_>) -> WatchdogAction {
    use WatchdogAction::{Continue, InputUnavailable, Withdraw};

    if trial.phase != TrialPhase::Pending {
        return Continue;
    }
    if now_ns >= trial.deadline_ns {
        return Withdraw(WithdrawReason::Deadline);
    }
    match event {
        WatchdogEvent::Tick => Continue,
        WatchdogEvent::DeviceLost => Withdraw(WithdrawReason::DeviceLost),
        WatchdogEvent::BlackScreen => Withdraw(WithdrawReason::BlackScreen),
        WatchdogEvent::PrepareForSleep => Withdraw(WithdrawReason::PrepareForSleep),
        WatchdogEvent::CoreTemperature {
            identity,
            bus_epoch,
            reading,
            limit_c,
        } => {
            let Some(c) = live_value(
                trial,
                identity,
                bus_epoch,
                reading,
                now_ns,
                "gpu_temperature",
                "C",
            ) else {
                return InputUnavailable;
            };
            if !limit_c.is_finite() {
                return InputUnavailable;
            }
            if c >= limit_c {
                Withdraw(WithdrawReason::CoreTemperature { c })
            } else {
                Continue
            }
        }
        WatchdogEvent::Xid {
            identity,
            bus_epoch,
            reading,
            abort_codes,
        } => {
            let Some(value) =
                live_value(trial, identity, bus_epoch, reading, now_ns, "xid", "code")
            else {
                return InputUnavailable;
            };
            if value.fract() != 0.0 || !(0.0..=f64::from(u32::MAX)).contains(&value) {
                return InputUnavailable;
            }
            let code = value as u32;
            if code != 0 && abort_codes.contains(&code) {
                Withdraw(WithdrawReason::Xid { code })
            } else {
                Continue
            }
        }
    }
}
