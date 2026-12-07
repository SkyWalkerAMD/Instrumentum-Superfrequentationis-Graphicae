use isg_protocol::{ErrorKind, IsgError, IsgResult};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use tokio::net::{UnixListener, UnixStream};

pub fn os_error(e: io::Error) -> IsgError {
    IsgError::new(ErrorKind::Io, e.to_string())
}

pub fn instance_id() -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok((u64::from_ne_bytes(bytes) & i64::MAX as u64).max(1))
}

pub fn private_parent(path: &Path) -> io::Result<PathBuf> {
    if path.file_name().is_none() || path.components().any(|c| c == Component::ParentDir) {
        return Err(io::Error::other("invalid local socket path"));
    }
    let path = std::path::absolute(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing socket directory"))?;
    let euid = nix::unistd::geteuid().as_raw();
    let mut prefix = PathBuf::new();
    for component in parent.components() {
        prefix.push(component);
        if !prefix.exists() {
            match fs::DirBuilder::new().mode(0o755).create(&prefix) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e),
            }
        }
        let m = fs::symlink_metadata(&prefix)?;
        let sticky_ancestor = prefix != parent && m.uid() == 0 && m.mode() & 0o1000 != 0;
        if !m.is_dir()
            || (m.uid() != 0 && m.uid() != euid)
            || (m.mode() & 0o022 != 0 && !sticky_ancestor)
        {
            return Err(io::Error::other(format!(
                "untrusted socket directory {}",
                prefix.display()
            )));
        }
    }
    Ok(path)
}

pub struct SocketPath {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl SocketPath {
    pub fn bind(path: &Path, mode: u32) -> io::Result<(UnixListener, Self)> {
        let path = private_parent(path)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.file_type().is_socket() || meta.uid() != nix::unistd::geteuid().as_raw() {
                    return Err(io::Error::other(
                        "existing path is not an owned Unix socket",
                    ));
                }
                match std::os::unix::net::UnixStream::connect(&path) {
                    Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                        fs::remove_file(&path)?
                    }
                    _ => return Err(io::Error::other("another listener owns this socket")),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(&path)?;
        let m = fs::symlink_metadata(&path)?;
        let guard = Self {
            path,
            device: m.dev(),
            inode: m.ino(),
        };
        fs::set_permissions(&guard.path, fs::Permissions::from_mode(mode))?;
        Ok((listener, guard))
    }
}

impl Drop for SocketPath {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|m| {
            m.file_type().is_socket() && (m.dev(), m.ino()) == (self.device, self.inode)
        }) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn socket_lease(socket: &Path) -> io::Result<File> {
    let path = private_parent(socket)?;
    let mut name = path.file_name().unwrap().to_os_string();
    name.push(".lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path.with_file_name(name))?;
    let m = lock.metadata()?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != nix::unistd::geteuid().as_raw()
        || m.mode() & 0o077 != 0
    {
        return Err(io::Error::other("unsafe controller socket lock"));
    }
    let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == -1 {
        return Err(io::Error::other(format!(
            "controller socket is busy: {}",
            io::Error::last_os_error()
        )));
    }
    Ok(lock)
}

pub fn admin_gid() -> IsgResult<Option<libc::gid_t>> {
    nix::unistd::Group::from_name("isg-admin")
        .map(|g| g.map(|group| group.gid.as_raw()))
        .map_err(|e| IsgError::new(ErrorKind::Io, e.to_string()))
}

fn supplementary_group(fd: RawFd, gid: libc::gid_t) -> bool {
    // Linux returns ERANGE plus the required byte count for a short group buffer.
    let mut buffer = vec![0 as libc::gid_t; 32];
    for _ in 0..2 {
        let mut len = std::mem::size_of_val(buffer.as_slice()) as libc::socklen_t;
        let status = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERGROUPS,
                buffer.as_mut_ptr().cast(),
                &mut len,
            )
        };
        let size = std::mem::size_of::<libc::gid_t>();
        if !(len as usize).is_multiple_of(size) {
            return false;
        }
        let count = len as usize / size;
        if status == 0 {
            return count <= buffer.len() && buffer[..count].contains(&gid);
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::ERANGE)
            || count <= buffer.len()
            || count > 65536
        {
            return false;
        }
        buffer.resize(count, 0);
    }
    false
}

pub fn may_write(socket: &UnixStream, group: Option<libc::gid_t>) -> io::Result<bool> {
    let cred = socket.peer_cred()?;
    Ok(cred.uid() == 0
        || group
            .is_some_and(|gid| cred.gid() == gid || supplementary_group(socket.as_raw_fd(), gid)))
}

pub fn boot_id() -> io::Result<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let id = id.trim();
    if id.is_empty() {
        return Err(io::Error::other("empty Linux boot identity"));
    }
    Ok(id.to_owned())
}
