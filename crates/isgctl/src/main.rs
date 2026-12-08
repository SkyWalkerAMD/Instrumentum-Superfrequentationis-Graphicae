mod accept;
mod args;
mod args_v04;
mod client;
mod input;
#[cfg(unix)]
mod live;
mod offline;
mod options;
mod output;
mod recording;
mod v03;
mod v04;

use args::{Action, Cli, CompletionShell, Task};
use clap::{CommandFactory, Parser};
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
    let task = match cli.command.prepare(cli.sim) {
        Ok(task) => task,
        Err(e) => return failure(Error::Input(e), cli.json, stream, 2),
    };
    let mut out = io::stdout().lock();
    let socket = cli
        .socket
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new(isg_protocol::DEFAULT_SOCKET));
    let result = match task {
        Task::V04(command) => v04::run(socket, command, cli.sim, cli.json, &mut out).await,
        Task::Rpc(call) => client::run(socket, &call, cli.json, &mut out).await,
        Task::Accept(options) => accept::run(socket, options, cli.json, &mut out).await,
        Task::Download(options) => recording::download(socket, options, cli.json, &mut out).await,
        Task::Replay(options) => recording::replay(options, cli.json, &mut out),
        Task::Serve(options) => v03::serve(cli.socket.as_deref(), options).await,
        Task::Local(local) => local.emit(cli.json, &mut out),
        Task::Completions(shell) => completions(shell, cli.json, &mut out).map_err(Error::Output),
    };
    drop(out);
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => failure(e, cli.json, stream, 1),
    }
}

fn completions(shell: CompletionShell, json: bool, out: &mut impl Write) -> io::Result<bool> {
    let generator = match shell {
        CompletionShell::Bash => clap_complete::Shell::Bash,
        CompletionShell::Zsh => clap_complete::Shell::Zsh,
        CompletionShell::Fish => clap_complete::Shell::Fish,
    };
    let mut script = Vec::new();
    let mut cli = Cli::command();
    clap_complete::generate(generator, &mut cli, "isgctl", &mut script);
    if matches!(shell, CompletionShell::Fish) {
        // The Fish generator covers named options. Include our enumerated positionals as well.
        for sub in cli.get_subcommands() {
            let Some(arg) = sub.get_positionals().next() else {
                continue;
            };
            let Some(values) = arg.get_value_parser().possible_values() else {
                continue;
            };
            let choices = values
                .map(|v| v.get_name().to_owned())
                .collect::<Vec<_>>()
                .join(" ");
            writeln!(script, "complete -c isgctl -n '__fish_isgctl_using_subcommand {}; and not __fish_seen_subcommand_from {choices}' -f -a '{choices}'", sub.get_name())?;
        }
    }
    if json {
        let script = String::from_utf8(script).map_err(io::Error::other)?;
        output::json_line(out, &serde_json::Value::String(script))?;
    } else {
        out.write_all(&script)?;
        out.flush()?;
    }
    Ok(true)
}
