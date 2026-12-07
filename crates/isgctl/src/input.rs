use isg_protocol::{parse_json, MAX_FRAME};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io::{self, Read};

/// Structured options accept inline JSON, a path (optionally prefixed by @), or stdin.
pub fn document<T: DeserializeOwned + Serialize>(source: &str, label: &str) -> Result<T, String> {
    let read = |reader: &mut dyn Read| {
        let mut bytes = Vec::new();
        reader
            .take(MAX_FRAME as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("cannot read {label}: {e}"))?;
        Ok::<_, String>(bytes)
    };
    let bytes = if source == "-" {
        read(&mut io::stdin().lock())?
    } else if source.trim_start().starts_with(['{', '[']) {
        source.as_bytes().to_vec()
    } else {
        let path = source.strip_prefix('@').unwrap_or(source);
        let mut file =
            File::open(path).map_err(|e| format!("cannot open {label} {path:?}: {e}"))?;
        read(&mut file)?
    };
    if bytes.len() > MAX_FRAME {
        return Err(format!("{label} exceeds the {MAX_FRAME}-byte frame limit"));
    }
    let raw = parse_json(&bytes, 32).map_err(|e| format!("invalid {label} JSON: {e}"))?;
    let typed: T =
        serde_json::from_value(raw.clone()).map_err(|e| format!("invalid {label}: {e}"))?;
    // Some shared records also represent extensible server output. Refuse unknown keys
    // in local input before a typed round trip can discard an operator's field.
    let accepted = serde_json::to_value(&typed).map_err(|e| format!("invalid {label}: {e}"))?;
    check_keys(&raw, &accepted, label)?;
    Ok(typed)
}

fn check_keys(raw: &Value, accepted: &Value, path: &str) -> Result<(), String> {
    match (raw, accepted) {
        (Value::Object(given), Value::Object(known)) => {
            for (key, value) in given {
                let path = format!("{path}.{key}");
                let counterpart = known
                    .get(key)
                    .ok_or_else(|| format!("unknown field {path}"))?;
                check_keys(value, counterpart, &path)?;
            }
        }
        (Value::Array(given), Value::Array(known)) => {
            for (index, (value, counterpart)) in given.iter().zip(known).enumerate() {
                check_keys(value, counterpart, &format!("{path}[{index}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}
