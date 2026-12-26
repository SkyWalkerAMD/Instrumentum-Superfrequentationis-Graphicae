use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{Args, Subcommand};
use isg_protocol::v04::{
    self, AmdFanAnchor, AmdTuningRead, AmdTuningState, AmdTuningWrite, GpuBinding, GpuObservation,
    GpuObservations, GpuVendor, StressWorkload, VfAdjustment, VfDomain, VfRead, VfResult, VfTable,
    VfWrite, MAX_EXPECTED_WORK, MAX_STRESS_TIMEOUT_MS, MAX_VF_POINTS,
};
use isg_protocol::PciBdf;
use serde::{Deserialize, Serialize};

#[derive(Subcommand)]
pub enum Telemetry {
    /// Read per-device measurements, units, source and freshness.
    Gpu {
        /// Limit observations to one full PCI address.
        #[arg(long, value_name = "BDF")]
        device: Option<PciBdf>,
    },
    /// List visible GPUs, bindings and providers without sampling sensors.
    Inventory {
        /// Limit inventory to one full PCI address.
        #[arg(long, value_name = "BDF")]
        device: Option<PciBdf>,
    },
}

#[derive(Subcommand)]
pub enum Stress {
    /// Start a GPU workload and return its run ID.
    Start {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long, value_parser = workload_parser())]
        workload: StressWorkload,
        /// Minimum number of independently verified u32 results required to pass.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=MAX_EXPECTED_WORK))]
        expected_min_work: u64,
        /// Run deadline in milliseconds.
        #[arg(long, value_name = "M", value_parser = clap::value_parser!(u64).range(1..=MAX_STRESS_TIMEOUT_MS))]
        timeout_ms: u64,
        /// Seed used to generate the workload's input data.
        #[arg(long, value_name = "N", default_value_t = 1)]
        seed: u32,
    },
    /// Read progress and the terminal result of a specific run.
    Status {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long, value_name = "ID", value_parser = clap::value_parser!(u64).range(1..))]
        run_id: u64,
        /// Saved GpuBinding or StressStatus JSON as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        binding: Option<String>,
    },
    /// Request cancellation of a specific run.
    Cancel {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long, value_name = "ID", value_parser = clap::value_parser!(u64).range(1..))]
        run_id: u64,
        /// Saved GpuBinding or StressStatus JSON as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        binding: Option<String>,
    },
}

#[derive(Args)]
pub struct VfReadArgs {
    /// Target NVIDIA GPU full PCI address.
    #[arg(long, value_name = "BDF")]
    pub device: PciBdf,
    /// Clock domain to read.
    #[arg(long, default_value = "graphics", value_parser = vf_domain_parser())]
    pub domain: VfDomain,
    /// V/F table to read.
    #[arg(long, default_value = "current", value_parser = vf_table_parser())]
    pub table: VfTable,
    /// Saved GpuBinding, GpuObservation(s), or VfResult JSON as inline JSON, a file, @FILE, or - for stdin.
    #[arg(long, value_name = "INPUT")]
    pub binding: Option<String>,
}

#[derive(Args)]
pub struct VfWriteArgs {
    /// Target NVIDIA GPU full PCI address.
    #[arg(long, value_name = "BDF")]
    pub device: PciBdf,
    /// Clock domain to write.
    #[arg(long, default_value = "graphics", value_parser = vf_domain_parser())]
    pub domain: VfDomain,
    /// Per-point V/F offset as INDEX=OFFSET_MHZ (index 0..=255, signed MHz). Repeat for multiple points.
    #[arg(
        long = "point",
        value_name = "INDEX=OFFSET_MHZ",
        value_parser = vf_point_parser,
        allow_hyphen_values = true,
        required_unless_present = "points",
        conflicts_with = "points"
    )]
    pub point: Vec<VfAdjustment>,
    /// Array of VfAdjustment objects as inline JSON, a file, @FILE, or - for stdin.
    #[arg(
        long = "points",
        value_name = "INPUT",
        required_unless_present = "point",
        conflicts_with = "point"
    )]
    pub points: Option<String>,
    /// Saved GpuBinding, GpuObservation(s), or VfResult JSON as inline JSON, a file, @FILE, or - for stdin.
    #[arg(long, value_name = "INPUT")]
    pub binding: Option<String>,
}

#[derive(Subcommand)]
pub enum AmdTuning {
    /// Read current AMD OverDrive capabilities and tuning state.
    Read {
        /// Target AMD GPU full PCI address.
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        /// Saved GpuBinding, GpuObservation(s), or AmdTuningState JSON as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        binding: Option<String>,
    },
    /// Write complete AMD OverDrive tuning settings (simulator only).
    Write(AmdTuningWriteArgs),
}

