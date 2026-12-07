use nix::unistd::{getgrouplist, Gid, Group, Uid, User};
use std::ffi::{CStr, CString};
use std::io;
use std::sync::Mutex;

fn invalid() -> io::Error {
    io::Error::other(
        "provider requires a fixed dedicated account and group with no additional memberships",
    )
}

// libc's passwd enumeration has a process-global cursor. All other account
// lookups in this service use the reentrant NSS APIs.
static PASSWD_CURSOR: Mutex<()> = Mutex::new(());

fn unique_account(user: &User) -> io::Result<()> {
    let _cursor = PASSWD_CURSOR.lock().map_err(|_| invalid())?;
    let mut found = false;
    unsafe { libc::setpwent() };
    let result = loop {
        nix::errno::Errno::clear();
        let entry = unsafe { libc::getpwent() };
        if entry.is_null() {
            let code = nix::errno::Errno::last_raw();
            break if code != 0 && code != libc::ENOENT {
                Err(io::Error::from_raw_os_error(code))
            } else if found {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        // The cursor stays locked while reading this libc-owned entry.
        let entry = unsafe { &*entry };
        if entry.pw_uid == user.uid.as_raw() || entry.pw_gid == user.gid.as_raw() {
            if found
                || entry.pw_name.is_null()
                || entry.pw_uid != user.uid.as_raw()
                || entry.pw_gid != user.gid.as_raw()
                || unsafe { CStr::from_ptr(entry.pw_name) }.to_bytes() != user.name.as_bytes()
            {
                break Err(invalid());
            }
            found = true;
        }
    };
    unsafe { libc::endpwent() };
    result
}

fn group_id(name: &str) -> io::Result<Gid> {
    if let Ok(n) = name.parse::<u32>() {
        return Ok(Gid::from_raw(n));
    }
    Group::from_name(name)?.map(|g| g.gid).ok_or_else(invalid)
}

pub(super) fn validate(
    uid: u32,
    gid: u32,
    unit_user: &str,
    unit_group: &str,
    extra: &[String],
) -> io::Result<()> {
    if [0, 65534, u32::MAX].contains(&uid)
        || [0, 65534, u32::MAX].contains(&gid)
        || crate::os::admin_gid().map_err(io::Error::other)? == Some(gid)
    {
        return Err(invalid());
    }
    let user = User::from_uid(Uid::from_raw(uid))?.ok_or_else(invalid)?;
    let group = Group::from_gid(Gid::from_raw(gid))?.ok_or_else(invalid)?;
    // Units use installed local service identities. NSS is still consulted
    // for memberships and any other enumerable account using these IDs.
    let local_user = std::fs::read_to_string("/etc/passwd")?;
    let local_group = std::fs::read_to_string("/etc/group")?;
    if !local_user.lines().any(|line| {
        let mut f = line.split(':');
        f.next() == Some(user.name.as_str())
            && f.nth(1).and_then(|v| v.parse().ok()) == Some(uid)
            && f.next().and_then(|v| v.parse().ok()) == Some(gid)
    }) || !local_group.lines().any(|line| {
        let mut f = line.split(':');
        f.next() == Some(group.name.as_str()) && f.nth(1).and_then(|v| v.parse().ok()) == Some(gid)
    }) {
        return Err(invalid());
    }
    let stated_uid = if let Ok(n) = unit_user.parse::<u32>() {
        Uid::from_raw(n)
    } else {
        User::from_name(unit_user)?.ok_or_else(invalid)?.uid
    };
    if user.uid != stated_uid
        || user.gid != group.gid
        || group_id(unit_group)? != group.gid
        || group.mem.iter().any(|member| member != &user.name)
    {
        return Err(invalid());
    }
    for name in extra {
        if group_id(name)? != group.gid {
            return Err(invalid());
        }
    }
    let name = CString::new(user.name.as_bytes())?;
    let memberships = getgrouplist(&name, user.gid)?;
    if memberships.is_empty() || memberships.iter().any(|g| *g != group.gid) {
        return Err(invalid());
    }
    unique_account(&user)
}
