use crate::input::document;
use clap::Args;
use isg_protocol::{
    AlarmSource, ClockDomain, ClockRange, FanMode, FanPoint, FanPolicy, SafeguardPolicy, Setting,
    AUTO_CLOCK_PSTATE,
};
use std::collections::BTreeSet;

#[derive(Args)]
pub struct Settings {
    /// Array of settings as inline JSON, a file, @FILE, or - for stdin.
    #[arg(long, value_name = "INPUT")]
    settings: Option<String>,
    /// A single setting as JSON input. Repeat to include several fields.
    #[arg(long = "setting", value_name = "INPUT")]
    items: Vec<String>,
    /// Configured power limit in milliwatts.
    #[arg(long, visible_alias = "power-limit-mw")]
    power_mw: Option<u32>,
    /// Temperature limit in degrees Celsius.
    #[arg(
        long,
        visible_alias = "temperature-limit-c",
        allow_negative_numbers = true
    )]
    temperature_c: Option<i32>,
    /// Offset scope for graphics and memory. Defaults to auto. Legacy covers all P-states of the domain.
    #[arg(long, value_name = "auto|legacy|N", value_parser = clock_pstate)]
    pstate: Option<u32>,
    /// Graphics clock offset in MHz.
    #[arg(long, allow_negative_numbers = true)]
    graphics_offset_mhz: Option<i32>,
    /// Memory clock offset in MHz.
    #[arg(long, allow_negative_numbers = true)]
    memory_offset_mhz: Option<i32>,
    /// Offset by domain and scope, e.g. graphics:auto=125, memory:P2=-50 or memory:legacy=100. Repeatable.
    #[arg(long = "clock-offset", value_name = "DOMAIN:PSTATE=MHz", value_parser = clock_offset)]
    offsets: Vec<Setting>,
    /// Configured lock range in MHz, or auto to request the driver default.
    #[arg(long, value_name = "MIN:MAX|auto", value_parser = clock_range)]
    locked_clocks: Option<Setting>,
    /// Fan channel and target percentage or auto, e.g. 0=63. Repeatable.
    #[arg(long = "fan", value_name = "INDEX=PERCENT|INDEX=auto", value_parser = fan_setting)]
    fans: Vec<Setting>,
}

impl Settings {
    pub fn collect(self) -> Result<Vec<Setting>, String> {
        let mut result: Vec<Setting> = match self.settings {
            Some(input) => document(&input, "settings")?,
            None => Vec::new(),
        };
        for item in self.items {
            result.push(document(&item, "setting")?);
        }
        if let Some(mw) = self.power_mw {
            result.push(Setting::PowerLimit { mw });
        }
        if let Some(c) = self.temperature_c {
            result.push(Setting::TemperatureLimit { c });
        }
        if self.pstate.is_some()
            && self.graphics_offset_mhz.is_none()
            && self.memory_offset_mhz.is_none()
        {
            return Err("--pstate applies to --graphics-offset-mhz and --memory-offset-mhz".into());
        }
        for (domain, offset) in [
            (ClockDomain::Graphics, self.graphics_offset_mhz),
            (ClockDomain::Memory, self.memory_offset_mhz),
        ] {
            if let Some(mhz) = offset {
                result.push(Setting::ClockOffset {
                    domain,
                    pstate: self.pstate.unwrap_or(AUTO_CLOCK_PSTATE),
                    mhz,
                });
            }
        }
        result.extend(self.offsets);
        result.extend(self.locked_clocks);
        result.extend(self.fans);
        if result.is_empty() {
            return Err("supply at least one setting for the trial".into());
        }
        let mut fields = BTreeSet::new();
        for setting in &result {
            let field = setting.field();
            if !fields.insert(field.clone()) {
                return Err(format!("duplicate setting field {field:?}"));
            }
            match setting {
                Setting::Fan {
                    percent: Some(p), ..
                } if *p > 100 => {
                    return Err("fan target must be 0 through 100 percent".into());
                }
                Setting::LockedClocks { range: Some(r) } if r.min_mhz > r.max_mhz => {
                    return Err("minimum locked clock exceeds maximum MHz".into());
                }
                _ => {}
            }
        }
        Ok(result)
    }
}

