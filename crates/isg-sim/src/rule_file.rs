use crate::{Effect, Program, Rule};
use isg_protocol::*;
use serde::Deserialize;
use serde_json::Value;

/// Accept the compact operation rule used in the published simulator specification.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureRule {
    device: String,
    device_epoch: u64,
    operation: String,
    nth: u64,
    effect: String,
    status: Option<String>,
    value: Option<Value>,
    unit: Option<String>,
    delay_ms: Option<u64>,
    domain: Option<ClockDomain>,
    pstate: Option<u32>,
    index: Option<u32>,
    role: Option<String>,
    required: Option<bool>,
}

pub fn parse_event(value: Value) -> IsgResult<(Option<String>, Program)> {
    let invalid = |e: serde_json::Error| IsgError::invalid(e.to_string());
    if value.get("event").is_some() {
        return Ok((None, serde_json::from_value(value).map_err(invalid)?));
    }
    let r: FixtureRule = serde_json::from_value(value).map_err(invalid)?;
    let (_, suffix) = r
        .operation
        .split_once('_')
        .ok_or_else(|| IsgError::invalid("unknown rule operation"))?;
    let field = match suffix {
        "power_limit" => Field::PowerLimit,
        "temperature_limit" => Field::TemperatureLimit,
        "locked_clocks" => Field::LockedClocks,
        "clock_offset" => Field::ClockOffset {
            domain: r
                .domain
                .ok_or_else(|| IsgError::invalid("clock domain required"))?,
            pstate: r
                .pstate
                .ok_or_else(|| IsgError::invalid("clock scope required"))?,
        },
        "fan" => Field::Fan {
            index: r
                .index
                .ok_or_else(|| IsgError::invalid("fan index required"))?,
        },
        _ => return Err(IsgError::invalid("unknown rule operation")),
    };
    let effect = match r.effect.as_str() {
        "commit_drop_ack" => Effect::CommitDropAck,
        "reject" => Effect::Reject {
            status: match r.status.as_deref() {
                Some("NOT_SUPPORTED") => ErrorKind::Unsupported,
                Some("NO_PERMISSION") => ErrorKind::Permission,
                Some("INVALID_ARGUMENT") => ErrorKind::Invalid,
                Some("GPU_IS_LOST") => ErrorKind::DeviceLost,
                Some("TIMEOUT") => ErrorKind::Timeout,
                _ => return Err(IsgError::invalid("unknown simulated driver status")),
            },
        },
        "wrong_read" => {
            let v = r
                .value
                .ok_or_else(|| IsgError::invalid("wrong_read needs a value"))?;
            let value = match field {
                Field::PowerLimit => Setting::PowerLimit {
                    mw: serde_json::from_value(v).map_err(invalid)?,
                },
                Field::TemperatureLimit => Setting::TemperatureLimit {
                    c: serde_json::from_value(v).map_err(invalid)?,
                },
                Field::ClockOffset { domain, pstate } => Setting::ClockOffset {
                    domain,
                    pstate,
                    mhz: serde_json::from_value(v).map_err(invalid)?,
                },
                Field::Fan { index } => Setting::Fan {
                    index,
                    percent: serde_json::from_value(v).map_err(invalid)?,
                },
                Field::LockedClocks => Setting::LockedClocks {
                    range: serde_json::from_value(v).map_err(invalid)?,
                },
            };
            Effect::WrongRead {
                value,
                unit: r
                    .unit
                    .ok_or_else(|| IsgError::invalid("wrong_read needs its unit"))?,
            }
        }
        "delay_reply" => Effect::DelayReply {
            delay_ms: r
                .delay_ms
                .ok_or_else(|| IsgError::invalid("delay_ms required"))?,
        },
        _ => return Err(IsgError::invalid("unknown call fault effect")),
    };
    Ok((
        Some(r.device),
        Program::Rule {
            rule: Rule {
                device_epoch: r.device_epoch,
                operation: r.operation,
                nth: r.nth,
                field,
                effect,
                required: r.required.unwrap_or(true),
                role: r.role,
            },
        },
    ))
}
