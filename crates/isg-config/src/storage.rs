//! All Unix pathname operations after directory traversal are relative to a pinned descriptor.

use std::{fs::File, io, path::Path};

#[cfg(unix)]
pub(crate) use unix::Directory;

#[cfg(unix)]
mod unix {
    use super::*;
    use nix::{
        dir::Dir,
        errno::Errno,
        fcntl::{open, openat, renameat, OFlag},
        sys::stat::{mkdirat, Mode},
        unistd::{geteuid, unlinkat, UnlinkatFlags},
    };
    use std::{
        io::{Read, Write},
        os::unix::fs::MetadataExt,
        path::Component,
        sync::atomic::{AtomicU64, Ordering},
    };

    const DIR: OFlag = OFlag::O_DIRECTORY
        .union(OFlag::O_CLOEXEC)
        .union(OFlag::O_NOFOLLOW)
        .union(OFlag::O_RDONLY);
    #[cfg(target_os = "linux")]
    const WALK: OFlag = DIR.union(OFlag::O_PATH);
    #[cfg(not(target_os = "linux"))]
    const WALK: OFlag = DIR;
    const FILE: OFlag = OFlag::O_NOFOLLOW
        .union(OFlag::O_CLOEXEC)
        .union(OFlag::O_NONBLOCK);
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    pub(crate) struct Directory(File);

    impl Directory {
        pub(crate) fn open(path: &Path) -> io::Result<Self> {
            if path.as_os_str().is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "empty state path",
                ));
            }
            let absolute = std::path::absolute(path)?;
            let mut directory = File::from(open("/", WALK, Mode::empty())?);
            for component in absolute.components() {
                let name = match component {
                    Component::Normal(name) => name,
                    Component::RootDir | Component::CurDir => continue,
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "invalid state path component",
                        ))
                    }
                };
                check_ancestor(&directory)?;
                let child = match openat(&directory, name, WALK, Mode::empty()) {
                    Err(Errno::ENOENT) => {
                        // Acquire a syncable handle to this pinned parent only when
                        // creating a directory entry. Existing ancestors only need traversal.
                        let parent = File::from(openat(&directory, ".", DIR, Mode::empty())?);
                        match mkdirat(&parent, name, Mode::S_IRWXU) {
                            Ok(()) => parent.sync_all()?,
                            Err(Errno::EEXIST) => (),
                            Err(e) => return Err(e.into()),
                        }
                        openat(&directory, name, WALK, Mode::empty())?
                    }
                    result => result?,
                };
                directory = File::from(child);
            }
            check_permissions(&directory)?;
            let leaf = File::from(openat(&directory, ".", DIR, Mode::empty())?);
            Ok(Self(leaf))
        }

        fn file(&self, name: &str, flags: OFlag) -> io::Result<File> {
            let file = File::from(openat(
                &self.0,
                name,
                FILE | flags,
                Mode::from_bits_truncate(0o600),
            )?);
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.nlink() != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "state entry must be a private regular file",
                ));
            }
            check_permissions(&file)?;
            Ok(file)
        }

        pub(crate) fn lock(&self, name: &str, blocking: bool) -> io::Result<File> {
            let file = self.file(name, OFlag::O_CREAT | OFlag::O_RDWR)?;
            if blocking {
                file.lock()?;
            } else {
                file.try_lock().map_err(io::Error::from)?;
            }
            Ok(file)
        }

        pub(crate) fn read(&self, name: &str) -> io::Result<Option<String>> {
            let mut file = match self.file(name, OFlag::O_RDONLY) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                result => result?,
            };
            let mut text = String::new();
            file.read_to_string(&mut text)?;
            Ok(Some(text))
        }

        pub(crate) fn names(&self) -> io::Result<Vec<String>> {
            let mut directory = Dir::openat(&self.0, ".", DIR, Mode::empty())?;
            let mut names = Vec::new();
            for entry in directory.iter() {
                let entry = entry?;
                if let Ok(name) = entry.file_name().to_str() {
                    if name.starts_with("card-") && name.ends_with(".toml") {
                        names.push(name.to_owned());
                    }
                }
            }
            names.sort_unstable();
            Ok(names)
        }

        pub(crate) fn replace(&self, name: &str, data: &[u8]) -> io::Result<()> {
            let (temporary, mut file) = loop {
                let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
                let temporary = format!(".commit-{}-{sequence}", std::process::id());
                match self.file(&temporary, OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_WRONLY) {
                    Ok(file) => break (temporary, file),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            };
            let result = (|| {
                file.write_all(data)?;
                file.sync_all()?;
                renameat(&self.0, temporary.as_str(), &self.0, name)?;
                self.0.sync_all()
            })();
            if result.is_err() {
                let _ = unlinkat(&self.0, temporary.as_str(), UnlinkatFlags::NoRemoveDir);
            }
            result
        }
    }

    fn check_ancestor(directory: &File) -> io::Result<()> {
        let metadata = directory.metadata()?;
        let root_owned = metadata.uid() == 0;
        let trusted_owner = root_owned || metadata.uid() == geteuid().as_raw();
        // In a root-owned sticky directory, an untrusted user cannot replace a
        // child owned by root or the service. The next pinned child is checked too.
        let protected_entries =
            metadata.mode() & 0o022 == 0 || (root_owned && metadata.mode() & 0o1000 != 0);
        if !trusted_owner || !protected_entries {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "state ancestor requires trusted ownership and protected directory entries",
            ));
        }
        Ok(())
    }

    fn check_permissions(file: &File) -> io::Result<()> {
        let metadata = file.metadata()?;
        if metadata.uid() != geteuid().as_raw() || metadata.mode() & 0o022 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "state must be owned by the service and protected against other writers",
            ));
        }
        Ok(())
    }
}

#[cfg(not(unix))]
pub(crate) struct Directory;

#[cfg(not(unix))]
impl Directory {
    fn unavailable<T>() -> io::Result<T> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "ISG requires a Unix state directory",
        ))
    }
    pub(crate) fn open(_: &Path) -> io::Result<Self> {
        Self::unavailable()
    }
    pub(crate) fn lock(&self, _: &str, _: bool) -> io::Result<File> {
        Self::unavailable()
    }
    pub(crate) fn read(&self, _: &str) -> io::Result<Option<String>> {
        Self::unavailable()
    }
    pub(crate) fn names(&self) -> io::Result<Vec<String>> {
        Self::unavailable()
    }
    pub(crate) fn replace(&self, _: &str, _: &[u8]) -> io::Result<()> {
        Self::unavailable()
    }
}
