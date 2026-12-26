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

fn supplementary_group_with(
    gid: libc::gid_t,
    initial_capacity: usize,
    mut read_groups: impl FnMut(&mut [libc::gid_t]) -> (i32, usize, Option<i32>),
) -> bool {
    // Linux returns ERANGE plus the required byte count for a short group buffer.
    let mut buffer = vec![0 as libc::gid_t; initial_capacity];
    let size = std::mem::size_of::<libc::gid_t>();
    for _ in 0..2 {
        let (status, len, errno) = read_groups(buffer.as_mut_slice());
        if !len.is_multiple_of(size) {
            return false;
        }
        let count = len / size;
        if status == 0 {
            return count <= buffer.len() && buffer[..count].contains(&gid);
        }
        if errno != Some(libc::ERANGE) || count <= buffer.len() || count > 65536 {
            return false;
        }
        buffer.resize(count, 0);
    }
    false
}

fn supplementary_group(fd: RawFd, gid: libc::gid_t) -> bool {
    supplementary_group_with(gid, 32, |buffer| {
        let mut len = std::mem::size_of_val(buffer) as libc::socklen_t;
        let status = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERGROUPS,
                buffer.as_mut_ptr().cast(),
                &mut len,
            )
        };
        let errno = (status != 0)
            .then(|| io::Error::last_os_error().raw_os_error())
            .flatten();
        (status, len as usize, errno)
    })
}

fn peer_may_write(
    peer_uid: u32,
    peer_gid: u32,
    group: Option<libc::gid_t>,
    has_supplementary: impl FnOnce(libc::gid_t) -> bool,
) -> bool {
    peer_uid == 0 || group.is_some_and(|gid| peer_gid == gid || has_supplementary(gid))
}

pub fn may_write(socket: &UnixStream, group: Option<libc::gid_t>) -> io::Result<bool> {
    let cred = socket.peer_cred()?;
    Ok(peer_may_write(cred.uid(), cred.gid(), group, |gid| {
        supplementary_group(socket.as_raw_fd(), gid)
    }))
}

