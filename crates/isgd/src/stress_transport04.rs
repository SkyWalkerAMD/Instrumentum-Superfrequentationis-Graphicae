//! Supervise one private compute connection independently of the public RPC client.
use crate::stress04::WorkerRun;
use crate::stress_physical04::{self, ExitProbe, PhysicalScope};
use isg_protocol::v04::{
    read_worker_message_async, write_worker_message_async, GpuBinding, StressPlan,
    TerminationReason, WorkerEvent, WorkerRequest,
};
use isg_protocol::{ErrorKind, IsgError, IsgResult};
use std::fs;
use std::future::Future;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{sleep, sleep_until, timeout, timeout_at, Instant};

const POLL: Duration = Duration::from_millis(10);
const WRITE_WAIT: Duration = Duration::from_millis(200);
const CLEAN_EXIT_GRACE: Duration = Duration::from_millis(2_000);
const CANCEL_GRACE: Duration = Duration::from_millis(500);
const CANCEL_EXIT_GRACE: Duration = Duration::from_millis(1_000);
const KILL_RETRY: Duration = Duration::from_secs(1);

pub(crate) fn launch(
    run_id: u64,
    plan: StressPlan,
    simulated: bool,
    run: WorkerRun,
) -> IsgResult<()> {
    std::thread::Builder::new()
        .name(format!("stress-{run_id}"))
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(start(run_id, plan, simulated, run)),
                Err(error) => {
                    tracing::warn!(run_id, %error, "could not create compute supervisor runtime");
                    run.fail(TerminationReason::WorkerExit);
                    run.cleaned(false);
                }
            }
        })
        .map_err(|error| IsgError::new(ErrorKind::Unavailable, error.to_string()))?;
    Ok(())
}

fn simulator_path(daemon: &Path) -> PathBuf {
    if daemon == Path::new("/usr/sbin/isgd") || daemon == Path::new("/usr/bin/isgd") {
        return PathBuf::from("/usr/libexec/isg/isg-compute-worker");
    }
    #[cfg(test)]
    if let Some(deps) = daemon.parent().filter(|dir| dir.ends_with("deps")) {
        if let Some(profile) = deps.parent() {
            return profile.join("isg-compute-worker");
        }
    }
    daemon.with_file_name("isg-compute-worker")
}

fn trusted_executable(candidate: &Path) -> io::Result<PathBuf> {
    // private_parent may create missing directories. A worker must already exist.
    fs::symlink_metadata(candidate)?;
    let path = crate::os::private_parent(candidate)?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_file()
        || (metadata.uid() != 0 && metadata.uid() != nix::unistd::geteuid().as_raw())
        || metadata.mode() & 0o6022 != 0
        || metadata.mode() & 0o111 == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "untrusted compute simulator executable",
        ));
    }
    Ok(path)
}

fn simulator() -> io::Result<Child> {
    let worker = trusted_executable(&simulator_path(&std::env::current_exe()?))?;
    let mut command = Command::new(worker);
    command
        .arg("--stdio-sim")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let broker_pid = std::process::id() as libc::pid_t;
    // A killed broker cannot run Tokio's child cleanup. Set the death signal
    // before exec and detect a parent that exited between fork and prctl.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != broker_pid {
                return Err(io::Error::from_raw_os_error(libc::ECHILD));
            }
            Ok(())
        });
    }
    command.spawn()
}

fn physical_start_failure(error: &io::Error) -> TerminationReason {
    use io::ErrorKind::*;
    match error.kind() {
        BrokenPipe | ConnectionAborted | ConnectionReset | UnexpectedEof => {
            TerminationReason::WorkerExit
        }
        InvalidData | InvalidInput => TerminationReason::ProtocolError,
        TimedOut => TerminationReason::TimedOut,
        // A missing socket, service account, permission or systemd facility
        // prevents authenticated dispatch. No GPU operation has taken place.
        _ => TerminationReason::Unsupported,
    }
}

