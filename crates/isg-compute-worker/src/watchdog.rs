use std::{
    io,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const CLEANUP_GRACE: Duration = Duration::from_secs(1);

enum Notice {
    ControlEnded,
    Finished,
}

pub(crate) struct Watchdog {
    send: Sender<Notice>,
    thread: Option<JoinHandle<()>>,
}

impl Watchdog {
    pub(crate) fn arm(job_duration: Duration) -> io::Result<Self> {
        Self::arm_with(
            job_duration,
            CLEANUP_GRACE,
            || {
                // A blocked ICD call, output pipe or driver destructor cannot keep the
                // one-job process alive after the broker vanished or the deadline expired.
                crate::job::exit_after_abandon(1);
            },
            || {},
        )
    }

    fn arm_with(
        job_duration: Duration,
        grace: Duration,
        on_timeout: impl FnOnce() + Send + 'static,
        on_exit: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        let (send, receive) = mpsc::channel();
        let deadline = Instant::now() + job_duration + grace;
        let thread = std::thread::Builder::new()
            .name("worker-watchdog".into())
            .spawn(move || {
                if needs_exit(receive, deadline, grace) {
                    on_timeout();
                }
                on_exit();
            })?;
        Ok(Self {
            send,
            thread: Some(thread),
        })
    }

    pub(crate) fn control_ended(&self) -> impl FnOnce() + Send + 'static {
        let send = self.send.clone();
        move || {
            let _ = send.send(Notice::ControlEnded);
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        let _ = self.send.send(Notice::Finished);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn needs_exit(receive: Receiver<Notice>, mut deadline: Instant, grace: Duration) -> bool {
    loop {
        match receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Notice::ControlEnded) => deadline = deadline.min(Instant::now() + grace),
            Ok(Notice::Finished) | Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => return true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stalled_job_has_a_deadline_even_with_the_broker_connected() {
        let (_send, receive) = mpsc::channel();
        assert!(needs_exit(receive, Instant::now(), Duration::ZERO));
    }

    #[test]
    fn control_eof_expires_grace_unless_cleanup_completes() {
        for finished in [false, true] {
            let (send, receive) = mpsc::channel();
            send.send(Notice::ControlEnded).unwrap();
            if finished {
                send.send(Notice::Finished).unwrap();
            }
            assert_eq!(
                needs_exit(
                    receive,
                    Instant::now() + Duration::from_secs(60),
                    Duration::ZERO
                ),
                !finished
            );
        }
    }

    #[test]
    fn drop_joins_watchdog_thread_promptly_after_completion() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let timed_out = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let timed_out_flag = Arc::clone(&timed_out);
        let exited_flag = Arc::clone(&exited);
        let watchdog = Watchdog::arm_with(
            Duration::from_secs(60),
            CLEANUP_GRACE,
            move || timed_out_flag.store(true, Ordering::SeqCst),
            move || {
                std::thread::sleep(Duration::from_millis(20));
                exited_flag.store(true, Ordering::SeqCst);
            },
        )
        .unwrap();
        let control_ended = watchdog.control_ended();
        control_ended();
        let start = Instant::now();
        drop(watchdog);
        assert!(exited.load(Ordering::SeqCst));
        assert!(!timed_out.load(Ordering::SeqCst));
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
