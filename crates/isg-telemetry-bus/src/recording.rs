//! A bounded disk recorder. Publication never performs filesystem I/O or waits
//! for storage. Control calls may block and belong on a separate RPC worker.
mod spool;

use crate::replay::{io_error, visit};
use isg_protocol::{
    ErrorKind, IsgError, IsgResult, Reading, RecordPage, RecordReadParams, RecordStartParams,
    RecordStatus, RecordedSample, RecordingEvent, RecordingLine, Sample, TelemetryFrame,
    RECORDING_VERSION_V1, RECORDING_VERSION_V2,
};
use spool::{gap, Spool};
use std::collections::VecDeque;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_RECORD_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_RECORD_PAGE: u16 = 8192;
const QUEUE_SIZE: usize = 64;
const MAX_SAMPLES: usize = 2048;
const MAX_GPU_DEVICES: usize = 64;

fn conflict(message: &str) -> IsgError {
    IsgError::new(ErrorKind::Conflict, message)
}

fn private_dir(dir: &Path) -> IsgResult<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io_error(e)),
    }
    let meta = fs::symlink_metadata(dir).map_err(io_error)?;
    if !meta.is_dir() {
        return Err(IsgError::invalid(
            "recording storage must be a private directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "recording directory requires exclusive owner access",
            ));
        }
    }
    Ok(())
}

fn private_options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC);
    }
    opts
}

fn check_private_file(meta: &fs::Metadata) -> IsgResult<()> {
    if !meta.is_file() {
        return Err(IsgError::invalid("unexpected recording storage entry"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw()
            || meta.mode() & 0o077 != 0
            || meta.nlink() != 1
        {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "recording file requires exclusive owner access",
            ));
        }
    }
    Ok(())
}

fn read_private_file(path: &Path) -> IsgResult<File> {
    let file = private_options()
        .write(false)
        .open(path)
        .map_err(io_error)?;
    let meta = file.metadata().map_err(io_error)?;
    check_private_file(&meta)?;
    if meta.len() > MAX_RECORD_BYTES {
        return Err(IsgError::invalid("recording exceeds storage limit"));
    }
    Ok(file)
}

fn storage_path(dir: &Path) -> IsgResult<PathBuf> {
    let path = std::path::absolute(dir).map_err(io_error)?;
    let name = path
        .file_name()
        .ok_or_else(|| IsgError::invalid("recordings need a dedicated subdirectory"))?;
    let parent = fs::canonicalize(
        path.parent()
            .ok_or_else(|| IsgError::invalid("missing storage parent"))?,
    )
    .map_err(io_error)?;
    #[cfg(unix)]
    for ancestor in parent.ancestors() {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(ancestor).map_err(io_error)?;
        if !meta.is_dir()
            || (meta.uid() != 0 && meta.uid() != nix::unistd::geteuid().as_raw())
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "recording storage has an untrusted parent",
            ));
        }
    }
    Ok(parent.join(name))
}

fn file_path(dir: &Path, id: u64, ext: &str) -> PathBuf {
    dir.join(format!("capture-{id}.{ext}"))
}

fn bounded_sample(s: &Sample) -> bool {
    let key = &s.key;
    [
        &key.provider,
        &key.device_id,
        &key.channel_id,
        &key.metric,
        &key.unit,
        &s.provider_epoch,
    ]
    .into_iter()
    .all(|s| s.len() <= 256)
        && s.value.is_none_or(f64::is_finite)
}

fn bounded_reading(r: &Reading) -> bool {
    let key = &r.key;
    [
        &key.provider,
        &key.device_id,
        &key.channel_id,
        &key.metric,
        &key.unit,
        &r.provider_epoch,
    ]
    .into_iter()
    .all(|s| s.len() <= 256)
        && r.value.is_none_or(f64::is_finite)
}