async fn start(run_id: u64, plan: StressPlan, simulated: bool, run: WorkerRun) {
    if run.stop_reason().is_some() {
        run.cleaned(false);
        return;
    }
    if simulated {
        match simulator() {
            Ok(mut child) => {
                let pipes = child.stdout.take().zip(child.stdin.take());
                let scope = Scope::Child(child);
                if let Some((reader, writer)) = pipes {
                    supervise(reader, writer, scope, run_id, plan, &run).await;
                } else {
                    run.fail(TerminationReason::WorkerExit);
                    reap(scope, &run, Instant::now()).await;
                }
            }
            Err(error) => {
                tracing::warn!(run_id, %error, "could not spawn compute simulator");
                run.fail(TerminationReason::WorkerExit);
                run.cleaned(false);
            }
        }
    } else {
        match stress_physical04::connect().await {
            Ok((stream, scope)) => {
                let (reader, writer) = stream.into_split();
                supervise(
                    reader,
                    writer,
                    Scope::Physical(Box::new(scope)),
                    run_id,
                    plan,
                    &run,
                )
                .await;
            }
            Err(error) => {
                tracing::warn!(run_id, %error, "could not establish authenticated compute scope");
                run.fail(physical_start_failure(&error));
                // The handshake never sends Start. Its peer has no job to clean up.
                run.cleaned(false);
            }
        }
    }
}

async fn send(output: &mut (impl AsyncWrite + Unpin), request: &WorkerRequest) -> io::Result<()> {
    timeout(WRITE_WAIT, write_worker_message_async(output, request))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

fn frame_failure(error: io::Error) -> TerminationReason {
    match error.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
            TerminationReason::ProtocolError
        }
        _ => TerminationReason::WorkerExit,
    }
}

async fn read_events(
    input: &mut (impl AsyncBufRead + Unpin),
    run_id: u64,
    binding: &GpuBinding,
    mut accept: impl FnMut(WorkerEvent),
) -> Result<(), TerminationReason> {
    loop {
        let event = read_worker_message_async(input)
            .await
            .map_err(frame_failure)?
            .ok_or(TerminationReason::WorkerExit)?;
        let finished = matches!(&event, WorkerEvent::Final { run_id: id, binding: target, .. }
            if *id == run_id && target == binding);
        accept(event);
        if finished {
            return Ok(());
        }
    }
}

async fn stop_requested(run: &WorkerRun) {
    while run.stop_reason().is_none() {
        sleep(POLL).await;
    }
}

async fn exchange(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    run_id: u64,
    plan: StressPlan,
    run: &WorkerRun,
) -> Instant {
    if run.stop_reason().is_some() {
        return Instant::now() + CANCEL_EXIT_GRACE;
    }
    let binding = plan.binding.clone();
    if let Err(error) = send(writer, &WorkerRequest::Start { run_id, plan }).await {
        run.fail(frame_failure(error));
        // A partially written Start cannot be followed by another frame.
        return Instant::now() + CANCEL_EXIT_GRACE;
    }

    // Keep this single read future, including any partially consumed JSON line,
    // alive through every poll and the entire cooperative cancellation window.
    let events = read_events(reader, run_id, &binding, |event| run.event(event));
    tokio::pin!(events);
    let still_reading = tokio::select! {
        result = &mut events => match result {
            Ok(()) => return Instant::now() + CLEAN_EXIT_GRACE,
            Err(reason) => {
                run.fail(reason);
                false
            }
        },
        () = stop_requested(run) => true,
    };
    let cancel_until = Instant::now() + CANCEL_GRACE;
    let cancel = WorkerRequest::Cancel {
        run_id,
        binding: binding.clone(),
    };
    if send(writer, &cancel).await.is_ok() && still_reading {
        let _ = timeout_at(cancel_until, &mut events).await;
    }
    Instant::now() + CANCEL_EXIT_GRACE
}

