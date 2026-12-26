use crate::job::{exit_after_abandon, Outcome};
use crate::sim::Simulator;
#[cfg(target_os = "linux")]
use crate::vulkan::{Target, Vulkan};
use isg_protocol::v04::{
    read_worker_message, write_worker_message, ComputeBackend, GpuBinding, StressPlan,
    TerminationReason, WorkerEvent, WorkerRequest,
};
use std::io::{self, BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const START_TIMEOUT: Duration = Duration::from_secs(2);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

type Frame = io::Result<Option<WorkerRequest>>;

#[derive(Clone, Copy)]
enum Mode {
    Simulator,
    #[cfg(target_os = "linux")]
    Hardware,
}

enum Engine {
    Simulator(Simulator),
    #[cfg(target_os = "linux")]
    Hardware(Box<Vulkan>),
}

impl Mode {
    fn initialize(self, plan: &StressPlan) -> Result<Engine, TerminationReason> {
        match self {
            Self::Simulator => Simulator::open(plan).map(Engine::Simulator),
            #[cfg(target_os = "linux")]
            Self::Hardware if plan.require_sim => Err(TerminationReason::Unsupported),
            #[cfg(target_os = "linux")]
            Self::Hardware => Vulkan::open(plan, Target::Physical(&plan.binding))
                .map(|vulkan| Engine::Hardware(Box::new(vulkan))),
        }
    }
}

#[derive(Clone, Copy)]
enum ControlDrain {
    Detach,
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    Join,
}

/// Once a Start has been accepted, a partial control frame cannot block the job or its
/// deadline. Socket transports shut down the stream and join this thread before exiting;
/// stdio simulator jobs detach it because a stdin pipe cannot be shut down locally.
fn read_control<R: BufRead + Send + 'static>(
    mut reader: R,
    control_ended: impl FnOnce() + Send + 'static,
) -> io::Result<(Receiver<Frame>, JoinHandle<()>)> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let thread = std::thread::Builder::new()
        .name("worker-control".into())
        .spawn(move || {
            let frame = read_worker_message(&mut reader);
            let _ = sender.send(frame);
            control_ended();
        })?;
    Ok((receiver, thread))
}

fn first_start(reader: &mut impl BufRead) -> io::Result<Option<(u64, StressPlan)>> {
    match read_worker_message(reader)? {
        Some(WorkerRequest::Start { run_id, plan }) => Ok(Some((run_id, plan))),
        Some(WorkerRequest::Cancel { .. }) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected Start as the first worker request",
        )),
        None => Ok(None),
    }
}

fn poll_control(
    receiver: &Receiver<Frame>,
    run_id: u64,
    binding: &GpuBinding,
) -> Option<TerminationReason> {
    match receiver.try_recv() {
        Ok(Ok(Some(WorkerRequest::Cancel {
            run_id: id,
            binding: target,
        }))) if id == run_id && &target == binding => Some(TerminationReason::Cancelled),
        Ok(Ok(Some(_))) => Some(TerminationReason::ProtocolError),
        Ok(Err(error))
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Some(TerminationReason::ProtocolError)
        }
        Ok(Ok(None)) | Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
            Some(TerminationReason::WorkerExit)
        }
        Err(TryRecvError::Empty) => None,
    }
}

fn emit<W: Write>(writer: &mut W, event: WorkerEvent) -> io::Result<()> {
    write_worker_message(writer, &event)
}

fn finish<W: Write>(
    writer: &mut W,
    run_id: u64,
    binding: GpuBinding,
    outcome: Outcome,
    prior_write_error: Option<io::Error>,
) -> io::Result<()> {
    // A partial write has already invalidated the stream. Never append a second JSON object
    // to a truncated frame. On an unretired submission, leave by _exit on either path.
    let delivery = match prior_write_error {
        Some(error) => Err(error),
        None => emit(
            writer,
            WorkerEvent::Final {
                run_id,
                binding,
                completed_work: outcome.completed_work,
                data_errors: outcome.data_errors,
                reason: outcome.reason,
                measurement: outcome.measurement,
            },
        ),
    };
    if outcome.abandon_driver {
        exit_after_abandon(i32::from(delivery.is_err()));
    }
    delivery
}

