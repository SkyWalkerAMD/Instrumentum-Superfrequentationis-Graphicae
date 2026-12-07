use isg_nvml_hal::observed::{self, Controls, EditorAction, EditorDriver};
use isg_nvml_hal::{apply_transaction, write_evidence, GpuBackend, TransactionCache};
use isg_protocol::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const VECTORS: &str = include_str!("../../../docs/discovery/deep/vectors/apply.json");
fn number(x: f64) -> Value {
    if x.fract() == 0.0 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

#[derive(Deserialize)]
struct EditorInput {
    initial: Controls,
    draft: Controls,
    defaults: Option<Controls>,
    event: String,
    force: bool,
    driver: EditorReplies,
}
#[derive(Deserialize)]
struct EditorReplies {
    power_ok: bool,
    power_readback_pct: Option<i32>,
    thermal_ok: bool,
    thermal_readback: Option<(i32, bool)>,
}
struct EditorIo {
    responses: EditorReplies,
    trace: Vec<Value>,
}
impl EditorDriver for EditorIo {
    fn set_power(&mut self, pct: i32) -> bool {
        self.trace.push(json!(["write_power", pct]));
        self.responses.power_ok
    }
    fn power(&mut self) -> Option<i32> {
        let got = self.responses.power_readback_pct;
        self.trace
            .push(json!(["read_power", got.unwrap_or_default()]));
        got
    }
    fn set_thermal(&mut self, c: i32, priority: bool) -> bool {
        self.trace.push(json!(["write_thermal", c, priority]));
        self.responses.thermal_ok
    }
    fn thermal(&mut self) -> Option<(i32, bool)> {
        let v = self.responses.thermal_readback;
        let (c, p) = v.unwrap_or_default();
        self.trace.push(json!(["read_thermal", c, p]));
        v
    }
}
fn editor_case(input: Value) -> Value {
    let ix: EditorInput = serde_json::from_value(input).unwrap();
    let mut io = EditorIo {
        responses: ix.driver,
        trace: vec![],
    };
    let action = match ix.event.as_str() {
        "apply" => EditorAction::Apply(ix.draft),
        "reset" => EditorAction::Reset {
            cached_defaults: ix.defaults.unwrap(),
        },
        event => panic!("unknown editor event {event}"),
    };
    let snapshot = observed::submit(&mut io, ix.initial, action, ix.force);
    // Each control can have one original write. A compensation for a touched control
    // is an additional write to that control, independently visible to this observer.
    let mut writes = BTreeMap::<&str, usize>::new();
    for call in &io.trace {
        let name = call[0].as_str().unwrap();
        if name.starts_with("write_") {
            *writes.entry(name).or_default() += 1;
        }
    }
    let compensation: usize = writes.values().map(|n| n.saturating_sub(1)).sum();
    json!({"trace":io.trace,"snapshot":snapshot,"compensation_writes":compensation})
}

#[derive(Clone, Deserialize)]
struct FieldInput {
    field: String,
    before: f64,
    request: f64,
    tolerance: f64,
    restorable: bool,
}
#[derive(Deserialize)]
struct TransactionInput {
    tx_id: String,
    fields: Vec<FieldInput>,
    forward: BTreeMap<String, Value>,
    restore: BTreeMap<String, Value>,
    replays: usize,
}
// The fixture's nominal board power is 100 W. Convert its percentage controls to
// the public mW setting before calling the real transaction path.
fn setting(name: &str, v: f64) -> Setting {
    match name {
        "power_pct" => Setting::PowerLimit {
            mw: (v * 1000.0).round() as u32,
        },
        "temp_c" => Setting::TemperatureLimit { c: v as i32 },
        "core_offset_mhz" | "memory_offset_mhz" => Setting::ClockOffset {
            domain: if name == "core_offset_mhz" {
                ClockDomain::Graphics
            } else {
                ClockDomain::Memory
            },
            pstate: 0,
            mhz: v as i32,
        },
        _ => panic!("unknown field {name}"),
    }
}
fn field_name(f: &Field) -> &'static str {
    match f {
        Field::PowerLimit => "power_pct",
        Field::TemperatureLimit => "temp_c",
        Field::ClockOffset {
            domain: ClockDomain::Graphics,
            ..
        } => "core_offset_mhz",
        Field::ClockOffset {
            domain: ClockDomain::Memory,
            ..
        } => "memory_offset_mhz",
        _ => panic!("unexpected field {f:?}"),
    }
}
fn measurement(setting: &Setting) -> f64 {
    match setting {
        Setting::PowerLimit { mw } => f64::from(*mw) / 1000.0,
        Setting::ClockOffset { mhz, .. } => f64::from(*mhz),
        Setting::TemperatureLimit { c } => f64::from(*c),
        _ => unreachable!(),
    }
}
#[derive(Clone, Copy)]
enum Phase {
    Baseline,
    AfterSet,
    Reread,
    Ownership,
    AfterRestore,
}
struct ScriptedDevice {
    enforced: Option<u32>,
    caps: DeviceCaps,
    input: TransactionInput,
    phases: BTreeMap<Field, Phase>,
    values: BTreeMap<Field, f64>,
    trace: Vec<Value>,
    cache: TransactionCache,
}
impl ScriptedDevice {
    fn new(input: TransactionInput) -> Self {
        let mut caps = DeviceCaps {
            identity: DeviceIdentity {
                bdf: "0000:21:00.0".parse().unwrap(),
                uuid: "fixture-uuid".into(),
                name: "fixture".into(),
                generation: 1,
            },
            driver: "fixture".into(),
            offsets: vec![],
            power: None,
            locked_clocks: None,
            fans: vec![],
            temperature_limit_c: None,
            locked_clock_step_mhz: None,
            locked_clock_readback: false,
            capabilities: BTreeMap::new(),
        };
        let mut values = BTreeMap::new();
        for f in &input.fields {
            let requested = setting(&f.field, f.request);
            values.insert(requested.field(), f.before);
            // A read-only baseline outside the admissible write range cannot be restored.
            let (lo, hi) = if f.restorable {
                (-10000.0, 10000.0)
            } else {
                (f.request, f.request)
            };
            match requested {
                Setting::PowerLimit { .. } => {
                    caps.power = Some(PowerCaps {
                        min_mw: (lo.max(0.0) * 1000.0) as u32,
                        max_mw: (hi * 1000.0) as u32,
                        default_mw: 100000,
                        step_mw: Some((f.tolerance * 2000.0) as u32),
                    })
                }
                Setting::TemperatureLimit { .. } => {
                    caps.temperature_limit_c = Some([lo as i32, hi as i32])
                }
                Setting::ClockOffset { domain, .. } => caps.offsets.push(OffsetCaps {
                    domain,
                    pstate: 0,
                    api: OffsetApi::ClockOffsets,
                    min_mhz: lo as i32,
                    max_mhz: hi as i32,
                    current_mhz: f.before as i32,
                    step_mhz: Some((f.tolerance * 2.0) as u32),
                    write_support: WriteSupport::Untested,
                }),
                _ => unreachable!(),
            }
        }
        Self {
            caps,
            input,
            enforced: None,
            values,
            phases: BTreeMap::new(),
            trace: vec![],
            cache: Default::default(),
        }
    }
}
impl GpuBackend for ScriptedDevice {
    fn enforced_power_limit(&mut self, _: &PciBdf) -> IsgResult<Option<u32>> {
        Ok(self.enforced)
    }
    fn devices(&mut self) -> IsgResult<Vec<DeviceCaps>> {
        Ok(vec![self.caps.clone()])
    }
    fn transaction_cache(&mut self) -> Option<&mut TransactionCache> {
        Some(&mut self.cache)
    }
    fn readings(&mut self, _: &PciBdf, _: u64, _: u64) -> IsgResult<Vec<Reading>> {
        unreachable!()
    }
    fn write(&mut self, _: &PciBdf, to: &Setting) -> IsgResult<()> {
        let field = to.field();
        let name = field_name(&field);
        let restoring = matches!(self.phases.get(&field), Some(Phase::Ownership));
        let (op, rule, next) = if restoring {
            ("restore", self.input.restore.get(name), Phase::AfterRestore)
        } else {
            ("set", self.input.forward.get(name), Phase::AfterSet)
        };
        let ack = rule
            .and_then(|v| v.get("ack"))
            .and_then(Value::as_str)
            .unwrap_or("ok");
        let value = measurement(to);
        self.trace.push(json!([op, name, number(value), ack]));
        self.phases.insert(field.clone(), next);
        match ack {
            "ok" => {
                self.values.insert(field, value);
                Ok(())
            }
            "rejected" => Err(IsgError::new(ErrorKind::Permission, "scripted refusal")),
            "unknown" => Err(IsgError::new(ErrorKind::Timeout, "ack lost")),
            _ => panic!("unexpected ack {ack}"),
        }
    }
    fn read(&mut self, _: &PciBdf, field: &Field) -> IsgResult<Setting> {
        let name = field_name(field);
        let phase = self.phases.get(field).copied().unwrap_or(Phase::Baseline);
        let (op, rule, member) = match phase {
            Phase::Baseline => return Ok(setting(name, self.values[field])),
            Phase::AfterSet => ("read", self.input.forward.get(name), "read"),
            Phase::Reread => ("reread", self.input.forward.get(name), "reread"),
            Phase::Ownership => ("own", self.input.restore.get(name), "current"),
            Phase::AfterRestore => ("verify", self.input.restore.get(name), "read"),
        };
        let value = rule
            .and_then(|r| r.get(member))
            .map_or(Some(self.values[field]), Value::as_f64);
        self.trace.push(json!([op, name, value.map(number)]));
        self.phases.insert(
            field.clone(),
            if matches!(phase, Phase::AfterSet) && value.is_none() {
                Phase::Reread
            } else {
                Phase::Ownership
            },
        );
        let v = value.ok_or_else(|| IsgError::new(ErrorKind::Readback, "no policy read"))?;
        self.values.insert(field.clone(), v);
        Ok(setting(name, v))
    }
}
fn outcome(r: ApplyOutcome) -> &'static str {
    match r {
        ApplyOutcome::Applied => "applied",
        ApplyOutcome::Restored => "reverted",
        ApplyOutcome::Partial => "partial",
        ApplyOutcome::Unknown => "unknown",
        ApplyOutcome::Rejected => "preflight_failed",
    }
}
fn transaction_case(input: Value) -> Value {
    let ix: TransactionInput = serde_json::from_value(input).unwrap();
    let params = ApplyParams {
        device: "0000:21:00.0".parse().unwrap(),
        transaction: ix.tx_id.clone(),
        timeout_s: 30,
        settings: ix
            .fields
            .iter()
            .map(|f| setting(&f.field, f.request))
            .collect(),
    };
    let replays = ix.replays;
    let mut gpu = ScriptedDevice::new(ix);
    let r = apply_transaction(&mut gpu, &params).unwrap();
    let mut replies = vec![outcome(r.outcome)];
    for _ in 0..replays {
        replies.push(outcome(
            apply_transaction(&mut gpu, &params).unwrap().outcome,
        ));
    }
    let mut unattempted = vec![];
    let mut issues = vec![];
    let mut last = BTreeMap::new();
    for s in &r.steps {
        let name = field_name(&s.requested.field());
        if !s.attempted {
            unattempted.push(name);
        }
        if let Some(code) = s
            .detail
            .split(" | ")
            .next()
            .and_then(|p| p.split_once(':'))
            .map(|(code, _)| code)
        {
            issues.push(json!([name, code]));
        }
        last.insert(name, s.readback.as_ref().map(|v| number(measurement(v))));
    }
    for s in r.steps.iter().rev() {
        let name = field_name(&s.requested.field());
        for item in s.detail.split(" | ").skip(1) {
            if item.starts_with("forward_readback=") {
                continue;
            }
            if let Some((code, _)) = item.split_once(':') {
                issues.push(json!([name, code]));
            }
        }
    }
    json!({"status":outcome(r.outcome),"trace":gpu.trace,"unattempted":unattempted,"restored_count":r.restored,
        "restore_required":r.required,"issues":issues,"last_read":last,"replies":replies})
}
fn replay(id: &str) {
    let suite: Value = serde_json::from_str(VECTORS).unwrap();
    let cases = suite["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 14);
    let case = cases.iter().find(|c| c["id"] == id).unwrap();
    let input = case["input"].clone();
    let actual = match case["operation"].as_str().unwrap() {
        "link" => {
            let from = serde_json::from_value(input["from_range"].clone()).unwrap();
            let to = serde_json::from_value(input["to_range"].clone()).unwrap();
            let values: Vec<i32> = serde_json::from_value(input["values"].clone()).unwrap();
            json!({"mapped":values.into_iter().map(|v|observed::linked_value(from,to,v)).collect::<Vec<_>>()})
        }
        "observed_apply" => editor_case(input),
        "transaction" => transaction_case(input),
        other => panic!("unsupported apply vector operation {other}"),
    };
    assert_eq!(actual, case["expected"], "{id}");
}
macro_rules! vectors {
    ($($name:ident = $id:literal),+ $(,)?) => { $(#[test] fn $name() { replay($id); })+ };
}
vectors! {
    link_forward = "apply-link-forward", link_reverse = "apply-link-reverse",
    observed_partial = "apply-observed-partial", observed_read_failed = "apply-observed-read-failed",
    observed_priority_only = "apply-observed-priority-only", observed_no_change = "apply-observed-no-change",
    observed_reset = "apply-observed-reset", quantized_readback = "apply-quantized-readback",
    reject_and_recover = "apply-reject-and-recover", ownership_conflict = "apply-ownership-conflict",
    partial_reverse_order = "apply-partial-reverse-order", out_of_tolerance = "apply-out-of-tolerance",
    unknown_after_reread = "apply-unknown-after-reread", preflight_no_write = "apply-preflight-no-write",
}

#[test]
fn compensation_preserves_a_new_tighter_power_constraint() {
    let data = json!({"tx_id":"new-constraint","fields":[
        {"field":"power_pct","before":100,"request":90,"tolerance":0,"restorable":true},
        {"field":"temp_c","before":65,"request":75,"tolerance":0,"restorable":true}],
        "forward":{"temp_c":{"ack":"rejected","read":65}},"restore":{},"replays":0});
    let mut gpu = ScriptedDevice::new(serde_json::from_value(data).unwrap());
    gpu.enforced = Some(80000);
    let p = ApplyParams {
        device: gpu.caps.identity.bdf.clone(),
        transaction: gpu.input.tx_id.clone(),
        timeout_s: 30,
        settings: gpu
            .input
            .fields
            .iter()
            .map(|f| setting(&f.field, f.request))
            .collect(),
    };
    let result = apply_transaction(&mut gpu, &p).unwrap();
    assert_eq!(result.outcome, ApplyOutcome::Partial);
    assert_eq!((result.restored, result.required), (0, 1));
    assert_eq!(gpu.values[&Field::PowerLimit], 90.0);
    assert!(gpu.trace.iter().all(|v| v[0] != "restore"));
    let t = gpu.trace.len();
    assert_eq!(apply_transaction(&mut gpu, &p).unwrap(), result);
    let mut changed = p;
    changed.settings[0] = Setting::PowerLimit { mw: 99000 };
    assert_eq!(
        apply_transaction(&mut gpu, &changed).unwrap_err().kind,
        ErrorKind::Conflict
    );
    assert_eq!(gpu.trace.len(), t);
}

#[test]
fn acknowledged_setter_and_failed_reads_have_independent_evidence() {
    let data = json!({"tx_id":"ack-before-read-error","fields":[
        {"field":"temp_c","before":65,"request":75,"tolerance":0,"restorable":true}],
        "forward":{"temp_c":{"ack":"ok","read":null,"reread":null}},"restore":{},"replays":0});
    let mut gpu = ScriptedDevice::new(serde_json::from_value(data).unwrap());
    let caps = gpu.caps.clone();
    let (error, actual, verified) = write_evidence(
        &mut gpu,
        &caps.identity.bdf,
        &caps,
        &Setting::TemperatureLimit { c: 75 },
    );
    assert!(error.is_none());
    assert_eq!(actual.unwrap_err().kind, ErrorKind::Readback);
    assert!(!verified);
    assert_eq!(gpu.trace.iter().filter(|v| v[0] == "set").count(), 1);
}