async fn exit_by_probe<F, Fut>(until: Instant, mut probe: F) -> Option<bool>
where
    F: FnMut(Duration) -> Fut,
    Fut: Future<Output = io::Result<ExitProbe>>,
{
    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        let empty_bus_error = match probe(remaining).await {
            Ok(ExitProbe::Exited(success)) => return Some(success),
            Ok(ExitProbe::TransientBusError) => true,
            Ok(ExitProbe::Running) | Err(_) => false,
        };
        let now = Instant::now();
        if now >= until {
            return empty_bus_error.then_some(false);
        }
        sleep_until(until.min(now + POLL)).await;
    }
}

enum Scope {
    Child(Child),
    Physical(Box<PhysicalScope>),
    #[cfg(test)]
    TestRelease {
        exit_ok: bool,
        release_started: Option<tokio::sync::oneshot::Sender<()>>,
        release_finish: Option<tokio::sync::oneshot::Receiver<()>>,
    },
}

impl Scope {
    async fn exit_by(&mut self, until: Instant) -> Option<bool> {
        match self {
            Self::Child(child) => {
                if let Ok(Ok(status)) = timeout_at(until, child.wait()).await {
                    return Some(status.success());
                }
                child
                    .try_wait()
                    .ok()
                    .flatten()
                    .map(|status| status.success())
            }
            Self::Physical(scope) => exit_by_probe(until, |budget| scope.try_exit(budget)).await,
            #[cfg(test)]
            Self::TestRelease { exit_ok, .. } => Some(*exit_ok),
        }
    }

    async fn terminate(&mut self) -> io::Result<()> {
        match self {
            Self::Child(child) => child.start_kill(),
            Self::Physical(scope) => scope.terminate().await,
            #[cfg(test)]
            Self::TestRelease { .. } => Ok(()),
        }
    }

    async fn release(self) {
        match self {
            Self::Child(_) => {}
            Self::Physical(scope) => scope.release().await,
            #[cfg(test)]
            Self::TestRelease {
                release_started,
                release_finish,
                ..
            } => {
                if let Some(started) = release_started {
                    let _ = started.send(());
                }
                if let Some(finish) = release_finish {
                    let _ = finish.await;
                }
            }
        }
    }
}

async fn reap(mut scope: Scope, run: &WorkerRun, mut until: Instant) {
    loop {
        if let Some(exit_ok) = scope.exit_by(until).await {
            // Complete any systemd UnrefUnit release before waking stop_all() waiters.
            scope.release().await;
            run.cleaned(exit_ok);
            return;
        }
        // A wait error may return early. Bound signal retries even if the
        // OS repeatedly declines to report the owned process's exit status.
        sleep_until(until).await;
        // Once exit grace has expired, latch fail-closed WorkerExit (preserving
        // any earlier failure reason) before terminating the worker.
        run.fail(TerminationReason::WorkerExit);
        let _ = scope.terminate().await;
        until = Instant::now() + KILL_RETRY;
    }
}

