use super::*;
use crate::scan_device::ScanOp;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Call {
    Open,
    Now,
    Boot,
    Enforced {
        bdf: PciBdf,
    },
    Devices,
    Verify {
        identity: DeviceIdentity,
    },
    Read {
        bdf: PciBdf,
        field: Field,
        transaction: String,
    },
    Write {
        bdf: PciBdf,
        setting: Setting,
        transaction: String,
    },
    Scan {
        identity: DeviceIdentity,
        command: ScanOp,
    },
    VfRead {
        identity: DeviceIdentity,
        domain: VfDomain,
        table: VfTable,
        cache_ttl_ms: u64,
    },
    VfWrite {
        identity: DeviceIdentity,
        domain: VfDomain,
        points: Vec<VfAdjustment>,
    },
    Readings {
        bdf: PciBdf,
        bus_epoch: u64,
    },
    GpuObserve {
        identity: DeviceIdentity,
        bus_epoch: u64,
    },
    Psu {
        bdf: PciBdf,
        connector: Option<String>,
    },
    Inject {
        bdf: PciBdf,
        fault: SimFault,
    },
    Invalidate,
    Inspect,
    Program {
        device: String,
        event: Program,
    },
}
#[derive(Clone, Copy)]
struct ReplyLimits {
    bytes: usize,
    timeout: Duration,
}
const HAL_REPLY: ReplyLimits = ReplyLimits {
    bytes: 1024 * 1024,
    timeout: Duration::from_secs(15),
};
const INSPECT_REPLY: ReplyLimits = ReplyLimits {
    bytes: 128 * 1024 * 1024,
    timeout: Duration::from_secs(120),
};
impl Call {
    fn reply_limits(&self) -> ReplyLimits {
        if matches!(self, Self::Inspect) {
            INSPECT_REPLY
        } else {
            HAL_REPLY
        }
    }
}
fn timeout() -> IsgError {
    IsgError::new(
        ErrorKind::Timeout,
        "simulator exchange exceeded its total time limit",
    )
}
fn remaining(deadline: Instant) -> IsgResult<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|v| !v.is_zero())
        .ok_or_else(timeout)
}
fn io_result(e: std::io::Error) -> IsgError {
    if matches!(
        e.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) {
        timeout()
    } else {
        io_error(e)
    }
}
fn read_until(stream: &mut UnixStream, mut buffer: &mut [u8], deadline: Instant) -> IsgResult<()> {
    while !buffer.is_empty() {
        stream
            .set_read_timeout(Some(remaining(deadline)?))
            .map_err(io_error)?;
        match stream.read(buffer) {
            Ok(0) => return Err(io_error("incomplete simulator frame")),
            Ok(n) => buffer = &mut buffer[n..],
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_result(e)),
        }
    }
    Ok(())
}
fn frame_out(stream: &mut UnixStream, bytes: &[u8], deadline: Instant) -> IsgResult<()> {
    if !(1..=MAX_FRAME).contains(&bytes.len()) {
        return Err(IsgError::invalid("invalid simulator frame size"));
    }
    for mut part in [&(bytes.len() as u32).to_be_bytes()[..], bytes] {
        while !part.is_empty() {
            stream
                .set_write_timeout(Some(remaining(deadline)?))
                .map_err(io_error)?;
            match stream.write(part) {
                Ok(0) => return Err(io_error("incomplete simulator send")),
                Ok(n) => part = &part[n..],
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_result(e)),
            }
        }
    }
    Ok(())
}
fn frame_in(stream: &mut UnixStream, deadline: Instant) -> IsgResult<Vec<u8>> {
    let mut head = [0u8; 4];
    read_until(stream, &mut head, deadline)?;
    let n = u32::from_be_bytes(head) as usize;
    if !(1..=MAX_FRAME).contains(&n) {
        return Err(IsgError::invalid("invalid simulator frame size"));
    }
    let mut bytes = vec![0; n];
    read_until(stream, &mut bytes, deadline)?;
    Ok(bytes)
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Part<'a> {
    last: bool,
    text: std::borrow::Cow<'a, str>,
}
struct ReplyBytes {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for ReplyBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn send_result(
    stream: &mut UnixStream,
    out: IsgResult<Value>,
    limits: ReplyLimits,
) -> IsgResult<()> {
    let deadline = Instant::now() + limits.timeout;
    let mut buffer = ReplyBytes {
        bytes: Vec::new(),
        limit: limits.bytes,
    };
    let text = match serde_json::to_writer(&mut buffer, &out) {
        Ok(()) => String::from_utf8(buffer.bytes).map_err(io_error)?,
        Err(e) if e.io_error_kind() == Some(std::io::ErrorKind::FileTooLarge) => {
            serde_json::to_string(&IsgResult::<Value>::Err(IsgError::invalid(
                "simulator response exceeds the byte limit for this operation",
            )))
            .map_err(io_error)?
        }
        Err(e) => return Err(io_error(e)),
    };
    let mut tail = text.as_str();
    loop {
        let mut end = tail.len().min(8192);
        while !tail.is_char_boundary(end) {
            end -= 1
        }
        let (part, rest) = tail.split_at(end);
        let data = serde_json::to_vec(&Part {
            last: rest.is_empty(),
            text: part.into(),
        })
        .map_err(io_error)?;
        frame_out(stream, &data, deadline)?;
        if rest.is_empty() {
            return Ok(());
        }
        tail = rest;
    }
}
fn ask<T: DeserializeOwned>(stream: &mut UnixStream, call: &Call) -> IsgResult<T> {
    exchange(stream, call, call.reply_limits())
}
fn exchange<T: DeserializeOwned>(
    stream: &mut UnixStream,
    call: &Call,
    limits: ReplyLimits,
) -> IsgResult<T> {
    let deadline = Instant::now() + limits.timeout;
    let response = (|| {
        frame_out(
            stream,
            &serde_json::to_vec(call).map_err(io_error)?,
            deadline,
        )?;
        read_reply::<T>(stream, limits, deadline)
    })();
    if response.is_err() {
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }
    response?
}
fn read_reply<T: DeserializeOwned>(
    stream: &mut UnixStream,
    limits: ReplyLimits,
    deadline: Instant,
) -> IsgResult<IsgResult<T>> {
    let mut text = String::new();
    // The producer sends up to 8192 UTF-8 bytes per part. Allow shorter encodings without
    // granting an independent unbounded stream of tiny framing and JSON overhead.
    let max_parts = limits.bytes.div_ceil(4096) + 1;
    // The envelope can escape each already serialized byte once and adds at most 32 bytes
    // per frame including the length prefix. Count the actual encoded representation as well.
    let mut wire_remaining = limits.bytes * 2 + max_parts * 32;
    for _ in 0..max_parts {
        let frame = frame_in(stream, deadline)?;
        wire_remaining = wire_remaining.checked_sub(frame.len() + 4).ok_or_else(|| {
            IsgError::invalid("simulator response exceeded cumulative wire byte limit")
        })?;
        let part: Part<'_> = serde_json::from_slice(&frame).map_err(io_error)?;
        if part.text.is_empty() {
            return Err(IsgError::invalid("empty simulator response part"));
        }
        if part.text.len() > limits.bytes - text.len() {
            return Err(IsgError::invalid(
                "simulator response exceeded cumulative byte limit",
            ));
        }
        text.push_str(&part.text);
        if part.last {
            let result = serde_json::from_str(&text).map_err(io_error)?;
            remaining(deadline)?;
            return Ok(result);
        }
    }
    Err(IsgError::invalid(
        "simulator response exceeded cumulative frame count",
    ))
}
fn open_stream(path: &Path) -> IsgResult<UnixStream> {
    let (dir, name) = endpoint_path(path, false)?;
    let inode = dir
        .socket(&name, true)
        .map_err(io_error)?
        .ok_or_else(|| IsgError::new(ErrorKind::Unavailable, "simulator socket is absent"))?;
    let s = connect_inode(&inode).map_err(|e| {
        IsgError::new(
            ErrorKind::Unavailable,
            format!("simulator {}: {e}", path.display()),
        )
    })?;
    let cred = credentials(&s)?;
    if cred.uid != unsafe { libc::geteuid() } || !dir.current(&name, &inode).map_err(io_error)? {
        return Err(IsgError::new(
            ErrorKind::Permission,
            "simulator socket identity changed",
        ));
    }
    if selinux_type(&own_context()?) == Some("isgd_t")
        && selinux_type(&peer_label(&s)?) != Some("isg_sim_t")
    {
        return Err(IsgError::new(
            ErrorKind::Permission,
            "simulator server SELinux domain mismatch",
        ));
    }
    Ok(s)
}
fn connect_inode(inode: &File) -> std::io::Result<UnixStream> {
    use std::os::unix::ffi::OsStrExt;
    let path = Directory::inode_path(inode);
    let path = path.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if path.len() >= address.sun_path.len() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    address.sun_family = libc::AF_UNIX as _;
    for (slot, byte) in address.sun_path.iter_mut().zip(path) {
        *slot = *byte as _;
    }
    let len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path.len() + 1) as libc::socklen_t;
    // Linux pathname stream connections complete locally. A full accept queue returns EAGAIN
    // immediately, so neither opening a client nor checking a stale listener can wait forever.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    let rc = unsafe {
        libc::connect(
            stream.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            len,
        )
    };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    stream.set_nonblocking(false)?;
    Ok(stream)
}
pub struct VirtualClient {
    stream: Arc<Mutex<UnixStream>>,
    transaction: String,
    cache: TransactionCache,
}
impl VirtualClient {
    pub fn connect(socket: &Path) -> IsgResult<Self> {
        let mut stream = open_stream(socket)?;
        let _: () = ask(&mut stream, &Call::Open)?;
        Ok(Self {
            stream: Arc::new(Mutex::new(stream)),
            cache: TransactionCache::default(),
            transaction: String::new(),
        })
    }
    fn call<T: DeserializeOwned>(&self, req: Call) -> IsgResult<T> {
        shared_call(&self.stream, &req)
    }

