use crate::ipc::{Answer, Reply};
use crate::service::{conflict, encode};
use isg_protocol::*;
use isg_telemetry_bus::Recorder;
use std::{
    path::PathBuf,
    sync::{mpsc, Arc, OnceLock},
    thread,
};

/// Storage RPCs share a bounded, ordered queue. A stopped or slow file never owns
/// the GPU coordinator, including while a client is exporting a large recording.
#[derive(Default)]
pub(crate) struct Recording {
    storage: Arc<OnceLock<IsgResult<Recorder>>>,
    requests: Option<mpsc::SyncSender<(V03Command, Reply)>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Recording {
    pub(crate) fn new(dir: PathBuf) -> Self {
        let mut recording = Self::default();
        let (requests, queue) = mpsc::sync_channel::<(V03Command, Reply)>(8);
        let storage = recording.storage.clone();
        let worker = thread::Builder::new()
            .name("isg-record-rpc".into())
            .spawn(move || {
                let ready = storage.get_or_init(|| Recorder::new(dir));
                if let Err(e) = ready {
                    tracing::warn!(error=%e,"recording storage unavailable");
                }
                while let Ok((method, reply)) = queue.recv() {
                    let result =
                        ready
                            .as_ref()
                            .map_err(Clone::clone)
                            .and_then(|files| match method {
                                V03Command::RecordStart(p) => files.start(p).and_then(encode),
                                V03Command::RecordStop(_) => files.stop().and_then(encode),
                                V03Command::RecordStatus(_) => files.status().and_then(encode),
                                V03Command::RecordRead(p) => files.read(&p).and_then(encode),
                                _ => Err(IsgError::invalid("unknown recording operation")),
                            });
                    let _ = reply.send(result.map(Answer::Json));
                }
                if let Ok(files) = ready {
                    if files.status().is_ok_and(|s| s.active) {
                        if let Err(e) = files.stop() {
                            tracing::warn!(error=%e,"closing recording");
                        }
                    }
                }
            });
        match worker {
            Ok(worker) => {
                recording.requests = Some(requests);
                recording.worker = Some(worker);
            }
            Err(e) => tracing::warn!(error=%e,"recording worker unavailable"),
        }
        recording
    }

    pub(crate) fn publish(&self, event: RecordingLine) {
        if let Some(Ok(files)) = self.storage.get() {
            files.publish(event);
        }
    }

    pub(crate) fn publish_frame(&self, frame: &TelemetryFrame) {
        if let Some(Ok(files)) = self.storage.get() {
            files.publish_frame(frame);
        }
    }

    pub(crate) fn submit(&self, method: V03Command, reply: Reply) {
        let Some(sender) = &self.requests else {
            let _ = reply.send(Err(IsgError::new(
                ErrorKind::Unavailable,
                "recording worker unavailable",
            )));
            return;
        };
        if let Err(err) = sender.try_send((method, reply)) {
            let (reply, msg) = match err {
                mpsc::TrySendError::Full((_, r)) => (r, "recording operation queue is full"),
                mpsc::TrySendError::Disconnected((_, r)) => (r, "recording worker disconnected"),
            };
            let _ = reply.send(Err(conflict(msg)));
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