pub(crate) fn event_fits(event: &RecordingEvent) -> bool {
    match event {
        RecordingEvent::Frame { samples, .. } => {
            samples.len() <= MAX_SAMPLES && samples.iter().all(|s| bounded_sample(&s.sample))
        }
        RecordingEvent::Scanner { progress } => {
            progress.anchors.len() <= 4
                && progress.reason.as_ref().is_none_or(|s| s.len() <= 1024)
                && progress.curve.as_ref().is_none_or(|c| {
                    c.points.len() <= 256
                        && c.points.iter().all(|p| {
                            p.mv.is_finite() && p.base_mhz.is_finite() && p.offset_mhz.is_finite()
                        })
                })
        }
        RecordingEvent::Safeguard { connector, .. } => connector.len() <= 256,
        RecordingEvent::Gap { dropped } => *dropped != 0,
        RecordingEvent::GpuObservations { observations } => {
            if observations.validate().is_err() || observations.devices.len() > MAX_GPU_DEVICES {
                return false;
            }
            let mut total_readings = 0usize;
            for device in &observations.devices {
                if device.provider.len() > 256 {
                    return false;
                }
                total_readings = total_readings.saturating_add(device.readings.len());
                if total_readings > MAX_SAMPLES || !device.readings.iter().all(bounded_reading) {
                    return false;
                }
            }
            true
        }
        RecordingEvent::StressStatus { status } => status.validate().is_ok(),
    }
}

struct Counters {
    id: u64,
    version: u32,
    accepting: RwLock<bool>,
    finished: AtomicBool,
    bytes: AtomicU64,
    dropped: AtomicU64,
    missing: AtomicU64,
    failure: Mutex<Option<IsgError>>,
}

impl Counters {
    fn new(id: u64, version: u32, bytes: u64, dropped: u64, finished: bool) -> Self {
        Self {
            id,
            version,
            accepting: RwLock::new(!finished),
            finished: AtomicBool::new(finished),
            bytes: AtomicU64::new(bytes),
            dropped: AtomicU64::new(dropped),
            missing: AtomicU64::new(0),
            failure: Mutex::new(None),
        }
    }

    fn status(&self) -> IsgResult<RecordStatus> {
        let active = !self.finished.load(Ordering::Acquire);
        if let Some(e) = &*self.failure.lock().unwrap() {
            return Err(e.clone());
        }
        Ok(RecordStatus {
            recording_id: self.id,
            active,
            bytes: self.bytes.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            version: (self.version == RECORDING_VERSION_V2).then_some(RECORDING_VERSION_V2),
        })
    }

    fn note_loss(&self) {
        add(&self.dropped, 1);
        add(&self.missing, 1);
    }
}

fn add(counter: &AtomicU64, delta: u64) {
    if delta > 0 {
        let mut n = counter.load(Ordering::Relaxed);
        while let Err(actual) = counter.compare_exchange_weak(
            n,
            n.saturating_add(delta),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            n = actual;
        }
    }
}

struct Input {
    line: RecordingLine,
    lost_before: u64,
}

struct Ingress {
    tx: SyncSender<Input>,
    counters: Arc<Counters>,
}

struct Session {
    counters: Arc<Counters>,
    worker: Option<JoinHandle<()>>,
}

impl Session {
    fn join(&mut self) -> IsgResult<()> {
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| IsgError::new(ErrorKind::Internal, "recording worker failed"))?;
        }
        Ok(())
    }
}

struct Store {
    dir: PathBuf,
    // At most one previous completed capture plus the current capture.
    sessions: Mutex<VecDeque<Session>>,
    input: RwLock<Option<Ingress>>,
    _lock: File,
}

impl Drop for Store {
    fn drop(&mut self) {
        self.input.get_mut().unwrap().take();
        for s in self.sessions.get_mut().unwrap() {
            let _ = s.join();
        }
    }
}

#[derive(Clone)]
pub struct Recorder(Arc<Store>);

