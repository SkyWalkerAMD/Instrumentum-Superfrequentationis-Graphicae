use isg_protocol::{ErrorKind, IsgError, IsgResult};
use nix::libc;
use nix::unistd::{Group, Uid, User};
use std::{io, mem, os::fd::AsRawFd};
use tokio::net::UnixStream;

fn denied(message: impl Into<String>) -> IsgError {
    IsgError::new(ErrorKind::Permission, message)
}

pub(super) fn account_gid(uid: u32) -> IsgResult<u32> {
    User::from_uid(Uid::from_raw(uid))
        .map_err(|e| denied(format!("plugin account lookup failed: {e}")))?
        .map(|user| user.gid.as_raw())
        .ok_or_else(|| denied("plugin UID has no fixed account"))
}

pub(super) fn validate_gid(expected_gid: u32) -> IsgResult<()> {
    let admin = Group::from_name("isg-admin")
        .map_err(|e| denied(format!("isg-admin lookup failed: {e}")))?;
    check_dedicated_gid(expected_gid, admin.map(|group| group.gid.as_raw()))
}

fn check_dedicated_gid(expected_gid: u32, admin_gid: Option<u32>) -> IsgResult<()> {
    if expected_gid == 0 || expected_gid == u32::MAX || admin_gid == Some(expected_gid) {
        return Err(denied("plugin requires a dedicated unprivileged GID"));
    }
    Ok(())
}

pub(super) fn matches(socket: &UnixStream, uid: u32, pid: i32, gid: u32) -> IsgResult<bool> {
    let cred = socket
        .peer_cred()
        .map_err(|e| denied(format!("cannot read plugin SO_PEERCRED: {e}")))?;
    if cred.pid() != Some(pid) || cred.uid() != uid {
        return Ok(false); // The supervised child may still connect before its deadline.
    }
    if cred.gid() != gid || !supplementary_only(socket, gid)? {
        return Err(denied(
            "kernel plugin groups do not match the dedicated GID",
        ));
    }
    Ok(true)
}

fn supplementary_only(socket: &UnixStream, gid: libc::gid_t) -> IsgResult<bool> {
    // NGROUPS_MAX in the Linux UAPI bounds the result for the authenticated PID.
    const MAX_GROUPS: usize = 65_536;
    let size = mem::size_of::<libc::gid_t>();
    let mut groups = vec![0 as libc::gid_t; 8];
    loop {
        let mut bytes = (groups.len() * size) as libc::socklen_t;
        // SAFETY: groups holds exactly bytes writable bytes when entering the
        // syscall. Its initialized prefix is inspected only after successful return.
        let rc = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERGROUPS,
                groups.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        let bytes = bytes as usize;
        if !bytes.is_multiple_of(size) || bytes / size > MAX_GROUPS {
            return Err(denied("invalid SO_PEERGROUPS length"));
        }
        let count = bytes / size;
        if rc == 0 {
            let list = groups
                .get(..count)
                .ok_or_else(|| denied("truncated SO_PEERGROUPS"))?;
            return Ok(list.iter().all(|actual| *actual == gid));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ERANGE) || count <= groups.len() {
            return Err(denied(format!(
                "cannot verify plugin SO_PEERGROUPS: {error}"
            )));
        }
        groups.resize(count, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::socket::{socket, AddressFamily, SockFlag, SockType};

    #[test]
    fn privileged_and_invalid_groups_cannot_be_pinned() {
        assert!(check_dedicated_gid(0, None).is_err());
        assert!(check_dedicated_gid(u32::MAX, None).is_err());
        assert!(check_dedicated_gid(1250, Some(1250)).is_err());
        assert!(check_dedicated_gid(1251, Some(1250)).is_ok());
    }

    #[tokio::test]
    async fn missing_peer_group_evidence_is_denied() {
        let fd = socket(
            AddressFamily::Unix,
            SockType::Stream,
            SockFlag::SOCK_NONBLOCK,
            None,
        )
        .unwrap();
        let unconnected = UnixStream::from_std(std::os::unix::net::UnixStream::from(fd)).unwrap();
        assert_eq!(
            supplementary_only(&unconnected, 1251).unwrap_err().kind,
            ErrorKind::Permission
        );
    }
}
