//! Linux equipment files are opened relative to directories pinned during a no-follow walk.
use serde::Serialize;
use std::{fs::File, io, path::Path};

#[cfg(target_os = "linux")]
pub(crate) use linux::Directory;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::io::{BufWriter, Write};
    use std::{
        ffi::{CStr, CString, OsStr},
        fs::Metadata,
        os::fd::{AsRawFd, FromRawFd, RawFd},
        os::unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
        },
        path::{Component, PathBuf},
    };

    fn denied(msg: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, msg)
    }
    fn invalid(msg: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, msg)
    }
    fn euid() -> u32 {
        unsafe { libc::geteuid() }
    }
    const DIR_PATH: i32 = libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    const LEAF_PATH: i32 = libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    const FILE_FLAGS: i32 = libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;

    fn leaf(name: &OsStr) -> io::Result<CString> {
        if name.is_empty() || name == "." || name == ".." || name.as_bytes().contains(&b'/') {
            return Err(invalid("expected a single equipment entry name"));
        }
        CString::new(name.as_bytes()).map_err(|_| invalid("NUL in equipment entry name"))
    }
    fn open_at(fd: RawFd, name: &CStr, flags: i32) -> io::Result<File> {
        // The fixed creation mode applies only when O_CREAT is present.
        let raw = unsafe { libc::openat(fd, name.as_ptr(), flags, 0o600 as libc::mode_t) };
        if raw < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { File::from_raw_fd(raw) })
        }
    }
    fn syscall(rc: i32) -> io::Result<()> {
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    fn protected_file(meta: &Metadata) -> io::Result<()> {
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != euid() || meta.mode() & 0o022 != 0
        {
            return Err(denied(
                "equipment entry must be an owner-controlled, single-link regular file",
            ));
        }
        Ok(())
    }
    fn safe_ancestor(meta: &Metadata) -> io::Result<()> {
        let trusted_owner = meta.uid() == 0 || meta.uid() == euid();
        if !meta.is_dir()
            || !trusted_owner
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(denied(
                "equipment ancestor has an untrusted owner or permits entry replacement",
            ));
        }
        Ok(())
    }
    fn same(a: &Metadata, b: &Metadata) -> bool {
        a.dev() == b.dev() && a.ino() == b.ino()
    }

    pub(crate) struct Directory {
        fd: File,
        path: PathBuf,
    }
    impl Directory {
        pub(crate) fn open(path: &Path, create: bool) -> io::Result<Self> {
            if path.as_os_str().is_empty() {
                return Err(invalid("empty equipment directory"));
            }
            let path = std::path::absolute(path)?;
            let mut fd = open_at(libc::AT_FDCWD, c"/", DIR_PATH)?;
            for component in path.components() {
                let name = match component {
                    Component::Normal(name) => leaf(name)?,
                    Component::CurDir | Component::RootDir => continue,
                    _ => return Err(invalid("parent traversal in equipment directory")),
                };
                safe_ancestor(&fd.metadata()?)?;
                fd = match open_at(fd.as_raw_fd(), &name, DIR_PATH) {
                    Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                        let rc = unsafe { libc::mkdirat(fd.as_raw_fd(), name.as_ptr(), 0o700) };
                        if let Err(e) = syscall(rc) {
                            if e.kind() != io::ErrorKind::AlreadyExists {
                                return Err(e);
                            }
                        }
                        open_at(fd.as_raw_fd(), &name, DIR_PATH)?
                    }
                    other => other?,
                };
            }
            let meta = fd.metadata()?;
            if !meta.is_dir() || meta.uid() != euid() || meta.mode() & 0o022 != 0 {
                return Err(denied("equipment directory must be owned by the service and protected against other writers"));
            }
            Ok(Self { fd, path })
        }
        pub(crate) fn readable(&self) -> io::Result<File> {
            open_at(
                self.fd.as_raw_fd(),
                c".",
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        }
        pub(crate) fn entry(&self, name: &OsStr) -> io::Result<Option<File>> {
            match open_at(self.fd.as_raw_fd(), &leaf(name)?, LEAF_PATH) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                result => result.map(Some),
            }
        }
        fn regular(&self, name: &str, create: bool, write: bool) -> io::Result<Option<File>> {
            let entry = leaf(OsStr::new(name))?;
            let flags = FILE_FLAGS | if write { libc::O_RDWR } else { libc::O_RDONLY };
            loop {
                let pinned = match self.entry(OsStr::new(name))? {
                    Some(pinned) => pinned,
                    None if !create => return Ok(None),
                    None => match open_at(
                        self.fd.as_raw_fd(),
                        &entry,
                        flags | libc::O_CREAT | libc::O_EXCL,
                    ) {
                        Ok(file) => {
                            protected_file(&file.metadata()?)?;
                            return Ok(Some(file));
                        }
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                        Err(e) => return Err(e),
                    },
                };
                let meta = pinned.metadata()?;
                protected_file(&meta)?;
                let file = open_at(self.fd.as_raw_fd(), &entry, flags)?;
                let actual = file.metadata()?;
                protected_file(&actual)?;
                if !same(&meta, &actual) {
                    return Err(denied("equipment entry changed while opening"));
                }
                return Ok(Some(file));
            }
        }
        pub(crate) fn checked_entries(&self) -> io::Result<()> {
            for name in [
                "equipment.json",
                "equipment.next",
                "equipment.lock",
                "producer.lock",
            ] {
                if let Some(entry) = self.entry(OsStr::new(name))? {
                    protected_file(&entry.metadata()?)?
                }
            }
            Ok(())
        }
        pub(crate) fn lock_file(&self, name: &str) -> io::Result<File> {
            self.regular(name, true, true)?
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
        pub(crate) fn state(&self) -> io::Result<Option<File>> {
            self.regular("equipment.json", false, false)
        }
        pub(crate) fn current(&self, name: &OsStr, pinned: &File) -> io::Result<bool> {
            match self.entry(name)? {
                Some(f) => Ok(same(&f.metadata()?, &pinned.metadata()?)),
                None => Ok(false),
            }
        }
        pub(crate) fn unlink_current(&self, name: &OsStr, pinned: &File) -> io::Result<()> {
            if !self.current(name, pinned)? {
                return Err(denied("equipment entry changed before removal"));
            }
            syscall(unsafe { libc::unlinkat(self.fd.as_raw_fd(), leaf(name)?.as_ptr(), 0) })
        }
        pub(crate) fn save<T: Serialize>(&self, state: &T) -> io::Result<()> {
            self.checked_entries()?;
            let next = OsStr::new("equipment.next");
            // A crash may leave a validated intermediate file. Never truncate a preexisting inode.
            if let Some(old) = self.entry(next)? {
                protected_file(&old.metadata()?)?;
                self.unlink_current(next, &old)?
            }
            let file = open_at(
                self.fd.as_raw_fd(),
                c"equipment.next",
                FILE_FLAGS | libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            )?;
            let result = (|| {
                protected_file(&file.metadata()?)?;
                let mut out = BufWriter::new(&file);
                serde_json::to_writer(&mut out, state)?;
                out.flush()?;
                file.sync_all()?;
                if !self.current(next, &file)? {
                    return Err(denied("equipment snapshot staging entry changed"));
                }
                if let Some(old) = self.entry(OsStr::new("equipment.json"))? {
                    protected_file(&old.metadata()?)?
                }
                syscall(unsafe {
                    libc::renameat(
                        self.fd.as_raw_fd(),
                        c"equipment.next".as_ptr(),
                        self.fd.as_raw_fd(),
                        c"equipment.json".as_ptr(),
                    )
                })?;
                self.readable()?.sync_all()
            })();
            if result.is_err() {
                let _ = self.unlink_current(next, &file);
            }
            result
        }
        pub(crate) fn socket(&self, name: &OsStr, check_mode: bool) -> io::Result<Option<File>> {
            let Some(inode) = self.entry(name)? else {
                return Ok(None);
            };
            let meta = inode.metadata()?;
            if !meta.file_type().is_socket()
                || meta.nlink() != 1
                || meta.uid() != euid()
                || (check_mode && meta.mode() & 0o077 != 0)
            {
                return Err(denied(
                    "socket must be an owner-controlled, single-link Unix socket",
                ));
            }
            Ok(Some(inode))
        }
        pub(crate) fn inode_path(file: &File) -> PathBuf {
            PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
        }
        pub(crate) fn socket_bind_path(&self, name: &OsStr) -> io::Result<PathBuf> {
            leaf(name)?;
            let anchored = Self::inode_path(&self.fd).join(name);
            // Long names valid in the caller's path can exceed sun_path through /proc/self/fd.
            // Every ancestor of the public path was validated, including sticky directories.
            if anchored.as_os_str().as_bytes().len() < 108 {
                return Ok(anchored);
            }
            let visible = Self::open(&self.path, false)?;
            if !same(&visible.fd.metadata()?, &self.fd.metadata()?) {
                return Err(denied("socket directory moved"));
            }
            Ok(self.path.join(name))
        }
        pub(crate) fn protect_socket(inode: &File) -> io::Result<()> {
            std::fs::set_permissions(
                Self::inode_path(inode),
                std::fs::Permissions::from_mode(0o600),
            )
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) struct Directory;
#[cfg(not(target_os = "linux"))]
impl Directory {
    fn unavailable<T>() -> io::Result<T> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "persistent virtual equipment requires Linux",
        ))
    }
    pub(crate) fn open(_: &Path, _: bool) -> io::Result<Self> {
        Self::unavailable()
    }
    pub(crate) fn checked_entries(&self) -> io::Result<()> {
        Self::unavailable()
    }
    pub(crate) fn state(&self) -> io::Result<Option<File>> {
        Self::unavailable()
    }
    pub(crate) fn lock_file(&self, _: &str) -> io::Result<File> {
        Self::unavailable()
    }
    pub(crate) fn save<T: Serialize>(&self, _: &T) -> io::Result<()> {
        Self::unavailable()
    }
}