fn recover(dir: &Path) -> IsgResult<VecDeque<Session>> {
    let mut complete = Vec::new();
    for entry in fs::read_dir(dir).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let name = entry.file_name();
        let Some((digits, ext)) = name
            .to_str()
            .and_then(|s| s.strip_prefix("capture-"))
            .and_then(|s| s.split_once('.'))
        else {
            continue;
        };
        let Some(id) = digits
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && n.to_string() == digits)
        else {
            continue;
        };
        if !matches!(ext, "part" | "jsonl") {
            continue;
        }
        check_private_file(&fs::symlink_metadata(entry.path()).map_err(io_error)?)?;
        if ext == "part" {
            // The exclusive store lock proves that an interrupted writer has exited.
            fs::remove_file(entry.path()).map_err(io_error)?;
        } else {
            complete.push(id);
        }
    }
    complete.sort_unstable();
    let old = complete.len().saturating_sub(2);
    for id in complete.drain(..old) {
        fs::remove_file(file_path(dir, id, "jsonl")).map_err(io_error)?;
    }
    let mut sessions = VecDeque::new();
    for id in complete {
        let file = read_private_file(&file_path(dir, id, "jsonl"))?;
        let bytes = file.metadata().map_err(io_error)?.len();
        let mut dropped = 0u64;
        let version = visit(file, |line| {
            if let RecordingEvent::Gap { dropped: n } = line.event {
                dropped = dropped.saturating_add(n);
            }
        })?
        .unwrap_or(RECORDING_VERSION_V1);
        sessions.push_back(Session {
            counters: Arc::new(Counters::new(id, version, bytes, dropped, true)),
            worker: None,
        });
    }
    Ok(sessions)
}

impl Recorder {
    pub fn new(dir: PathBuf) -> IsgResult<Self> {
        let dir = storage_path(&dir)?;
        private_dir(&dir)?;
        let lock = private_options()
            .create(true)
            .truncate(false)
            .open(dir.join("store.lock"))
            .map_err(io_error)?;
        check_private_file(&lock.metadata().map_err(io_error)?)?;
        lock.try_lock()
            .map_err(|_| conflict("recording storage is already locked"))?;
        let sessions = recover(&dir)?;
        Ok(Self(Arc::new(Store {
            dir,
            sessions: Mutex::new(sessions),
            input: RwLock::new(None),
            _lock: lock,
        })))
    }