    pub fn scanner_session(&self) -> SimScanSession {
        SimScanSession {
            stream: Arc::clone(&self.stream),
        }
    }
}

fn shared_call<T: DeserializeOwned>(stream: &Mutex<UnixStream>, req: &Call) -> IsgResult<T> {
    let mut s = stream
        .lock()
        .map_err(|_| io_error("simulator client mutex poisoned"))?;
    ask(&mut s, req)
}

/// Shares the existing HAL controller connection and its process lifetime fence.
#[derive(Clone)]
pub struct SimScanSession {
    stream: Arc<Mutex<UnixStream>>,
}
impl SimScanSession {
    pub fn for_device(&self, identity: &DeviceIdentity) -> SimScanBackend<'static> {
        let stream = Arc::clone(&self.stream);
        let identity = identity.clone();
        SimScanBackend::new(move |command| {
            shared_call(
                &stream,
                &Call::Scan {
                    identity: identity.clone(),
                    command,
                },
            )
        })
    }
}
impl GpuBackend for VirtualClient {
    fn devices(&mut self) -> IsgResult<Vec<DeviceCaps>> {
        self.call(Call::Devices)
    }
    fn read(&mut self, bdf: &PciBdf, field: &Field) -> IsgResult<Setting> {
        self.call(Call::Read {
            bdf: bdf.clone(),
            field: field.clone(),
            transaction: self.transaction.clone(),
        })
    }
    fn write(&mut self, bdf: &PciBdf, setting: &Setting) -> IsgResult<()> {
        self.call(Call::Write {
            bdf: bdf.clone(),
            setting: setting.clone(),
            transaction: self.transaction.clone(),
        })
    }
    fn vf_read(
        &mut self,
        identity: &DeviceIdentity,
        domain: VfDomain,
        table: VfTable,
        cache_ttl_ms: u64,
    ) -> IsgResult<VfSample> {
        self.call(Call::VfRead {
            identity: identity.clone(),
            domain,
            table,
            cache_ttl_ms,
        })
    }
    fn vf_write(
        &mut self,
        identity: &DeviceIdentity,
        domain: VfDomain,
        points: &[VfAdjustment],
    ) -> IsgResult<VfSample> {
        self.call(Call::VfWrite {
            identity: identity.clone(),
            domain,
            points: points.to_vec(),
        })
    }
    fn readings(&mut self, bdf: &PciBdf, bus_epoch: u64, _now_ns: u64) -> IsgResult<Vec<Reading>> {
        self.call(Call::Readings {
            bdf: bdf.clone(),
            bus_epoch,
        })
    }
    fn observe_gpu(
        &mut self,
        identity: &DeviceIdentity,
        bus_epoch: u64,
        _now_ns: u64,
    ) -> IsgResult<Vec<Reading>> {
        self.call(Call::GpuObserve {
            identity: identity.clone(),
            bus_epoch,
        })
    }
    fn psu(&mut self, bdf: &PciBdf, _now_ns: u64) -> IsgResult<Option<PsuFrame>> {
        self.call(Call::Psu {
            bdf: bdf.clone(),
            connector: None,
        })
    }
    fn psu_for(
        &mut self,
        bdf: &PciBdf,
        connector: &str,
        _now_ns: u64,
    ) -> IsgResult<Option<PsuFrame>> {
        self.call(Call::Psu {
            bdf: bdf.clone(),
            connector: Some(connector.into()),
        })
    }
    fn inject(&mut self, bdf: &PciBdf, fault: &SimFault) -> IsgResult<()> {
        self.call(Call::Inject {
            bdf: bdf.clone(),
            fault: fault.clone(),
        })
    }
    fn virtual_now_ns(&self) -> Option<u64> {
        self.call(Call::Now).ok()
    }
    fn virtual_boot_id(&self) -> Option<String> {
        self.call(Call::Boot).ok()
    }
    fn enforced_power_limit(&mut self, bdf: &PciBdf) -> IsgResult<Option<u32>> {
        self.call(Call::Enforced { bdf: bdf.clone() })
    }
    fn transaction_cache(&mut self) -> Option<&mut TransactionCache> {
        Some(&mut self.cache)
    }
    fn set_context(&mut self, transaction: &str) {
        self.transaction = transaction.into();
    }
    fn invalidate_bindings(&mut self) {
        let _: IsgResult<()> = self.call(Call::Invalidate);
        self.cache = TransactionCache::default();
    }
    fn verify_identity(&mut self, expected: &DeviceIdentity) -> IsgResult<()> {
        self.call(Call::Verify {
            identity: expected.clone(),
        })
    }
}
pub fn inspect_socket(path: &Path) -> IsgResult<Value> {
    ask(&mut open_stream(path)?, &Call::Inspect)
}
pub fn program_socket(path: &Path, bdf: &PciBdf, event: Program) -> IsgResult<()> {
    program_named_socket(path, bdf.as_str(), event)
}
pub fn program_named_socket(path: &Path, device: &str, event: Program) -> IsgResult<()> {
    ask(
        &mut open_stream(path)?,
        &Call::Program {
            device: device.into(),
            event,
        },
    )
}
struct Server {
    hardware: VirtualHardware,
    next: u64,
    controller: Option<u64>,
}
struct Shared {
    server: Mutex<Server>,
    changed: Condvar,
}
impl Shared {
    fn dispatch(&self, s: &mut Session, call: Call, stream: &UnixStream) -> IsgResult<Value> {
        let mut srv = self
            .server
            .lock()
            .map_err(|_| io_error("equipment state poisoned"))?;
        let index = srv.hardware.state.late_replies.len();
        let control = matches!(&call, Call::Read { .. } | Call::Write { .. });
        let out = process(&mut srv, s, call);
        self.changed.notify_all();
        if !control
            || srv.hardware.state.late_replies.len() == index
            || !srv.hardware.state.late_replies[index].awaited
        {
            return out;
        }
        // The test advances device time from a separate connection. This wall-clock limit only
        // catches a missing test barrier; it never advances the equipment clock or retries a write.
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let m = &srv.hardware.state;
            let r = &m.late_replies[index];
            let invalid = m.boot_id != r.boot_id
                || m.active(&r.bdf)
                    .ok()
                    .is_none_or(|i| m.devices[i].identity.generation != r.device_epoch);
            let mut p = libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLRDHUP,
                revents: 0,
            };
            let closed = unsafe { libc::poll(&mut p, 1, 0) } > 0
                && p.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0;
            let fenced = s
                .lifetime
                .as_ref()
                .is_some_and(|l| !l.running() || srv.controller != Some(s.actor.session));
            let cancel = if closed || fenced {
                Some("old_session")
            } else if m.sleeping {
                Some("sleep_fence")
            } else if Instant::now() >= deadline {
                Some("host_barrier_timeout")
            } else {
                None
            };
            if invalid || cancel.is_some() || m.now_ns >= r.due_ns {
                return srv
                    .hardware
                    .modify(|m| m.finish_reply(index, cancel))
                    .map(|v| json!(v));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            (srv, _) = self
                .changed
                .wait_timeout(srv, remaining)
                .map_err(|_| io_error("equipment state poisoned"))?;
        }
    }
}
struct Session {
    actor: Actor,
    open: bool,
    observer_only: bool,
    lifetime: Option<ProcessLife>,
    handles: BTreeMap<PciBdf, DeviceIdentity>,
}

