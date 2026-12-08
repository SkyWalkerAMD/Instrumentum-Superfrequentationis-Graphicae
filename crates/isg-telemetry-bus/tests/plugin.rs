#![cfg(target_os = "linux")]

use isg_protocol::{ErrorKind, IsgResult, PluginRole, SampleStatus};
use isg_telemetry_bus::{
    boottime_ns, run_plugin_endpoint_until, run_plugin_endpoint_with_display_gid, AllowedSource,
    PluginBinding, PluginEvent, TelemetryBus,
};
use nix::unistd::{chown, getegid, geteuid, getgroups, setgid, setgroups, setuid, Gid, Uid};
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream as BlockingStream;
use std::process::Stdio;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const MS: u64 = 1_000_000;

fn binding(uid: u32) -> PluginBinding {
    let current = AllowedSource {
        id: "pin1.current".into(),
        device: "psu-a".into(),
        channel: "c0.pin1".into(),
        metric: "current".into(),
        unit: "mA".into(),
        min_period_ms: 100,
        ttl_ms: 250,
        min_value: 0.0,
        max_value: 25000.0,
    };
    let alarm = AllowedSource {
        id: "c0.alarm".into(),
        channel: "c0".into(),
        metric: "alarm".into(),
        unit: "flag".into(),
        max_value: 1.0,
        ..current.clone()
    };
    PluginBinding {
        provider: "bench.meter".into(),
        uid,
        roles: vec![PluginRole::Telemetry],
        sources: vec![current, alarm],
    }
}

fn accounts() -> (u32, u32) {
    if geteuid().is_root() {
        (65534, 65534)
    } else {
        (geteuid().as_raw(), getegid().as_raw())
    }
}

struct Harness {
    _dir: TempDir,
    host: JoinHandle<IsgResult<()>>,
    child: Child,
    stop: watch::Sender<bool>,
    events: mpsc::Receiver<PluginEvent>,
}

impl Harness {
    async fn start(mode: &str, old: &str, deny: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (uid, gid) = accounts();
        let socket = dir.path().join("meter.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        if geteuid().is_root() {
            chown(dir.path(), None, Some(Gid::from_raw(gid))).unwrap();
            chown(&socket, None, Some(Gid::from_raw(gid))).unwrap();
        }
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o660)).unwrap();
        let child = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "synthetic_peripheral",
                "--ignored",
                "--nocapture",
            ])
            .env("ISG_TEST_SOCKET", socket)
            .env("ISG_TEST_MODE", mode)
            .env("ISG_TEST_GROUPS", deny)
            .env("ISG_TEST_OLD_EPOCH", old)
            .env("ISG_TEST_HOST_UID", geteuid().to_string())
            .env("ISG_TEST_HOST_GID", getegid().to_string())
            .env("ISG_TEST_HOST_PID", std::process::id().to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = if deny == "pid" {
            std::process::id()
        } else {
            child.id().unwrap()
        };
        let uid = if deny == "uid" {
            if uid == 1001 {
                1002
            } else {
                1001
            }
        } else {
            uid
        };
        let (sink, events) = mpsc::channel(32);
        let (stop, stop_rx) = watch::channel(false);
        let expected_gid = if deny == "primary" { gid ^ 0x4000 } else { gid };
        let legacy = deny == "account";
        let v2 = mode.starts_with("v2_");
        let host = tokio::spawn(async move {
            if legacy {
                return run_plugin_endpoint_until(listener, binding(uid), pid, 1, sink, stop_rx)
                    .await;
            }
            let (_display, lines) = watch::channel(Vec::new());
            if v2 {
                return isg_telemetry_bus::run_plugin_endpoint_versioned_gid(
                    listener,
                    binding(uid),
                    pid,
                    expected_gid,
                    1,
                    sink,
                    stop_rx,
                    lines,
                    isg_telemetry_bus::PLUGIN_PROTOCOL_VERSION,
                )
                .await;
            }
            run_plugin_endpoint_with_display_gid(
                listener,
                binding(uid),
                pid,
                expected_gid,
                1,
                sink,
                stop_rx,
                lines,
            )
            .await
        });
        Self {
            _dir: dir,
            host,
            child,
            stop,
            events,
        }
    }

    async fn event(&mut self) -> PluginEvent {
        timeout(Duration::from_secs(5), self.events.recv())
            .await
            .unwrap()
            .expect("missing host event")
    }

    async fn finish(self) -> IsgResult<()> {
        let result = timeout(Duration::from_secs(6), self.host)
            .await
            .unwrap()
            .unwrap();
        child_ok(self.child).await;
        result
    }
}