fn run_job<W: Write>(
    receiver: &Receiver<Frame>,
    writer: &mut W,
    mode: Mode,
    run_id: u64,
    plan: StressPlan,
) -> io::Result<()> {
    if run_id == 0 || plan.validate().is_err() {
        return finish(
            writer,
            run_id,
            plan.binding,
            Outcome::empty(TerminationReason::ProtocolError),
            None,
        );
    }
    let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);
    let mut stopped = None;
    let mut control = || {
        if stopped.is_none() {
            stopped = if Instant::now() >= deadline {
                Some(TerminationReason::TimedOut)
            } else {
                poll_control(receiver, run_id, &plan.binding).or_else(|| {
                    SHUTTING_DOWN
                        .load(Ordering::Relaxed)
                        .then_some(TerminationReason::WorkerExit)
                })
            };
        }
        stopped
    };
    if let Some(reason) = control() {
        return finish(writer, run_id, plan.binding, Outcome::empty(reason), None);
    }
    let engine = match mode.initialize(&plan) {
        Ok(engine) => engine,
        Err(reason) => return finish(writer, run_id, plan.binding, Outcome::empty(reason), None),
    };
    if let Some(reason) = control() {
        return finish(writer, run_id, plan.binding, Outcome::empty(reason), None);
    }
    let backend = match &engine {
        Engine::Simulator(_) => ComputeBackend::Simulator,
        #[cfg(target_os = "linux")]
        Engine::Hardware(_) => ComputeBackend::VulkanHardware,
    };
    emit(
        writer,
        WorkerEvent::Ready {
            run_id,
            binding: plan.binding.clone(),
            backend,
        },
    )?;
    let mut write_error = None;
    let progress = |completed_work, data_errors| {
        let event = WorkerEvent::Progress {
            run_id,
            binding: plan.binding.clone(),
            completed_work,
            data_errors,
        };
        write_error = emit(writer, event).err();
        write_error.is_none()
    };
    let outcome = match engine {
        Engine::Simulator(sim) => sim.execute(&plan, deadline, control, progress),
        #[cfg(target_os = "linux")]
        Engine::Hardware(vulkan) => vulkan.execute(&plan, deadline, control, progress),
    };
    finish(writer, run_id, plan.binding, outcome, write_error)
}

fn serve_started<R: BufRead + Send + 'static, W: Write>(
    reader: R,
    writer: &mut W,
    mode: Mode,
    run_id: u64,
    plan: StressPlan,
    shutdown_io: impl FnOnce(&mut W),
    drain: ControlDrain,
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    linux::handle_shutdown()?;
    let timeout = plan
        .timeout_ms
        .min(isg_protocol::v04::MAX_STRESS_TIMEOUT_MS);
    let watchdog = crate::watchdog::Watchdog::arm(Duration::from_millis(timeout))?;
    let (receiver, control_thread) = read_control(reader, watchdog.control_ended())?;
    let result = run_job(&receiver, writer, mode, run_id, plan);
    drop(receiver);
    // Shut down the socket before Watchdog drops so worker-control observes EOF and
    // exits cleanly before libc exit(0) runs .fini_array destructors.
    shutdown_io(writer);
    match drain {
        ControlDrain::Join => {
            let _ = control_thread.join();
        }
        ControlDrain::Detach => drop(control_thread),
    }
    drop(watchdog);
    result
}

