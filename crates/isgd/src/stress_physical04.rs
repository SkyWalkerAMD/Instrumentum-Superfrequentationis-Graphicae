//! Authenticate and track one socket-activated, unprivileged worker instance.
use crate::systemd_bus::{self, PROPERTIES, SERVICE, UNIT};
use isg_protocol::{write_worker_message_async, WorkerHandshake};
use nix::sys::socket::{
    connect as connect_fd, recvmsg, setsockopt, socket, sockopt, AddressFamily,
    ControlMessageOwned, MsgFlags, SockFlag, SockType, UnixAddr, UnixCredentials,
};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, IoSliceMut, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, Interest};
use tokio::net::UnixStream;
use tokio::time::timeout;
use zbus::names::OwnedUniqueName;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::Proxy;

const PARENT: &str = "/run/isg-compute";
const SOCKET: &str = "/run/isg-compute/worker.sock";
const BUS_WAIT: Duration = Duration::from_millis(1_000);
const MIN_BUS_WAIT: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitProbe {
    Running,
    Exited(bool),
    TransientBusError,
}

fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn authenticated_paths(
    parent_path: &Path,
    socket_path: &Path,
    expected_uid: u32,
    expected_gid: u32,
) -> io::Result<()> {
    let parent = fs::symlink_metadata(parent_path)?;
    let socket = fs::symlink_metadata(socket_path)?;
    if !parent.is_dir()
        || parent.uid() != expected_uid
        || parent.gid() != expected_gid
        || parent.mode() & 0o7777 != 0o700
        || !socket.file_type().is_socket()
        || socket.uid() != expected_uid
        || socket.gid() != expected_gid
        || socket.mode() & 0o7777 != 0o600
    {
        return Err(denied("untrusted packaged compute socket or directory"));
    }
    Ok(())
}

fn authenticated_path() -> io::Result<()> {
    let run = fs::symlink_metadata("/run")?;
    if !run.is_dir() || run.uid() != 0 || run.mode() & 0o022 != 0 {
        return Err(denied("untrusted /run runtime directory"));
    }
    authenticated_paths(Path::new(PARENT), Path::new(SOCKET), 0, 0)
}

async fn open_socket() -> io::Result<UnixStream> {
    authenticated_path()?;
    let fd = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC,
        None,
    )?;
    // SO_PEERCRED here could name the systemd listener. Receive the credentials
    // attached by the kernel to the worker's actual first message instead.
    setsockopt(&fd, sockopt::PassCred, &true)?;
    match connect_fd(fd.as_raw_fd(), &UnixAddr::new(SOCKET)?) {
        Ok(()) | Err(nix::errno::Errno::EINPROGRESS) => {}
        Err(e) => return Err(e.into()),
    }
    let stream = UnixStream::from_std(std::os::unix::net::UnixStream::from(fd))?;
    stream.writable().await?;
    if let Some(e) = stream.take_error()? {
        return Err(e);
    }
    Ok(stream)
}

async fn hello(stream: &mut UnixStream, uid: u32, gid: u32) -> io::Result<i32> {
    let mut first = [0; 1];
    let cred = loop {
        stream.readable().await?;
        let read = stream.try_io(Interest::READABLE, || {
            let mut iov = [IoSliceMut::new(&mut first)];
            // Linux caps ancillary rights at 253 descriptors. Close unexpected
            // rights immediately, even when the peer also supplied credentials.
            let mut control = nix::cmsg_space!(UnixCredentials, [i32; 253]);
            let msg = recvmsg::<()>(
                stream.as_raw_fd(),
                &mut iov,
                Some(&mut control),
                MsgFlags::MSG_CMSG_CLOEXEC,
            )?;
            let mut credentials = None;
            let mut invalid = msg.bytes != 1;
            for ancillary in msg.cmsgs()? {
                match ancillary {
                    ControlMessageOwned::ScmCredentials(c) if credentials.is_none() => {
                        credentials = Some(c)
                    }
                    ControlMessageOwned::ScmRights(fds) => {
                        invalid = true;
                        for fd in fds {
                            let _ = nix::unistd::close(fd);
                        }
                    }
                    _ => invalid = true,
                }
            }
            credentials
                .filter(|c| !invalid && c.pid() > 1 && c.uid() == uid && c.gid() == gid)
                .ok_or_else(|| {
                    denied("compute sender credentials did not match the worker account")
                })
        });
        match read {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            result => break result?,
        }
    };
    let mut expected = serde_json::to_vec(&WorkerHandshake::Hello).map_err(io::Error::other)?;
    expected.push(b'\n');
    let mut line = vec![0; expected.len()];
    line[0] = first[0];
    stream.read_exact(&mut line[1..]).await?;
    if line != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid hardware worker greeting",
        ));
    }
    Ok(cred.pid())
}