async fn child_ok(child: Child) {
    let o = timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        o.status.success(),
        "synthetic peer: {} {}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
}

fn encoded(value: &Value) -> Vec<u8> {
    let data = serde_json::to_vec(value).unwrap();
    let mut frame = (data.len() as u32).to_be_bytes().to_vec();
    frame.extend(data);
    frame
}

fn send_result(socket: &mut BlockingStream, id: u32, result: Value) {
    let bytes = encoded(&json!({"jsonrpc":"2.0","id":id,"result":result}));
    for fragment in bytes.chunks(7) {
        socket.write_all(fragment).unwrap();
    }
}

fn with_rights(socket: &BlockingStream, bytes: &mut [u8]) {
    use nix::libc;
    let file = fs::File::open("/dev/null").unwrap();
    let size = std::mem::size_of::<i32>() as u32;
    // SAFETY: the control storage is sized with CMSG_SPACE and aligned to a
    // machine word. All referenced buffers and the harmless file outlive sendmsg.
    unsafe {
        let space = libc::CMSG_SPACE(size) as usize;
        let mut control = vec![0usize; space.div_ceil(std::mem::size_of::<usize>())];
        let mut iov = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let header = libc::CMSG_FIRSTHDR(&msg);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<i32>(), file.as_raw_fd());
        assert_eq!(
            libc::sendmsg(socket.as_raw_fd(), &msg, libc::MSG_NOSIGNAL),
            bytes.len() as isize
        );
    }
}

