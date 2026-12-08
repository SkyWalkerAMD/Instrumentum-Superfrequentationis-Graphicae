mod buffers;
mod device;
mod fence;
mod job;
mod reference;
mod self_check;
mod sim;
mod transport;
mod vulkan;
mod watchdog;

use std::ffi::OsString;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    StdioSimulator,
    SystemdSocket,
    SoftwareSelfCheck,
}

fn command(args: &[OsString]) -> Option<Command> {
    match args {
        [mode] if mode == "--stdio-sim" => Some(Command::StdioSimulator),
        [mode, backend] if mode == "--stdio" && backend == "--sim" => Some(Command::StdioSimulator),
        [mode] if mode == "--systemd-socket" => Some(Command::SystemdSocket),
        [mode] if mode == "--self-check-vulkan-software" => Some(Command::SoftwareSelfCheck),
        _ => None,
    }
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = match command(&args) {
        Some(Command::StdioSimulator) => transport::stdio_simulator(),
        Some(Command::SystemdSocket) => transport::systemd_socket(),
        Some(Command::SoftwareSelfCheck) => std::process::exit(self_check::run()),
        None => {
            eprintln!("usage: isg-compute-worker --stdio-sim | --stdio --sim | --systemd-socket | --self-check-vulkan-software");
            std::process::exit(2);
        }
    };
    if let Err(error) = result {
        eprintln!("isg-compute-worker: transport failed ({:?})", error.kind());
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_transport_has_an_explicit_backend() {
        fn parse(args: &[&str]) -> Option<Command> {
            command(&args.iter().map(OsString::from).collect::<Vec<_>>())
        }
        assert_eq!(parse(&["--stdio-sim"]), Some(Command::StdioSimulator));
        assert_eq!(parse(&["--stdio", "--sim"]), Some(Command::StdioSimulator));
        assert_eq!(parse(&["--systemd-socket"]), Some(Command::SystemdSocket));
        assert_eq!(
            parse(&["--self-check-vulkan-software"]),
            Some(Command::SoftwareSelfCheck)
        );
        for args in [
            &[][..],
            &["--stdio"],
            &["--sim"],
            &["--systemd-socket", "--sim"],
            &["--stdio", "--self-check-vulkan-software"],
            &["--stdio-sim", "extra"],
        ] {
            assert_eq!(parse(args), None);
        }
    }
}
