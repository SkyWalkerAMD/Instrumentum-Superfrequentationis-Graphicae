use std::{
    io,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};

const CLEANUP_GRACE: Duration = Duration::from_secs(1);

enum Notice {
    ControlEnded,
    Finished,
}

pub(crate) struct Watchdog(Sender<Notice>);

impl Watchdog {
    pub(crate) fn arm(job_duration: Duration) -> io::Result<Self> {
        let (send, receive) = mpsc::channel();
        let deadline = Instant::now() + job_duration + CLEANUP_GRACE;
        std::thread::Builder::new()
            .name("worker-watchdog".into())
            .spawn(move || {
                if needs_exit(receive, deadline, CLEANUP_GRACE) {
                    // A blocked ICD call, output pipe or driver destructor cannot keep the
                    // one-job process alive after the broker vanished or the deadline expired.
                    crate::job::exit_after_abandon(1);
                }
            })?;
        Ok(Self(send))
    }

    pub(crate) fn control_ended(&self) -> impl FnOnce() + Send + 'static {
        let send = self.0.clone();
        move || {
            let _ = send.send(Notice::ControlEnded);
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        let _ = self.0.send(Notice::Finished);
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
}