pub(crate) fn clock_pstate(s: &str) -> Result<u32, String> {
    if s.eq_ignore_ascii_case("auto") {
        return Ok(AUTO_CLOCK_PSTATE);
    }
    if s.eq_ignore_ascii_case("legacy") {
        return Ok(u32::MAX);
    }
    s.strip_prefix(['P', 'p'])
        .unwrap_or(s)
        .parse()
        .map_err(|_| "expected auto, legacy, or a P-state such as 0 or P2".into())
}

fn clock_offset(s: &str) -> Result<Setting, String> {
    let (scope, value) = s.split_once('=').ok_or("expected DOMAIN:PSTATE=MHz")?;
    let (domain, pstate) = scope.split_once(':').ok_or("expected DOMAIN:PSTATE=MHz")?;
    let domain = match domain {
        "graphics" => ClockDomain::Graphics,
        "memory" => ClockDomain::Memory,
        _ => return Err("clock domain must be graphics or memory".into()),
    };
    let pstate = clock_pstate(pstate)?;
    let mhz = value
        .parse()
        .map_err(|_| "expected an integer offset in MHz")?;
    Ok(Setting::ClockOffset {
        domain,
        pstate,
        mhz,
    })
}

fn clock_range(s: &str) -> Result<Setting, String> {
    let range = if s == "auto" {
        None
    } else {
        let (min, max) = s.split_once(':').ok_or("expected MIN:MAX in MHz or auto")?;
        let min_mhz = min
            .parse()
            .map_err(|_| "expected nonnegative minimum MHz")?;
        let max_mhz = max
            .parse()
            .map_err(|_| "expected nonnegative maximum MHz")?;
        if min_mhz > max_mhz {
            return Err("minimum locked clock exceeds maximum MHz".into());
        }
        Some(ClockRange { min_mhz, max_mhz })
    };
    Ok(Setting::LockedClocks { range })
}

fn fan_setting(s: &str) -> Result<Setting, String> {
    let (index, target) = s
        .split_once('=')
        .ok_or("expected INDEX=PERCENT or INDEX=auto")?;
    let index = index
        .parse()
        .map_err(|_| "expected a nonnegative fan index")?;
    let percent = if target == "auto" {
        None
    } else {
        let percent = target
            .parse::<u8>()
            .map_err(|_| "expected fan target in percent")?;
        if percent > 100 {
            return Err("fan target must be 0 through 100 percent".into());
        }
        Some(percent)
    };
    Ok(Setting::Fan { index, percent })
}

pub(crate) fn fan_node(s: &str) -> Result<FanPoint, String> {
    let (temp, pct) = s.split_once('=').ok_or("expected TEMP_C=PERCENT")?;
    let temp_c: f64 = temp.parse().map_err(|_| "invalid node temperature")?;
    let percent: f64 = pct.parse().map_err(|_| "invalid node percentage")?;
    if !temp_c.is_finite() || !(0.0..=100.0).contains(&percent) {
        return Err("expected a finite temperature and a percentage from 0 through 100".into());
    }
    Ok(FanPoint { temp_c, percent })
}

pub(crate) fn fan_mode(s: &str) -> Result<FanMode, String> {
    match s {
        "linear" => Ok(FanMode::Linear),
        "step" => Ok(FanMode::Step),
        _ => Err("expected linear or step".into()),
    }
}