// Invoked as a separate test process for each case. It drops privilege before
// opening the socket, independently checks the host credential, and speaks bytes.
#[test]
#[ignore = "subprocess entry point for the Unix socket integration tests"]
fn synthetic_peripheral() {
    let (uid, gid) = accounts();
    if geteuid().is_root() {
        let groups = match env::var("ISG_TEST_GROUPS").unwrap().as_str() {
            "foreign" => vec![Gid::from_raw(62_042)],
            "same" => vec![Gid::from_raw(gid); 12],
            _ => Vec::new(),
        };
        setgroups(&groups).unwrap();
        setgid(Gid::from_raw(gid)).unwrap();
        setuid(Uid::from_raw(uid)).unwrap();
    }
    let mode = env::var("ISG_TEST_MODE").unwrap();
    if mode == "v2_sdk" {
        serve_sdk_fixture(uid);
        return;
    }
    let mut socket = BlockingStream::connect(env::var_os("ISG_TEST_SOCKET").unwrap()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(if mode == "v2_health" {
            8
        } else {
            4
        })))
        .unwrap();
    let peer =
        nix::sys::socket::getsockopt(&socket, nix::sys::socket::sockopt::PeerCredentials).unwrap();
    assert_eq!(
        peer.uid(),
        env::var("ISG_TEST_HOST_UID")
            .unwrap()
            .parse::<u32>()
            .unwrap()
    );
    if mode == "intruder" {
        assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
        return;
    }
    let mut reads = 0;
    let mut epoch = String::new();
    let mut expected_id = 1u32;
    let mut stamp = 0;
    loop {
        let mut size = [0; 4];
        if socket.read_exact(&mut size).is_err() {
            return;
        }
        let mut data = vec![0; u32::from_be_bytes(size) as usize];
        socket.read_exact(&mut data).unwrap();
        let request: Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(request["id"], expected_id);
        let id = expected_id;
        expected_id += 1;
        let params = &request["params"];
        if id > 1 {
            assert_eq!(params["provider_epoch"], epoch);
        }
        let result = match request["method"].as_str().unwrap() {
            "session.hello" | "plugin.hello" => {
                epoch = params["provider_epoch"].as_str().unwrap().to_owned();
                assert_eq!(epoch.len(), 22);
                let version = if mode.starts_with("v2_") { 2 } else { 1 };
                assert_eq!(params["versions"], json!([version]));
                let welcome = json!({"provider":params["provider"],"provider_epoch":epoch,
                    "version":version,"roles":["telemetry"]});
                if mode == "coalesced" {
                    let mut batch = encoded(&json!({"jsonrpc":"2.0","id":1,"result":welcome}));
                    batch.extend(encoded(&json!({"jsonrpc":"2.0","id":2,
                        "result":{"provider_epoch":epoch,"revision":1,"sources":[],"next":null}})));
                    socket.write_all(&batch).unwrap();
                    return;
                }
                if mode == "rights" {
                    let mut frame = encoded(&json!({"jsonrpc":"2.0","id":id,"result":welcome}));
                    with_rights(&socket, &mut frame);
                    return;
                }
                if mode == "oversize" {
                    socket.write_all(&65537u32.to_be_bytes()).unwrap();
                    return;
                }
                if mode == "duplicate_key" {
                    let payload = br#"{"jsonrpc":"2.0","id":1,"id":1,"result":{}}"#;
                    socket
                        .write_all(&(payload.len() as u32).to_be_bytes())
                        .unwrap();
                    socket.write_all(payload).unwrap();
                    return;
                }
                welcome
            }
            "sources.list" | "plugin.sources" => {
                let offset = params["offset"].as_u64().unwrap() as usize;
                let grants = binding(uid);
                let s = &grants.sources[offset];
                let mut desc = json!({"id":s.id,"device":s.device,"channel":s.channel,"metric":s.metric,
                    "unit":s.unit,"min_period_ms":100,"ttl_ms":200});
                match mode.as_str() {
                    "v2_health" => desc["min_period_ms"] = json!(60_000),
                    "unbound" => desc["device"] = json!("psu-b"),
                    "unit" => desc["unit"] = json!("A"),
                    "unknown" => desc["id"] = json!("unauthorized"),
                    _ => {}
                }
                let next = if mode == "offset" {
                    Some(0)
                } else if offset == 0 {
                    Some(1)
                } else {
                    None
                };
                json!({"provider_epoch":epoch,"revision":1,"sources":[desc],"next":next})
            }
            "plugin.health" => {
                assert_eq!(mode, "v2_health");
                send_result(
                    &mut socket,
                    id,
                    json!({"provider_epoch":epoch,"alive":true}),
                );
                return;
            }
            "plugin.poll" => {
                reads += 1;
                if mode == "v2_slow" {
                    std::thread::sleep(Duration::from_millis(1150));
                    return;
                }
                if reads == 1 {
                    stamp = boottime_ns().unwrap();
                }
                let mut rows: Vec<_> = params["ids"].as_array().unwrap().iter().map(|src| json!({
                    "id":src, "provider":"bench.meter", "ttl_ms":200, "stale":false, "value":0,
                    "sample_seq":1, "time_basis":"source_sample", "status":"ok", "collected_at_mono_ns":stamp
                })).collect();
                match mode.as_str() {
                    "v2_provider" => rows[0]["provider"] = json!("unbound"),
                    "v2_ttl" => rows[0]["ttl_ms"] = json!(101),
                    "v2_future" => rows[0]["collected_at_mono_ns"] = json!(u64::MAX),
                    "v2_seq" if reads > 1 => rows[0]["value"] = json!(1),
                    _ => {}
                }
                json!({"provider_epoch":epoch, "revision":1, "samples":rows})
            }
            "samples.read" => {
                reads += 1;
                if matches!(mode.as_str(), "cache" | "per_item") && reads == 3 {
                    // The body never completes. The last published data stays visible and goes stale.
                    socket.write_all(&[0, 0, 0, 20, b'{']).unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(3));
                let now_ms = boottime_ns().unwrap() / MS;
                let (sample_ms, seq) = if mode == "cache" && reads == 1 {
                    (now_ms.saturating_sub(1000), 7)
                } else if mode == "cache" {
                    (now_ms, reads - 1)
                } else {
                    (now_ms, reads)
                };
                let mut samples: Vec<_> = params["ids"].as_array().unwrap().iter().rev().map(|src| {
                    if mode == "per_item" && reads == 2 && src == "c0.alarm" {
                        json!({"id":src,"status":"unavailable","value":null,"collected_at_ms":null,
                            "sample_seq":null,"time_basis":"unknown"})
                    } else {
                        json!({"id":src,"status":"ok","value":0,"collected_at_ms":sample_ms,
                            "sample_seq":seq,"time_basis":"source_sample"})
                    }
                }).collect();
                let epoch = if mode == "old_epoch" {
                    env::var("ISG_TEST_OLD_EPOCH").unwrap()
                } else {
                    epoch.clone()
                };
                if mode == "incomplete" {
                    samples.pop();
                }
                if mode == "out_of_range" {
                    samples[0]["value"] = json!(99999);
                }
                let result = json!({"provider_epoch":epoch,"revision":1,"samples":samples});
                if mode == "timeout" && reads == 2 {
                    let late = encoded(&json!({"jsonrpc":"2.0","id":id,"result":result}));
                    socket.write_all(&late[..5]).unwrap();
                    std::thread::sleep(Duration::from_millis(1150));
                    let _ = socket.write_all(&late[5..]);
                    return;
                }
                result
            }
            "session.close" => {
                send_result(
                    &mut socket,
                    id,
                    json!({"provider_epoch":epoch,"closed":true}),
                );
                return;
            }
            other => panic!("unexpected method {other}"),
        };
        send_result(&mut socket, id, result);
    }
}