#[derive(Args)]
pub struct AmdTuningWriteArgs {
    /// Target AMD GPU full PCI address.
    #[arg(long, value_name = "BDF")]
    pub device: PciBdf,
    /// Base AmdTuning or AmdTuningState JSON as inline JSON, a file, @FILE, or - for stdin.
    #[arg(long, value_name = "INPUT")]
    pub tuning: Option<String>,
    /// Minimum core clock in MHz.
    #[arg(long, value_name = "U32", required_unless_present = "tuning")]
    pub core_min_mhz: Option<u32>,
    /// Maximum core clock in MHz.
    #[arg(long, value_name = "U32", required_unless_present = "tuning")]
    pub core_max_mhz: Option<u32>,
    /// Signed core voltage offset in mV.
    #[arg(
        long,
        value_name = "I32",
        allow_negative_numbers = true,
        required_unless_present = "tuning"
    )]
    pub voltage_offset_mv: Option<i32>,
    /// Fan curve anchor as TEMP_C=DUTY_PERCENT. Repeat exactly 5 times in curve order.
    #[arg(
        long = "fan-point",
        value_name = "TEMP_C=DUTY_PERCENT",
        value_parser = amd_fan_point_parser,
        allow_hyphen_values = true,
        required_unless_present = "tuning"
    )]
    pub fan_point: Vec<AmdFanAnchor>,
    /// Ask the simulator to clamp the ordered candidate to device-reported limits.
    #[arg(long)]
    pub clamp: bool,
    /// Saved GpuBinding, GpuObservation(s), or AmdTuningState JSON as inline JSON, a file, @FILE, or - for stdin.
    #[arg(long, value_name = "INPUT")]
    pub binding: Option<String>,
}

