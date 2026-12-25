use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::Subcommand;
use isg_protocol::v04::{StressWorkload, MAX_EXPECTED_WORK, MAX_STRESS_TIMEOUT_MS};
use isg_protocol::PciBdf;

#[derive(Subcommand)]
pub enum Telemetry {
    /// Read per-device measurements, units, source and freshness.
    Gpu {
        /// Limit observations to one full PCI address.
        #[arg(long, value_name = "BDF")]
        device: Option<PciBdf>,
    },
}

#[derive(Subcommand)]
pub enum Command {
    // Reached through `telemetry gpu`; only the other variants are stress subcommands.
    #[command(skip)]
    Observations { device: Option<PciBdf> },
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

fn workload_parser() -> impl TypedValueParser<Value = StressWorkload> {
    PossibleValuesParser::new(["vram", "interconnect"])
        .try_map(|name| serde_json::from_value(serde_json::Value::String(name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Cli, Task};
    use clap::Parser;
    use isg_protocol::AcceptanceMode;

    const BDF: &str = "0000:01:00.0";

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("isgctl").chain(args.iter().copied()))
    }

    #[test]
    fn gpu_and_stress_parse_global_flags_and_full_width_ids() {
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
        ] {
            let cli = parse(args).unwrap();
            assert!(cli
                .command
                .prepare(cli.sim)
                .err()
                .unwrap()
                .contains("--sim"));
        }
        let cli = parse(&["reset", "--device", BDF]).unwrap();
        assert!(matches!(cli.command.prepare(cli.sim), Ok(Task::Rpc(_))));
    }
}