fn instance_name(name: &str) -> bool {
    name.strip_prefix("isg-compute@")
        .and_then(|name| name.strip_suffix(".service"))
        .is_some_and(|id| {
            !id.is_empty()
                && id.len() < 230
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:\\".contains(&b))
        })
}

fn parse_service_exit_ok(props: &HashMap<String, OwnedValue>) -> bool {
    let Some(code) = props
        .get("ExecMainCode")
        .and_then(|value| i32::try_from(value).ok())
    else {
        return false;
    };
    let Some(status) = props
        .get("ExecMainStatus")
        .and_then(|value| i32::try_from(value).ok())
    else {
        return false;
    };
    let Some(result) = props
        .get("Result")
        .and_then(|value| <&str>::try_from(value).ok())
    else {
        return false;
    };
    code == libc::CLD_EXITED && status == 0 && result == "success"
}

struct Group {
    directory: File,
    unified: bool,
}

impl Group {
    fn member(pid: i32, unit: &str) -> io::Result<Self> {
        let memberships = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
        Self::member_from(
            pid,
            unit,
            &memberships,
            Path::new("/sys/fs/cgroup"),
            Path::new("/sys/fs/cgroup/systemd"),
        )
    }

    fn member_from(
        pid: i32,
        unit: &str,
        memberships: &str,
        unified_root: &Path,
        legacy_root: &Path,
    ) -> io::Result<Self> {
        for line in memberships.lines() {
            let mut fields = line.splitn(3, ':');
            let (Some(id), Some(controllers), Some(path)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let unified = id == "0" && controllers.is_empty();
            if !unified && !controllers.split(',').any(|c| c == "name=systemd") {
                continue;
            }
            let Ok(relative) = Path::new(path).strip_prefix("/") else {
                continue;
            };
            if relative.file_name().is_none_or(|name| name != unit)
                || !relative
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
            {
                continue;
            }
            let root = if unified { unified_root } else { legacy_root };
            let group = Self {
                directory: File::open(root.join(relative))?,
                unified,
            };
            let members = group.read("cgroup.procs")?;
            if members.lines().any(|p| p.parse::<i32>() == Ok(pid)) && group.populated()? {
                return Ok(group);
            }
        }
        Err(denied(
            "compute process is outside its activated service cgroup",
        ))
    }

    fn read(&self, name: &str) -> io::Result<String> {
        let path =
            PathBuf::from(format!("/proc/self/fd/{}", self.directory.as_raw_fd())).join(name);
        let mut contents = String::new();
        File::open(path)?
            .take(65537)
            .read_to_string(&mut contents)?;
        if contents.len() > 65536 {
            return Err(io::Error::other("cgroup status exceeds limit"));
        }
        Ok(contents)
    }

    fn populated(&self) -> io::Result<bool> {
        let contents = match self.read(if self.unified {
            "cgroup.events"
        } else {
            "cgroup.procs"
        }) {
            Ok(contents) => contents,
            // The pinned cgroup directory has been removed by its manager.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        if self.unified {
            return contents
                .lines()
                .find_map(|line| match line {
                    "populated 0" => Some(false),
                    "populated 1" => Some(true),
                    _ => None,
                })
                .ok_or_else(|| io::Error::other("missing cgroup population state"));
        }
        Ok(!contents.trim().is_empty())
    }
}

fn pidfd(pid: i32) -> Option<OwnedFd> {
    // Older kernels use the manager's verified service instance for signalling.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) } as i32;
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(crate) struct PhysicalScope {
    _owner: OwnedUniqueName,
    manager: Proxy<'static>,
    unit: Proxy<'static>,
    props: Proxy<'static>,
    name: String,
    group: Group,
    main: Option<OwnedFd>,
}

pub(crate) async fn connect() -> io::Result<(UnixStream, PhysicalScope)> {
    timeout(Duration::from_secs(2), scoped_connection())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "compute scope handshake timed out"))?
}