#[derive(Args)]
pub struct FanOptions {
    /// Full fan policy as inline JSON, a file, @FILE, or - for stdin.
    #[arg(long, value_name = "INPUT", conflicts_with_all = ["nodes", "mode", "hysteresis_c", "interval_ms", "force_refresh", "zero_auto"])]
    policy: Option<String>,
    /// Temperature in degrees Celsius and percentage. Repeat in curve order.
    #[arg(long = "node", value_name = "TEMP_C=PERCENT", value_parser = fan_node, allow_hyphen_values = true, required_unless_present = "policy")]
    nodes: Vec<FanPoint>,
    /// Interpolation mode.
    #[arg(long, value_name = "linear|step", value_parser = fan_mode, required_unless_present = "policy")]
    mode: Option<FanMode>,
    /// Cooling hysteresis in degrees Celsius.
    #[arg(long, required_unless_present = "policy")]
    hysteresis_c: Option<f64>,
    /// Policy refresh interval in milliseconds.
    #[arg(long, required_unless_present = "policy")]
    interval_ms: Option<u64>,
    /// Send a target on every refresh.
    #[arg(long)]
    force_refresh: bool,
    /// Return the channel to automatic control when the target is zero.
    #[arg(long)]
    zero_auto: bool,
}

impl FanOptions {
    pub fn policy(self) -> Result<FanPolicy, String> {
        if let Some(input) = self.policy {
            return document(&input, "fan policy");
        }
        let hysteresis_c = self.hysteresis_c.ok_or("missing --hysteresis-c")?;
        if !hysteresis_c.is_finite() {
            return Err("fan hysteresis must be finite".into());
        }
        Ok(FanPolicy {
            nodes: self.nodes,
            mode: self.mode.ok_or("missing --mode")?,
            hysteresis_c,
            interval_ms: self.interval_ms.ok_or("missing --interval-ms")?,
            force_refresh: self.force_refresh,
            zero_auto: self.zero_auto,
        })
    }
}

fn alarm_source(s: &str) -> Result<AlarmSource, String> {
    match s {
        "firmware" => Ok(AlarmSource::Firmware),
        "software" => Ok(AlarmSource::Software),
        "either" => Ok(AlarmSource::Either),
        _ => Err("expected firmware, software or either".into()),
    }
}

#[derive(Args)]
pub struct SafeguardOptions {
    /// Full PSU policy as inline JSON, a file, @FILE, or - for stdin.
    #[arg(long, value_name = "INPUT", conflicts_with_all = ["connector", "source", "pin_limit_ma", "spread_limit_ma", "hold_ms", "recovery_ms", "ttl_ms", "average_four"])]
    policy: Option<String>,
    /// PSU connector bound to the selected GPU.
    #[arg(long, required_unless_present = "policy")]
    connector: Option<String>,
    #[arg(long, value_name = "firmware|software|either", value_parser = alarm_source, required_unless_present = "policy")]
    source: Option<AlarmSource>,
    /// Per-pin current limit in mA.
    #[arg(long, required_unless_present = "policy")]
    pin_limit_ma: Option<u32>,
    /// Limit on max minus min pin current in mA.
    #[arg(long, required_unless_present = "policy")]
    spread_limit_ma: Option<u32>,
    /// Continuous alarm time before acting, in ms.
    #[arg(long, required_unless_present = "policy")]
    hold_ms: Option<u64>,
    /// Recovery delay in ms.
    #[arg(long, required_unless_present = "policy")]
    recovery_ms: Option<u64>,
    /// Maximum PSU sample age in ms.
    #[arg(long, required_unless_present = "policy")]
    ttl_ms: Option<u64>,
    /// Enable the policy's four-sample averaging option.
    #[arg(long)]
    average_four: bool,
}

impl SafeguardOptions {
    pub fn policy(self) -> Result<SafeguardPolicy, String> {
        if let Some(input) = self.policy {
            return document(&input, "PSU policy");
        }
        Ok(SafeguardPolicy {
            connector: self.connector.ok_or("missing --connector")?,
            source: self.source.ok_or("missing --source")?,
            pin_limit_ma: self.pin_limit_ma.ok_or("missing --pin-limit-ma")?,
            spread_limit_ma: self.spread_limit_ma.ok_or("missing --spread-limit-ma")?,
            hold_ms: self.hold_ms.ok_or("missing --hold-ms")?,
            recovery_ms: self.recovery_ms.ok_or("missing --recovery-ms")?,
            ttl_ms: self.ttl_ms.ok_or("missing --ttl-ms")?,
            average_four: self.average_four,
        })
    }
}