    pub fn start(&self, options: RecordStartParams) -> IsgResult<RecordStatus> {
        if !matches!(options.version, RECORDING_VERSION_V1 | RECORDING_VERSION_V2) {
            return Err(IsgError::invalid("recording version must be 1 or 2"));
        }
        if !(1..=86400).contains(&options.max_duration_secs)
            || !(1024..=MAX_RECORD_BYTES).contains(&options.max_bytes)
        {
            return Err(IsgError::invalid(
                "recording limits must be 1..86400 seconds and 1024..67108864 bytes",
            ));
        }
        let mut sessions = self.0.sessions.lock().unwrap();
        let mut next = 1;
        if let Some(last) = sessions.back_mut() {
            if !last.counters.finished.load(Ordering::Acquire) {
                return Err(conflict("recording already active"));
            }
            last.join()?;
            next = last
                .counters
                .id
                .checked_add(1)
                .ok_or_else(|| IsgError::invalid("recording IDs exhausted"))?;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| IsgError::new(ErrorKind::Io, e.to_string()))?;
        let id = next.max(
            u64::try_from(now.as_millis()).map_err(|_| IsgError::invalid("invalid wall clock"))?,
        );
        let dir = self.0.dir.clone();
        while sessions.len() >= 2 {
            let old = &sessions[0];
            match fs::remove_file(file_path(&dir, old.counters.id, "jsonl")) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_error(e)),
            }
            sessions.pop_front();
        }
        let file = private_options()
            .create_new(true)
            .open(file_path(&dir, id, "part"))
            .map_err(io_error)?;
        let counters = Arc::new(Counters::new(id, options.version, 0, 0, false));
        let (tx, rx) = mpsc::sync_channel(QUEUE_SIZE);
        let worker_counters = counters.clone();
        let deadline = Instant::now() + Duration::from_secs(u64::from(options.max_duration_secs));
        let worker = thread::Builder::new()
            .name("isg-record".into())
            .spawn(move || {
                let result = write_recording(
                    file,
                    options.max_bytes,
                    options.version,
                    deadline,
                    rx,
                    &worker_counters,
                )
                .and_then(|()| {
                    fs::rename(file_path(&dir, id, "part"), file_path(&dir, id, "jsonl"))
                        .map_err(io_error)
                });
                *worker_counters.accepting.write().unwrap() = false;
                if let Err(e) = result {
                    *worker_counters.failure.lock().unwrap() = Some(e);
                    let _ = fs::remove_file(file_path(&dir, id, "part"));
                }
                worker_counters.finished.store(true, Ordering::Release);
            })
            .map_err(|e| {
                let _ = fs::remove_file(file_path(&self.0.dir, id, "part"));
                io_error(e)
            })?;
        *self.0.input.write().unwrap() = Some(Ingress {
            tx,
            counters: counters.clone(),
        });
        sessions.push_back(Session {
            counters: counters.clone(),
            worker: Some(worker),
        });
        counters.status()
    }

    pub fn stop(&self) -> IsgResult<RecordStatus> {
        let mut sessions = self.0.sessions.lock().unwrap();
        self.0.input.write().unwrap().take();
        if let Some(last) = sessions.back_mut() {
            last.join()?;
            return last.counters.status();
        }
        Ok(idle())
    }

    pub fn status(&self) -> IsgResult<RecordStatus> {
        self.0
            .sessions
            .lock()
            .unwrap()
            .back()
            .map_or_else(|| Ok(idle()), |s| s.counters.status())
    }

    pub fn active_session(&self) -> Option<(u64, u32)> {
        let lock = self.0.input.try_read().ok()?;
        let input = lock.as_ref()?;
        let accepting = input.counters.accepting.try_read().ok()?;
        (*accepting).then_some((input.counters.id, input.counters.version))
    }

    pub fn is_recording_v2(&self) -> bool {
        self.active_session()
            .is_some_and(|(_, version)| version == RECORDING_VERSION_V2)
    }

    fn submit(&self, make: impl FnOnce(u32) -> Submission) {
        let Ok(lock) = self.0.input.try_read() else {
            return;
        };
        let Some(input) = &*lock else {
            return;
        };
        let stats = &input.counters;
        let Ok(accepting) = stats.accepting.try_read() else {
            return;
        };
        if !*accepting {
            return;
        }
        let line = match make(stats.version) {
            Submission::Line(line) => line,
            Submission::Ignore => return,
            Submission::Drop => {
                stats.note_loss();
                return;
            }
        };
        let lost_before = stats.missing.swap(0, Ordering::AcqRel);
        if input.tx.try_send(Input { line, lost_before }).is_err() {
            add(&stats.missing, lost_before);
            stats.note_loss();
        }
    }

    pub fn publish(&self, mut line: RecordingLine) {
        self.submit(|version| {
            if line.validate().is_err() {
                return Submission::Drop;
            }
            if line.event.min_version() > version {
                return Submission::Ignore;
            }
            if line.version == RECORDING_VERSION_V1 && version == RECORDING_VERSION_V2 {
                line.version = version;
            }
            if line.version == version && event_fits(&line.event) {
                Submission::Line(line)
            } else {
                Submission::Drop
            }
        });
    }

    pub fn publish_event(&self, at_mono_ns: u64, event: RecordingEvent) {
        self.submit(|version| {
            if event.min_version() > version {
                return Submission::Ignore;
            }
            let line = RecordingLine {
                version,
                at_mono_ns,
                event,
            };
            if line.validate().is_ok() && event_fits(&line.event) {
                Submission::Line(line)
            } else {
                Submission::Drop
            }
        });
    }

    pub fn publish_frame(&self, frame: &TelemetryFrame) {
        self.submit(|version| {
            if frame.samples.len() > MAX_SAMPLES || !frame.samples.iter().all(bounded_sample) {
                return Submission::Drop;
            }
            let samples = frame
                .samples
                .iter()
                .map(|sample| RecordedSample {
                    ttl_ms: sample.ttl_ns.div_ceil(1_000_000),
                    sample: sample.clone(),
                })
                .collect();
            Submission::Line(RecordingLine {
                version,
                at_mono_ns: frame.published_at_mono_ns,
                event: RecordingEvent::Frame {
                    bus_epoch: frame.bus_epoch,
                    frame_seq: frame.frame_seq,
                    samples,
                },
            })
        });
    }

    pub fn read(&self, page: &RecordReadParams) -> IsgResult<RecordPage> {
        if !(1..=MAX_RECORD_PAGE).contains(&page.limit) {
            return Err(IsgError::invalid("record page must be 1..8192 bytes"));
        }
        let sessions = self.0.sessions.lock().unwrap();
        let session = sessions
            .iter()
            .find(|s| s.counters.id == page.recording_id)
            .ok_or_else(|| IsgError::new(ErrorKind::Unavailable, "unknown recording ID"))?;
        let status = session.counters.status()?;
        if status.active {
            return Err(conflict("recording is still active"));
        }
        if page.offset > status.bytes {
            return Err(IsgError::invalid("offset past end of recording"));
        }
        let mut file = read_private_file(&file_path(&self.0.dir, page.recording_id, "jsonl"))?;
        let metadata = file.metadata().map_err(io_error)?;
        if metadata.len() != status.bytes {
            return Err(IsgError::invalid("recording size changed"));
        }
        let length = (status.bytes - page.offset).min(u64::from(page.limit));
        file.seek(SeekFrom::Start(page.offset)).map_err(io_error)?;
        let mut data = vec![0; length as usize];
        file.read_exact(&mut data).map_err(io_error)?;
        Ok(RecordPage {
            recording_id: page.recording_id,
            next_offset: page.offset + length,
            data,
            eof: page.offset + length == status.bytes,
        })
    }
}