async fn scoped_connection() -> io::Result<(UnixStream, PhysicalScope)> {
    let account = nix::unistd::User::from_name("isg-compute")?
        .filter(|u| u.uid.as_raw() != 0 && u.gid.as_raw() != 0)
        .ok_or_else(|| denied("dedicated compute worker account is unavailable"))?;
    let (uid, gid) = (account.uid.as_raw(), account.gid.as_raw());
    let mut stream = open_socket().await?;
    let pid = hello(&mut stream, uid, gid).await?;
    let main = pidfd(pid);
    let (conn, owner, manager) = systemd_bus::connect_systemd().await?;
    let object: OwnedObjectPath = manager
        .call("GetUnitByPID", &(pid as u32))
        .await
        .map_err(io::Error::other)?;
    let unit = systemd_bus::proxy(&conn, &owner, object.clone(), UNIT)
        .await
        .map_err(io::Error::other)?;
    let name: String = unit.get_property("Id").await.map_err(io::Error::other)?;
    if !instance_name(&name) {
        return Err(denied("unexpected compute service instance"));
    }
    let service = systemd_bus::proxy(&conn, &owner, object.clone(), SERVICE)
        .await
        .map_err(io::Error::other)?;
    let main_pid: u32 = service
        .get_property("MainPID")
        .await
        .map_err(io::Error::other)?;
    if main_pid != pid as u32 {
        return Err(denied("compute sender is not the service main process"));
    }
    let props = systemd_bus::proxy(&conn, &owner, object, PROPERTIES)
        .await
        .map_err(io::Error::other)?;
    let group = Group::member(pid, &name)?;
    // A per-run bus connection holds this reference through main-process exit,
    // so a successful result can verify the actual exit code before collection.
    if let Err(error) = manager.call::<_, _, ()>("RefUnit", &name).await {
        tracing::warn!(unit = %name, %error, "RefUnit rejected by systemd");
        return Err(io::Error::other(error));
    }
    write_worker_message_async(&mut stream, &WorkerHandshake::Hello).await?;
    if hello(&mut stream, uid, gid).await? != pid {
        return Err(denied("compute scope changed during handshake"));
    }
    // No Start has been sent until all checks, including the second live reply.
    Ok((
        stream,
        PhysicalScope {
            _owner: owner,
            manager,
            unit,
            props,
            name,
            group,
            main,
        },
    ))
}

impl PhysicalScope {
    /// `ExitProbe::Exited(true)` requires actual normal exit and an empty service cgroup.
    pub(crate) async fn try_exit(&self, budget: Duration) -> io::Result<ExitProbe> {
        if self.group.populated()? {
            return Ok(ExitProbe::Running);
        }
        let wait = budget.min(BUS_WAIT).max(MIN_BUS_WAIT);
        let state = timeout(wait, async {
            let state: String = self.unit.get_property("ActiveState").await?;
            if !matches!(state.as_str(), "inactive" | "failed") {
                return Ok::<_, zbus::Error>(ExitProbe::Running);
            }
            let props: HashMap<String, OwnedValue> = self.props.call("GetAll", &(SERVICE,)).await?;
            Ok(ExitProbe::Exited(parse_service_exit_ok(&props)))
        })
        .await;
        match state {
            Ok(Ok(probe)) => Ok(probe),
            // Retry within the grace window; caller fails closed once grace expires.
            _ => Ok(ExitProbe::TransientBusError),
        }
    }