// An unprivileged multi-group login cannot manufacture a dedicated peer.
// Exercise its real rejection, and run admitted-session scenarios under a
// dedicated account or a supervisor able to drop groups in the child.
async fn dedicated_fixture() -> bool {
    if geteuid().is_root() || getgroups().unwrap().iter().all(|g| *g == getegid()) {
        return true;
    }
    assert_group_denied("login").await;
    eprintln!("Verified multi-group login rejection; admitted-session checks require a dedicated test identity.");
    false
}

async fn assert_group_denied(case: &str) {
    let mut h = Harness::start("intruder", "", case).await;
    assert!(timeout(Duration::from_secs(5), h.events.recv())
        .await
        .unwrap()
        .is_none());
    assert_eq!(h.finish().await.unwrap_err().kind, ErrorKind::Permission);
}

#[tokio::test]
async fn fragmented_pages_cached_start_real_zero_and_partial_eof() {
    if !dedicated_fixture().await {
        return;
    }
    let mut h = Harness::start("cache", "", "").await;
    let mut bus = TelemetryBus::new(1);
    h.event().await.apply(&mut bus).unwrap(); // hello
    h.event().await.apply(&mut bus).unwrap(); // complete two-page directory
    h.event().await.apply(&mut bus).unwrap(); // old upstream cache
    let first = bus.snapshot(boottime_ns().unwrap());
    assert_eq!(first.samples.len(), 2);
    assert!(first.samples.iter().all(|s| s.stale && s.value.is_none()));
    h.event().await.apply(&mut bus).unwrap();
    let now = boottime_ns().unwrap();
    let frame = bus.snapshot(now);
    for s in &frame.samples {
        assert!(!s.stale);
        assert_eq!(
            (s.value, s.sample_seq, s.ttl_ns),
            (Some(0.0), Some(1), 200 * MS)
        );
        assert_eq!(s.collected_at_mono_ns.unwrap() % MS, 0);
        assert_eq!(bus.stats(&s.key).unwrap().count, 1);
        assert!(bus.fresh_for_control(&s.key, now).is_none());
    }
    h.event().await.apply(&mut bus).unwrap();
    for s in bus.snapshot(boottime_ns().unwrap()).samples {
        assert!(s.stale);
        assert_eq!(s.value, Some(0.0));
        assert_eq!(s.last_status, SampleStatus::Unavailable);
    }
    assert_eq!(h.finish().await.unwrap_err().kind, ErrorKind::Unavailable);
}