pub fn boot_id() -> io::Result<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let id = id.trim();
    if id.is_empty() {
        return Err(io::Error::other("empty Linux boot identity"));
    }
    Ok(id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn private_tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn private_parent_rejects_traversal_writable_and_symlink_parents() {
        let dir = private_tempdir();
        let sock = dir.path().join("isgd.sock");
        assert_eq!(private_parent(&sock).unwrap(), sock);

        // Creates missing nested private subdirectories cleanly.
        let nested = dir.path().join("nested").join("isgd.sock");
        assert_eq!(private_parent(&nested).unwrap(), nested);
        assert!(dir.path().join("nested").is_dir());

        // Rejects empty/root paths and `..` parent traversal.
        for bad in [
            PathBuf::from(""),
            PathBuf::from("/"),
            PathBuf::from("."),
            dir.path().join("nested").join("..").join("isgd.sock"),
            dir.path().join("..").join("isgd.sock"),
        ] {
            assert!(private_parent(&bad).is_err(), "{} must fail", bad.display());
        }

        // Rejects group- or world-writable immediate parent directories.
        let writable = dir.path().join("writable");
        fs::create_dir(&writable).unwrap();
        for mode in [0o775, 0o757, 0o777, 0o1777] {
            fs::set_permissions(&writable, fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                private_parent(&writable.join("isgd.sock")).is_err(),
                "mode {mode:#o} must fail"
            );
        }
        fs::set_permissions(&writable, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(private_parent(&writable.join("isgd.sock")).is_ok());

        // Rejects symlinked parent directories and non-directory parents.
        let link_parent = dir.path().join("link-parent");
        symlink(&writable, &link_parent).unwrap();
        assert!(private_parent(&link_parent.join("isgd.sock")).is_err());

        let file_parent = dir.path().join("file-parent");
        fs::write(&file_parent, b"not a dir").unwrap();
        fs::set_permissions(&file_parent, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(private_parent(&file_parent.join("isgd.sock")).is_err());
    }

    #[test]
    fn socket_lease_enforces_flock_exclusivity_and_lock_file_invariants() {
        let dir = private_tempdir();

        // Exclusive non-blocking flock rejects concurrent lease and recovers after drop.
        let sock = dir.path().join("isgd.sock");
        let first = socket_lease(&sock).unwrap();
        let busy = socket_lease(&sock).unwrap_err();
        assert!(
            busy.to_string().contains("controller socket is busy"),
            "unexpected busy error: {busy}"
        );
        drop(first);
        let second = socket_lease(&sock).unwrap();
        drop(second);

        // Rejects symlinked `.lock` (O_NOFOLLOW).
        let target = dir.path().join("target.lock");
        fs::write(&target, b"").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        let sym_sock = dir.path().join("sym.sock");
        symlink(&target, dir.path().join("sym.sock.lock")).unwrap();
        assert!(socket_lease(&sym_sock).is_err());

        // Rejects hard-linked `.lock` (nlink > 1).
        let hl_sock = dir.path().join("hl.sock");
        let hl_lock = dir.path().join("hl.sock.lock");
        fs::write(&hl_lock, b"").unwrap();
        fs::set_permissions(&hl_lock, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&hl_lock, dir.path().join("hl-alias.lock")).unwrap();
        assert!(socket_lease(&hl_sock).is_err());

        // Rejects group- or world-accessible `.lock` modes (e.g. 0o644 / 0o640 / 0o604).
        let perm_sock = dir.path().join("perm.sock");
        let perm_lock = dir.path().join("perm.sock.lock");
        fs::write(&perm_lock, b"").unwrap();
        for bad_mode in [0o644, 0o640, 0o604, 0o660] {
            fs::set_permissions(&perm_lock, fs::Permissions::from_mode(bad_mode)).unwrap();
            assert!(
                socket_lease(&perm_sock).is_err(),
                "lock mode {bad_mode:#o} must fail"
            );
        }

        // Rejects non-regular `.lock` (FIFO).
        let fifo_sock = dir.path().join("fifo.sock");
        let fifo_lock = dir.path().join("fifo.sock.lock");
        nix::unistd::mkfifo(&fifo_lock, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
        assert!(socket_lease(&fifo_sock).is_err());
    }

    #[tokio::test]
    async fn may_write_and_supplementary_group_cover_erange_bounds_and_uid_rules() {
        let size = std::mem::size_of::<libc::gid_t>();

        // Direct match and miss without retry.
        assert!(supplementary_group_with(42, 4, |buf| {
            buf[0] = 10;
            buf[1] = 42;
            (0, 2 * size, None)
        }));
        assert!(!supplementary_group_with(99, 4, |buf| {
            buf[0] = 10;
            buf[1] = 42;
            (0, 2 * size, None)
        }));

        // ERANGE triggers one exact resize and retry.
        let mut attempts = 0_usize;
        assert!(supplementary_group_with(777, 2, |buf| {
            attempts += 1;
            if attempts == 1 {
                assert_eq!(buf.len(), 2);
                (-1, 5 * size, Some(libc::ERANGE))
            } else {
                assert_eq!(buf.len(), 5);
                buf.copy_from_slice(&[1, 2, 3, 4, 777]);
                (0, 5 * size, None)
            }
        }));
        assert_eq!(attempts, 2);

        // Repeated ERANGE fails closed after two attempts.
        let mut retry_calls = 0_usize;
        assert!(!supplementary_group_with(777, 2, |buf| {
            retry_calls += 1;
            (-1, (buf.len() + 4) * size, Some(libc::ERANGE))
        }));
        assert_eq!(retry_calls, 2);

        // Guardrails: oversized count (>65536), non-growing ERANGE, non-ERANGE error,
        // misaligned length, and status==0 returning more items than capacity.
        assert!(!supplementary_group_with(1, 2, |_| (
            -1,
            65_537 * size,
            Some(libc::ERANGE)
        )));
        assert!(!supplementary_group_with(1, 4, |_| (
            -1,
            4 * size,
            Some(libc::ERANGE)
        )));
        assert!(!supplementary_group_with(1, 4, |_| (
            -1,
            8 * size,
            Some(libc::EACCES)
        )));
        assert!(!supplementary_group_with(1, 4, |_| (0, size + 1, None)));
        assert!(!supplementary_group_with(1, 2, |_| (0, 3 * size, None)));

        // peer_may_write covers UID 0, None admin group, primary GID, and supplementary GID.
        assert!(peer_may_write(0, 0, None, |_| {
            panic!("root should not query supplementary groups")
        }));
        assert!(!peer_may_write(1001, 1001, None, |_| {
            panic!("None group should not query supplementary groups")
        }));
        assert!(peer_may_write(1001, 500, Some(500), |_| {
            panic!("primary GID match should not query supplementary groups")
        }));
        assert!(peer_may_write(1001, 1001, Some(500), |gid| gid == 500));
        assert!(!peer_may_write(1001, 1001, Some(500), |_| false));

        // Real UnixStream pair exercises kernel SO_PEERCRED and SO_PEERGROUPS.
        let (peer, _client) = UnixStream::pair().unwrap();
        let is_root = nix::unistd::geteuid().is_root();
        let egid = nix::unistd::getegid().as_raw();
        assert!(may_write(&peer, Some(egid)).unwrap());
        assert_eq!(may_write(&peer, None).unwrap(), is_root);
        let groups = nix::unistd::getgroups().unwrap_or_default();
        let group_ids: Vec<libc::gid_t> = groups.iter().map(|g| g.as_raw()).collect();
        if let Some(&sup_gid) = group_ids.iter().find(|&&g| g != egid) {
            assert!(supplementary_group(peer.as_raw_fd(), sup_gid));
            assert!(may_write(&peer, Some(sup_gid)).unwrap());
        }
        let absent_gid = (u32::MAX - 1024..u32::MAX)
            .find(|g| *g != egid && !group_ids.contains(g))
            .unwrap();
        assert!(!supplementary_group(peer.as_raw_fd(), absent_gid));
        assert_eq!(may_write(&peer, Some(absent_gid)).unwrap(), is_root);
        assert!(!supplementary_group(-1, egid));
    }
}