    /// Used only after a bounded cooperative cancel/exit grace period.
    pub(crate) async fn terminate(&self) -> io::Result<()> {
        let populated = self.group.populated()?;
        let args = (&self.name, "replace");
        let stop = self
            .manager
            .call::<_, _, OwnedObjectPath>("StopUnit", &args);
        let stopped = matches!(timeout(BUS_WAIT, stop).await, Ok(Ok(_)));
        if let Some(fd) = self.main.as_ref().filter(|_| populated) {
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    fd.as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0u32,
                )
            };
            if rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
        }
        if stopped {
            Ok(())
        } else {
            Err(io::Error::other("compute service stop was not accepted"))
        }
    }

    pub(crate) async fn release(self) {
        let _ = timeout(
            BUS_WAIT,
            self.manager.call::<_, _, ()>("UnrefUnit", &self.name),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::os::unix::net::UnixListener;
    use std::sync::{
        atomic::{AtomicI32, Ordering},
        Arc, Mutex,
    };

    #[test]
    fn accepts_only_a_single_worker_instance() {
        assert!(instance_name("isg-compute@3-693-0.service"));
        for name in [
            "isg-compute.service",
            "isg-compute@.service",
            "isg-compute@*.service",
            "isg-compute@a/b.service",
            "isgd@3.service",
            "isg-compute@a.socket",
        ] {
            assert!(!instance_name(name));
        }
    }

    #[test]
    fn authenticated_paths_require_exact_owner_group_modes_and_types() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("isg-compute");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        let socket_path = parent.join("worker.sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)).unwrap();

        let uid = nix::unistd::geteuid().as_raw();
        let gid = nix::unistd::getegid().as_raw();

        assert!(authenticated_paths(&parent, &socket_path, uid, gid).is_ok());

        for bad_dir_mode in [0o755, 0o750, 0o711, 0o770, 0o2700, 0o1700] {
            fs::set_permissions(&parent, fs::Permissions::from_mode(bad_dir_mode)).unwrap();
            let err = authenticated_paths(&parent, &socket_path, uid, gid).unwrap_err();
            assert_eq!(
                err.kind(),
                io::ErrorKind::PermissionDenied,
                "directory mode {bad_dir_mode:#o} must be rejected"
            );
        }
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();

        for bad_sock_mode in [0o660, 0o644, 0o606, 0o1600] {
            fs::set_permissions(&socket_path, fs::Permissions::from_mode(bad_sock_mode)).unwrap();
            let err = authenticated_paths(&parent, &socket_path, uid, gid).unwrap_err();
            assert_eq!(
                err.kind(),
                io::ErrorKind::PermissionDenied,
                "socket mode {bad_sock_mode:#o} must be rejected"
            );
        }
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)).unwrap();

        assert_eq!(
            authenticated_paths(&parent, &socket_path, uid.wrapping_add(1), gid)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            authenticated_paths(&parent, &socket_path, uid, gid.wrapping_add(1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        let parent_link = root.path().join("parent-link");
        symlink(&parent, &parent_link).unwrap();
        assert_eq!(
            authenticated_paths(&parent_link, &socket_path, uid, gid)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        let socket_link = parent.join("socket-link");
        symlink(&socket_path, &socket_link).unwrap();
        assert_eq!(
            authenticated_paths(&parent, &socket_link, uid, gid)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        let regular = parent.join("regular");
        fs::write(&regular, b"not a socket").unwrap();
        fs::set_permissions(&regular, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            authenticated_paths(&parent, &regular, uid, gid)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[tokio::test]
    async fn kernel_authenticates_the_process_that_writes_the_greeting() {
        let (mut broker, mut worker) = UnixStream::pair().unwrap();
        setsockopt(&broker, sockopt::PassCred, &true).unwrap();
        let uid = nix::unistd::geteuid().as_raw();
        let gid = nix::unistd::getegid().as_raw();
        write_worker_message_async(&mut worker, &WorkerHandshake::Hello)
            .await
            .unwrap();
        assert_eq!(
            hello(&mut broker, uid, gid).await.unwrap(),
            std::process::id() as i32
        );
        write_worker_message_async(&mut worker, &WorkerHandshake::Hello)
            .await
            .unwrap();
        let err = hello(&mut broker, uid.wrapping_add(1), gid)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        write_worker_message_async(&mut worker, &WorkerHandshake::Hello)
            .await
            .unwrap();
        let err = hello(&mut broker, uid, gid.wrapping_add(1))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn parse_service_exit_ok_requires_exact_cldexited_zero_and_success() {
        let valid = || {
            HashMap::from([
                (
                    "ExecMainCode".to_owned(),
                    OwnedValue::from(libc::CLD_EXITED),
                ),
                ("ExecMainStatus".to_owned(), OwnedValue::from(0_i32)),
                (
                    "Result".to_owned(),
                    OwnedValue::try_from(zbus::zvariant::Value::from("success")).unwrap(),
                ),
            ])
        };
        assert!(parse_service_exit_ok(&valid()));

        for missing in ["ExecMainCode", "ExecMainStatus", "Result"] {
            let mut props = valid();
            props.remove(missing);
            assert!(
                !parse_service_exit_ok(&props),
                "missing {missing} must fail closed"
            );
        }

        let mut wrong_code_type = valid();
        wrong_code_type.insert(
            "ExecMainCode".to_owned(),
            OwnedValue::from(libc::CLD_EXITED as u32),
        );
        assert!(!parse_service_exit_ok(&wrong_code_type));

        let mut wrong_status_type = valid();
        wrong_status_type.insert("ExecMainStatus".to_owned(), OwnedValue::from(0_u32));
        assert!(!parse_service_exit_ok(&wrong_status_type));

        let mut wrong_result_type = valid();
        wrong_result_type.insert("Result".to_owned(), OwnedValue::from(0_i32));
        assert!(!parse_service_exit_ok(&wrong_result_type));

        let mut killed = valid();
        killed.insert(
            "ExecMainCode".to_owned(),
            OwnedValue::from(libc::CLD_KILLED),
        );
        assert!(!parse_service_exit_ok(&killed));

        let mut nonzero = valid();
        nonzero.insert("ExecMainStatus".to_owned(), OwnedValue::from(1_i32));
        assert!(!parse_service_exit_ok(&nonzero));

        for bad_result in ["exit-code", "signal", "oom-kill", "timeout", ""] {
            let mut props = valid();
            props.insert(
                "Result".to_owned(),
                OwnedValue::try_from(zbus::zvariant::Value::from(bad_result)).unwrap(),
            );
            assert!(!parse_service_exit_ok(&props));
        }
    }

    struct ServiceExitFixture {
        code: Arc<AtomicI32>,
        status: Arc<AtomicI32>,
        result: Arc<Mutex<String>>,
    }

    #[zbus::interface(name = "org.freedesktop.systemd1.Service")]
    impl ServiceExitFixture {
        #[zbus(property, name = "ExecMainCode")]
        fn exec_main_code(&self) -> i32 {
            self.code.load(Ordering::SeqCst)
        }

        #[zbus(property, name = "ExecMainStatus")]
        fn exec_main_status(&self) -> i32 {
            self.status.load(Ordering::SeqCst)
        }

        #[zbus(property, name = "Result")]
        fn result(&self) -> String {
            self.result.lock().unwrap().clone()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn properties_proxy_get_all_decodes_service_exit_state() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus");
        let address = format!("unix:path={}", socket.display());
        let mut daemon = tokio::process::Command::new("dbus-daemon")
            .args([
                "--session",
                "--nofork",
                "--nopidfile",
                "--address",
                &address,
            ])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        timeout(Duration::from_secs(4), async {
            while !socket.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let code = Arc::new(AtomicI32::new(libc::CLD_EXITED));
        let status = Arc::new(AtomicI32::new(0));
        let result = Arc::new(Mutex::new("success".to_owned()));
        let unit_path: OwnedObjectPath = "/org/freedesktop/systemd1/unit/test".try_into().unwrap();
        let source = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .serve_at(
                unit_path.as_str(),
                ServiceExitFixture {
                    code: code.clone(),
                    status: status.clone(),
                    result: result.clone(),
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let owner: OwnedUniqueName = source.unique_name().unwrap().to_owned();
        let props = systemd_bus::proxy(&client, &owner, unit_path, PROPERTIES)
            .await
            .unwrap();

        let map: HashMap<String, OwnedValue> = props.call("GetAll", &(SERVICE,)).await.unwrap();
        assert!(parse_service_exit_ok(&map));

        *result.lock().unwrap() = "exit-code".to_owned();
        let map: HashMap<String, OwnedValue> = props.call("GetAll", &(SERVICE,)).await.unwrap();
        assert!(!parse_service_exit_ok(&map));

        *result.lock().unwrap() = "success".to_owned();
        status.store(1, Ordering::SeqCst);
        let map: HashMap<String, OwnedValue> = props.call("GetAll", &(SERVICE,)).await.unwrap();
        assert!(!parse_service_exit_ok(&map));

        status.store(0, Ordering::SeqCst);
        code.store(libc::CLD_KILLED, Ordering::SeqCst);
        let map: HashMap<String, OwnedValue> = props.call("GetAll", &(SERVICE,)).await.unwrap();
        assert!(!parse_service_exit_ok(&map));

        daemon.kill().await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires root and the installed socket-activated worker"]
    async fn packaged_scope_confirms_clean_exit_without_dispatching_gpu_work() {
        let (stream, scope) = connect().await.unwrap();
        drop(stream);
        let exited_cleanly = timeout(Duration::from_secs(5), async {
            loop {
                match scope.try_exit(BUS_WAIT).await.unwrap() {
                    ExitProbe::Exited(exit) => break exit,
                    ExitProbe::Running | ExitProbe::TransientBusError => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
        })
        .await
        .unwrap();
        scope.release().await;
        assert!(exited_cleanly);
    }

    #[test]
    fn only_an_empty_pinned_group_confirms_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let group = Group {
            directory: File::open(dir.path()).unwrap(),
            unified: true,
        };
        let events = dir.path().join("cgroup.events");
        fs::write(&events, "populated 1\nfrozen 0\n").unwrap();
        assert!(group.populated().unwrap());
        fs::write(&events, "frozen 0\n").unwrap();
        assert!(group.populated().is_err());
        fs::write(&events, "populated 0\nfrozen 0\n").unwrap();
        assert!(!group.populated().unwrap());
        let legacy = Group {
            directory: File::open(dir.path()).unwrap(),
            unified: false,
        };
        fs::write(dir.path().join("cgroup.procs"), "224\n").unwrap();
        assert!(legacy.populated().unwrap());
        fs::write(dir.path().join("cgroup.procs"), "").unwrap();
        assert!(!legacy.populated().unwrap());
    }

    #[tokio::test]
    async fn hello_rejects_scm_rights_and_closes_received_fds_without_leaking() {
        use nix::fcntl::OFlag;
        use nix::sys::socket::{sendmsg, ControlMessage};
        use nix::unistd::{pipe2, read};
        use std::io::IoSlice;

        let (mut broker, worker) = UnixStream::pair().unwrap();
        setsockopt(&broker, sockopt::PassCred, &true).unwrap();
        let uid = nix::unistd::geteuid().as_raw();
        let gid = nix::unistd::getegid().as_raw();

        let (read_a, write_a) = pipe2(OFlag::O_CLOEXEC | OFlag::O_NONBLOCK).unwrap();
        let (read_b, write_b) = pipe2(OFlag::O_CLOEXEC | OFlag::O_NONBLOCK).unwrap();
        let mut greeting = serde_json::to_vec(&WorkerHandshake::Hello).unwrap();
        greeting.push(b'\n');
        let fds = [write_a.as_raw_fd(), write_b.as_raw_fd()];
        let cmsgs = [ControlMessage::ScmRights(&fds)];
        let iov = [IoSlice::new(&greeting)];
        let sent = sendmsg::<()>(worker.as_raw_fd(), &iov, &cmsgs, MsgFlags::empty(), None)
            .expect("send greeting with SCM_RIGHTS");
        assert_eq!(sent, greeting.len());
        // Drop sender write ends so the only live write-end references are in-flight rights.
        drop(write_a);
        drop(write_b);
        let mut probe = [0_u8; 1];
        assert_eq!(read(&read_a, &mut probe), Err(nix::errno::Errno::EAGAIN));
        assert_eq!(read(&read_b, &mut probe), Err(nix::errno::Errno::EAGAIN));

        let err = hello(&mut broker, uid, gid).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        // Both pipes must immediately hit EOF, proving hello() closed every received FD.
        assert_eq!(read(&read_a, &mut probe), Ok(0));
        assert_eq!(read(&read_b, &mut probe), Ok(0));
    }

    #[tokio::test]
    async fn hello_rejects_malformed_truncated_and_empty_greetings() {
        use tokio::io::AsyncWriteExt;

        let uid = nix::unistd::geteuid().as_raw();
        let gid = nix::unistd::getegid().as_raw();
        let mut expected = serde_json::to_vec(&WorkerHandshake::Hello).unwrap();
        expected.push(b'\n');

        // Same-length greeting with corrupted payload byte -> InvalidData.
        {
            let (mut broker, mut worker) = UnixStream::pair().unwrap();
            setsockopt(&broker, sockopt::PassCred, &true).unwrap();
            let mut corrupted = expected.clone();
            let last = corrupted.len() - 1;
            corrupted[last] = b' ';
            worker.write_all(&corrupted).await.unwrap();
            let err = hello(&mut broker, uid, gid).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }

        // Same-length greeting with invalid leading byte -> InvalidData.
        {
            let (mut broker, mut worker) = UnixStream::pair().unwrap();
            setsockopt(&broker, sockopt::PassCred, &true).unwrap();
            let wrong = vec![b'X'; expected.len()];
            worker.write_all(&wrong).await.unwrap();
            let err = hello(&mut broker, uid, gid).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }

        // Truncated greeting followed by EOF -> UnexpectedEof.
        {
            let (mut broker, mut worker) = UnixStream::pair().unwrap();
            setsockopt(&broker, sockopt::PassCred, &true).unwrap();
            worker.write_all(&expected[..3]).await.unwrap();
            drop(worker);
            let err = hello(&mut broker, uid, gid).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        }

        // Immediate EOF with zero bytes -> PermissionDenied.
        {
            let (mut broker, worker) = UnixStream::pair().unwrap();
            setsockopt(&broker, sockopt::PassCred, &true).unwrap();
            drop(worker);
            let err = hello(&mut broker, uid, gid).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn group_member_rejects_path_traversal_and_wrong_unit_names() {
        let root = tempfile::tempdir().unwrap();
        let unified_root = root.path().join("unified");
        let legacy_root = root.path().join("legacy");
        let unit = "isg-compute@1.service";
        let pid = 4242_i32;

        let valid_unified = unified_root.join("system.slice").join(unit);
        fs::create_dir_all(&valid_unified).unwrap();
        fs::write(valid_unified.join("cgroup.procs"), format!("{pid}\n")).unwrap();
        fs::write(valid_unified.join("cgroup.events"), "populated 1\n").unwrap();

        // Populate a traversal decoy at unified_root/<unit> so path traversal would resolve
        // to a populated directory if Component::Normal validation were ever bypassed.
        let decoy = unified_root.join(unit);
        fs::create_dir_all(&decoy).unwrap();
        fs::write(decoy.join("cgroup.procs"), format!("{pid}\n")).unwrap();
        fs::write(decoy.join("cgroup.events"), "populated 1\n").unwrap();

        let sub = valid_unified.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("cgroup.procs"), format!("{pid}\n")).unwrap();
        fs::write(sub.join("cgroup.events"), "populated 1\n").unwrap();

        let valid_legacy = legacy_root.join("system.slice").join(unit);
        fs::create_dir_all(&valid_legacy).unwrap();
        fs::write(valid_legacy.join("cgroup.procs"), format!("{pid}\n")).unwrap();

        let group = Group::member_from(
            pid,
            unit,
            "0::/system.slice/isg-compute@1.service\n",
            &unified_root,
            &legacy_root,
        )
        .unwrap();
        assert!(group.populated().unwrap());

        let legacy_group = Group::member_from(
            pid,
            unit,
            "1:name=systemd:/system.slice/isg-compute@1.service\n",
            &unified_root,
            &legacy_root,
        )
        .unwrap();
        assert!(legacy_group.populated().unwrap());

        for (case, memberships, query_unit, query_pid) in [
            (
                "parent traversal",
                "0::/system.slice/../isg-compute@1.service\n",
                unit,
                pid,
            ),
            (
                "root traversal",
                "0::/../isg-compute@1.service\n",
                unit,
                pid,
            ),
            (
                "relative path",
                "0::system.slice/isg-compute@1.service\n",
                unit,
                pid,
            ),
            (
                "wrong unit name",
                "0::/system.slice/isg-compute@other.service\n",
                unit,
                pid,
            ),
            (
                "nested sub-cgroup",
                "0::/system.slice/isg-compute@1.service/sub\n",
                unit,
                pid,
            ),
            (
                "non-systemd controller",
                "2:cpu,memory:/system.slice/isg-compute@1.service\n",
                unit,
                pid,
            ),
            (
                "traversal in unit argument",
                "0::/system.slice/isg-compute@1.service\n",
                "../isg-compute@1.service",
                pid,
            ),
            (
                "slash in unit argument",
                "0::/system.slice/isg-compute@1.service\n",
                "system.slice/isg-compute@1.service",
                pid,
            ),
            (
                "mismatched pid",
                "0::/system.slice/isg-compute@1.service\n",
                unit,
                pid + 1,
            ),
        ] {
            let err = Group::member_from(
                query_pid,
                query_unit,
                memberships,
                &unified_root,
                &legacy_root,
            )
            .err()
            .unwrap_or_else(|| panic!("{case} must be rejected"));
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{case}");
        }

        // Unpopulated unified cgroup must also be rejected even when PID is listed.
        fs::write(valid_unified.join("cgroup.events"), "populated 0\n").unwrap();
        assert_eq!(
            Group::member_from(
                pid,
                unit,
                "0::/system.slice/isg-compute@1.service\n",
                &unified_root,
                &legacy_root,
            )
            .err()
            .unwrap()
            .kind(),
            io::ErrorKind::PermissionDenied
        );

        // Live /proc/self/cgroup check refuses nonexistent and traversal unit names.
        let self_pid = std::process::id() as i32;
        for bad_unit in [
            "isg-compute@nonexistent.service",
            "../isg-compute@1.service",
        ] {
            assert_eq!(
                Group::member(self_pid, bad_unit).err().unwrap().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }
}