pub(crate) fn stdio_simulator() -> io::Result<()> {
    let mut reader = BufReader::new(io::stdin());
    if let Some((run_id, plan)) = first_start(&mut reader)? {
        serve_started(
            reader,
            &mut io::stdout().lock(),
            Mode::Simulator,
            run_id,
            plan,
            |_| {},
            ControlDrain::Detach,
        )?;
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn systemd_socket() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
pub(crate) fn systemd_socket() -> io::Result<()> {
    linux::physical_connection(linux::activated_stream()?, START_TIMEOUT)
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use isg_protocol::v04::WorkerHandshake;
    use std::io::Read;
    use std::mem::size_of_val;
    use std::os::fd::{FromRawFd, RawFd};
    use std::os::unix::net::UnixStream;

    const SYSTEMD_FD: RawFd = 3;

    struct StartReader {
        stream: UnixStream,
        deadline: Option<Instant>,
    }

    impl Read for StartReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Some(until) = self.deadline else {
                return self.stream.read(buffer);
            };
            loop {
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                self.stream.set_read_timeout(Some(remaining))?;
                let result = self.stream.read(buffer);
                if Instant::now() >= until {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                match result {
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue
                    }
                    other => return other,
                }
            }
        }
    }

    pub(super) fn physical_connection(mut stream: UnixStream, timeout: Duration) -> io::Result<()> {
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(timeout))?;
        let until = Instant::now() + timeout;
        let mut reader = BufReader::new(StartReader {
            stream: stream.try_clone()?,
            deadline: Some(until),
        });
        write_worker_message(&mut stream, &WorkerHandshake::Hello)?;
        // The challenge and Start share one deadline, including frames buffered by an
        // earlier read. The broker checks the credentials on both outgoing Hellos.
        match read_worker_message::<_, WorkerHandshake>(&mut reader) {
            Ok(Some(WorkerHandshake::Hello)) if Instant::now() < until => {}
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => return Ok(()),
            Err(error) => return Err(error),
        }
        write_worker_message(&mut stream, &WorkerHandshake::Hello)?;
        let (run_id, plan) = match first_start(&mut reader) {
            Ok(Some(start)) if Instant::now() < until => start,
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => return Ok(()),
            Err(error) => return Err(error),
        };
        reader.get_mut().stream.set_read_timeout(None)?;
        reader.get_mut().deadline = None;
        serve_started(
            reader,
            &mut stream,
            Mode::Hardware,
            run_id,
            plan,
            |stream| {
                // Wake the control reader even when the broker keeps its write side open.
                let _ = stream.shutdown(std::net::Shutdown::Both);
            },
            ControlDrain::Join,
        )
    }

    pub(super) fn handle_shutdown() -> io::Result<()> {
        extern "C" fn stop(_: libc::c_int) {
            SHUTTING_DOWN.store(true, Ordering::Relaxed);
        }
        // The signal handler only touches a lock-free atomic. The main thread observes it
        // before dispatch and during fence polling, while the protocol reader may block.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = stop as *const () as libc::sighandler_t;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        for signal in [libc::SIGTERM, libc::SIGINT] {
            if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn socket_integer(fd: RawFd, option: libc::c_int) -> io::Result<libc::c_int> {
        let mut value: libc::c_int = 0;
        let mut length = size_of_val(&value) as libc::socklen_t;
        // Both callers use int-valued Linux SOL_SOCKET options.
        if unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                option,
                (&mut value as *mut libc::c_int).cast(),
                &mut length,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        if length as usize != size_of_val(&value) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(value)
    }

    pub(super) fn validate_listen_env(
        listen_pid: Option<&str>,
        listen_fds: Option<&str>,
        expected_pid: u32,
    ) -> io::Result<()> {
        let owner = listen_pid.and_then(|pid| pid.parse::<u32>().ok());
        if owner != Some(expected_pid) || listen_fds != Some("1") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected one systemd descriptor for this process",
            ));
        }
        Ok(())
    }

    pub(super) fn validate_socket_kind(fd: RawFd) -> io::Result<()> {
        if socket_integer(fd, libc::SO_DOMAIN)? != libc::AF_UNIX
            || socket_integer(fd, libc::SO_TYPE)? != libc::SOCK_STREAM
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an accepted Unix stream",
            ));
        }
        Ok(())
    }

    pub(super) fn peer_credentials(fd: RawFd) -> io::Result<libc::ucred> {
        let mut peer = libc::ucred {
            pid: 0,
            uid: !0,
            gid: !0,
        };
        let mut length = size_of_val(&peer) as libc::socklen_t;
        // SO_PEERCRED returns the kernel-captured credentials of the connected peer.
        if unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut peer as *mut libc::ucred).cast(),
                &mut length,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        if length as usize != size_of_val(&peer) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "expected root broker peer",
            ));
        }
        Ok(peer)
    }

    pub(super) fn validate_peer_uid(
        peer: &libc::ucred,
        expected_uid: libc::uid_t,
    ) -> io::Result<()> {
        if peer.uid != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "expected root broker peer",
            ));
        }
        Ok(())
    }

    pub(super) fn activated_stream_with(
        listen_pid: Option<&str>,
        listen_fds: Option<&str>,
        expected_pid: u32,
        fd: RawFd,
        expected_peer_uid: libc::uid_t,
    ) -> io::Result<UnixStream> {
        validate_listen_env(listen_pid, listen_fds, expected_pid)?;
        validate_socket_kind(fd)?;
        // The activation contract transfers ownership of the verified open descriptor to us.
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        stream.peer_addr()?;
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let peer = peer_credentials(fd)?;
        validate_peer_uid(&peer, expected_peer_uid)?;
        Ok(stream)
    }

    pub(super) fn activated_stream() -> io::Result<UnixStream> {
        let listen_pid = std::env::var("LISTEN_PID").ok();
        let listen_fds = std::env::var("LISTEN_FDS").ok();
        activated_stream_with(
            listen_pid.as_deref(),
            listen_fds.as_deref(),
            std::process::id(),
            SYSTEMD_FD,
            0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::v04::{GpuVendor, StressWorkload};

    fn plan(workload: StressWorkload, words: u64) -> StressPlan {
        StressPlan {
            binding: GpuBinding {
                bdf: "0000:03:00.0".parse().unwrap(),
                uuid: Some("gpu-fixture".to_owned()),
                generation: u64::MAX,
                vendor: GpuVendor::Amd,
            },
            workload,
            expected_min_work: words,
            timeout_ms: 2000,
            seed: 0x5128_b3af,
            require_sim: true,
        }
    }

    #[test]
    fn simulator_ready_verified_batches_and_one_terminal_frame() {
        for workload in [StressWorkload::Vram, StressWorkload::Interconnect] {
            let plan = plan(workload, 4103);
            let binding = plan.binding.clone();
            let (_sender, receiver) = mpsc::sync_channel(1);
            let mut wire = Vec::new();
            let run_id = u64::MAX;
            run_job(&receiver, &mut wire, Mode::Simulator, run_id, plan).unwrap();
            let mut input = wire.as_slice();
            let events = [
                WorkerEvent::Ready {
                    run_id,
                    binding: binding.clone(),
                    backend: ComputeBackend::Simulator,
                },
                WorkerEvent::Progress {
                    run_id,
                    binding: binding.clone(),
                    completed_work: 4096,
                    data_errors: 0,
                },
                WorkerEvent::Progress {
                    run_id,
                    binding: binding.clone(),
                    completed_work: 4103,
                    data_errors: 0,
                },
                WorkerEvent::Final {
                    run_id,
                    binding,
                    completed_work: 4103,
                    data_errors: 0,
                    reason: TerminationReason::Completed,
                    measurement: None,
                },
            ];
            for expected in events {
                assert_eq!(read_worker_message(&mut input).unwrap(), Some(expected));
            }
            assert!(input.is_empty());
        }
    }

    #[test]
    fn cancellation_checks_every_identity_field() {
        let plan = plan(StressWorkload::Vram, 1);
        let run_id = 42;
        let mut mismatches = Vec::new();
        let mut wrong = plan.binding.clone();
        wrong.bdf = "0000:04:00.0".parse().unwrap();
        mismatches.push((run_id, wrong));
        let mut wrong = plan.binding.clone();
        wrong.uuid = None;
        mismatches.push((run_id, wrong));
        let mut wrong = plan.binding.clone();
        wrong.generation -= 1;
        mismatches.push((run_id, wrong));
        let mut wrong = plan.binding.clone();
        wrong.vendor = GpuVendor::Nvidia;
        mismatches.push((run_id, wrong));
        mismatches.push((run_id + 1, plan.binding.clone()));
        for (id, target) in mismatches {
            let (sender, receiver) = mpsc::sync_channel(1);
            sender
                .send(Ok(Some(WorkerRequest::Cancel {
                    run_id: id,
                    binding: target,
                })))
                .unwrap();
            assert_eq!(
                poll_control(&receiver, run_id, &plan.binding),
                Some(TerminationReason::ProtocolError)
            );
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        sender
            .send(Ok(Some(WorkerRequest::Cancel {
                run_id,
                binding: plan.binding.clone(),
            })))
            .unwrap();
        assert_eq!(
            poll_control(&receiver, run_id, &plan.binding),
            Some(TerminationReason::Cancelled)
        );
    }

    #[test]
    fn private_eof_and_bad_control_preserve_their_reasons() {
        let plan = plan(StressWorkload::Vram, 1);
        for (frame, reason) in [
            (Ok(None), TerminationReason::WorkerExit),
            (
                Err(io::ErrorKind::InvalidData.into()),
                TerminationReason::ProtocolError,
            ),
            (
                Err(io::ErrorKind::UnexpectedEof.into()),
                TerminationReason::ProtocolError,
            ),
            (
                Ok(Some(WorkerRequest::Start {
                    run_id: 2,
                    plan: plan.clone(),
                })),
                TerminationReason::ProtocolError,
            ),
        ] {
            let (sender, receiver) = mpsc::sync_channel(1);
            sender.send(frame).unwrap();
            let mut out = Vec::new();
            run_job(&receiver, &mut out, Mode::Simulator, 1, plan.clone()).unwrap();
            let mut bytes = out.as_slice();
            assert_eq!(
                read_worker_message(&mut bytes).unwrap(),
                Some(WorkerEvent::Final {
                    run_id: 1,
                    binding: plan.binding.clone(),
                    completed_work: 0,
                    data_errors: 0,
                    reason,
                    measurement: None,
                })
            );
            assert!(bytes.is_empty());
        }
    }

    #[test]
    fn simulator_retains_compared_work_on_cancel_and_respects_expired_deadline() {
        let plan = plan(StressWorkload::Interconnect, 9000);
        let last = std::cell::Cell::new(0);
        let result = Simulator::open(&plan).unwrap().execute(
            &plan,
            Instant::now() + Duration::from_secs(2),
            || (last.get() > 0).then_some(TerminationReason::Cancelled),
            |done, errors| {
                assert_eq!(errors, 0);
                last.set(done);
                true
            },
        );
        assert_eq!(
            (result.reason, result.completed_work, result.measurement),
            (TerminationReason::Cancelled, 4096, None)
        );
        let expired = Simulator::open(&plan).unwrap().execute(
            &plan,
            Instant::now(),
            || None,
            |_, _| panic!("published work past deadline"),
        );
        assert_eq!(
            (expired.reason, expired.completed_work),
            (TerminationReason::TimedOut, 0)
        );
    }

    #[test]
    fn serve_started_shuts_down_and_joins_control_thread_when_requested() {
        use std::io::Read;
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Condvar, Mutex,
        };

        struct BlockingReader {
            gate: Arc<(Mutex<bool>, Condvar)>,
            exited: Arc<AtomicBool>,
        }

        impl Read for BlockingReader {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                let (lock, condvar) = &*self.gate;
                let mut closed = lock.lock().unwrap();
                while !*closed {
                    closed = condvar.wait(closed).unwrap();
                }
                std::thread::sleep(Duration::from_millis(20));
                Ok(0)
            }
        }

        impl Drop for BlockingReader {
            fn drop(&mut self) {
                self.exited.store(true, Ordering::SeqCst);
            }
        }

        // Socket-style drain: shutdown_io runs after Final and control thread is joined.
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let exited = Arc::new(AtomicBool::new(false));
        let reader = BufReader::new(BlockingReader {
            gate: Arc::clone(&gate),
            exited: Arc::clone(&exited),
        });
        let shutdown_gate = Arc::clone(&gate);
        let mut wire = Vec::new();
        let mut wire_len_at_shutdown = 0usize;
        let plan_join = plan(StressWorkload::Vram, 1);
        serve_started(
            reader,
            &mut wire,
            Mode::Simulator,
            9,
            plan_join.clone(),
            |out| {
                wire_len_at_shutdown = out.len();
                let (lock, condvar) = &*shutdown_gate;
                *lock.lock().unwrap() = true;
                condvar.notify_all();
            },
            ControlDrain::Join,
        )
        .unwrap();
        assert!(exited.load(Ordering::SeqCst));
        assert!(wire_len_at_shutdown > 0);
        assert_eq!(wire_len_at_shutdown, wire.len());
        let mut input = wire.as_slice();
        assert_eq!(
            read_worker_message(&mut input).unwrap(),
            Some(WorkerEvent::Ready {
                run_id: 9,
                binding: plan_join.binding.clone(),
                backend: ComputeBackend::Simulator,
            })
        );
        assert_eq!(
            read_worker_message(&mut input).unwrap(),
            Some(WorkerEvent::Progress {
                run_id: 9,
                binding: plan_join.binding.clone(),
                completed_work: 1,
                data_errors: 0,
            })
        );
        assert_eq!(
            read_worker_message(&mut input).unwrap(),
            Some(WorkerEvent::Final {
                run_id: 9,
                binding: plan_join.binding.clone(),
                completed_work: 1,
                data_errors: 0,
                reason: TerminationReason::Completed,
                measurement: None,
            })
        );
        assert!(input.is_empty());

        // Stdio-style drain: returns promptly without deadlocking on an open reader.
        let open_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let open_exited = Arc::new(AtomicBool::new(false));
        let open_reader = BufReader::new(BlockingReader {
            gate: Arc::clone(&open_gate),
            exited: Arc::clone(&open_exited),
        });
        let mut stdio_wire = Vec::new();
        let start = Instant::now();
        serve_started(
            open_reader,
            &mut stdio_wire,
            Mode::Simulator,
            10,
            plan(StressWorkload::Interconnect, 1),
            |_| {},
            ControlDrain::Detach,
        )
        .unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(!open_exited.load(Ordering::SeqCst));
        // Release the background reader cleanly at test teardown.
        let (lock, condvar) = &*open_gate;
        *lock.lock().unwrap() = true;
        condvar.notify_all();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn physical_handshake_precedes_rejection_of_simulator_request() {
        use isg_protocol::v04::WorkerHandshake;
        use std::os::unix::net::UnixStream;
        let (worker, mut broker) = UnixStream::pair().unwrap();
        broker
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut responses = BufReader::new(broker.try_clone().unwrap());
        let task = std::thread::spawn(|| linux::physical_connection(worker, START_TIMEOUT));
        assert_eq!(
            read_worker_message(&mut responses).unwrap(),
            Some(WorkerHandshake::Hello)
        );
        write_worker_message(&mut broker, &WorkerHandshake::Hello).unwrap();
        assert_eq!(
            read_worker_message(&mut responses).unwrap(),
            Some(WorkerHandshake::Hello)
        );
        let plan = plan(StressWorkload::Vram, 1);
        let expected = WorkerEvent::Final {
            run_id: 7,
            binding: plan.binding.clone(),
            completed_work: 0,
            data_errors: 0,
            reason: TerminationReason::Unsupported,
            measurement: None,
        };
        write_worker_message(&mut broker, &WorkerRequest::Start { run_id: 7, plan }).unwrap();
        assert_eq!(read_worker_message(&mut responses).unwrap(), Some(expected));
        task.join().unwrap().unwrap();
        assert!(read_worker_message::<_, WorkerEvent>(&mut responses)
            .unwrap()
            .is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn trickled_start_cannot_extend_the_hello_deadline() {
        use isg_protocol::v04::WorkerHandshake;
        use std::os::unix::net::UnixStream;
        let (worker, mut broker) = UnixStream::pair().unwrap();
        broker
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut responses = BufReader::new(broker.try_clone().unwrap());
        let task =
            std::thread::spawn(|| linux::physical_connection(worker, Duration::from_millis(300)));
        assert_eq!(
            read_worker_message(&mut responses).unwrap(),
            Some(WorkerHandshake::Hello)
        );
        write_worker_message(&mut broker, &WorkerHandshake::Hello).unwrap();
        assert_eq!(
            read_worker_message(&mut responses).unwrap(),
            Some(WorkerHandshake::Hello)
        );
        let start = WorkerRequest::Start {
            run_id: 7,
            plan: plan(StressWorkload::Vram, 1),
        };
        let trickle = std::thread::spawn(move || {
            for _ in 0..25 {
                if broker.write_all(b" ").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = write_worker_message(&mut broker, &start);
        });
        task.join().unwrap().unwrap();
        // Without the absolute budget the complete Start would yield a typed Final.
        match read_worker_message::<_, WorkerEvent>(&mut responses) {
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
            other => panic!("unexpected reply after the Start deadline: {other:?}"),
        }
        trickle.join().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn activated_stream_validates_listen_pid_and_listen_fds() {
        linux::validate_listen_env(Some("4242"), Some("1"), 4242).unwrap();
        for (pid, fds) in [
            (None, Some("1")),
            (Some(""), Some("1")),
            (Some("0"), Some("1")),
            (Some("4243"), Some("1")),
            (Some("not-a-pid"), Some("1")),
            (Some(" 4242"), Some("1")),
            (Some("4242"), None),
            (Some("4242"), Some("")),
            (Some("4242"), Some("0")),
            (Some("4242"), Some("2")),
            (Some("4242"), Some(" 1")),
            (Some("4242"), Some("one")),
        ] {
            let err = linux::validate_listen_env(pid, fds, 4242).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{pid:?} {fds:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn activated_stream_validates_socket_domain_type_cloexec_and_peercred() {
        use std::io::Read;
        use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
        use std::os::unix::net::{UnixDatagram, UnixStream};

        let pid = std::process::id();
        let pid_str = pid.to_string();
        let euid = unsafe { libc::geteuid() };

        // Connected AF_UNIX SOCK_STREAM passes socket kind validation.
        let (stream_a, _stream_b) = UnixStream::pair().unwrap();
        linux::validate_socket_kind(stream_a.as_raw_fd()).unwrap();

        // AF_UNIX SOCK_DGRAM fails SO_TYPE check without closing the caller's fd.
        let (dgram_a, _dgram_b) = UnixDatagram::pair().unwrap();
        assert_eq!(
            linux::validate_socket_kind(dgram_a.as_raw_fd())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            linux::activated_stream_with(Some(&pid_str), Some("1"), pid, dgram_a.as_raw_fd(), euid)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_ne!(
            unsafe { libc::fcntl(dgram_a.as_raw_fd(), libc::F_GETFD) },
            -1
        );

        // AF_INET SOCK_STREAM fails SO_DOMAIN check.
        let raw_inet =
            unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        assert!(raw_inet >= 0, "create AF_INET socket");
        let inet_fd = unsafe { OwnedFd::from_raw_fd(raw_inet) };
        assert_eq!(
            linux::validate_socket_kind(inet_fd.as_raw_fd())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        // Non-socket pipe fd fails getsockopt with ENOTSOCK.
        let mut pipe_fds = [-1; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let pipe_read = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
        let _pipe_write = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };
        assert_eq!(
            linux::validate_socket_kind(pipe_read.as_raw_fd())
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ENOTSOCK)
        );

        // Invalid descriptor fails with EBADF.
        assert_eq!(
            linux::validate_socket_kind(-1).unwrap_err().raw_os_error(),
            Some(libc::EBADF)
        );

        // Unconnected AF_UNIX SOCK_STREAM fails peer_addr() with ENOTCONN and closes the fd.
        let raw_unconn =
            unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        assert!(raw_unconn >= 0, "create unconnected AF_UNIX socket");
        let err = linux::activated_stream_with(Some(&pid_str), Some("1"), pid, raw_unconn, euid)
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOTCONN));

        // LISTEN_PID / LISTEN_FDS mismatch rejects before taking ownership of fd.
        let (keep_a, _keep_b) = UnixStream::pair().unwrap();
        assert_eq!(
            linux::activated_stream_with(
                Some(&pid.wrapping_add(1).to_string()),
                Some("1"),
                pid,
                keep_a.as_raw_fd(),
                euid,
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_ne!(
            unsafe { libc::fcntl(keep_a.as_raw_fd(), libc::F_GETFD) },
            -1
        );

        // Pure SO_PEERCRED UID helper check for root (0) vs non-root.
        let root_cred = libc::ucred {
            pid: 1,
            uid: 0,
            gid: 0,
        };
        linux::validate_peer_uid(&root_cred, 0).unwrap();
        for bad_uid in [1000, u32::MAX] {
            let bad_cred = libc::ucred {
                pid: 1,
                uid: bad_uid,
                gid: bad_uid,
            };
            assert_eq!(
                linux::validate_peer_uid(&bad_cred, 0).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }

        // End-to-end connected stream: clears CLOEXEC first, verifies activated_stream_with
        // restores FD_CLOEXEC, verifies SO_PEERCRED uid match, and passes data cleanly.
        let (worker, mut broker) = UnixStream::pair().unwrap();
        let worker_fd = worker.into_raw_fd();
        assert_ne!(unsafe { libc::fcntl(worker_fd, libc::F_SETFD, 0) }, -1);
        let mut accepted =
            linux::activated_stream_with(Some(&pid_str), Some("1"), pid, worker_fd, euid)
                .expect("accept connected stream matching peer uid");
        let flags = unsafe { libc::fcntl(accepted.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && (flags & libc::FD_CLOEXEC) != 0);
        broker.write_all(b"ok").unwrap();
        let mut buf = [0u8; 2];
        accepted.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ok");

        // Mismatched SO_PEERCRED UID is rejected with PermissionDenied.
        let (worker_bad, _broker_bad) = UnixStream::pair().unwrap();
        assert_eq!(
            linux::activated_stream_with(
                Some(&pid_str),
                Some("1"),
                pid,
                worker_bad.into_raw_fd(),
                euid.wrapping_add(1),
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::PermissionDenied
        );
        if euid != 0 {
            let (worker_nonroot, _broker_nonroot) = UnixStream::pair().unwrap();
            assert_eq!(
                linux::activated_stream_with(
                    Some(&pid_str),
                    Some("1"),
                    pid,
                    worker_nonroot.into_raw_fd(),
                    0,
                )
                .unwrap_err()
                .kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }
}