struct ProcessLife {
    pid: u32,
    fd: Option<OwnedFd>,
    start_ticks: Option<u64>,
}
impl ProcessLife {
    fn proc_state(pid: u32) -> Option<(u8, u64)> {
        let line = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let mut fields = line.rsplit_once(") ")?.1.split_whitespace();
        let state = *fields.next()?.as_bytes().first()?;
        Some((state, fields.nth(18)?.parse().ok()?))
    }
    fn open(pid: u32) -> IsgResult<Self> {
        // A pidfd remains bound to the original process even if its numeric PID is reused.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) };
        let fd = if raw >= 0 {
            Some(unsafe { OwnedFd::from_raw_fd(raw as i32) })
        } else {
            let e = std::io::Error::last_os_error();
            if !matches!(
                e.raw_os_error(),
                Some(libc::ENOSYS | libc::EINVAL | libc::EPERM)
            ) {
                return Err(io_error(e));
            }
            None
        };
        let start_ticks = if fd.is_none() {
            Some(
                Self::proc_state(pid)
                    .ok_or_else(|| io_error("controller process identity unavailable"))?
                    .1,
            )
        } else {
            None
        };
        Ok(Self {
            pid,
            fd,
            start_ticks,
        })
    }
    fn running(&self) -> bool {
        if let Some(fd) = &self.fd {
            let mut p = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            return unsafe { libc::poll(&mut p, 1, 0) } == 0;
        }
        Self::proc_state(self.pid).is_some_and(|(state, start)| {
            !matches!(state, b'Z' | b'X') && Some(start) == self.start_ticks
        })
    }
}

