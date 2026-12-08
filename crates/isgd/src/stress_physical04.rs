//! Authenticate and track one socket-activated, unprivileged worker instance.
use isg_protocol::{write_worker_message_async, WorkerHandshake};
use nix::sys::socket::{
    connect as connect_fd, recvmsg, setsockopt, socket, sockopt, AddressFamily,
    ControlMessageOwned, MsgFlags, SockFlag, SockType, UnixAddr, UnixCredentials,
};
use std::fs::{self, File};
use std::io::{self, IoSliceMut, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, Interest};
use tokio::net::UnixStream;
use tokio::time::timeout;
use zbus::proxy::{Builder, CacheProperties};
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

const SOCKET: &str = "/run/isg-compute/worker.sock";
const BUS_NAME: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const BUS_WAIT: Duration = Duration::from_millis(500);

fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn authenticated_path() -> io::Result<()> {
    let parent = fs::symlink_metadata("/run/isg-compute")?;
    let socket = fs::symlink_metadata(SOCKET)?;
    if !parent.is_dir()
        || parent.uid() != 0
        || parent.mode() & 0o022 != 0
        || !socket.file_type().is_socket()
        || socket.uid() != 0
        || socket.gid() != 0
        || socket.mode() & 0o777 != 0o600
    {
        return Err(denied("untrusted packaged compute socket or directory"));
    }
    Ok(())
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

async fn hello(stream: &mut UnixStream, uid: u32) -> io::Result<i32> {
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
                .filter(|c| !invalid && c.pid() > 1 && c.uid() == uid)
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

struct Group {
    directory: File,
    unified: bool,
}

impl Group {
    fn member(pid: i32, unit: &str) -> io::Result<Self> {
        let memberships = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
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
            let root = if unified {
                "/sys/fs/cgroup"
            } else {
                "/sys/fs/cgroup/systemd"
            };
            let group = Self {
                directory: File::open(Path::new(root).join(relative))?,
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

async fn proxy(bus: &Connection, path: String, iface: &'static str) -> io::Result<Proxy<'static>> {
    let proxy = Builder::<Proxy<'_>>::new(bus)
        .destination(BUS_NAME)
        .map_err(io::Error::other)?
        .path(path)
        .map_err(io::Error::other)?
        .interface(iface)
        .map_err(io::Error::other)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(io::Error::other)?;
    Ok(proxy)
}

pub(crate) struct PhysicalScope {
    manager: Proxy<'static>,
    unit: Proxy<'static>,
    service: Proxy<'static>,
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
    let uid = nix::unistd::User::from_name("isg-compute")?
        .filter(|u| u.uid.as_raw() != 0)
        .ok_or_else(|| denied("dedicated compute worker account is unavailable"))?
        .uid
        .as_raw();
    let mut stream = open_socket().await?;
    let pid = hello(&mut stream, uid).await?;
    let main = pidfd(pid);
    let bus = zbus::connection::Builder::address("unix:path=/run/dbus/system_bus_socket")
        .map_err(io::Error::other)?
        .build()
        .await
        .map_err(io::Error::other)?;
    let manager = proxy(&bus, MANAGER_PATH.to_owned(), MANAGER).await?;
    let object: OwnedObjectPath = manager
        .call("GetUnitByPID", &(pid as u32))
        .await
        .map_err(io::Error::other)?;
    let unit = proxy(&bus, object.to_string(), UNIT).await?;
    let name: String = unit.get_property("Id").await.map_err(io::Error::other)?;
    if !instance_name(&name) {
        return Err(denied("unexpected compute service instance"));
    }
    let service = proxy(&bus, object.to_string(), SERVICE).await?;
    let main_pid: u32 = service
        .get_property("MainPID")
        .await
        .map_err(io::Error::other)?;
    if main_pid != pid as u32 {
        return Err(denied("compute sender is not the service main process"));
    }
    let group = Group::member(pid, &name)?;
    // A per-run bus connection holds this reference through main-process exit,
    // so a successful result can verify the actual exit code before collection.
    manager
        .call::<_, _, ()>("RefUnit", &name)
        .await
        .map_err(io::Error::other)?;
    write_worker_message_async(&mut stream, &WorkerHandshake::Hello).await?;
    if hello(&mut stream, uid).await? != pid {
        return Err(denied("compute scope changed during handshake"));
    }
    // No Start has been sent until all checks, including the second live reply.
    Ok((
        stream,
        PhysicalScope {
            manager,
            unit,
            service,
            name,
            group,
            main,
        },
    ))
}

impl PhysicalScope {
    /// Some(true) requires actual normal exit and an empty service cgroup.
    pub(crate) async fn try_exit(&self) -> io::Result<Option<bool>> {
        if self.group.populated()? {
            return Ok(None);
        }
        let state = timeout(BUS_WAIT, async {
            let state: String = self.unit.get_property("ActiveState").await?;
            if !matches!(state.as_str(), "inactive" | "failed") {
                return Ok(None);
            }
            let code: i32 = self.service.get_property("ExecMainCode").await?;
            let status: i32 = self.service.get_property("ExecMainStatus").await?;
            let result: String = self.service.get_property("Result").await?;
            Ok::<_, zbus::Error>(Some(
                code == libc::CLD_EXITED && status == 0 && result == "success",
            ))
        })
        .await;
        match state {
            Ok(Ok(exit)) => Ok(exit),
            // The pinned scope is empty. Lost exit evidence can never pass a job.
            _ => Ok(Some(false)),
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

    #[tokio::test]
    async fn kernel_authenticates_the_process_that_writes_the_greeting() {
        let (mut broker, mut worker) = UnixStream::pair().unwrap();
        setsockopt(&broker, sockopt::PassCred, &true).unwrap();
        let uid = nix::unistd::geteuid().as_raw();
        write_worker_message_async(&mut worker, &WorkerHandshake::Hello)
            .await
            .unwrap();
        assert_eq!(
            hello(&mut broker, uid).await.unwrap(),
            std::process::id() as i32
        );
        write_worker_message_async(&mut worker, &WorkerHandshake::Hello)
            .await
            .unwrap();
        let err = hello(&mut broker, uid.wrapping_add(1)).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    #[ignore = "requires root and the installed socket-activated worker"]
    async fn packaged_scope_confirms_clean_exit_without_dispatching_gpu_work() {
        let (stream, scope) = connect().await.unwrap();
        drop(stream);
        let exited_cleanly = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(exit) = scope.try_exit().await.unwrap() {
                    break exit;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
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
}
