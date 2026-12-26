use crate::provider::session::Session;
use crate::{
    identifier, invalid, HidInput, HostCredentials, InputDecoder, PassiveV1, TelemetryProvider,
};
use isg_protocol::{parse_json, write_frame, Request, MAX_FRAME};
use nix::libc;
use nix::sys::{
    stat::{major, minor},
    statfs::{fstatfs, SYSFS_MAGIC},
};
use nix::time::{clock_gettime, ClockId};
use serde::Deserialize;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::Interest,
    net::UnixStream,
    time::{timeout, timeout_at, Instant},
};

fn denied(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, msg)
}
fn unsupported(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, msg)
}
fn deadline_error() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "provider request deadline")
}

pub(crate) fn boottime_ns() -> io::Result<u64> {
    let ts = clock_gettime(ClockId::CLOCK_BOOTTIME)?;
    u64::try_from(ts.tv_sec())
        .ok()
        .and_then(|sec| sec.checked_mul(1_000_000_000))
        .and_then(|base| base.checked_add(u64::try_from(ts.tv_nsec()).ok()?))
        .ok_or_else(|| invalid("invalid Linux boot clock"))
}

fn check_host(stream: &UnixStream, expected: HostCredentials) -> io::Result<()> {
    let peer = stream.peer_cred()?;
    let pid = peer
        .pid()
        .and_then(|i| u32::try_from(i).ok())
        .filter(|n| *n != 0);
    if peer.uid() != expected.uid
        || peer.gid() != expected.gid
        || pid.is_none()
        || expected.pid.is_some_and(|id| Some(id) != pid)
    {
        return Err(denied("unexpected telemetry host credentials"));
    }
    Ok(())
}

/// Supplying no ancillary buffer makes Linux discard and close any received
/// descriptors. MSG_CTRUNC is checked for every byte of header and body.
fn recv(stream: &UnixStream, buf: &mut [u8], flags: i32) -> io::Result<usize> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: zero is the empty socket address/control representation; iov
    // references a live writable slice for the duration of this syscall.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    // SAFETY: stream owns the descriptor and msg describes exactly buf.
    let count = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, flags | libc::MSG_DONTWAIT) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    if msg.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) != 0 {
        return Err(invalid("ancillary or truncated provider input"));
    }
    Ok(count as usize)
}

async fn read_some(stream: &UnixStream, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match stream
            .async_io(Interest::READABLE, || recv(stream, buf, 0))
            .await
        {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

async fn read_exact(stream: &UnixStream, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        let n = read_some(stream, buf).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "partial provider frame",
            ));
        }
        buf = &mut buf[n..];
    }
    Ok(())
}

fn reject_pipeline(stream: &UnixStream) -> io::Result<()> {
    loop {
        match recv(stream, &mut [0; 1], libc::MSG_PEEK) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
            Ok(0) => return Ok(()), // A peer may finish its send side after a complete request.
            Ok(_) => return Err(invalid("more than one outstanding provider request")),
        }
    }
}

pub(crate) async fn connect(socket: &Path, host: HostCredentials) -> io::Result<UnixStream> {
    let stream = timeout(Duration::from_secs(3), UnixStream::connect(socket))
        .await
        .map_err(|_| deadline_error())??;
    check_host(&stream, host)?;
    Ok(stream)
}

pub(crate) async fn serve(
    socket: &Path,
    provider: &str,
    host: HostCredentials,
    backend: &mut impl TelemetryProvider,
) -> io::Result<()> {
    serve_stream(connect(socket, host).await?, provider, backend).await
}