#[tokio::test]
async fn timeout_late_reply_reconnect_and_stale_session_event() {
    if !dedicated_fixture().await {
        return;
    }
    let mut bus = TelemetryBus::new(1);
    let mut first = Harness::start("timeout", "", "").await;
    first.event().await.apply(&mut bus).unwrap();
    first.event().await.apply(&mut bus).unwrap();
    let old = bus.snapshot(boottime_ns().unwrap()).samples[0]
        .provider_epoch
        .clone();
    let delayed = first.event().await;
    first.event().await.apply(&mut bus).unwrap();
    assert_eq!(
        bus.snapshot(boottime_ns().unwrap()).samples[0].last_status,
        SampleStatus::Timeout
    );
    assert_eq!(first.finish().await.unwrap_err().kind, ErrorKind::Timeout);
    let mut second = Harness::start("old_epoch", &old, "").await;
    second.event().await.apply(&mut bus).unwrap();
    assert_eq!(delayed.apply(&mut bus).unwrap_err().kind, ErrorKind::Stale);
    second.event().await.apply(&mut bus).unwrap();
    second.event().await.apply(&mut bus).unwrap();
    let new = bus.snapshot(boottime_ns().unwrap());
    assert!(new
        .samples
        .iter()
        .all(|s| s.provider_epoch != old && s.sample_seq.is_none()));
    assert_eq!(second.finish().await.unwrap_err().kind, ErrorKind::Invalid);
}

#[tokio::test]
async fn device_failure_isolated_and_unmapped_virtual_clock_has_no_sample() {
    if !dedicated_fixture().await {
        return;
    }
    let mut bus = TelemetryBus::new(1);
    let mut h = Harness::start("per_item", "", "").await;
    for _ in 0..3 {
        h.event().await.apply(&mut bus).unwrap();
    }
    h.event().await.apply(&mut bus).unwrap();
    let frame = bus.snapshot(boottime_ns().unwrap());
    assert!(frame
        .samples
        .iter()
        .any(|s| s.key.metric == "current" && s.sample_seq == Some(2) && !s.stale));
    assert!(frame
        .samples
        .iter()
        .any(|s| s.key.metric == "alarm" && s.sample_seq == Some(1) && s.stale));
    h.event().await.apply(&mut bus).unwrap();
    h.finish().await.unwrap_err();

    let mut h = Harness::start("graceful", "", "").await;
    for t in 0..3 {
        h.event().await.apply_unmapped(&mut bus, t).unwrap();
    }
    for s in bus.snapshot(2).samples {
        assert!(s.stale && s.value.is_none() && s.collected_at_mono_ns.is_none());
        assert_eq!(s.last_status, SampleStatus::UnknownTime);
        assert_eq!(s.last_attempt_mono_ns, Some(2));
        assert_eq!(bus.stats(&s.key).unwrap().count, 0);
    }
    h.stop.send(true).unwrap();
    h.finish().await.unwrap();
}

