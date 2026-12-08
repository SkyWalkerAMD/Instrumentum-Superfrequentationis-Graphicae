use clap::{Parser, Subcommand};
use isg_protocol::{parse_json, ErrorKind, IsgError, IsgResult, PciBdf, DEFAULT_SIM_SOCKET};
use isg_sim::passive_hid::{write_capture, HidScenario};
use serde_json::Value;
use std::io::BufWriter;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "isg-sim", about = "Independent synthetic GPU and HID PSU")]
struct Args {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Own the virtual equipment and persist its state across control-service exits.
    Serve {
        #[arg(long,default_value=DEFAULT_SIM_SOCKET)]
        socket: PathBuf,
        #[arg(long, default_value = "/var/lib/isg-sim")]
        state_dir: PathBuf,
        #[arg(long,default_value_t=570,value_parser=driver)]
        driver: u32,
        #[arg(long, default_value = "modern-pair")]
        family: String,
    },
    /// Read the independent observer view and ordered device operations as JSON.
    Inspect {
        #[arg(long,default_value=DEFAULT_SIM_SOCKET)]
        socket: PathBuf,
    },
    /// Apply one fixture event, including an absolute clock advance or a scheduled call fault.
    Program {
        #[arg(long,default_value=DEFAULT_SIM_SOCKET)]
        socket: PathBuf,
        #[arg(long, default_value = "0000:21:00.0")]
        device: PciBdf,
        #[arg(long)]
        event: String,
    },
    /// Run a device_model, library_model, driver_blackbox or stress script from JSON.
    Scanner {
        #[arg(long)]
        input: PathBuf,
    },
    /// Emit a synthetic passive PSU input capture as JSON Lines.
    HidReplay {
        #[arg(long, value_enum, default_value = "normal")]
        scenario: HidScenario,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}
fn driver(v: &str) -> Result<u32, String> {
    match v {
        "535" => Ok(535),
        "570" => Ok(570),
        "590" => Ok(590),
        "620" => Ok(620),
        _ => Err("expected 535, 570, 590 or 620".into()),
    }
}
fn run() -> IsgResult<Option<Value>> {
    match Args::parse().command {
        Command::HidReplay { scenario, output } => {
            let result = match output {
                Some(path) => std::fs::File::create(path)
                    .and_then(|file| write_capture(scenario, BufWriter::new(file))),
                None => write_capture(scenario, std::io::stdout().lock()),
            };
            result
                .map(|()| None)
                .map_err(|e| IsgError::new(ErrorKind::Io, e.to_string()))
        }
        Command::Scanner { input } => {
            let bytes =
                std::fs::read(input).map_err(|e| IsgError::new(ErrorKind::Io, e.to_string()))?;
            let input = parse_json(&bytes, 32)
                .and_then(serde_json::from_value)
                .map_err(|e| IsgError::invalid(e.to_string()))?;
            isg_sim::scanner::run(input).map(Some)
        }
        #[cfg(target_os = "linux")]
        Command::Serve {
            socket,
            state_dir,
            driver,
            family,
        } => isg_sim::serve(&socket, &state_dir, &family, driver).map(|()| None),
        #[cfg(target_os = "linux")]
        Command::Inspect { socket } => isg_sim::inspect_socket(&socket).map(Some),
        #[cfg(target_os = "linux")]
        Command::Program {
            socket,
            device,
            event,
        } => {
            let value =
                parse_json(event.as_bytes(), 32).map_err(|e| IsgError::invalid(e.to_string()))?;
            let (target, e) = isg_sim::parse_event(value)?;
            isg_sim::program_named_socket(&socket, target.as_deref().unwrap_or(device.as_str()), e)
                .map(|()| None)
        }
        #[cfg(not(target_os = "linux"))]
        _ => Err(IsgError::unsupported(
            "the private device socket requires Linux",
        )),
    }
}
fn main() {
    match run() {
        Ok(Some(v)) => println!("{v}"),
        Ok(None) => {}
        Err(e) => {
            eprintln!("isg-sim: {e}");
            std::process::exit(1)
        }
    }
}