pub(crate) async fn serve_stream(
    mut stream: UnixStream,
    provider: &str,
    backend: &mut impl TelemetryProvider,
) -> io::Result<()> {
    let mut session = Session::new(provider)?;
    loop {
        let hello = session.next_id == 1;
        let budget = Duration::from_secs(if hello { 2 } else { 1 });
        let mut end = Instant::now() + budget;
        let mut start_ns = boottime_ns()?;
        let mut size = [0; 4];
        let first_byte = read_some(&stream, &mut size[..1]);
        let n = if hello {
            timeout_at(end, first_byte)
                .await
                .map_err(|_| deadline_error())??
        } else {
            let n = first_byte.await?;
            end = Instant::now() + budget;
            start_ns = boottime_ns()?;
            n
        };
        if n == 0 {
            return if hello {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "host closed before hello",
                ))
            } else {
                Ok(())
            };
        }
        timeout_at(end, async {
            read_exact(&stream, &mut size[1..]).await?;
            let len = u32::from_be_bytes(size) as usize;
            if !(1..=MAX_FRAME).contains(&len) {
                return Err(invalid("invalid provider frame length"));
            }
            let mut data = vec![0; len];
            read_exact(&stream, &mut data).await?;
            let req: Request = serde_json::from_value(parse_json(&data, 8)?)?;
            let reply = session.handle(req, backend, boottime_ns)?;
            if boottime_ns()?.saturating_sub(start_ns) >= budget.as_nanos() as u64 {
                return Err(deadline_error());
            }
            reject_pipeline(&stream)?;
            write_frame(&mut stream, &reply).await
        })
        .await
        .map_err(|_| deadline_error())??;
        if session.next_id > crate::provider::session::MAX_ID {
            return Ok(());
        }
    }
}

/// Open an administrator-controlled regular file without following symlinks.
/// The sticky system temporary directory may contain a root-owned private
/// subtree, but must never be the immediate parent of the file.
pub(crate) fn trusted_file(path: &Path) -> io::Result<File> {
    trusted_file_with(path, 0)
}

fn trusted_file_with(path: &Path, expected_uid: u32) -> io::Result<File> {
    if !path.is_absolute()
        || path
            .components()
            .any(|p| matches!(p, Component::ParentDir | Component::CurDir))
    {
        return Err(denied("provider data requires an absolute enrolled path"));
    }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        let m = fs::symlink_metadata(&prefix)?;
        let allowed_owner = if prefix == path {
            m.uid() == expected_uid
        } else {
            m.uid() == 0 || m.uid() == expected_uid
        };
        if !allowed_owner || m.file_type().is_symlink() {
            return Err(denied("provider data path must be root owned"));
        }
        if prefix == path {
            if !m.is_file() || m.mode() & 0o022 != 0 {
                return Err(denied("provider data must be a protected regular file"));
            }
        } else if !m.is_dir()
            || (m.mode() & 0o022 != 0
                && (m.mode() & 0o1000 == 0 || Some(prefix.as_path()) == path.parent()))
        {
            return Err(denied("provider data has an untrusted parent directory"));
        }
    }
    let file = read_only(path)?;
    let m = file.metadata()?;
    if !m.is_file() || m.uid() != expected_uid || m.mode() & 0o022 != 0 {
        return Err(denied("invalid opened provider data file"));
    }
    Ok(file)
}

fn read_only(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(path)
}

fn bounded(file: File, max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(invalid("HID binding data exceeds limit"));
    }
    Ok(bytes)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    device: String,
    decoder: String,
    hidraw_index: u32,
    major: u32,
    minor: u32,
    hid_id: String,
    hid_phys: String,
    hid_uniq: String,
}

impl Binding {
    fn validate(&self, device: &str) -> io::Result<()> {
        if self.decoder != "isg-passive-v1" {
            return Err(unsupported("no approved passive input decoder"));
        }
        let ids: Vec<_> = self.hid_id.split(':').collect();
        if self.device != device
            || !identifier(device)
            || self.major == 0
            || self.hidraw_index > 255
            || ids.len() != 3
            || !ids
                .iter()
                .zip([4, 8, 8])
                .all(|(v, n)| v.len() == n && v.bytes().all(|b| b.is_ascii_hexdigit()))
            || !ids[0].eq_ignore_ascii_case("0003")
            || self.hid_phys.is_empty()
            || [&self.hid_phys, &self.hid_uniq]
                .iter()
                .any(|v| v.len() > 255 || v.chars().any(char::is_control))
        {
            return Err(denied("invalid physical HID enrollment"));
        }
        Ok(())
    }