#[tokio::test]
async fn wrong_credentials_are_refused_before_hello() {
    for deny in ["pid", "uid"] {
        let mut h = Harness::start("intruder", "", deny).await;
        let exit = timeout(Duration::from_secs(3), h.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(exit.success());
        assert!(h.events.try_recv().is_err());
        h.stop.send(true).unwrap();
        h.finish().await.unwrap();
    }
}

#[tokio::test]
async fn envelope_coalescing_ancillary_data_directory_and_grant_failures() {
    if !dedicated_fixture().await {
        return;
    }
    for (mode, expected) in [
        ("coalesced", ErrorKind::Invalid),
        ("rights", ErrorKind::Invalid),
        ("oversize", ErrorKind::Invalid),
        ("duplicate_key", ErrorKind::Invalid),
        ("offset", ErrorKind::Invalid),
        ("unbound", ErrorKind::Permission),
        ("unit", ErrorKind::Permission),
        ("unknown", ErrorKind::Permission),
        ("incomplete", ErrorKind::Invalid),
        ("out_of_range", ErrorKind::Invalid),
    ] {
        let mut h = Harness::start(mode, "", "").await;
        let mut bus = TelemetryBus::new(1);
        while let Some(event) = timeout(Duration::from_secs(4), h.events.recv())
            .await
            .unwrap()
        {
            event.apply(&mut bus).unwrap();
        }
        assert!(bus
            .snapshot(boottime_ns().unwrap())
            .samples
            .iter()
            .all(|s| s.value.is_none()));
        assert_eq!(h.finish().await.unwrap_err().kind, expected, "{mode}");
    }
}

#[tokio::test]
async fn primary_and_supplementary_groups_checked_by_kernel_before_hello() {
    assert_group_denied("primary").await;
    if geteuid().is_root() {
        assert_group_denied("foreign").await;
    }
    if dedicated_fixture().await {
        for case in ["same", "account"] {
            let mut h = Harness::start("graceful", "", case).await;
            let mut bus = TelemetryBus::new(1);
            for _ in 0..3 {
                h.event().await.apply(&mut bus).unwrap();
            }
            assert_eq!(bus.snapshot(boottime_ns().unwrap()).samples.len(), 2);
            h.stop.send(true).unwrap();
            h.finish().await.unwrap();
        }
    }
}

struct SdkFixture {
    sources: Vec<isg_protocol::SourceDescriptor>,
    pin_time: Option<u64>,
    reads: u64,
}

impl isg_plugin_sdk::TelemetryProvider for SdkFixture {
    fn sources(&self) -> &[isg_protocol::SourceDescriptor] {
        &self.sources
    }
    fn poll(
        &mut self,
        ids: &[String],
        now: u64,
    ) -> std::io::Result<Vec<isg_protocol::PluginSampleV2>> {
        self.reads += 1;
        let pin_time = *self.pin_time.get_or_insert(now);
        Ok(ids
            .iter()
            .map(|id| {
                let pin = id == "pin1.current";
                isg_protocol::PluginSampleV2 {
                    id: id.clone(),
                    provider: "bench.meter".into(),
                    status: isg_protocol::PluginStatus::Ok,
                    value: Some(0.0),
                    sample_seq: Some(if pin { 1 } else { self.reads }),
                    collected_at_mono_ns: Some(if pin { pin_time } else { now }),
                    ttl_ms: 1000,
                    time_basis: isg_protocol::TimeBasis::DirectRead,
                    stale: pin && self.reads >= 2,
                }
            })
            .collect())
    }
}

fn serve_sdk_fixture(uid: u32) {
    use isg_plugin_sdk::{serve_provider, HostCredentials};
    let fixture = binding(uid);
    let sources = fixture
        .sources
        .iter()
        .map(|s| isg_protocol::SourceDescriptor {
            id: s.id.clone(),
            device: s.device.clone(),
            channel: s.channel.clone(),
            metric: s.metric.clone(),
            unit: s.unit.clone(),
            min_period_ms: 100,
            ttl_ms: 1000,
        })
        .collect();
    let mut provider = SdkFixture {
        sources,
        pin_time: None,
        reads: 0,
    };
    let host = HostCredentials {
        uid: env::var("ISG_TEST_HOST_UID").unwrap().parse().unwrap(),
        gid: env::var("ISG_TEST_HOST_GID").unwrap().parse().unwrap(),
        pid: Some(env::var("ISG_TEST_HOST_PID").unwrap().parse().unwrap()),
    };
    let socket = std::path::PathBuf::from(env::var_os("ISG_TEST_SOCKET").unwrap());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(serve_provider(
            &socket,
            &fixture.provider,
            host,
            &mut provider,
        ))
        .unwrap();
}

#[tokio::test]
async fn authenticated_sdk_poll_disconnect_health_and_original_stale_time() {
    if !dedicated_fixture().await {
        return;
    }
    let mut h = Harness::start("v2_sdk", "", "").await;
    let mut bus = TelemetryBus::new(1);
    for _ in 0..3 {
        h.event().await.apply(&mut bus).unwrap();
    }
    let now = boottime_ns().unwrap();
    let frames = bus.snapshot(now);
    let pin = frames
        .samples
        .iter()
        .find(|s| s.key.metric == "current")
        .unwrap();
    assert!(!pin.stale);
    assert_eq!(pin.ttl_ns, 250 * MS);
    assert!(bus.fresh_for_control(&pin.key, now).is_none());
    let health = &bus.plugin_health(now)[0];
    assert!(health.online && !health.stale);
    assert_eq!((health.protocol_version, health.source_count), (2, 2));
    assert!(health.latency_ms.is_some() && health.last_poll_mono_ns.is_some());
    h.event().await.apply(&mut bus).unwrap();
    let frame = bus.snapshot(boottime_ns().unwrap());
    let retained = frame.samples.iter().find(|s| s.key == pin.key).unwrap();
    assert!(retained.stale);
    assert_eq!(
        (retained.collected_at_mono_ns, retained.sample_seq),
        (pin.collected_at_mono_ns, pin.sample_seq)
    );
    assert!(frame
        .samples
        .iter()
        .any(|s| s.key.metric == "alarm" && !s.stale));
    h.stop.send(true).unwrap();
    while let Some(e) = timeout(Duration::from_secs(3), h.events.recv())
        .await
        .unwrap()
    {
        e.apply(&mut bus).unwrap();
    }
    h.finish().await.unwrap();
    let now = boottime_ns().unwrap();
    assert_eq!(
        (
            bus.plugin_health(now)[0].online,
            bus.plugin_health(now)[0].stale
        ),
        (false, true)
    );
    assert!(bus
        .snapshot(now)
        .samples
        .iter()
        .all(|s| s.stale && s.collected_at_mono_ns.is_some()));
}

#[tokio::test]
async fn v2_rejects_foreign_identity_ttl_future_and_reused_sequence() {
    if !dedicated_fixture().await {
        return;
    }
    for (mode, expected) in [
        ("v2_provider", ErrorKind::Permission),
        ("v2_ttl", ErrorKind::Invalid),
        ("v2_future", ErrorKind::Invalid),
        ("v2_seq", ErrorKind::Invalid),
    ] {
        let mut h = Harness::start(mode, "", "").await;
        let mut bus = TelemetryBus::new(1);
        while let Some(e) = timeout(Duration::from_secs(4), h.events.recv())
            .await
            .unwrap()
        {
            e.apply(&mut bus).unwrap();
        }
        assert_eq!(h.finish().await.unwrap_err().kind, expected, "{mode}");
        assert!(bus
            .snapshot(boottime_ns().unwrap())
            .samples
            .iter()
            .all(|s| s.stale && s.value != Some(1.0)));
    }
}

#[tokio::test]
async fn stalled_v2_backend_does_not_block_an_independent_publication() {
    if !dedicated_fixture().await {
        return;
    }
    let mut h = Harness::start("v2_slow", "", "").await;
    let mut bus = TelemetryBus::new(1);
    for _ in 0..2 {
        h.event().await.apply(&mut bus).unwrap();
    }
    let at = boottime_ns().unwrap();
    let key = isg_protocol::StreamKey {
        provider: "nvml".into(),
        device_id: "bench".into(),
        channel_id: "gpu".into(),
        metric: "temperature".into(),
        unit: "C".into(),
    };
    bus.ingest(
        isg_protocol::Reading {
            key: key.clone(),
            bus_epoch: 1,
            provider_epoch: "native".into(),
            sample_seq: Some(1),
            value: Some(43.0),
            collected_at_mono_ns: Some(at),
            time_basis: isg_protocol::TimeBasis::DirectRead,
            status: SampleStatus::Ok,
            ttl_ns: 10_000 * MS,
        },
        at,
    )
    .unwrap();
    assert!(bus
        .snapshot(at)
        .samples
        .iter()
        .any(|s| s.key == key && !s.stale));
    assert!(timeout(Duration::from_millis(100), h.events.recv())
        .await
        .is_err());
    h.event().await.apply(&mut bus).unwrap();
    assert_eq!(h.finish().await.unwrap_err().kind, ErrorKind::Timeout);
    assert!(bus
        .fresh_for_control(&key, boottime_ns().unwrap())
        .is_some());
}

#[tokio::test]
async fn v2_idle_heartbeat_retains_poll_and_collection_clocks() {
    if !dedicated_fixture().await {
        return;
    }
    let mut h = Harness::start("v2_health", "", "").await;
    let mut bus = TelemetryBus::new(1);
    for _ in 0..3 {
        h.event().await.apply(&mut bus).unwrap();
    }
    let at = boottime_ns().unwrap();
    let last_poll = bus.plugin_health(at)[0].last_poll_mono_ns;
    let old = bus.snapshot(at).samples[0].collected_at_mono_ns;
    // The peer finishes after its first scheduled plugin.health response.
    timeout(Duration::from_secs(8), h.events.recv())
        .await
        .unwrap()
        .unwrap()
        .apply(&mut bus)
        .unwrap();
    assert_eq!(h.finish().await.unwrap_err().kind, ErrorKind::Unavailable);
    let now = boottime_ns().unwrap();
    assert_eq!(bus.plugin_health(now)[0].last_poll_mono_ns, last_poll);
    let reading = &bus.snapshot(now).samples[0];
    assert!(reading.stale);
    assert_eq!(reading.collected_at_mono_ns, old);
}
