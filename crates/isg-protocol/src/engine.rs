use crate::{ClockRange, Field, PciBdf, Setting};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VfPoint {
    pub mv: f64,
    pub base_mhz: f64,
    pub offset_mhz: f64,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum VfLock {
    #[default]
    None,
    Node {
        index: usize,
    },
    Frequency {
        mhz: i32,
    },
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VfCurve {
    pub points: Vec<VfPoint>,
    #[serde(default)]
    pub lock: VfLock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DragMode {
    Assign,
    Relative,
    All,
    Tilt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum VfEdit {
    Add {
        point: VfPoint,
    },
    Drag {
        index: usize,
        target_mhz: f64,
        selection_mv: Option<[f64; 2]>,
        bounds_mhz: [f64; 2],
        mode: DragMode,
    },
    Interpolate {
        from: usize,
        to: usize,
    },
    Flatten {
        selection_mv: [f64; 2],
        target_mhz: f64,
    },
    Text {
        index: usize,
        selection_mv: Option<[f64; 2]>,
        value_mhz: i32,
        absolute: bool,
        bounds_mhz: [f64; 2],
    },
    Nudge {
        index: usize,
        up: bool,
        tens: bool,
        selection_mv: Option<[f64; 2]>,
        bounds_mhz: [f64; 2],
    },
    ToggleLock {
        index: Option<usize>,
    },
    Reset,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VfPlan {
    pub settings: Vec<Setting>,
    pub offset_mhz: i32,
    pub cap: Option<ClockRange>,
    pub max_abs_error_mhz: f64,
    pub rms_error_mhz: f64,
    pub point_count: usize,
    pub approximate: bool,
    pub offset_api: crate::OffsetApi,
    pub pstate: u32,
    pub predicted_mhz: Vec<f64>,
    pub error_mhz: Vec<f64>,
    pub sum_squared_error_mhz2: f64,
    pub limitations: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanPoint {
    pub temp_c: f64,
    pub percent: f64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FanMode {
    Linear,
    Step,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanPolicy {
    pub nodes: Vec<FanPoint>,
    pub mode: FanMode,
    pub hysteresis_c: f64,
    pub interval_ms: u64,
    pub force_refresh: bool,
    pub zero_auto: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlarmSource {
    Firmware,
    Software,
    Either,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SafeguardPolicy {
    pub connector: String,
    pub source: AlarmSource,
    pub pin_limit_ma: u32,
    pub spread_limit_ma: u32,
    pub hold_ms: u64,
    pub recovery_ms: u64,
    pub ttl_ms: u64,
    pub average_four: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PsuFrame {
    pub connector: String,
    pub pins_ma: [Option<u32>; 6],
    pub currents_at_ns: Option<u64>,
    pub currents_stale: bool,
    pub firmware_alarm: Option<bool>,
    pub alarm_at_ns: Option<u64>,
    pub alarm_stale: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub version: u32,
    pub name: String,
    pub bdf: PciBdf,
    pub uuid: String,
    pub settings: Vec<Setting>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyOutcome {
    Applied,
    Restored,
    Partial,
    Unknown,
    Rejected,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepReport {
    pub requested: Setting,
    pub before: Option<Setting>,
    pub readback: Option<Setting>,
    pub restored: bool,
    pub attempted: bool,
    pub detail: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
    pub transaction: String,
    pub bdf: PciBdf,
    pub outcome: ApplyOutcome,
    pub steps: Vec<StepReport>,
    pub restored: usize,
    pub required: usize,
    pub pending_confirmation: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmdSimScenario {
    OverdriveClamp,
    ReadUnsupported,
    WriteUnsupported,
    DeviceLoss,
    GenerationChange,
    Reset,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SimFault {
    Advance {
        ms: u64,
    },
    Temperature {
        c: i32,
    },
    Xid {
        code: u32,
    },
    Psu {
        frame: PsuFrame,
    },
    Stale {
        metric: String,
    },
    RejectNext {
        field: Field,
    },
    ReadbackFailure {
        field: Field,
    },
    ExternalWrite {
        setting: Setting,
    },
    LoseDevice,
    Reconnect,
    Sleep {
        preparing: bool,
    },
    DropSymbol {
        name: String,
    },
    RestoreSymbol {
        name: String,
    },
    ClearFaults,
    LockReadback {
        available: bool,
    },
    ReadFailure {
        field: Field,
    },
    RejectRestore {
        field: Field,
    },
    EnforcedPower {
        mw: u32,
    },
    ReorderDevices,
    ReplaceDevice {
        uuid: String,
    },
    Quantum {
        field: Field,
        step: u32,
    },
    CommitDropAck {
        field: Field,
    },
    WrongRead {
        setting: Setting,
    },
    PsuBinding {
        connector: String,
        device: Option<PciBdf>,
    },
    PowerBounds {
        min_mw: u32,
        default_mw: u32,
        max_mw: u32,
    },
    AmdTuningFault {
        #[serde(default)]
        read: Option<crate::ErrorKind>,
        #[serde(default)]
        write: Option<crate::ErrorKind>,
    },
    AmdTuningCaps {
        capabilities: crate::AmdTuningCaps,
    },
    AmdScenario {
        scenario: AmdSimScenario,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialPhase {
    Pending,
    RecoveryClaimed,
    NeedsRecovery,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    pub identity: crate::DeviceIdentity,
    pub transaction: String,
    pub boot_id: String,
    pub deadline_ns: u64,
    pub before: Vec<Setting>,
    pub requested: Vec<Setting>,
    pub phase: TrialPhase,
    pub profile: Option<String>,
    /// An explicitly accepted best-effort cap has a driver-default recovery target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optional_clock_cap: Option<ClockRange>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanOwner {
    pub identity: crate::DeviceIdentity,
    pub index: u32,
    pub expected_percent: u8,
    pub previous_percent: Option<u8>,
    pub session: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AmdRange, AmdTuningCaps, Command, ErrorKind, InjectParams, Request};
    use serde_json::{json, Value};

    fn known_keys(input: &Value, typed: &Value) -> bool {
        match input {
            Value::Object(map) => map
                .iter()
                .all(|(k, v)| typed.get(k).is_some_and(|t| known_keys(v, t))),
            Value::Array(items) => typed.as_array().is_some_and(|t| {
                items.len() == t.len() && items.iter().zip(t).all(|(v, t)| known_keys(v, t))
            }),
            _ => true,
        }
    }

    fn assert_sim_inject_wire(raw_fault: Value, expected: &SimFault) {
        let raw_params = json!({
            "device": "0000:7e:00.0",
            "fault": raw_fault,
        });
        let req = Request {
            jsonrpc: "2.0".into(),
            id: 1,
            method: "sim-inject".into(),
            params: raw_params.clone(),
        };
        let Command::SimInject(parsed) = Command::decode(req).expect("decode sim-inject") else {
            panic!("expected SimInject command");
        };
        assert_eq!(parsed.device.as_str(), "0000:7e:00.0");
        assert_eq!(&parsed.fault, expected);
        let shape = serde_json::to_value(&parsed).expect("serialize InjectParams");
        assert!(
            known_keys(&raw_params, &shape),
            "known_keys rejected valid payload: raw={raw_params} shape={shape}"
        );
        let roundtrip: InjectParams =
            serde_json::from_value(shape).expect("roundtrip InjectParams");
        assert_eq!(&roundtrip.fault, expected);
    }

    #[test]
    fn amd_sim_faults_match_known_keys_and_deny_unknown_fields() {
        assert_sim_inject_wire(
            json!({"kind": "amd_tuning_fault"}),
            &SimFault::AmdTuningFault {
                read: None,
                write: None,
            },
        );
        assert_sim_inject_wire(
            json!({"kind": "amd_tuning_fault", "read": "unsupported"}),
            &SimFault::AmdTuningFault {
                read: Some(ErrorKind::Unsupported),
                write: None,
            },
        );
        assert_sim_inject_wire(
            json!({"kind": "amd_tuning_fault", "read": null, "write": "permission"}),
            &SimFault::AmdTuningFault {
                read: None,
                write: Some(ErrorKind::Permission),
            },
        );
        let caps = AmdTuningCaps {
            core_min_mhz: Some(AmdRange {
                min: 300,
                max: 2000,
                step: Some(50),
                step_origin: Some(300),
            }),
            core_max_mhz: Some(AmdRange {
                min: 500,
                max: 2200,
                step: None,
                step_origin: None,
            }),
            voltage_offset_mv: None,
            fan_temperature_c: Some(AmdRange {
                min: 20,
                max: 100,
                step: Some(1),
                step_origin: Some(20),
            }),
            fan_duty_percent: Some(AmdRange {
                min: 0,
                max: 100,
                step: Some(1),
                step_origin: Some(0),
            }),
        };
        assert_sim_inject_wire(
            json!({"kind": "amd_tuning_caps", "capabilities": caps}),
            &SimFault::AmdTuningCaps { capabilities: caps },
        );
        for (wire, scenario) in [
            ("overdrive_clamp", AmdSimScenario::OverdriveClamp),
            ("read_unsupported", AmdSimScenario::ReadUnsupported),
            ("write_unsupported", AmdSimScenario::WriteUnsupported),
            ("device_loss", AmdSimScenario::DeviceLoss),
            ("generation_change", AmdSimScenario::GenerationChange),
            ("reset", AmdSimScenario::Reset),
        ] {
            assert_sim_inject_wire(
                json!({"kind": "amd_scenario", "scenario": wire}),
                &SimFault::AmdScenario { scenario },
            );
        }

        for invalid in [
            json!({"device": "0000:7e:00.0", "fault": {"kind": "amd_tuning_fault", "extra": 1}}),
            json!({"device": "0000:7e:00.0", "fault": {"kind": "amd_scenario", "scenario": "unknown"}}),
            json!({"device": "0000:7e:00.0", "fault": {"kind": "amd_scenario", "scenario": "reset", "extra": true}}),
            json!({"device": "0000:7e:00.0", "fault": {"kind": "amd_tuning_caps", "capabilities": {"unknown": null}}}),
        ] {
            let req = Request {
                jsonrpc: "2.0".into(),
                id: 2,
                method: "sim-inject".into(),
                params: invalid,
            };
            assert!(Command::decode(req).is_err());
        }
    }
}