enum Submission {
    Line(RecordingLine),
    Ignore,
    Drop,
}

fn idle() -> RecordStatus {
    RecordStatus {
        recording_id: 0,
        active: false,
        bytes: 0,
        dropped: 0,
        version: None,
    }
}

fn write_recording(
    file: File,
    max_bytes: u64,
    version: u32,
    deadline: Instant,
    rx: Receiver<Input>,
    counters: &Counters,
) -> IsgResult<()> {
    let mut spool = Spool::new(file, max_bytes, version);
    let mut pending = 0u64;
    let mut expired = false;
    loop {
        let now = Instant::now();
        let next = if now >= deadline {
            if !expired {
                // Wait for in-flight, already admitted publishers before draining
                // the fixed queue. New publishers always use a nonblocking try_read.
                *counters.accepting.write().unwrap() = false;
                expired = true;
            }
            rx.try_recv().ok()
        } else {
            match rx.recv_timeout(deadline - now) {
                Ok(input) => Some(input),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => None,
            }
        };
        let Some(Input { line, lost_before }) = next else {
            break;
        };
        pending = pending.saturating_add(lost_before);
        if line.at_mono_ns < spool.last_ns {
            pending = pending.saturating_add(1);
            add(&counters.dropped, 1);
            continue;
        }
        if pending != 0 {
            let gap_at = spool.last_ns.saturating_add(1).min(line.at_mono_ns);
            let evicted = spool
                .append(&gap(
                    version,
                    if spool.bytes == 0 {
                        line.at_mono_ns
                    } else {
                        gap_at
                    },
                    pending,
                ))?
                .expect("gap fits minimum capacity");
            add(&counters.dropped, evicted);
            pending = 0;
        }
        match spool.append(&line)? {
            Some(evicted) => {
                let explicit = match line.event {
                    RecordingEvent::Gap { dropped } => dropped,
                    _ => 0,
                };
                add(&counters.dropped, evicted.saturating_add(explicit));
            }
            None => {
                pending += 1;
                add(&counters.dropped, 1);
            }
        }
        counters.bytes.store(spool.bytes, Ordering::Relaxed);
    }
    pending = pending.saturating_add(counters.missing.swap(0, Ordering::AcqRel));
    if pending != 0 {
        let evicted = spool
            .append(&gap(version, spool.last_ns, pending))?
            .expect("gap fits minimum capacity");
        add(&counters.dropped, evicted);
    }
    counters.bytes.store(spool.bytes, Ordering::Relaxed);
    spool.finish()
}