pub enum Command {
    Inventory {
        device: Option<PciBdf>,
    },
    Observations {
        device: Option<PciBdf>,
    },
    Start {
        device: PciBdf,
        workload: StressWorkload,
        expected_min_work: u64,
        timeout_ms: u64,
        seed: u32,
    },
    Status {
        device: PciBdf,
        run_id: u64,
        binding: Option<String>,
    },
    Cancel {
        device: PciBdf,
        run_id: u64,
        binding: Option<String>,
    },
    VfRead {
        device: PciBdf,
        domain: VfDomain,
        table: VfTable,
        binding: Option<GpuBinding>,
    },
    VfWrite {
        device: PciBdf,
        domain: VfDomain,
        points: Vec<VfAdjustment>,
        binding: Option<GpuBinding>,
    },
    AmdTuningRead {
        device: PciBdf,
        binding: Option<GpuBinding>,
    },
    AmdTuningWrite {
        device: PciBdf,
        tuning: v04::AmdTuning,
        clamp: bool,
        binding: Option<GpuBinding>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum VfBindingInput {
    Binding(GpuBinding),
    Observation(Box<GpuObservation>),
    Observations(Box<GpuObservations>),
    VfResult(Box<VfResult>),
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum AmdBindingInput {
    Binding(GpuBinding),
    Observation(Box<GpuObservation>),
    Observations(Box<GpuObservations>),
    AmdTuningState(Box<AmdTuningState>),
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum AmdTuningInput {
    Tuning(v04::AmdTuning),
    State(Box<AmdTuningState>),
}

fn vendor_name(vendor: GpuVendor) -> &'static str {
    match vendor {
        GpuVendor::Nvidia => "nvidia",
        GpuVendor::Amd => "amd",
    }
}

fn select_from_observations(
    observations: GpuObservations,
    device: &PciBdf,
    require_sim: bool,
) -> Result<GpuBinding, String> {
    observations.validate().map_err(|e| e.to_string())?;
    if require_sim && !observations.simulated {
        return Err("saved GPU inventory/observations are from hardware, not the simulator".into());
    }
    observations
        .devices
        .into_iter()
        .find(|gpu| &gpu.binding.bdf == device)
        .map(|gpu| gpu.binding)
        .ok_or_else(|| format!("saved binding document does not contain GPU {device}"))
}

fn check_binding(
    binding: GpuBinding,
    device: &PciBdf,
    expected_vendor: GpuVendor,
) -> Result<GpuBinding, String> {
    binding.validate().map_err(|e| e.to_string())?;
    if &binding.bdf != device {
        return Err(format!("binding is for GPU {}, not {device}", binding.bdf));
    }
    if binding.vendor != expected_vendor {
        return Err(format!(
            "binding vendor is {}, expected {}",
            vendor_name(binding.vendor),
            vendor_name(expected_vendor)
        ));
    }
    Ok(binding)
}

fn parse_vf_binding(
    source: &str,
    device: &PciBdf,
    require_sim: bool,
) -> Result<GpuBinding, String> {
    let input: VfBindingInput = crate::input::document(source, "binding")?;
    let binding = match input {
        VfBindingInput::Binding(binding) => binding,
        VfBindingInput::Observation(observation) => {
            observation.validate().map_err(|e| e.to_string())?;
            observation.binding
        }
        VfBindingInput::Observations(observations) => {
            select_from_observations(*observations, device, require_sim)?
        }
        VfBindingInput::VfResult(result) => {
            if require_sim && !result.simulated {
                return Err("saved V/F result is from hardware, not the simulator".into());
            }
            result.binding
        }
    };
    check_binding(binding, device, GpuVendor::Nvidia)
}

fn parse_amd_binding(
    source: &str,
    device: &PciBdf,
    require_sim: bool,
) -> Result<GpuBinding, String> {
    let input: AmdBindingInput = crate::input::document(source, "binding")?;
    let binding = match input {
        AmdBindingInput::Binding(binding) => binding,
        AmdBindingInput::Observation(observation) => {
            observation.validate().map_err(|e| e.to_string())?;
            observation.binding
        }
        AmdBindingInput::Observations(observations) => {
            select_from_observations(*observations, device, require_sim)?
        }
        AmdBindingInput::AmdTuningState(state) => {
            if require_sim && !state.simulated {
                return Err("saved AMD tuning state is from hardware, not the simulator".into());
            }
            state.binding
        }
    };
    check_binding(binding, device, GpuVendor::Amd)
}

fn parse_amd_tuning(
    source: &str,
    device: &PciBdf,
    require_sim: bool,
) -> Result<v04::AmdTuning, String> {
    let input: AmdTuningInput = crate::input::document(source, "tuning")?;
    match input {
        AmdTuningInput::Tuning(tuning) => Ok(tuning),
        AmdTuningInput::State(state) => {
            if require_sim && !state.simulated {
                return Err("tuning state is from hardware, not the simulator".into());
            }
            check_binding(state.binding, device, GpuVendor::Amd)?;
            Ok(state.tuning)
        }
    }
}

fn validate_vf_points(points: &[VfAdjustment]) -> Result<(), String> {
    if !(1..=MAX_VF_POINTS).contains(&points.len()) {
        return Err("expected 1 to 256 V/F adjustments".into());
    }
    let mut seen = [false; MAX_VF_POINTS];
    for point in points {
        let used = seen
            .get_mut(usize::from(point.index))
            .ok_or_else(|| "V/F point index exceeds 255".to_string())?;
        if *used {
            return Err(format!("duplicate V/F point index {}", point.index));
        }
        *used = true;
    }
    Ok(())
}

impl Telemetry {
    pub fn prepare(self) -> Result<Command, String> {
        Ok(match self {
            Self::Gpu { device } => Command::Observations { device },
            Self::Inventory { device } => Command::Inventory { device },
        })
    }
}

impl Stress {
    pub fn prepare(self) -> Result<Command, String> {
        Ok(match self {
            Self::Start {
                device,
                workload,
                expected_min_work,
                timeout_ms,
                seed,
            } => Command::Start {
                device,
                workload,
                expected_min_work,
                timeout_ms,
                seed,
            },
            Self::Status {
                device,
                run_id,
                binding,
            } => Command::Status {
                device,
                run_id,
                binding,
            },
            Self::Cancel {
                device,
                run_id,
                binding,
            } => Command::Cancel {
                device,
                run_id,
                binding,
            },
        })
    }
}

impl VfReadArgs {
    pub fn prepare(self, require_sim: bool) -> Result<Command, String> {
        let binding = match self.binding {
            Some(source) => {
                let parsed = parse_vf_binding(&source, &self.device, require_sim)?;
                VfRead {
                    binding: parsed.clone(),
                    domain: self.domain,
                    table: self.table,
                    require_sim,
                }
                .validate()
                .map_err(|e| e.to_string())?;
                Some(parsed)
            }
            None => None,
        };
        Ok(Command::VfRead {
            device: self.device,
            domain: self.domain,
            table: self.table,
            binding,
        })
    }
}

impl VfWriteArgs {
    pub fn prepare(self, require_sim: bool) -> Result<Command, String> {
        if self.binding.as_deref() == Some("-") && self.points.as_deref() == Some("-") {
            return Err("cannot read both --binding and --points from stdin (-)".into());
        }
        let binding = match self.binding {
            Some(source) => Some(parse_vf_binding(&source, &self.device, require_sim)?),
            None => None,
        };
        let points = match self.points {
            Some(source) => crate::input::document::<Vec<VfAdjustment>>(&source, "V/F points")?,
            None => self.point,
        };
        validate_vf_points(&points)?;
        if let Some(binding) = &binding {
            VfWrite {
                binding: binding.clone(),
                domain: self.domain,
                points: points.clone(),
                require_sim,
            }
            .validate()
            .map_err(|e| e.to_string())?;
        }
        Ok(Command::VfWrite {
            device: self.device,
            domain: self.domain,
            points,
            binding,
        })
    }
}

impl AmdTuning {
    pub fn prepare(self, require_sim: bool) -> Result<Command, String> {
        match self {
            Self::Read { device, binding } => {
                let binding = match binding {
                    Some(source) => {
                        let parsed = parse_amd_binding(&source, &device, require_sim)?;
                        AmdTuningRead {
                            binding: parsed.clone(),
                            require_sim,
                        }
                        .validate()
                        .map_err(|e| e.to_string())?;
                        Some(parsed)
                    }
                    None => None,
                };
                Ok(Command::AmdTuningRead { device, binding })
            }
            Self::Write(args) => args.prepare(require_sim),
        }
    }
}

impl AmdTuningWriteArgs {
    pub fn prepare(self, require_sim: bool) -> Result<Command, String> {
        if self.binding.as_deref() == Some("-") && self.tuning.as_deref() == Some("-") {
            return Err("cannot read both --binding and --tuning from stdin (-)".into());
        }
        let binding = match self.binding {
            Some(source) => Some(parse_amd_binding(&source, &self.device, require_sim)?),
            None => None,
        };
        let tuning = match self.tuning {
            Some(source) => {
                let mut base = parse_amd_tuning(&source, &self.device, require_sim)?;
                if let Some(min) = self.core_min_mhz {
                    base.core_min_mhz = min;
                }
                if let Some(max) = self.core_max_mhz {
                    base.core_max_mhz = max;
                }
                if let Some(offset) = self.voltage_offset_mv {
                    base.voltage_offset_mv = offset;
                }
                if !self.fan_point.is_empty() {
                    let count = self.fan_point.len();
                    base.fan_curve = self.fan_point.try_into().map_err(|_| {
                        format!("expected exactly 5 --fan-point entries to replace fan_curve, got {count}")
                    })?;
                }
                base
            }
            None => {
                let count = self.fan_point.len();
                let fan_curve: [AmdFanAnchor; 5] = self
                    .fan_point
                    .try_into()
                    .map_err(|_| format!("expected exactly 5 --fan-point entries, got {count}"))?;
                v04::AmdTuning {
                    core_min_mhz: self.core_min_mhz.ok_or("missing --core-min-mhz")?,
                    core_max_mhz: self.core_max_mhz.ok_or("missing --core-max-mhz")?,
                    voltage_offset_mv: self
                        .voltage_offset_mv
                        .ok_or("missing --voltage-offset-mv")?,
                    fan_curve,
                }
            }
        };
        if self.clamp {
            tuning.validate_order().map_err(|e| e.to_string())?;
        } else {
            tuning.validate().map_err(|e| e.to_string())?;
        }
        if let Some(binding) = &binding {
            AmdTuningWrite {
                binding: binding.clone(),
                require_sim,
                tuning: tuning.clone(),
                clamp: self.clamp,
            }
            .validate()
            .map_err(|e| e.to_string())?;
        }
        Ok(Command::AmdTuningWrite {
            device: self.device,
            tuning,
            clamp: self.clamp,
            binding,
        })
    }
}

fn workload_parser() -> impl TypedValueParser<Value = StressWorkload> {
    PossibleValuesParser::new(["vram", "interconnect"])
        .try_map(|name| serde_json::from_value(serde_json::Value::String(name)))
}

fn vf_domain_parser() -> impl TypedValueParser<Value = VfDomain> {
    PossibleValuesParser::new(["graphics", "memory", "crossbar", "system", "video"])
        .try_map(|name| serde_json::from_value(serde_json::Value::String(name)))
}

fn vf_table_parser() -> impl TypedValueParser<Value = VfTable> {
    PossibleValuesParser::new(["current", "base"])
        .try_map(|name| serde_json::from_value(serde_json::Value::String(name)))
}

fn vf_point_parser(s: &str) -> Result<VfAdjustment, String> {
    let (index_str, offset_str) = s
        .split_once('=')
        .ok_or_else(|| "expected INDEX=OFFSET_MHZ".to_string())?;
    let index: u16 = index_str
        .parse()
        .map_err(|_| "V/F point index must be an integer from 0 through 255".to_string())?;
    if usize::from(index) >= MAX_VF_POINTS {
        return Err("V/F point index must be an integer from 0 through 255".into());
    }
    let offset_mhz: i32 = offset_str
        .parse()
        .map_err(|_| "V/F point offset must be a signed integer in MHz".to_string())?;
    Ok(VfAdjustment { index, offset_mhz })
}

fn amd_fan_point_parser(s: &str) -> Result<AmdFanAnchor, String> {
    let (temp_str, duty_str) = s
        .split_once('=')
        .ok_or_else(|| "expected TEMP_C=DUTY_PERCENT".to_string())?;
    let temperature_c: i32 = temp_str
        .parse()
        .map_err(|_| "fan point temperature must be a signed integer in C".to_string())?;
    let duty_percent: u8 = duty_str
        .parse()
        .map_err(|_| "fan point duty must be an integer from 0 through 255".to_string())?;
    Ok(AmdFanAnchor {
        temperature_c,
        duty_percent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Cli, Task};
    use clap::{CommandFactory, Parser};
    use isg_protocol::AcceptanceMode;
    use serde_json::json;

    const BDF: &str = "0000:01:00.0";
    const AMD_BDF: &str = "0000:7e:00.0";

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("isgctl").chain(args.iter().copied()))
    }

    fn nv_binding_json(bdf: &str) -> String {
        json!({
            "bdf": bdf,
            "uuid": "GPU-test-nv",
            "generation": 9_007_199_254_740_993_u64,
            "vendor": "nvidia"
        })
        .to_string()
    }

    fn amd_binding_json(bdf: &str) -> String {
        json!({
            "bdf": bdf,
            "uuid": "SIM-AMD-7E00",
            "generation": 9_007_199_254_740_995_u64,
            "vendor": "amd"
        })
        .to_string()
    }

    fn sample_tuning_json() -> String {
        json!({
            "core_min_mhz": 500,
            "core_max_mhz": 2400,
            "voltage_offset_mv": -15,
            "fan_curve": [
                {"temperature_c": 35, "duty_percent": 0},
                {"temperature_c": 50, "duty_percent": 25},
                {"temperature_c": 65, "duty_percent": 50},
                {"temperature_c": 80, "duty_percent": 75},
                {"temperature_c": 95, "duty_percent": 100}
            ]
        })
        .to_string()
    }

    fn sample_amd_state_json(bdf: &str, simulated: bool) -> String {
        json!({
            "binding": {
                "bdf": bdf,
                "uuid": "SIM-AMD-7E00",
                "generation": 42,
                "vendor": "amd"
            },
            "simulated": simulated,
            "capabilities": {
                "core_min_mhz": {"min": 300, "max": 2500, "step": 25, "step_origin": 300},
                "core_max_mhz": {"min": 500, "max": 3000, "step": 25, "step_origin": 500},
                "voltage_offset_mv": {"min": -150, "max": 50, "step": 5, "step_origin": 0},
                "fan_temperature_c": {"min": 20, "max": 100, "step": 1, "step_origin": 20},
                "fan_duty_percent": {"min": 0, "max": 100, "step": 1, "step_origin": 0}
            },
            "tuning": serde_json::from_str::<serde_json::Value>(&sample_tuning_json()).unwrap()
        })
        .to_string()
    }

    #[test]
    fn clap_definition_passes_debug_assert() {
        Cli::command().debug_assert();
    }

    #[test]
    fn gpu_inventory_and_stress_parse_global_flags_and_full_width_ids() {
        let cli = parse(&["--sim", "telemetry", "gpu", "--json", "--device", BDF]).unwrap();
        assert!(cli.sim && cli.json);
        assert!(matches!(
            cli.command.prepare(cli.sim),
            Ok(Task::V04(Command::Observations { device: Some(device) })) if device.as_str() == BDF
        ));
        let cli = parse(&["telemetry", "gpu"]).unwrap();
        assert!(!cli.sim);
        assert!(matches!(
            cli.command.prepare(cli.sim),
            Ok(Task::V04(Command::Observations { device: None }))
        ));

        let cli = parse(&["--sim", "telemetry", "inventory", "--device", BDF]).unwrap();
        assert!(cli.sim);
        assert!(matches!(
            cli.command.prepare(cli.sim),
            Ok(Task::V04(Command::Inventory { device: Some(device) })) if device.as_str() == BDF
        ));
        let cli = parse(&["telemetry", "inventory", "--json"]).unwrap();
        assert!(!cli.sim && cli.json);
        assert!(matches!(
            cli.command.prepare(cli.sim),
            Ok(Task::V04(Command::Inventory { device: None }))
        ));

        for subcommand in ["status", "cancel"] {
            let id = u64::MAX.to_string();
            let cli = parse(&[
                "stress", subcommand, "--device", BDF, "--run-id", &id, "--sim",
            ])
            .unwrap();
            assert!(cli.sim);
            match (subcommand, cli.command.prepare(cli.sim).unwrap()) {
                (
                    "status",
                    Task::V04(Command::Status {
                        device,
                        run_id,
                        binding,
                    }),
                )
                | (
                    "cancel",
                    Task::V04(Command::Cancel {
                        device,
                        run_id,
                        binding,
                    }),
                ) => {
                    assert_eq!(device.as_str(), BDF);
                    assert_eq!(run_id, u64::MAX);
                    assert_eq!(binding, None);
                }
                _ => panic!("unexpected stress command"),
            }
        }
        assert!(parse(&["stress", "observations"]).is_err());
        assert!(parse(&["stress", "cancel", "--device", BDF, "--run-id", "0"]).is_err());
    }

    #[test]
    fn status_and_cancel_parse_optional_binding_source() {
        for (subcommand, source) in [
            ("status", "@job.json"),
            (
                "cancel",
                r#"{"bdf":"0000:01:00.0","generation":1,"vendor":"amd"}"#,
            ),
        ] {
            let cli = parse(&[
                "stress",
                subcommand,
                "--device",
                BDF,
                "--run-id",
                "42",
                "--binding",
                source,
            ])
            .unwrap();
            assert!(!cli.sim);
            match (subcommand, cli.command.prepare(cli.sim).unwrap()) {
                (
                    "status",
                    Task::V04(Command::Status {
                        device,
                        run_id,
                        binding,
                    }),
                )
                | (
                    "cancel",
                    Task::V04(Command::Cancel {
                        device,
                        run_id,
                        binding,
                    }),
                ) => {
                    assert_eq!(device.as_str(), BDF);
                    assert_eq!(run_id, 42);
                    assert_eq!(binding.as_deref(), Some(source));
                }
                _ => panic!("unexpected stress command"),
            }
        }
        assert!(parse(&[
            "stress",
            "start",
            "--device",
            BDF,
            "--workload",
            "vram",
            "--expected-min-work",
            "1",
            "--timeout-ms",
            "100",
            "--binding",
            "@job.json",
        ])
        .is_err());
    }

    #[test]
    fn start_validates_workload_numbers_and_seed_default() {
        let start = |workload: &str, work: &str, timeout: &str| {
            parse(&[
                "stress",
                "start",
                "--device",
                BDF,
                "--workload",
                workload,
                "--expected-min-work",
                work,
                "--timeout-ms",
                timeout,
            ])
        };
        let max_work = MAX_EXPECTED_WORK.to_string();
        let max_timeout = MAX_STRESS_TIMEOUT_MS.to_string();
        for (name, expected) in [
            ("vram", StressWorkload::Vram),
            ("interconnect", StressWorkload::Interconnect),
        ] {
            let cli = start(name, &max_work, &max_timeout).unwrap();
            assert!(matches!(
                cli.command.prepare(cli.sim),
                Ok(Task::V04(Command::Start { device, workload, expected_min_work: MAX_EXPECTED_WORK, timeout_ms: MAX_STRESS_TIMEOUT_MS, seed: 1 }))
                    if workload == expected && device.as_str() == BDF
            ));
        }
        assert!(start("other", "1", "1").is_err());
        assert!(start("vram", "0", "1").is_err());
        assert!(start("vram", "1", "0").is_err());
        assert!(start("vram", &(MAX_EXPECTED_WORK + 1).to_string(), "1").is_err());
        assert!(start("vram", "1", &(MAX_STRESS_TIMEOUT_MS + 1).to_string()).is_err());
    }

    #[test]
    fn vf_read_and_write_parse_domains_tables_points_and_bindings() {
        let cli = parse(&["--sim", "vf", "read", "--device", BDF]).unwrap();
        assert!(matches!(
            cli.command.prepare(cli.sim),
            Ok(Task::V04(Command::VfRead {
                device,
                domain: VfDomain::Graphics,
                table: VfTable::Current,
                binding: None,
            })) if device.as_str() == BDF
        ));

        for (domain_str, expected_domain) in [
            ("graphics", VfDomain::Graphics),
            ("memory", VfDomain::Memory),
            ("crossbar", VfDomain::Crossbar),
            ("system", VfDomain::System),
            ("video", VfDomain::Video),
        ] {
            let cli = parse(&[
                "vf", "read", "--device", BDF, "--domain", domain_str, "--table", "base",
            ])
            .unwrap();
            assert!(matches!(
                cli.command.prepare(cli.sim),
                Ok(Task::V04(Command::VfRead { domain, table: VfTable::Base, .. }))
                    if domain == expected_domain
            ));
        }
        assert!(parse(&["vf", "read", "--device", BDF, "--domain", "other"]).is_err());
        assert!(parse(&["vf", "read", "--device", BDF, "--table", "other"]).is_err());

        let nv_binding = nv_binding_json(BDF);
        let cli = parse(&[
            "--sim",
            "vf",
            "write",
            "--device",
            BDF,
            "--domain",
            "memory",
            "--point",
            "0=-15",
            "--point",
            "255=30",
            "--binding",
            &nv_binding,
        ])
        .unwrap();
        match cli.command.prepare(cli.sim).unwrap() {
            Task::V04(Command::VfWrite {
                device,
                domain,
                points,
                binding,
            }) => {
                assert_eq!(device.as_str(), BDF);
                assert_eq!(domain, VfDomain::Memory);
                assert_eq!(
                    points,
                    vec![
                        VfAdjustment {
                            index: 0,
                            offset_mhz: -15
                        },
                        VfAdjustment {
                            index: 255,
                            offset_mhz: 30
                        },
                    ]
                );
                assert_eq!(binding.unwrap().generation, 9_007_199_254_740_993);
            }
            _ => panic!("expected VfWrite"),
        }

        // --points JSON input works and --point / --points are mutually exclusive and required.
        let cli = parse(&[
            "vf",
            "write",
            "--device",
            BDF,
            "--points",
            r#"[{"index":3,"offset_mhz":-20}]"#,
        ])
        .unwrap();
        assert!(matches!(
            cli.command.prepare(cli.sim),
            Ok(Task::V04(Command::VfWrite { points, .. }))
                if points == vec![VfAdjustment { index: 3, offset_mhz: -20 }]
        ));

        for bad in [
            vec!["vf", "write", "--device", BDF],
            vec![
                "vf",
                "write",
                "--device",
                BDF,
                "--point",
                "0=5",
                "--points",
                r#"[{"index":0,"offset_mhz":5}]"#,
            ],
            vec!["vf", "write", "--device", BDF, "--point", "256=0"],
            vec!["vf", "write", "--device", BDF, "--point", "-1=0"],
            vec!["vf", "write", "--device", BDF, "--point", "0=abc"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }

        // Duplicate index, empty points, >256 points, wrong vendor, and dual stdin fail in prepare().
        let amd_binding = amd_binding_json(BDF);
        let too_many = serde_json::to_string(
            &(0..257_u16)
                .map(|i| json!({"index": i % 256, "offset_mhz": 0}))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        for bad in [
            vec![
                "vf", "write", "--device", BDF, "--point", "1=10", "--point", "1=-5",
            ],
            vec!["vf", "write", "--device", BDF, "--points", "[]"],
            vec![
                "vf",
                "write",
                "--device",
                BDF,
                "--points",
                r#"[{"index":256,"offset_mhz":0}]"#,
            ],
            vec!["vf", "write", "--device", BDF, "--points", &too_many],
            vec![
                "vf",
                "write",
                "--device",
                BDF,
                "--points",
                "-",
                "--binding",
                "-",
            ],
            vec!["vf", "read", "--device", BDF, "--binding", &amd_binding],
        ] {
            let cli = parse(&bad).unwrap();
            assert!(cli.command.prepare(cli.sim).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn amd_tuning_read_and_write_parse_flags_overlay_clamp_and_rejections() {
        let amd_binding = amd_binding_json(AMD_BDF);
        let cli = parse(&[
            "--sim",
            "amd-tuning",
            "read",
            "--device",
            AMD_BDF,
            "--binding",
            &amd_binding,
        ])
        .unwrap();
        assert!(matches!(
            cli.command.prepare(cli.sim),
            Ok(Task::V04(Command::AmdTuningRead { device, binding: Some(binding) }))
                if device.as_str() == AMD_BDF && binding.vendor == GpuVendor::Amd
        ));

        // Standalone flags with negative temperature and voltage offset.
        let cli = parse(&[
            "--sim",
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--core-min-mhz",
            "500",
            "--core-max-mhz",
            "2400",
            "--voltage-offset-mv",
            "-35",
            "--fan-point",
            "-10=0",
            "--fan-point",
            "20=25",
            "--fan-point",
            "50=50",
            "--fan-point",
            "75=75",
            "--fan-point",
            "95=100",
        ])
        .unwrap();
        match cli.command.prepare(cli.sim).unwrap() {
            Task::V04(Command::AmdTuningWrite {
                device,
                tuning,
                clamp,
                binding,
            }) => {
                assert_eq!(device.as_str(), AMD_BDF);
                assert!(!clamp);
                assert!(binding.is_none());
                assert_eq!(tuning.voltage_offset_mv, -35);
                assert_eq!(tuning.fan_curve[0].temperature_c, -10);
            }
            _ => panic!("expected AmdTuningWrite"),
        }

        // Overlay onto AmdTuningState with --clamp allowing duty > 100.
        let sim_state = sample_amd_state_json(AMD_BDF, true);
        let cli = parse(&[
            "--sim",
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &sim_state,
            "--voltage-offset-mv",
            "-200",
            "--fan-point",
            "30=0",
            "--fan-point",
            "45=25",
            "--fan-point",
            "60=50",
            "--fan-point",
            "75=75",
            "--fan-point",
            "90=120",
            "--clamp",
        ])
        .unwrap();
        match cli.command.prepare(cli.sim).unwrap() {
            Task::V04(Command::AmdTuningWrite { tuning, clamp, .. }) => {
                assert!(clamp);
                assert_eq!(tuning.voltage_offset_mv, -200);
                assert_eq!(tuning.fan_curve[4].duty_percent, 120);
            }
            _ => panic!("expected AmdTuningWrite"),
        }

        // Duty > 100 without --clamp must fail offline.
        let cli = parse(&[
            "--sim",
            "amd-tuning",
            "write",
            "--device",
            AMD_BDF,
            "--tuning",
            &sim_state,
            "--fan-point",
            "30=0",
            "--fan-point",
            "45=25",
            "--fan-point",
            "60=50",
            "--fan-point",
            "75=75",
            "--fan-point",
            "90=120",
        ])
        .unwrap();
        assert!(cli.command.prepare(cli.sim).is_err());

        // Missing standalone required fields fail in clap.
        for bad in [
            vec!["amd-tuning", "write", "--device", AMD_BDF],
            vec![
                "amd-tuning",
                "write",
                "--device",
                AMD_BDF,
                "--core-min-mhz",
                "500",
                "--core-max-mhz",
                "2000",
                "--voltage-offset-mv",
                "0",
            ],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }

        // Prepare-time rejections: wrong fan-point count, inverted clocks, hardware state under --sim,
        // mismatched BDF in AmdTuningState, wrong vendor in --binding, dual stdin.
        let hw_state = sample_amd_state_json(AMD_BDF, false);
        let other_state = sample_amd_state_json(BDF, true);
        let nv_binding = nv_binding_json(AMD_BDF);
        let tuning = sample_tuning_json();
        for bad in [
            vec![
                "amd-tuning",
                "write",
                "--device",
                AMD_BDF,
                "--tuning",
                &tuning,
                "--fan-point",
                "30=10",
            ],
            vec![
                "amd-tuning",
                "write",
                "--device",
                AMD_BDF,
                "--tuning",
                &tuning,
                "--core-min-mhz",
                "2500",
                "--clamp",
            ],
            vec![
                "--sim",
                "amd-tuning",
                "write",
                "--device",
                AMD_BDF,
                "--tuning",
                &hw_state,
            ],
            vec![
                "--sim",
                "amd-tuning",
                "write",
                "--device",
                AMD_BDF,
                "--tuning",
                &other_state,
            ],
            vec![
                "amd-tuning",
                "read",
                "--device",
                AMD_BDF,
                "--binding",
                &nv_binding,
            ],
            vec![
                "amd-tuning",
                "write",
                "--device",
                AMD_BDF,
                "--tuning",
                "-",
                "--binding",
                "-",
            ],
        ] {
            let cli = parse(&bad).unwrap();
            assert!(cli.command.prepare(cli.sim).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn binding_accepts_inventory_envelope_and_selects_matching_device() {
        let inventory = json!({
            "simulated": true,
            "devices": [
                {
                    "binding": {
                        "bdf": BDF,
                        "uuid": "GPU-nv",
                        "generation": 77,
                        "vendor": "nvidia"
                    },
                    "provider": "sim.nvml",
                    "readings": []
                },
                {
                    "binding": {
                        "bdf": AMD_BDF,
                        "uuid": "SIM-AMD-7E00",
                        "generation": 88,
                        "vendor": "amd"
                    },
                    "provider": "sim-amdgpu",
                    "readings": []
                }
            ]
        })
        .to_string();

        let cli = parse(&[
            "--sim",
            "vf",
            "read",
            "--device",
            BDF,
            "--binding",
            &inventory,
        ])
        .unwrap();
        assert!(matches!(
            cli.command.prepare(cli.sim),
            Ok(Task::V04(Command::VfRead { binding: Some(b), .. }))
                if b.bdf.as_str() == BDF && b.generation == 77
        ));

        let cli = parse(&[
            "--sim",
            "amd-tuning",
            "read",
            "--device",
            AMD_BDF,
            "--binding",
            &inventory,
        ])
        .unwrap();
        assert!(matches!(
            cli.command.prepare(cli.sim),
            Ok(Task::V04(Command::AmdTuningRead { binding: Some(b), .. }))
                if b.bdf.as_str() == AMD_BDF && b.generation == 88
        ));

        // Wrong vendor for device inside inventory fails offline.
        let cli = parse(&[
            "--sim",
            "vf",
            "read",
            "--device",
            AMD_BDF,
            "--binding",
            &inventory,
        ])
        .unwrap();
        assert!(cli.command.prepare(cli.sim).is_err());

        // Hardware inventory rejected under --sim.
        let hw_inventory = inventory.replace("\"simulated\":true", "\"simulated\":false");
        let cli = parse(&[
            "--sim",
            "vf",
            "read",
            "--device",
            BDF,
            "--binding",
            &hw_inventory,
        ])
        .unwrap();
        assert!(cli.command.prepare(cli.sim).is_err());
    }

    #[test]
    fn global_sim_and_legacy_accept_modes_remain_exclusive() {
        for (args, expected) in [
            (&["--sim", "accept"][..], AcceptanceMode::Sim),
            (&["accept", "--sim"][..], AcceptanceMode::Sim),
            (&["accept", "--mode", "sim"][..], AcceptanceMode::Sim),
            (&["accept", "--hardware"][..], AcceptanceMode::Hardware),
            (
                &["accept", "--mode", "hardware"][..],
                AcceptanceMode::Hardware,
            ),
        ] {
            let cli = parse(args).unwrap();
            assert!(
                matches!(cli.command.prepare(cli.sim), Ok(Task::Accept(options)) if options.mode == expected)
            );
        }
        for args in [
            &["accept"][..],
            &["--sim", "accept", "--hardware"][..],
            &["accept", "--sim", "--hardware"][..],
            &["--sim", "accept", "--mode", "sim"][..],
            &["accept", "--mode", "hardware", "--sim"][..],
        ] {
            if let Ok(cli) = parse(args) {
                assert!(cli.command.prepare(cli.sim).is_err(), "{args:?}");
            }
        }
    }

    #[test]
    fn legacy_commands_reject_a_simulator_guard_before_preparation() {
        for args in [
            &["--sim", "reset", "--device", BDF][..],
            &["vf", "import", "--input", "no-such-input", "--sim"][..],
            &[
                "--sim",
                "vf",
                "preview",
                "--device",
                BDF,
                "--curve",
                "no-such-curve",
            ][..],
            &[
                "--sim",
                "vf",
                "edit",
                "--curve",
                "no-such-curve",
                "--edit",
                "no-such-edit",
            ][..],
            &[
                "--sim",
                "vf",
                "export",
                "--template",
                "--output",
                "out.json",
            ][..],
            &[
                "--sim",
                "vf",
                "plan",
                "--device",
                BDF,
                "--curve",
                "no-such-curve",
            ][..],
            &[
                "--sim",
                "vf",
                "apply",
                "--device",
                BDF,
                "--curve",
                "no-such-curve",
                "--transaction",
                "t1",
            ][..],
        ] {
            let cli = parse(args).unwrap();
            assert!(
                cli.command
                    .prepare(cli.sim)
                    .err()
                    .unwrap()
                    .contains("--sim"),
                "{args:?}"
            );
        }
        let cli = parse(&["reset", "--device", BDF]).unwrap();
        assert!(matches!(cli.command.prepare(cli.sim), Ok(Task::Rpc(_))));
    }
}