async fn supervise(
    reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    scope: Scope,
    run_id: u64,
    plan: StressPlan,
    run: &WorkerRun,
) {
    let mut reader = BufReader::new(reader);
    let until = exchange(&mut reader, &mut writer, run_id, plan, run).await;
    drop(writer);

    // Drain trailing bytes until exit without accepting additional evidence.
    // Dropping the write half also wakes any worker still waiting for input.
    let cleanup = reap(scope, run, until);
    tokio::pin!(cleanup);
    let mut sink = tokio::io::sink();
    tokio::select! {
        biased;
        () = &mut cleanup => {}
        _ = tokio::io::copy(&mut reader, &mut sink) => cleanup.await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stress04::StressRuns;
    use isg_protocol::v04::{ComputeBackend, GpuVendor, StressLookup, StressWorkload};
    use std::collections::VecDeque;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use tokio::io::AsyncWriteExt;

    fn binding() -> GpuBinding {
        GpuBinding {
            bdf: "0000:01:00.0".parse().unwrap(),
            uuid: None,
            generation: 1,
            vendor: GpuVendor::Amd,
        }
    }

    fn test_plan() -> StressPlan {
        StressPlan {
            binding: binding(),
            workload: StressWorkload::Vram,
            expected_min_work: 8,
            timeout_ms: 30_000,
            seed: 7,
            require_sim: true,
        }
    }

    fn spawn_delayed_exit_fixture(
        ready: &WorkerEvent,
        final_event: &WorkerEvent,
        delay_secs: &str,
    ) -> Child {
        let ready_line = serde_json::to_string(ready).unwrap();
        let final_line = serde_json::to_string(final_event).unwrap();
        let script =
            format!("IFS= read -r _; printf '%s\\n%s\\n' \"$1\" \"$2\"; exec sleep {delay_secs}");
        Command::new("/bin/sh")
            .args(["-c", &script, "_", &ready_line, &final_line])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    fn start_test_run(plan: &StressPlan) -> (StressRuns, StressLookup, WorkerRun) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut runs = StressRuns::default();
        runs.set_test_launcher(move |_, _, _, run| {
            tx.send(run).unwrap();
            Ok(())
        });
        let started = runs.start(plan.clone(), true).unwrap();
        let run = rx.recv().unwrap();
        let lookup = StressLookup {
            binding: started.binding,
            run_id: started.run_id,
            require_sim: true,
        };
        (runs, lookup, run)
    }

    #[test]
    fn resolves_packaged_development_and_test_workers() {
        for (daemon, worker) in [
            ("/usr/sbin/isgd", "/usr/libexec/isg/isg-compute-worker"),
            ("/usr/bin/isgd", "/usr/libexec/isg/isg-compute-worker"),
            ("/build/debug/isgd", "/build/debug/isg-compute-worker"),
            (
                "/build/debug/deps/isgd-abc",
                "/build/debug/isg-compute-worker",
            ),
        ] {
            assert_eq!(simulator_path(Path::new(daemon)), Path::new(worker));
        }
    }

    #[test]
    fn simulator_requires_an_existing_protected_regular_executable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker");
        fs::write(&path, b"fixture").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(trusted_executable(&path).unwrap(), path);

        let link = dir.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(trusted_executable(&link).is_err());
        for mode in [0o775, 0o757, 0o644] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(trusted_executable(&path).is_err());
        }
        let absent = dir.path().join("absent");
        assert!(trusted_executable(&absent.join("worker")).is_err());
        assert!(!absent.exists());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(trusted_executable(&path).is_err());
    }

    #[test]
    fn distinguishes_missing_facilities_from_peer_loss_and_handshake_timeout() {
        use io::ErrorKind as E;
        for (kind, expected) in [
            (E::NotFound, TerminationReason::Unsupported),
            (E::PermissionDenied, TerminationReason::Unsupported),
            (E::ConnectionRefused, TerminationReason::Unsupported),
            (E::ConnectionReset, TerminationReason::WorkerExit),
            (E::UnexpectedEof, TerminationReason::WorkerExit),
            (E::TimedOut, TerminationReason::TimedOut),
        ] {
            assert_eq!(physical_start_failure(&kind.into()), expected);
        }
    }

    #[tokio::test]
    async fn interrupted_poll_preserves_partial_ready_and_only_matching_final_ends_receipt() {
        let binding = binding();
        let ready = WorkerEvent::Ready {
            run_id: 7,
            binding: binding.clone(),
            backend: ComputeBackend::Simulator,
        };
        let finish = |run_id| WorkerEvent::Final {
            run_id,
            binding: binding.clone(),
            completed_work: 2,
            data_errors: 0,
            reason: TerminationReason::Completed,
            measurement: None,
        };
        let mut wire = serde_json::to_vec(&ready).unwrap();
        wire.push(b'\n');
        let (mut writer, reader) = tokio::io::duplex(4096);
        let mut input = BufReader::with_capacity(3, reader);
        let mut seen = Vec::new();
        writer.write_all(&wire[..10]).await.unwrap();
        {
            let events = read_events(&mut input, 7, &binding, |event| seen.push(event));
            tokio::pin!(events);
            assert!(futures_util::poll!(&mut events).is_pending());
            writer.write_all(&wire[10..]).await.unwrap();
            for id in [8, 7, 9] {
                write_worker_message_async(&mut writer, &finish(id))
                    .await
                    .unwrap();
            }
            assert_eq!(events.await, Ok(()));
        }
        assert_eq!(seen, [ready, finish(8), finish(7)]);
        assert_eq!(
            read_worker_message_async(&mut input).await.unwrap(),
            Some(finish(9))
        );
    }

    #[tokio::test]
    async fn missing_final_and_truncated_line_have_distinct_outcomes() {
        for (bytes, expected) in [
            (&b""[..], TerminationReason::WorkerExit),
            (
                &b"{\"type\":\"final\""[..],
                TerminationReason::ProtocolError,
            ),
        ] {
            let mut reader = BufReader::new(bytes);
            assert_eq!(
                read_events(&mut reader, 1, &binding(), |_| {}).await,
                Err(expected)
            );
        }
    }

    #[tokio::test]
    async fn grace_expiry_is_distinct_from_a_confirmed_child_exit() {
        for force in [false, true] {
            // The fixed fixture waits for EOF on its pipe and performs no compute.
            let mut child = Command::new("/bin/cat")
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let input = child.stdin.take().unwrap();
            let mut scope = Scope::Child(child);
            assert_eq!(scope.exit_by(Instant::now() + POLL).await, None);
            if force {
                scope.terminate().await.unwrap();
            }
            drop(input);
            assert_eq!(
                scope.exit_by(Instant::now() + Duration::from_secs(3)).await,
                Some(!force)
            );
        }
    }

    #[tokio::test]
    async fn clean_final_tolerates_post_final_exit_above_500ms_within_clean_grace() {
        let plan = test_plan();
        let (runs, lookup, run) = start_test_run(&plan);
        let ready = WorkerEvent::Ready {
            run_id: lookup.run_id,
            binding: plan.binding.clone(),
            backend: ComputeBackend::Simulator,
        };
        let final_event = WorkerEvent::Final {
            run_id: lookup.run_id,
            binding: plan.binding.clone(),
            completed_work: 8,
            data_errors: 0,
            reason: TerminationReason::Completed,
            measurement: None,
        };
        let mut child = spawn_delayed_exit_fixture(&ready, &final_event, "0.7");
        let reader = child.stdout.take().unwrap();
        let writer = child.stdin.take().unwrap();
        timeout(
            Duration::from_secs(5),
            supervise(
                reader,
                writer,
                Scope::Child(child),
                lookup.run_id,
                plan,
                &run,
            ),
        )
        .await
        .unwrap();
        let status = runs.status(&lookup).unwrap();
        assert_eq!(
            status.termination_reason,
            Some(TerminationReason::Completed)
        );
        assert!(status.passed());
        assert_eq!(status.completed_work, 8);
        assert_eq!(status.data_errors, 0);
    }

    #[tokio::test]
    async fn hung_post_final_exit_past_clean_grace_escalates_and_fails_closed() {
        let plan = test_plan();
        let (runs, lookup, run) = start_test_run(&plan);
        let ready = WorkerEvent::Ready {
            run_id: lookup.run_id,
            binding: plan.binding.clone(),
            backend: ComputeBackend::Simulator,
        };
        let final_event = WorkerEvent::Final {
            run_id: lookup.run_id,
            binding: plan.binding.clone(),
            completed_work: 8,
            data_errors: 0,
            reason: TerminationReason::Completed,
            measurement: None,
        };
        let mut child = spawn_delayed_exit_fixture(&ready, &final_event, "60");
        let reader = child.stdout.take().unwrap();
        let writer = child.stdin.take().unwrap();
        let started_at = Instant::now();
        timeout(
            Duration::from_secs(6),
            supervise(
                reader,
                writer,
                Scope::Child(child),
                lookup.run_id,
                plan,
                &run,
            ),
        )
        .await
        .unwrap();
        assert!(started_at.elapsed() >= CLEAN_EXIT_GRACE.saturating_sub(Duration::from_millis(50)));
        let status = runs.status(&lookup).unwrap();
        assert_eq!(
            status.termination_reason,
            Some(TerminationReason::WorkerExit)
        );
        assert!(!status.passed());
        assert_eq!(status.completed_work, 8);
    }

    #[tokio::test]
    async fn transient_dbus_error_retries_within_grace_and_fails_closed_at_expiry() {
        let mut sequence = VecDeque::from([
            Ok(ExitProbe::Running),
            Ok(ExitProbe::TransientBusError),
            Ok(ExitProbe::TransientBusError),
            Ok(ExitProbe::Exited(true)),
        ]);
        let mut calls = 0_usize;
        let recovered = exit_by_probe(Instant::now() + Duration::from_secs(1), |_| {
            calls += 1;
            let next = sequence.pop_front().unwrap();
            async move { next }
        })
        .await;
        assert_eq!(recovered, Some(true));
        assert_eq!(calls, 4);

        let mut transient_calls = 0_usize;
        let expired = exit_by_probe(Instant::now() + Duration::from_millis(250), |_| {
            transient_calls += 1;
            async { Ok(ExitProbe::TransientBusError) }
        })
        .await;
        assert_eq!(expired, Some(false));
        assert!(transient_calls >= 2);

        let mut mixed = VecDeque::from([Ok(ExitProbe::TransientBusError)]);
        let still_running = exit_by_probe(Instant::now() + Duration::from_millis(250), |_| {
            let next = mixed.pop_front().unwrap_or(Ok(ExitProbe::Running));
            async move { next }
        })
        .await;
        assert_eq!(still_running, None);

        let io_err = exit_by_probe(Instant::now() + Duration::from_millis(45), |_| async {
            Err(io::Error::other("cgroup read failed"))
        })
        .await;
        assert_eq!(io_err, None);

        let mut fail_fast = VecDeque::from([
            Ok(ExitProbe::TransientBusError),
            Ok(ExitProbe::Exited(false)),
        ]);
        let failed = exit_by_probe(Instant::now() + Duration::from_secs(5), |_| {
            let next = fail_fast.pop_front().unwrap();
            async move { next }
        })
        .await;
        assert_eq!(failed, Some(false));
    }

    #[tokio::test]
    async fn reap_completes_scope_release_before_marking_run_cleaned() {
        for exit_ok in [true, false] {
            let plan = test_plan();
            let (mut runs, lookup, run) = start_test_run(&plan);
            run.event(WorkerEvent::Ready {
                run_id: lookup.run_id,
                binding: plan.binding.clone(),
                backend: ComputeBackend::Simulator,
            });
            run.event(WorkerEvent::Final {
                run_id: lookup.run_id,
                binding: plan.binding.clone(),
                completed_work: plan.expected_min_work,
                data_errors: 0,
                reason: TerminationReason::Completed,
                measurement: None,
            });

            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
            let scope = Scope::TestRelease {
                exit_ok,
                release_started: Some(started_tx),
                release_finish: Some(finish_rx),
            };
            let run_for_reap = run.clone();
            let reaper = tokio::spawn(async move {
                reap(
                    scope,
                    &run_for_reap,
                    Instant::now() + Duration::from_secs(1),
                )
                .await;
            });

            timeout(Duration::from_secs(2), started_rx)
                .await
                .unwrap()
                .unwrap();
            // Yield to catch any premature run.cleaned() before release() finishes.
            tokio::task::yield_now().await;
            assert_eq!(runs.active_bindings(), vec![plan.binding.clone()]);
            assert_eq!(runs.status(&lookup).unwrap().termination_reason, None);

            finish_tx.send(()).unwrap();
            timeout(Duration::from_secs(2), reaper)
                .await
                .unwrap()
                .unwrap();

            assert!(runs.active_bindings().is_empty());
            let status = runs.status(&lookup).unwrap();
            assert_eq!(
                status.termination_reason,
                Some(if exit_ok {
                    TerminationReason::Completed
                } else {
                    TerminationReason::WorkerExit
                })
            );
            assert_eq!(status.passed(), exit_ok);
            runs.stop_all().unwrap();
        }
    }
}
