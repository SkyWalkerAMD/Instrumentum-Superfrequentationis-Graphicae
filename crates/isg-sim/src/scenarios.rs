//! Desktop presets use the same equipment operations as individual simulator injections.

use isg_protocol::{
    AlarmSource, FanMode, FanPoint, FanPolicy, IsgError, IsgResult, PciBdf, PsuFrame,
    SafeguardPolicy, Setting, SimFault, SimScenario,
};

pub const SCENARIO_WATCHDOG_TIMEOUT_S: u32 = 1;
const NS_PER_MS: u64 = 1_000_000;
const BALANCED_MA: [u32; 6] = [6000, 6100, 6200, 6250, 6100, 6000];
const IMBALANCED_MA: [u32; 6] = [5800, 5900, 6000, 8600, 10900, 5900];

/// The linear curve makes the requested duty equal to the core temperature over the wave.
/// On descent the fan retains its previous target for a drop of up to four degrees.
pub fn scenario_fan_policy() -> FanPolicy {
    FanPolicy {
        nodes: vec![
            FanPoint {
                temp_c: 35.0,
                percent: 35.0,
            },
            FanPoint {
                temp_c: 85.0,
                percent: 85.0,
            },
        ],
        mode: FanMode::Linear,
        hysteresis_c: 4.0,
        interval_ms: 100,
        force_refresh: false,
        zero_auto: false,
    }
}

// The modern-pair fixture ships with its primary card on c0 and its second outlet free.
fn connector_for(device: &PciBdf) -> &'static str {
    if device.as_str() == "0000:21:00.0" {
        "c0"
    } else {
        "c1"
    }
}

/// With firmware alarm clear, only the spread between six fresh pin currents trips this policy.
pub fn scenario_guard_policy(device: &PciBdf) -> SafeguardPolicy {
    SafeguardPolicy {
        connector: connector_for(device).into(),
        source: AlarmSource::Software,
        pin_limit_ma: 12_000,
        spread_limit_ma: 3_000,
        hold_ms: 100,
        recovery_ms: 100,
        ttl_ms: 200,
        average_four: false,
    }
}

fn psu_sample(connector: &str, at_ms: u64, currents: Option<[u32; 6]>) -> SimFault {
    let at_ns = at_ms * NS_PER_MS;
    SimFault::Psu {
        frame: PsuFrame {
            connector: connector.into(),
            pins_ma: currents.map_or([None; 6], |pins| pins.map(Some)),
            currents_at_ns: currents.map(|_| at_ns),
            currents_stale: currents.is_none(),
            firmware_alarm: Some(false),
            alarm_at_ns: Some(at_ns),
            alarm_stale: false,
        },
    }
}

/// Anchor only the source timestamps in a preset to the virtual time when replay began.
/// A failed acquisition has no timestamp to translate. Normal sim-inject frames use
/// absolute timestamps and bypass this conversion.
pub fn scenario_step_at(mut fault: SimFault, start_ns: u64) -> IsgResult<SimFault> {
    if let SimFault::Psu { frame } = &mut fault {
        let absolute = |offset| {
            start_ns
                .checked_add(offset)
                .ok_or_else(|| IsgError::invalid("scenario source time overflow"))
        };
        frame.currents_at_ns = frame.currents_at_ns.map(absolute).transpose()?;
        frame.alarm_at_ns = frame.alarm_at_ns.map(absolute).transpose()?;
    }
    Ok(fault)
}

/// Ordered equipment inputs for a preset. The daemon polls and publishes between inputs.
/// Supply the replay origin to [`scenario_step_at`] before injecting each input.
/// Fan/guard policy configuration and watchdog trial/rollback belong to the daemon.
pub fn scenario_steps(scenario: SimScenario, device: &PciBdf) -> Vec<SimFault> {
    use SimFault::{Advance, Temperature};

    let connector = connector_for(device);
    let bind = || SimFault::PsuBinding {
        connector: connector.into(),
        device: Some(device.clone()),
    };
    match scenario {
        SimScenario::ThermalCycle => {
            // 250 ms exceeds the 200 ms sample TTL: polling the time advance cannot consume
            // a fan tick with the old temperature immediately before the new acquisition.
            [40, 60, 74, 72, 70, 69, 56, 40]
                .into_iter()
                .flat_map(|c| [Advance { ms: 250 }, Temperature { c }])
                .collect()
        }
        SimScenario::PinImbalance => vec![
            SimFault::PowerBounds {
                min_mw: 200_000,
                default_mw: 240_000,
                max_mw: 350_000,
            },
            bind(),
            Advance { ms: 1 },
            psu_sample(connector, 1, Some(BALANCED_MA)),
            Advance { ms: 50 },
            psu_sample(connector, 51, Some(IMBALANCED_MA)),
            Advance { ms: 99 },
            psu_sample(connector, 150, Some(IMBALANCED_MA)),
            Advance { ms: 1 },
            psu_sample(connector, 151, Some(IMBALANCED_MA)),
        ],
        SimScenario::StaleTelemetry => vec![
            bind(),
            Advance { ms: 1 },
            Temperature { c: 58 },
            psu_sample(connector, 1, Some(BALANCED_MA)),
            Advance { ms: 50 },
            SimFault::Stale {
                metric: "gpu_temperature".into(),
            },
            // The HID current read times out while the independent alarm report succeeds.
            psu_sample(connector, 51, None),
            Advance { ms: 151 },
        ],
        SimScenario::WatchdogTimeout => vec![
            Advance {
                ms: u64::from(SCENARIO_WATCHDOG_TIMEOUT_S) * 1000 - 1,
            },
            Advance { ms: 1 },
        ],
        SimScenario::ExternalFan => vec![
            Advance { ms: 1 },
            SimFault::ExternalWrite {
                setting: Setting::Fan {
                    index: 0,
                    percent: Some(77),
                },
            },
            Advance { ms: 100 },
        ],
        SimScenario::DriverMix => {
            let restore = |name: &str| SimFault::RestoreSymbol { name: name.into() };
            let drop = |name: &str| SimFault::DropSymbol { name: name.into() };
            vec![
                restore("nvmlDeviceGetGpcClkVfOffset"),
                restore("nvmlDeviceGetGpcClkMinMaxVfOffset"),
                restore("nvmlDeviceSetGpcClkVfOffset"),
                restore("nvmlDeviceGetMemClkVfOffset"),
                restore("nvmlDeviceGetMemClkMinMaxVfOffset"),
                drop("nvmlDeviceGetClockOffsets"),
                Advance { ms: 25 },
                drop("nvmlDeviceSetClockOffsets"),
                drop("nvmlDeviceSetMemClkVfOffset"),
                restore("nvmlDeviceGetClockOffsets"),
                Advance { ms: 25 },
            ]
        }
    }
}

#[cfg(test)]
mod tests;
