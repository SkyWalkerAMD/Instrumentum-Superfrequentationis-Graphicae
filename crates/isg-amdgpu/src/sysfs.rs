use crate::sensors;
use isg_protocol::{
    AmdTuningRead, AmdTuningState, ErrorKind, GpuBinding, GpuObservation, GpuVendor, IsgError,
    IsgResult, PciBdf,
};
use std::collections::{hash_map::RandomState, BTreeMap};
use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::hash::BuildHasher;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

const ATTRIBUTE_LIMIT: u64 = 4096;

fn proc_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn invalid_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected sysfs node")
}

/// A directory pinned to its inode, including while the PCI address is being reused.
pub(crate) struct Dir(File);

impl Dir {
    fn open(path: &Path) -> io::Result<Self> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map(Self)
    }

    fn open_child(&self, name: &OsStr, flags: i32) -> io::Result<File> {
        if !matches!(Path::new(name).components().next(), Some(Component::Normal(n)) if n == name) {
            return Err(invalid_path());
        }
        let name = CString::new(name.as_bytes()).map_err(|_| invalid_path())?;
        // The borrowed directory and C string outlive openat. No mode argument is needed.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // openat returned a new descriptor owned solely by this File.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(crate) fn child(&self, name: &OsStr) -> io::Result<Self> {
        self.open_child(name, libc::O_PATH | libc::O_DIRECTORY)
            .map(Self)
    }

    pub(crate) fn entries(&self) -> io::Result<fs::ReadDir> {
        fs::read_dir(proc_path(&self.0))
    }

    pub(crate) fn bytes(&self, name: &str) -> io::Result<Vec<u8>> {
        // Pin first so neither a link nor a special file is opened for I/O.
        let node = self.open_child(OsStr::new(name), libc::O_PATH)?;
        if !node.metadata()?.is_file() {
            return Err(invalid_path());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(proc_path(&node))?;
        let mut bytes = Vec::new();
        file.take(ATTRIBUTE_LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > ATTRIBUTE_LIMIT {
            return Err(invalid_path());
        }
        Ok(bytes)
    }

    pub(crate) fn text(&self, name: &str) -> io::Result<String> {
        let value = String::from_utf8(self.bytes(name)?).map_err(|_| invalid_path())?;
        Ok(value.trim().to_owned())
    }

    fn link_target(&self, name: &str) -> io::Result<PathBuf> {
        let link = proc_path(&self.0).join(name);
        if !fs::symlink_metadata(&link)?.is_symlink() {
            return Err(invalid_path());
        }
        fs::canonicalize(link)
    }

    pub(crate) fn check_hwmon_owner(&self, device_path: &Path) -> io::Result<()> {
        let link = proc_path(&self.0).join("device");
        match fs::symlink_metadata(&link) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Ok(info) if info.is_symlink() && fs::canonicalize(link)? == device_path => Ok(()),
            Ok(_) => Err(invalid_path()),
            Err(e) => Err(e),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Identity {
    path: PathBuf,
    filesystem: u64,
    inode: u64,
    driver_inode: u64,
    product: u16,
    unique_id: Option<u64>,
}

struct Source {
    dir: Dir,
    // Keep the symlink pinned to distinguish unbind/rebind at a surviving PCI directory.
    _driver_link: File,
    id: Identity,
}

fn pci_hex(value: &str) -> Option<u32> {
    u32::from_str_radix(value.strip_prefix("0x")?, 16).ok()
}

struct Tree {
    pci: PathBuf,
    devices: PathBuf,
    driver: PathBuf,
}

impl Tree {
    fn open(root: &Path) -> io::Result<Self> {
        let root = fs::canonicalize(root)?;
        let local = |suffix: &str| {
            let path = root.join(suffix);
            if fs::canonicalize(&path)? == path {
                Ok(path)
            } else {
                Err(invalid_path())
            }
        };
        Ok(Self {
            pci: local("bus/pci/devices")?,
            devices: local("devices")?,
            driver: local("bus/pci/drivers/amdgpu")?,
        })
    }

    fn source(&self, bdf: &PciBdf) -> io::Result<Option<Source>> {
        let path = fs::canonicalize(self.pci.join(bdf.as_str()))?;
        let relative = path
            .strip_prefix(&self.devices)
            .map_err(|_| invalid_path())?;
        if path.file_name() != Some(OsStr::new(bdf.as_str())) {
            return Err(invalid_path());
        }
        let mut dir = Dir::open(&self.devices)?;
        for component in relative.components() {
            dir = dir.child(component.as_os_str())?;
        }
        if pci_hex(&dir.text("vendor")?) != Some(0x1002) {
            return Ok(None);
        }
        let driver_link = dir.open_child(OsStr::new("driver"), libc::O_PATH)?;
        let driver_inode = driver_link.metadata()?.ino();
        if dir.link_target("driver")? != self.driver {
            return Ok(None);
        }
        if fs::symlink_metadata(proc_path(&dir.0).join("driver"))?.ino() != driver_inode {
            return Err(invalid_path());
        }
        let class = pci_hex(&dir.text("class")?).ok_or_else(invalid_path)?;
        if !matches!(class >> 16, 0x03 | 0x12) {
            return Ok(None);
        }
        let product = pci_hex(&dir.text("device")?)
            .and_then(|id| u16::try_from(id).ok())
            .ok_or_else(invalid_path)?;
        // ASIC unique_id is an optional Linux identity hint, not a Vulkan UUID.
        let unique_id = dir.text("unique_id").ok().and_then(|text| {
            let hex = text.strip_prefix("0x").unwrap_or(&text);
            u64::from_str_radix(hex, 16)
                .ok()
                .filter(|&id| id != 0 && id != u64::MAX)
        });
        let metadata = dir.0.metadata()?;
        let id = Identity {
            path,
            filesystem: metadata.dev(),
            inode: metadata.ino(),
            driver_inode,
            product,
            unique_id,
        };
        Ok(Some(Source {
            id,
            dir,
            _driver_link: driver_link,
        }))
    }
}

struct Bound {
    binding: GpuBinding,
    source: Source,
    sequence: u64,
}

fn error(e: io::Error) -> IsgError {
    let kind = match e.kind() {
        io::ErrorKind::PermissionDenied => ErrorKind::Permission,
        io::ErrorKind::NotFound => ErrorKind::DeviceLost,
        _ => ErrorKind::Io,
    };
    IsgError::new(kind, format!("amdgpu sysfs: {e}"))
}

/// Read-only inventory under a trusted sysfs mount. Keep one observer per daemon.
pub struct AmdObserver {
    root: PathBuf,
    next_generation: u64,
    devices: BTreeMap<PciBdf, Bound>,
}

impl Default for AmdObserver {
    fn default() -> Self {
        Self::new()
    }
}

impl AmdObserver {
    pub fn new() -> Self {
        Self::with_root("/sys")
    }

    /// The root is daemon configuration or a test fixture, never an RPC parameter.
    pub fn with_root(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_owned(),
            // RandomState uses OS-seeded per-instance keys. Reopening the daemon
            // must not reissue generation 1 to an unrelated card at the same BDF.
            next_generation: RandomState::new().hash_one("amdgpu incarnation").max(1),
            devices: BTreeMap::new(),
        }
    }

    fn bind(&mut self, bdf: PciBdf, source: Source) {
        if self
            .devices
            .get(&bdf)
            .is_some_and(|old| old.source.id == source.id)
        {
            return;
        }
        let binding = GpuBinding {
            bdf: bdf.clone(),
            vendor: GpuVendor::Amd,
            uuid: None,
            generation: self.next_generation,
        };
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.devices.insert(
            bdf,
            Bound {
                binding,
                source,
                sequence: 0,
            },
        );
    }

    /// Cards are sorted by full PCI address. A single unbound or disappearing
    /// endpoint cannot suppress an independently verified endpoint.
    pub fn enumerate(&mut self) -> IsgResult<Vec<GpuBinding>> {
        let tree = match Tree::open(&self.root) {
            Ok(tree) => tree,
            Err(e) => {
                self.devices.clear();
                return if e.kind() == io::ErrorKind::NotFound {
                    Ok(Vec::new())
                } else {
                    Err(error(e))
                };
            }
        };
        let mut seen = std::collections::BTreeSet::new();
        let mut inventory_error = None;
        let entries = fs::read_dir(&tree.pci)
            .inspect_err(|_| self.devices.clear())
            .map_err(error)?;
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    inventory_error = Some(e);
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(bdf) = name.to_str().and_then(|s| s.parse::<PciBdf>().ok()) else {
                continue;
            };
            if name != OsStr::new(bdf.as_str()) {
                continue;
            }
            match tree.source(&bdf) {
                Ok(Some(source)) => {
                    seen.insert(bdf.clone());
                    self.bind(bdf, source);
                }
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => inventory_error = Some(e),
                _ => {}
            }
        }
        self.devices.retain(|bdf, _| seen.contains(bdf));
        if let Some(e) = inventory_error.filter(|_| self.devices.is_empty()) {
            return Err(error(e));
        }
        Ok(self.devices.values().map(|d| d.binding.clone()).collect())
    }

    /// Recheck one existing PCI/driver incarnation without sampling telemetry.
    pub fn verify_binding(&mut self, requested: &GpuBinding) -> IsgResult<()> {
        requested.validate()?;
        if requested.vendor != GpuVendor::Amd {
            return Err(IsgError::invalid("expected an AMD GPU binding"));
        }
        let bdf = &requested.bdf;
        let found = Tree::open(&self.root).and_then(|tree| tree.source(bdf));
        match found {
            Ok(Some(source)) => self.bind(bdf.clone(), source),
            Ok(None) => {
                self.devices.remove(bdf);
                return Err(IsgError::new(
                    ErrorKind::DeviceLost,
                    "PCI address is no longer bound to amdgpu",
                ));
            }
            Err(e) => {
                self.devices.remove(bdf);
                return Err(error(e));
            }
        }
        if self.devices[bdf].binding != *requested {
            return Err(IsgError::new(
                ErrorKind::Stale,
                "AMD device binding changed",
            ));
        }
        Ok(())
    }

    pub fn read_tuning(&mut self, request: &AmdTuningRead) -> IsgResult<AmdTuningState> {
        request.validate()?;
        if request.require_sim {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "this request requires a simulated daemon",
            ));
        }
        self.verify_binding(&request.binding)?;
        let dir = &self.devices[&request.binding.bdf].source.dir;
        let first = crate::overdrive::PhysicalTuning::read(dir);
        let mut state = first.state(&request.binding);
        if state.is_ok() && crate::overdrive::PhysicalTuning::read(dir) != first {
            state = Err(IsgError::new(
                ErrorKind::Conflict,
                "AMD tuning changed during readback",
            ));
        }
        self.verify_binding(&request.binding)?;
        state
    }

    pub fn observe(
        &mut self,
        binding: &GpuBinding,
        bus_epoch: u64,
        now_ns: u64,
    ) -> IsgResult<GpuObservation> {
        self.verify_binding(binding)?;
        let bound = self
            .devices
            .get_mut(&binding.bdf)
            .expect("verified binding");
        bound.sequence = bound.sequence.saturating_add(1);
        let readings = sensors::collect(
            &bound.source.dir,
            &bound.source.id.path,
            binding,
            bus_epoch,
            now_ns,
            bound.sequence,
        );
        self.verify_binding(binding)?;
        Ok(GpuObservation {
            binding: binding.clone(),
            provider: sensors::PROVIDER.into(),
            readings,
        })
    }
}