fn selinux_type(context: &str) -> Option<&str> {
    context.trim_end_matches(['\0', '\n']).split(':').nth(2)
}

fn peer_label(stream: &UnixStream) -> IsgResult<String> {
    let mut label = vec![0u8; 4096];
    let mut len = label.len() as libc::socklen_t;
    // Linux supplies the peer's LSM label for the connected Unix socket.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERSEC,
            label.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    label.truncate(len as usize);
    String::from_utf8(label).map_err(io_error)
}

fn credentials(stream: &UnixStream) -> IsgResult<libc::ucred> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
    // SO_PEERCRED returns credentials fixed by Linux when this local connection was made.
    let ret = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if ret != 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(cred)
}
fn own_context() -> IsgResult<String> {
    Ok(match fs::read_to_string("/proc/self/attr/current") {
        Ok(value) => value,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
            ) =>
        {
            String::new()
        }
        Err(e) => return Err(io_error(e)),
    })
}
fn peer(stream: &UnixStream) -> IsgResult<(u32, String, bool)> {
    let cred = credentials(stream)?;
    if cred.uid != unsafe { libc::geteuid() } || cred.pid <= 0 {
        return Err(IsgError::new(
            ErrorKind::Permission,
            "simulator client UID mismatch",
        ));
    }
    let pid = cred.pid as u32;
    let own_label = own_context()?;
    let name = if selinux_type(&own_label) == Some("isg_sim_t") {
        let peer = peer_label(stream)?;
        match selinux_type(&peer) {
            Some("isgd_t") => "isgd".to_owned(),
            Some(domain) => return Ok((pid, domain.to_owned(), true)),
            None => {
                return Err(IsgError::new(
                    ErrorKind::Permission,
                    "invalid SELinux peer label",
                ))
            }
        }
    } else {
        match fs::read_link(format!("/proc/{pid}/exe")) {
            Ok(path) => path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                fs::read_to_string(format!("/proc/{pid}/comm"))
                    .map_err(io_error)?
                    .trim_end()
                    .to_owned()
            }
            Err(e) => return Err(io_error(e)),
        }
    };
    let role = if name == "isgd" {
        let args = fs::read(format!("/proc/{pid}/cmdline")).map_err(io_error)?;
        if args.split(|b| *b == 0).any(|a| a == b"--recover-fans") {
            "recover-fans".to_owned()
        } else {
            "isgd".to_owned()
        }
    } else {
        name
    };
    Ok((pid, role, false))
}
fn valid_session(s: &Session) -> IsgResult<()> {
    if s.open {
        Ok(())
    } else {
        Err(IsgError::new(
            ErrorKind::Permission,
            "backend session is not open",
        ))
    }
}
fn bound(m: &Machine, s: &Session, bdf: &PciBdf) -> IsgResult<()> {
    valid_session(s)?;
    m.identity(
        s.handles
            .get(bdf)
            .ok_or_else(|| IsgError::new(ErrorKind::DeviceLost, "enumerate a fresh GPU handle"))?,
    )
}
fn process(srv: &mut Server, s: &mut Session, call: Call) -> IsgResult<Value> {
    let hw = &mut srv.hardware;
    let controller = matches!(s.actor.role.as_str(), "isgd" | "recover-fans");
    let mutating = matches!(
        call,
        Call::Write { .. } | Call::Inject { .. } | Call::Scan { .. } | Call::VfWrite { .. }
    );
    if mutating && s.lifetime.as_ref().is_some_and(|l| !l.running()) {
        return Err(IsgError::new(
            ErrorKind::Conflict,
            "controller process exited",
        ));
    }
    match call {
        Call::Inspect if !s.open && !controller => Ok(hw.inspect()),
        Call::Program { device, event } if !s.open && !controller => hw
            .modify(|m| {
                let bdf = match device.parse::<PciBdf>() {
                    Ok(bdf) => bdf,
                    Err(_) => m
                        .devices
                        .iter()
                        .find(|d| d.label == device)
                        .map(|d| d.identity.bdf.clone())
                        .ok_or_else(|| IsgError::invalid("unknown fixture device"))?,
                };
                m.program(&bdf, &event, &s.actor)
            })
            .map(|()| Value::Null),
        Call::Inspect | Call::Program { .. } => Err(IsgError::new(
            ErrorKind::Permission,
            "observer endpoint requires its own connection",
        )),
        Call::Open => {
            if s.observer_only {
                return Err(IsgError::new(
                    ErrorKind::Permission,
                    "SELinux peer is not a controller",
                ));
            }
            if s.open {
                return Err(IsgError::new(
                    ErrorKind::Conflict,
                    "backend session already open",
                ));
            }
            s.handles = hw
                .state
                .caps()?
                .into_iter()
                .map(|d| (d.identity.bdf.clone(), d.identity))
                .collect();
            s.open = true;
            if controller {
                srv.controller = Some(s.actor.session)
            }
            Ok(Value::Null)
        }
        call => {
            valid_session(s)?;
            if mutating && controller && srv.controller != Some(s.actor.session) {
                return Err(IsgError::new(
                    ErrorKind::Conflict,
                    "controller session fenced",
                ));
            }
            match call {
                Call::Now => Ok(json!(hw.state.now_ns)),
                Call::Boot => Ok(json!(hw.state.boot_id)),
                Call::Enforced { bdf } => {
                    bound(&hw.state, s, &bdf)?;
                    hw.state.enforced(&bdf).map(|v| json!(v))
                }
                Call::Devices => {
                    let ds = hw.state.caps()?;
                    s.handles = ds
                        .iter()
                        .map(|d| (d.identity.bdf.clone(), d.identity.clone()))
                        .collect();
                    Ok(json!(ds))
                }
                Call::Invalidate => {
                    s.handles.clear();
                    Ok(Value::Null)
                }
                Call::Verify { identity } => {
                    bound(&hw.state, s, &identity.bdf)?;
                    hw.state.identity(&identity)?;
                    Ok(Value::Null)
                }
                Call::Read {
                    bdf,
                    field,
                    transaction,
                } => {
                    s.actor.tx_id = transaction;
                    hw.modify(|m| {
                        bound(m, s, &bdf)?;
                        m.access(&bdf, &field, None, &s.actor).map(|v| json!(v))
                    })
                }
                Call::Write {
                    bdf,
                    setting,
                    transaction,
                } => {
                    s.actor.tx_id = transaction;
                    hw.modify(|m| {
                        bound(m, s, &bdf)?;
                        m.access(&bdf, &setting.field(), Some(&setting), &s.actor)
                            .map(|_| Value::Null)
                    })
                }
                Call::Scan { identity, command } => {
                    bound(&hw.state, s, &identity.bdf)?;
                    if matches!(command, ScanOp::Observe) {
                        hw.poll(|m| m.scan(&identity, command))
                    } else {
                        hw.modify(|m| m.scan(&identity, command))
                    }
                }
                Call::VfRead {
                    identity,
                    domain,
                    table,
                    cache_ttl_ms,
                } => {
                    bound(&hw.state, s, &identity.bdf)?;
                    hw.read_vf_table(&identity, domain, table, cache_ttl_ms)
                        .map(|sample| json!(sample))
                }
                Call::VfWrite {
                    identity,
                    domain,
                    points,
                } => {
                    bound(&hw.state, s, &identity.bdf)?;
                    hw.write_vf_table(&identity, domain, &points)
                        .map(|sample| json!(sample))
                }
                Call::Readings { bdf, bus_epoch } => hw.poll(|m| {
                    bound(m, s, &bdf)?;
                    m.readings(&bdf, bus_epoch).map(|r| json!(r))
                }),
                Call::GpuObserve {
                    identity,
                    bus_epoch,
                } => hw.poll(|m| {
                    bound(m, s, &identity.bdf)?;
                    m.observe_gpu(&identity, bus_epoch).map(|r| json!(r))
                }),
                Call::Psu { bdf, connector } => hw.poll(|m| {
                    bound(m, s, &bdf)?;
                    m.psu(&bdf, connector.as_deref()).map(|r| json!(r))
                }),
                Call::Inject { bdf, fault } => hw
                    .modify(|m| m.inject(&bdf, &fault, &s.actor))
                    .map(|()| Value::Null),
                _ => unreachable!(),
            }
        }
    }
}
fn connection(mut stream: UnixStream, server: Arc<Shared>) -> IsgResult<()> {
    let (pid, role, observer_only) = peer(&stream)?;
    let lifetime = if matches!(role.as_str(), "isgd" | "recover-fans") {
        Some(ProcessLife::open(pid)?)
    } else {
        None
    };
    let id = {
        let mut srv = server
            .server
            .lock()
            .map_err(|_| io_error("equipment state poisoned"))?;
        srv.next += 1;
        srv.next
    };
    let mut session = Session {
        actor: Actor {
            pid,
            peer_role: role.clone(),
            role,
            session: id,
            tx_id: String::new(),
        },
        open: false,
        observer_only,
        lifetime,
        handles: BTreeMap::new(),
    };
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
        .map_err(io_error)?;
    loop {
        // Idle HAL sessions remain connected; once a frame starts, bound the rest of its read.
        stream.set_read_timeout(None).map_err(io_error)?;
        let mut first = [0; 1];
        if stream.read(&mut first).map_err(io_error)? == 0 {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut header = [0; 4];
        header[0] = first[0];
        read_until(&mut stream, &mut header[1..], deadline)?;
        let size = u32::from_be_bytes(header) as usize;
        if !(1..=MAX_FRAME).contains(&size) {
            return Err(IsgError::invalid("invalid private frame length"));
        }
        let mut bytes = vec![0; size];
        read_until(&mut stream, &mut bytes, deadline)?;
        let mut limits = HAL_REPLY;
        let response = parse_json(&bytes, 32)
            .and_then(serde_json::from_value)
            .map_err(|e| IsgError::invalid(e.to_string()))
            .and_then(|call: Call| {
                limits = call.reply_limits();
                server.dispatch(&mut session, call, &stream)
            });
        send_result(&mut stream, response, limits)?;
    }
}
fn ready() -> IsgResult<()> {
    use std::os::unix::ffi::OsStrExt;
    let Some(name) = std::env::var_os("NOTIFY_SOCKET") else {
        return Ok(());
    };
    let socket = UnixDatagram::unbound().map_err(io_error)?;
    if let Some(bytes) = name.as_bytes().strip_prefix(b"@") {
        let addr = SocketAddr::from_abstract_name(bytes).map_err(io_error)?;
        socket.send_to_addr(b"READY=1", &addr).map_err(io_error)?;
    } else {
        socket
            .send_to(b"READY=1", Path::new(&name))
            .map_err(io_error)?;
    }
    Ok(())
}
fn endpoint_path(path: &Path, create: bool) -> IsgResult<(Directory, OsString)> {
    let name = path
        .file_name()
        .ok_or_else(|| IsgError::invalid("socket needs a basename"))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok((
        Directory::open(parent, create).map_err(io_error)?,
        name.to_owned(),
    ))
}
struct BoundSocket {
    listener: UnixListener,
    dir: Directory,
    name: OsString,
    inode: File,
}
impl BoundSocket {
    fn bind(dir: Directory, name: OsString) -> IsgResult<Self> {
        // The state-directory lock cannot serialize two state directories using one endpoint.
        let guard = dir.readable().map_err(io_error)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match guard.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(IsgError::new(
                        ErrorKind::Conflict,
                        "simulator runtime directory is busy",
                    ))
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(io_error(e)),
            }
        }
        if let Some(old) = dir.socket(&name, true).map_err(io_error)? {
            match connect_inode(&old) {
                Ok(_) => return Err(IsgError::new(ErrorKind::Conflict, "socket already served")),
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                    dir.unlink_current(&name, &old).map_err(io_error)?
                }
                Err(e) => return Err(io_error(e)),
            }
        }
        let listener =
            UnixListener::bind(dir.socket_bind_path(&name).map_err(io_error)?).map_err(io_error)?;
        let inode = dir
            .socket(&name, false)
            .map_err(io_error)?
            .ok_or_else(|| io_error("new simulator socket disappeared"))?;
        if let Err(e) = Directory::protect_socket(&inode) {
            let _ = dir.unlink_current(&name, &inode);
            return Err(io_error(e));
        }
        if !dir.current(&name, &inode).map_err(io_error)? {
            return Err(io_error("new simulator socket changed"));
        }
        Ok(Self {
            listener,
            dir,
            name,
            inode,
        })
    }
}
impl Drop for BoundSocket {
    fn drop(&mut self) {
        if let Ok(guard) = self.dir.readable() {
            if guard.try_lock().is_ok() {
                let _ = self.dir.unlink_current(&self.name, &self.inode);
            }
        }
    }
}
pub fn serve(path: &Path, dir: &Path, family: &str, driver: u32) -> IsgResult<()> {
    let (socket_dir, socket_name) = endpoint_path(path, true)?;
    let state_dir = Directory::open(dir, true).map_err(io_error)?;
    state_dir.checked_entries().map_err(io_error)?;
    let owner = state_dir.lock_file("producer.lock").map_err(io_error)?;
    owner.try_lock().map_err(|_| {
        IsgError::new(
            ErrorKind::Conflict,
            "another simulator owns this state directory",
        )
    })?;
    let mut hardware = VirtualHardware::open_directory(state_dir, family, driver)?;
    hardware.producer = true;
    if hardware.state.late_replies.iter().any(|r| r.awaited) {
        hardware.modify(|m| {
            for r in &mut m.late_replies {
                if r.awaited {
                    r.awaited = false;
                    r.reason = Some("producer_restart".into());
                    r.discarded_at_ns = Some(m.now_ns)
                }
            }
            Ok(())
        })?;
    }
    let endpoint = BoundSocket::bind(socket_dir, socket_name)?;
    let last_session = hardware
        .state
        .operations
        .iter()
        .map(|op| op.actor.session)
        .max()
        .unwrap_or(0);
    let server = Arc::new(Shared {
        server: Mutex::new(Server {
            hardware,
            next: last_session,
            controller: None,
        }),
        changed: Condvar::new(),
    });
    let active = Arc::new(AtomicUsize::new(0));
    ready()?;
    for stream in endpoint.listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_error(e)),
        };
        if active.fetch_add(1, Ordering::AcqRel) >= 64 {
            active.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let srv = server.clone();
        let n = active.clone();
        std::thread::spawn(move || {
            let _ = connection(stream, srv);
            n.fetch_sub(1, Ordering::AcqRel);
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_rejects_empty_parts_excess_bytes_and_excess_parts() {
        let limits = ReplyLimits {
            bytes: 16,
            timeout: Duration::from_secs(2),
        };
        for (parts, diagnostic) in [
            (vec![("", false)], "empty simulator response part"),
            (
                vec![("abcdefghij", false), ("0123456", true)],
                "cumulative byte limit",
            ),
            (vec![("a", false), ("b", false)], "cumulative frame count"),
        ] {
            let (mut client, mut server) = UnixStream::pair().unwrap();
            for (text, last) in parts {
                let part = serde_json::to_vec(&Part {
                    last,
                    text: text.into(),
                })
                .unwrap();
                frame_out(&mut server, &part, Instant::now() + limits.timeout).unwrap();
            }
            let err = exchange::<Value>(&mut client, &Call::Now, limits).unwrap_err();
            assert!(err.message.contains(diagnostic), "{err:?}");
            assert!(
                client.write(b"x").is_err(),
                "invalid framing left the connection reusable"
            );
        }
    }

    #[test]
    fn multipart_counts_encoded_wire_bytes_before_decoding() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let limits = ReplyLimits {
            bytes: 16,
            timeout: Duration::from_secs(2),
        };
        let mut data = vec![b' '; 96];
        data.extend(
            serde_json::to_vec(&Part {
                last: true,
                text: r#"{"Ok":1}"#.into(),
            })
            .unwrap(),
        );
        frame_out(&mut server, &data, Instant::now() + limits.timeout).unwrap();
        let err = exchange::<u64>(&mut client, &Call::Now, limits).unwrap_err();
        assert!(err.message.contains("wire byte limit"));
    }

    #[test]
    fn slow_partial_frame_expires_at_the_exchange_deadline() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let limits = ReplyLimits {
            bytes: 1024,
            timeout: Duration::from_millis(150),
        };
        let writer = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            frame_in(&mut server, deadline).unwrap();
            let data = serde_json::to_vec(&Part {
                last: true,
                text: r#"{"Ok":1}"#.into(),
            })
            .unwrap();
            server
                .write_all(&(data.len() as u32).to_be_bytes())
                .unwrap();
            for b in data {
                if server.write_all(&[b]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        let start = Instant::now();
        assert_eq!(
            exchange::<u64>(&mut client, &Call::Now, limits)
                .unwrap_err()
                .kind,
            ErrorKind::Timeout
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        writer.join().unwrap();
    }

    #[test]
    fn large_observer_response_and_bounded_hal_error_preserve_the_next_exchange() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let size = HAL_REPLY.bytes + 8192;
        let producer = std::thread::spawn(move || {
            for (expected, output) in [
                ("now", Value::String("x".repeat(size))),
                ("now", Value::from(42)),
                ("inspect", Value::String("x".repeat(size))),
            ] {
                let request = frame_in(&mut server, Instant::now() + HAL_REPLY.timeout).unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&request).unwrap()["op"],
                    expected
                );
                let call = serde_json::from_slice::<Call>(&request).unwrap();
                send_result(&mut server, Ok(output), call.reply_limits()).unwrap();
            }
        });
        let err = ask::<Value>(&mut client, &Call::Now).unwrap_err();
        assert!(err.message.contains("byte limit"));
        assert_eq!(ask::<u64>(&mut client, &Call::Now).unwrap(), 42);
        assert_eq!(
            ask::<String>(&mut client, &Call::Inspect).unwrap().len(),
            size
        );
        producer.join().unwrap();
    }

    #[test]
    fn kernel_lifetime_expires_before_a_late_control_write() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let life = ProcessLife::open(child.id()).unwrap();
        assert!(life.running());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!life.running());
    }
}