    fn check_node_with(
        &self,
        m: &Metadata,
        expected_uid: u32,
        require_char_device: bool,
    ) -> io::Result<()> {
        let valid_type = if require_char_device {
            m.file_type().is_char_device()
                && major(m.rdev()) == u64::from(self.major)
                && minor(m.rdev()) == u64::from(self.minor)
        } else {
            !m.file_type().is_symlink() && (m.is_file() || m.file_type().is_char_device())
        };
        if !valid_type
            || m.uid() != expected_uid
            || m.mode() & 0o777 != 0o440
            || m.gid() != nix::unistd::getegid().as_raw()
        {
            return Err(denied(
                "hidraw node disagrees with enrolled device or read-only permissions",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    fn check_node(&self, m: &Metadata) -> io::Result<()> {
        self.check_node_with(m, 0, true)
    }

    fn check_identity(&self, bytes: &[u8]) -> io::Result<()> {
        let attrs =
            std::str::from_utf8(bytes).map_err(|_| invalid("invalid HID identity metadata"))?;
        for (key, expected) in [
            ("HID_ID", self.hid_id.as_str()),
            ("HID_PHYS", self.hid_phys.as_str()),
            ("HID_UNIQ", self.hid_uniq.as_str()),
        ] {
            let mut values = attrs
                .lines()
                .filter_map(|line| line.split_once('='))
                .filter(|(name, _)| *name == key)
                .map(|(_, v)| v);
            let actual = values.next();
            let optional_empty = key == "HID_UNIQ" && expected.is_empty() && actual.is_none();
            if (!optional_empty && actual != Some(expected)) || values.next().is_some() {
                return Err(denied("physical HID identity changed"));
            }
        }
        Ok(())
    }
}

fn kernel_attribute_with(
    path: &Path,
    max: usize,
    expected_uid: u32,
    require_sysfs: bool,
) -> io::Result<Vec<u8>> {
    let file = trusted_file_with(path, expected_uid)?;
    if require_sysfs && fstatfs(&file)?.filesystem_type() != SYSFS_MAGIC {
        return Err(denied(
            "HID identity requires a bound kernel sysfs attribute",
        ));
    }
    bounded(file, max)
}

#[cfg(test)]
fn kernel_attribute(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    kernel_attribute_with(path, max, 0, true)
}

struct OpenEnv<F> {
    dev_root: PathBuf,
    expected_uid: u32,
    require_sysfs: bool,
    require_char_device: bool,
    open_node: F,
}

/// One explicitly authorized physical reader. Its descriptor is never exposed
/// to protocol clients and has no device output operations.
pub(crate) struct PassiveReader {
    file: File,
}

impl PassiveReader {
    pub(crate) fn open(config: &Path, socket: &Path, device: &str) -> io::Result<Self> {
        Self::open_with(
            config,
            socket,
            device,
            OpenEnv {
                dev_root: PathBuf::from("/dev"),
                expected_uid: 0,
                require_sysfs: true,
                require_char_device: true,
                open_node: read_only,
            },
        )
    }

    fn open_with<F>(
        config: &Path,
        socket: &Path,
        device: &str,
        mut env: OpenEnv<F>,
    ) -> io::Result<Self>
    where
        F: FnMut(&Path) -> io::Result<File>,
    {
        let data = bounded(trusted_file_with(config, env.expected_uid)?, 4096)?;
        let binding: Binding = serde_json::from_value(parse_json(&data, 5)?)?;
        binding.validate(device)?;
        let directory = socket
            .parent()
            .ok_or_else(|| invalid("missing provider socket directory"))?;
        let identity = directory.join("hid-identity");
        let descriptor = directory.join("hid-descriptor");
        let verify = || -> io::Result<()> {
            binding.check_identity(&kernel_attribute_with(
                &identity,
                4096,
                env.expected_uid,
                env.require_sysfs,
            )?)?;
            if !PassiveV1.accepts_descriptor(&kernel_attribute_with(
                &descriptor,
                4096,
                env.expected_uid,
                env.require_sysfs,
            )?) {
                return Err(unsupported(
                    "device has no approved passive input report layout",
                ));
            }
            Ok(())
        };
        verify()?;
        let node = env.dev_root.join(format!("hidraw{}", binding.hidraw_index));
        let before = fs::symlink_metadata(&node)?;
        binding.check_node_with(&before, env.expected_uid, env.require_char_device)?;
        let file = (env.open_node)(&node)?;
        let after = file.metadata()?;
        binding.check_node_with(&after, env.expected_uid, env.require_char_device)?;
        if (before.dev(), before.ino()) != (after.dev(), after.ino()) {
            return Err(denied("hidraw node changed while opening"));
        }
        verify()?;
        Ok(Self { file })
    }

    pub(crate) fn next_input(&mut self) -> io::Result<Option<(u64, HidInput)>> {
        let mut report = [0; 64];
        match self.file.read(&mut report) {
            Ok(0) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "passive device disconnected",
            )),
            Ok(n) => Ok(Some((boottime_ns()?, PassiveV1.decode(&report[..n])?))),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::{read_frame, PluginSampleV2, PluginStatus, SourceDescriptor, TimeBasis};
    use serde_json::{json, Value};
    use tokio::io::AsyncWriteExt;
    use tokio::net::UnixListener;

    const EPOCH: &str = "ERITFBUWFxgZGhscHR4fIA";
    struct Meter(Vec<SourceDescriptor>);
    impl TelemetryProvider for Meter {
        fn sources(&self) -> &[SourceDescriptor] {
            &self.0
        }
        fn poll(&mut self, ids: &[String], now: u64) -> io::Result<Vec<PluginSampleV2>> {
            Ok(ids
                .iter()
                .map(|id| PluginSampleV2 {
                    id: id.clone(),
                    provider: "meter".into(),
                    status: PluginStatus::Ok,
                    value: Some(0.0),
                    sample_seq: Some(1),
                    collected_at_mono_ns: Some(now),
                    time_basis: TimeBasis::DirectRead,
                    ttl_ms: 1000,
                    stale: false,
                })
                .collect())
        }
    }
    fn me() -> HostCredentials {
        HostCredentials {
            uid: nix::unistd::geteuid().as_raw(),
            gid: nix::unistd::getegid().as_raw(),
            pid: Some(std::process::id()),
        }
    }
    fn hello() -> Value {
        json!({"jsonrpc":"2.0","id":1,"method":"plugin.hello","params":
            {"provider":"meter","provider_epoch":EPOCH,"roles":["telemetry"],"versions":[2]}})
    }
    async fn reply(stream: &mut UnixStream) -> Value {
        parse_json(&read_frame(stream).await.unwrap().unwrap(), 8).unwrap()
    }

    #[tokio::test]
    async fn authenticated_unix_session_handles_fragmentation_and_registered_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let mut meter = Meter(crate::hid_sources("bound").unwrap());
        let provider = serve(&path, "meter", me(), &mut meter);
        let host = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let data = serde_json::to_vec(&hello()).unwrap();
            socket
                .write_all(&(data.len() as u32).to_be_bytes())
                .await
                .unwrap();
            for chunk in data.chunks(7) {
                socket.write_all(chunk).await.unwrap();
                tokio::task::yield_now().await;
            }
            assert_eq!(reply(&mut socket).await["result"]["version"], 2);
            write_frame(&mut socket,&json!({"jsonrpc":"2.0","id":2,"method":"plugin.sources","params":{"provider_epoch":EPOCH,"offset":0}})).await.unwrap();
            assert_eq!(
                reply(&mut socket).await["result"]["sources"]
                    .as_array()
                    .unwrap()
                    .len(),
                16
            );
            write_frame(&mut socket,&json!({"jsonrpc":"2.0","id":3,"method":"plugin.poll","params":{"provider_epoch":EPOCH,"revision":1,"ids":["c1.pin1.current"]}})).await.unwrap();
            let r = reply(&mut socket).await;
            assert_eq!(r["result"]["samples"][0]["value"], 0.0);
            assert_eq!(r["result"]["samples"][0]["stale"], false);
            write_frame(&mut socket,&json!({"jsonrpc":"2.0","id":4,"method":"plugin.health","params":{"provider_epoch":EPOCH}})).await.unwrap();
            assert_eq!(reply(&mut socket).await["result"]["alive"], true);
        };
        let (result, ()) = tokio::join!(provider, host);
        result.unwrap();
    }

    #[tokio::test]
    async fn kernel_credentials_and_unexpected_ancillary_data_are_checked() {
        use nix::sys::socket::{setsockopt, sockopt::PassCred};
        let (rx, mut tx) = UnixStream::pair().unwrap();
        let cred = me();
        check_host(&rx, cred).unwrap();
        for bad in [
            HostCredentials {
                uid: cred.uid ^ 1,
                ..cred
            },
            HostCredentials {
                gid: cred.gid ^ 1,
                ..cred
            },
            HostCredentials {
                pid: Some(0),
                ..cred
            },
        ] {
            assert_eq!(
                check_host(&rx, bad).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        setsockopt(&rx, PassCred, &true).unwrap();
        tx.write_all(&[1]).await.unwrap();
        assert_eq!(
            read_some(&rx, &mut [0; 1]).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[tokio::test]
    async fn truncated_oversized_duplicate_and_pipelined_requests_close_session() {
        let mut pipeline = Vec::new();
        for _ in 0..2 {
            let bytes = serde_json::to_vec(&hello()).unwrap();
            pipeline.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            pipeline.extend_from_slice(&bytes);
        }
        let dup = br#"{"jsonrpc":"2.0","id":1,"id":1,"method":"plugin.hello","params":{}}"#;
        let mut duplicate = (dup.len() as u32).to_be_bytes().to_vec();
        duplicate.extend_from_slice(dup);
        for bytes in [
            vec![0, 0],
            vec![0, 0, 0, 0],
            vec![0, 1, 0, 1],
            duplicate,
            pipeline,
        ] {
            let (rx, mut tx) = UnixStream::pair().unwrap();
            tx.write_all(&bytes).await.unwrap();
            tx.shutdown().await.unwrap();
            assert!(serve_stream(rx, "meter", &mut Meter(Vec::new()))
                .await
                .is_err());
        }
    }

    #[tokio::test]
    async fn partial_post_hello_frame_has_one_absolute_deadline() {
        let (rx, mut tx) = UnixStream::pair().unwrap();
        let mut meter = Meter(Vec::new());
        let host = async {
            write_frame(&mut tx, &hello()).await.unwrap();
            reply(&mut tx).await;
            tx.write_all(&[0]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(600)).await;
            tx.write_all(&[0]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(600)).await;
        };
        let (result, ()) = tokio::join!(serve_stream(rx, "meter", &mut meter), host);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn synthetic_nonblocking_input_reports_and_eof_use_the_passive_reader() {
        use nix::{
            fcntl::OFlag,
            unistd::{pipe2, write},
        };
        let (read_end, synthetic_writer) = pipe2(OFlag::O_CLOEXEC | OFlag::O_NONBLOCK).unwrap();
        let mut reader = PassiveReader {
            file: File::from(read_end),
        };
        assert!(reader.next_input().unwrap().is_none());
        let expected = HidInput::Currents {
            connector: 2,
            milliamps: [Some(0), Some(6_250), None, Some(12_250), None, Some(8_000)],
        };
        let bytes = expected.encode().unwrap();
        let earliest = boottime_ns().unwrap();
        assert_eq!(write(&synthetic_writer, &bytes).unwrap(), bytes.len());
        let (at, input) = reader.next_input().unwrap().unwrap();
        assert_eq!(input, expected);
        assert!((earliest..=boottime_ns().unwrap()).contains(&at));
        drop(synthetic_writer);
        assert_eq!(
            reader.next_input().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn physical_enrollment_requires_matching_identity_decoder_and_character_device() {
        let mut b = Binding {
            device: "psu".into(),
            decoder: "isg-passive-v1".into(),
            hidraw_index: 0,
            major: 240,
            minor: 3,
            hid_id: "0003:00001234:00005678".into(),
            hid_phys: "usb-fixture/input0".into(),
            hid_uniq: "enrolled".into(),
        };
        b.validate("psu").unwrap();
        assert!(b.validate("another").is_err());
        let identity =
            b"HID_ID=0003:00001234:00005678\nHID_PHYS=usb-fixture/input0\nHID_UNIQ=enrolled\n";
        b.check_identity(identity).unwrap();
        b.hid_uniq.clear();
        assert!(b.check_identity(identity).is_err());
        b.check_identity(b"HID_ID=0003:00001234:00005678\nHID_PHYS=usb-fixture/input0\n")
            .unwrap();
        assert!(b
            .check_node(&fs::symlink_metadata("/dev/null").unwrap())
            .is_err());
        b.decoder = "active-query".into();
        assert_eq!(
            b.validate("psu").unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        let dir = tempfile::tempdir().unwrap();
        let regular = dir.path().join("invalid-device");
        fs::write(&regular, b"fixture").unwrap();
        assert!(b
            .check_node(&fs::symlink_metadata(&regular).unwrap())
            .is_err());
        assert!(kernel_attribute(&regular, 32).is_err());
        let link = dir.path().join("config-link");
        std::os::unix::fs::symlink(&regular, &link).unwrap();
        assert!(trusted_file(&link).is_err());
    }

    struct PassiveFixture {
        _dir: tempfile::TempDir,
        config: PathBuf,
        socket: PathBuf,
        identity: PathBuf,
        descriptor: PathBuf,
        dev_root: PathBuf,
        node: PathBuf,
    }

    impl PassiveFixture {
        fn new(report_bytes: &[u8]) -> Self {
            use std::os::unix::fs::PermissionsExt;

            let dir = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let config_dir = dir.path().join("etc");
            let sock_dir = dir.path().join("run");
            let dev_root = dir.path().join("dev");
            for subdir in [&config_dir, &sock_dir, &dev_root] {
                fs::create_dir(subdir).unwrap();
                fs::set_permissions(subdir, fs::Permissions::from_mode(0o700)).unwrap();
            }

            let config = config_dir.join("binding.json");
            let config_json = json!({
                "device": "psu",
                "decoder": "isg-passive-v1",
                "hidraw_index": 0,
                "major": 240,
                "minor": 3,
                "hid_id": "0003:00001234:00005678",
                "hid_phys": "usb-fixture/input0",
                "hid_uniq": "enrolled"
            });
            fs::write(&config, serde_json::to_vec(&config_json).unwrap()).unwrap();
            fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();

            let identity = sock_dir.join("hid-identity");
            fs::write(
                &identity,
                b"HID_ID=0003:00001234:00005678\nHID_PHYS=usb-fixture/input0\nHID_UNIQ=enrolled\n",
            )
            .unwrap();
            fs::set_permissions(&identity, fs::Permissions::from_mode(0o600)).unwrap();

            let descriptor = sock_dir.join("hid-descriptor");
            fs::write(&descriptor, crate::PASSIVE_DESCRIPTOR).unwrap();
            fs::set_permissions(&descriptor, fs::Permissions::from_mode(0o600)).unwrap();

            let node = dev_root.join("hidraw0");
            fs::write(&node, report_bytes).unwrap();
            fs::set_permissions(&node, fs::Permissions::from_mode(0o440)).unwrap();

            Self {
                _dir: dir,
                config,
                socket: sock_dir.join("provider.sock"),
                identity,
                descriptor,
                dev_root,
                node,
            }
        }
    }

    #[test]
    fn passive_reader_open_rejects_toctou_inode_symlink_and_post_open_swaps() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let uid = nix::unistd::geteuid().as_raw();
        let expected_input = HidInput::FirmwareAlarm {
            connector: 1,
            active: true,
        };
        let encoded = expected_input.encode().unwrap();

        // 1. Clean open with matching inode decodes the passive report.
        {
            let fixture = PassiveFixture::new(&encoded);
            let mut reader = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: read_only,
                },
            )
            .unwrap();
            let (_at, decoded) = reader.next_input().unwrap().unwrap();
            assert_eq!(decoded, expected_input);
        }

        // 2. TOCTOU inode swap between symlink_metadata() and open() is rejected.
        {
            let fixture = PassiveFixture::new(&encoded);
            let replacement = fixture.dev_root.join("replacement");
            fs::write(&replacement, &encoded).unwrap();
            fs::set_permissions(&replacement, fs::Permissions::from_mode(0o440)).unwrap();
            let node_path = fixture.node.clone();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: move |path: &Path| {
                        fs::rename(&replacement, &node_path)?;
                        read_only(path)
                    },
                },
            )
            .err()
            .expect("inode swap must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert!(err.to_string().contains("changed while opening"));
        }

        // 3. TOCTOU symlink swap between symlink_metadata() and open() fails O_NOFOLLOW.
        {
            let fixture = PassiveFixture::new(&encoded);
            let decoy = fixture.dev_root.join("decoy");
            fs::write(&decoy, &encoded).unwrap();
            fs::set_permissions(&decoy, fs::Permissions::from_mode(0o440)).unwrap();
            let node_path = fixture.node.clone();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: move |path: &Path| {
                        fs::remove_file(&node_path)?;
                        symlink(&decoy, &node_path)?;
                        read_only(path)
                    },
                },
            )
            .err()
            .expect("symlink swap must be rejected");
            assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
        }

        // 4. Post-open descriptor mutation is caught by the second verify() pass.
        {
            let fixture = PassiveFixture::new(&encoded);
            let descriptor = fixture.descriptor.clone();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: move |path: &Path| {
                        let file = read_only(path)?;
                        fs::write(&descriptor, b"corrupted")?;
                        fs::set_permissions(&descriptor, fs::Permissions::from_mode(0o600))?;
                        Ok(file)
                    },
                },
            )
            .err()
            .expect("post-open descriptor change must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        }

        // 5. Post-open identity mutation is caught by the second verify() pass.
        {
            let fixture = PassiveFixture::new(&encoded);
            let identity = fixture.identity.clone();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: move |path: &Path| {
                        let file = read_only(path)?;
                        fs::write(
                            &identity,
                            b"HID_ID=0003:00001234:00009999\nHID_PHYS=usb-fixture/input0\nHID_UNIQ=enrolled\n",
                        )?;
                        fs::set_permissions(&identity, fs::Permissions::from_mode(0o600))?;
                        Ok(file)
                    },
                },
            )
            .err()
            .expect("post-open identity change must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn passive_reader_open_rejects_symlink_and_non_char_device_nodes() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let uid = nix::unistd::geteuid().as_raw();

        // 1. Regular file (even with 0o440 permissions) rejected when require_char_device is true.
        {
            let fixture = PassiveFixture::new(b"");
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: true,
                    open_node: read_only,
                },
            )
            .err()
            .expect("regular file must be rejected as non-char-device");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }

        // 2. Symlink node is rejected before open().
        {
            let fixture = PassiveFixture::new(b"");
            let target = fixture.dev_root.join("real-target");
            fs::write(&target, b"").unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o440)).unwrap();
            fs::remove_file(&fixture.node).unwrap();
            symlink(&target, &fixture.node).unwrap();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: true,
                    open_node: read_only,
                },
            )
            .err()
            .expect("symlink node must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }

        // 3. Symlink to a real character device (/dev/null) is still rejected as symlink.
        {
            let fixture = PassiveFixture::new(b"");
            fs::remove_file(&fixture.node).unwrap();
            symlink(Path::new("/dev/null"), &fixture.node).unwrap();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: true,
                    open_node: read_only,
                },
            )
            .err()
            .expect("symlink to char device must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }

        // 4. FIFO node is rejected even when require_char_device is false.
        {
            let fixture = PassiveFixture::new(b"");
            fs::remove_file(&fixture.node).unwrap();
            nix::unistd::mkfifo(
                &fixture.node,
                nix::sys::stat::Mode::from_bits_truncate(0o440),
            )
            .unwrap();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: read_only,
                },
            )
            .err()
            .expect("FIFO node must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }

        // 5. Writable mode 0o640 on node is rejected (must be strictly 0o440).
        {
            let fixture = PassiveFixture::new(b"");
            fs::set_permissions(&fixture.node, fs::Permissions::from_mode(0o640)).unwrap();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: read_only,
                },
            )
            .err()
            .expect("mode 0o640 node must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn passive_reader_open_rejects_oversized_invalid_and_non_sysfs_descriptors() {
        use std::os::unix::fs::PermissionsExt;

        let uid = nix::unistd::geteuid().as_raw();

        // 1. Oversized HID descriptor (>4096 bytes) -> InvalidData.
        {
            let fixture = PassiveFixture::new(b"");
            fs::write(&fixture.descriptor, vec![0x00; 4097]).unwrap();
            fs::set_permissions(&fixture.descriptor, fs::Permissions::from_mode(0o600)).unwrap();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: read_only,
                },
            )
            .err()
            .expect("oversized descriptor must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }

        // 2. Invalid / modified HID descriptor -> Unsupported.
        for bad in [
            Vec::new(),
            crate::PASSIVE_DESCRIPTOR[..crate::PASSIVE_DESCRIPTOR.len() - 1].to_vec(),
            {
                let mut mutated = crate::PASSIVE_DESCRIPTOR.to_vec();
                mutated[0] ^= 0x01;
                mutated
            },
        ] {
            let fixture = PassiveFixture::new(b"");
            fs::write(&fixture.descriptor, &bad).unwrap();
            fs::set_permissions(&fixture.descriptor, fs::Permissions::from_mode(0o600)).unwrap();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: read_only,
                },
            )
            .err()
            .expect("invalid descriptor must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        }

        // 3. Oversized HID identity (>4096 bytes) -> InvalidData.
        {
            let fixture = PassiveFixture::new(b"");
            fs::write(&fixture.identity, vec![b'A'; 4097]).unwrap();
            fs::set_permissions(&fixture.identity, fs::Permissions::from_mode(0o600)).unwrap();
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: false,
                    require_char_device: false,
                    open_node: read_only,
                },
            )
            .err()
            .expect("oversized identity must be rejected");
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }

        // 4. require_sysfs == true rejects regular tmpfs/ext4 attributes.
        {
            let fixture = PassiveFixture::new(b"");
            let err = PassiveReader::open_with(
                &fixture.config,
                &fixture.socket,
                "psu",
                OpenEnv {
                    dev_root: fixture.dev_root.clone(),
                    expected_uid: uid,
                    require_sysfs: true,
                    require_char_device: false,
                    open_node: read_only,
                },
            )
            .err()
            .expect("non-sysfs identity must be rejected when require_sysfs is true");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }
    }
}
