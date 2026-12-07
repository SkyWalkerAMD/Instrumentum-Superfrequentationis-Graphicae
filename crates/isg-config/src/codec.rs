use crate::model::Card;
use isg_protocol::{ErrorKind, IsgError, IsgResult};
use serde_json::Value;

// TOML has signed 64-bit integers. For unsigned schema fields above that range,
// the on-disk form is a decimal string. Slot names and IDs stay opaque strings.
fn wide_field(name: &str) -> bool {
    matches!(
        name,
        "generation"
            | "deadline_ns"
            | "interval_ms"
            | "hold_ms"
            | "recovery_ms"
            | "ttl_ms"
            | "restored"
            | "required"
    )
}

fn convert(value: &mut Value, encode: bool) -> bool {
    let mut changed = false;
    match value {
        Value::Array(items) => {
            for item in items {
                changed |= convert(item, encode);
            }
        }
        Value::Object(map) => {
            if encode {
                map.retain(|_, value| !value.is_null());
            }
            for (name, field) in map {
                if wide_field(name) {
                    let n = if encode {
                        field.as_u64()
                    } else {
                        field.as_str().and_then(|s| s.parse::<u64>().ok())
                    };
                    if let Some(n) = n.filter(|n| *n > i64::MAX as u64) {
                        *field = if encode {
                            Value::String(n.to_string())
                        } else {
                            Value::from(n)
                        };
                        changed = true;
                        continue;
                    }
                }
                changed |= convert(field, encode);
            }
        }
        _ => (),
    }
    changed
}

pub(crate) fn encode(card: &Card) -> IsgResult<String> {
    let original = match toml::to_string(card) {
        Ok(data) => return Ok(data),
        Err(error) => error,
    };
    let io = |s: String| IsgError::new(ErrorKind::Io, s);
    let mut tree = serde_json::to_value(card).map_err(|e| io(e.to_string()))?;
    if !convert(&mut tree, true) {
        return Err(io(original.to_string()));
    }
    toml::to_string(&tree).map_err(|e| io(e.to_string()))
}

pub(crate) fn decode(data: &str) -> IsgResult<Card> {
    let original = match toml::from_str(data) {
        Ok(card) => return Ok(card),
        Err(error) => error,
    };
    let error = || IsgError::invalid(format!("invalid card document: {}", original.message()));
    let mut tree: Value = toml::from_str(data).map_err(|_| error())?;
    if !convert(&mut tree, false) {
        return Err(error());
    }
    serde_json::from_value(tree).map_err(|_| error())
}
