mod args;
mod client;
mod input;
mod options;
mod output;

use args::{Action, Cli};
use clap::Parser;
use client::Error;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::process::ExitCode;

fn failure(error: Error, json: bool, stream: bool, code: u8) -> ExitCode {
    if stream && matches!(&error, Error::Output(e) if e.kind() == io::ErrorKind::BrokenPipe) {
        return ExitCode::SUCCESS;
    }
    let detail = error.value();
    if json {
        // Keep watch stdout a stream of complete telemetry frames even when the peer fails.
        if stream {
            let _ = output::json_line(&mut io::stderr().lock(), &detail);
        } else {
            let _ = output::json_line(&mut io::stdout().lock(), &detail);
        }
    } else {
        let mut err = io::stderr().lock();
        let rpc = &detail["error"];
        let message = output::clean(rpc["message"].as_str().unwrap_or("unknown error"));
        let code = rpc
            .get("code")
            .map(|n| format!(" ({n})"))
            .unwrap_or_default();
        let source = detail["source"].as_str().unwrap_or("client");
        let _ = writeln!(err, "isgctl {source} error{code}: {message}");
        if let Some(data) = rpc.get("data") {
            let _ = writeln!(err, "{data}");
        }
    }
    ExitCode::from(code)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let argv: Vec<_> = std::env::args_os().collect();
    let cli = match Cli::try_parse_from(&argv) {
        Ok(cli) => cli,
        Err(e) => {
            if e.use_stderr() && argv.iter().skip(1).any(|arg| arg == OsStr::new("--json")) {
                return failure(Error::Input(e.to_string()), true, false, 2);
            }
            let _ = e.print();
            return ExitCode::from(e.exit_code() as u8);
        }
    };
    let stream = matches!(&cli.command, Action::Watch { .. });
    let call = match cli.command.call() {
        Ok(call) => call,
        Err(e) => return failure(Error::Input(e), cli.json, stream, 2),
    };
    let result = client::run(&cli.socket, &call, cli.json, &mut io::stdout().lock()).await;
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => failure(e, cli.json, stream, 1),
    }
}
