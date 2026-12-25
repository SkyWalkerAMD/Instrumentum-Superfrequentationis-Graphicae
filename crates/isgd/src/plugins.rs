use crate::ipc::{Control, Publication, State, Work};
use crate::os;
use isg_protocol::{
    parse_json, DisplayLine, ErrorKind, IsgError, IsgResult, PluginRole, ProviderHealth, StreamKey,
};
use isg_telemetry_bus::{run_plugin_endpoint_versioned_gid, PluginBinding};
mod identity;
mod manager;
mod unit;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    executable: PathBuf,
    gid: u32,
    binding: PluginBinding,
    #[serde(default = "legacy_version")]
    protocol_version: u32,
    #[serde(default = "enabled")]
    auto_start: bool,
    #[serde(default)]
    hidraw_index: Option<u16>,
    #[serde(default)]
    display: Vec<DisplayItem>,
}
fn legacy_version() -> u32 {
    1
}
fn enabled() -> bool {
    true
}

#[derive(Clone, Default)]
pub(crate) struct Registry {
    providers: BTreeMap<String, (u32, watch::Sender<bool>)>,
}

impl Registry {
    pub(crate) fn new(manifests: &[Manifest]) -> Self {
        Self {
            providers: manifests
                .iter()
                .map(|m| {
                    (
                        m.binding.provider.clone(),
                        (m.protocol_version, watch::channel(m.auto_start).0),
                    )
                })
                .collect(),
        }
    }

    fn select(&self, provider: &str) -> IsgResult<&watch::Sender<bool>> {
        self.providers
            .get(provider)
            .map(|(_, on)| on)
            .ok_or_else(|| {
                IsgError::new(
                    ErrorKind::Permission,
                    "provider ID has no approved manifest",
                )
            })
    }
}

impl crate::service::Service {
    pub(crate) fn plugin_health(&self) -> IsgResult<Vec<ProviderHealth>> {
        let live: BTreeMap<_, _> = self
            .bus
            .plugin_health(self.now().or_else(|_| isg_telemetry_bus::boottime_ns())?)
            .into_iter()
            .map(|h| (h.provider.clone(), h))
            .collect();
        Ok(self
            .plugins
            .providers
            .iter()
            .map(|(provider, (version, _))| {
                if let Some(row) = live.get(provider) {
                    let mut row = row.clone();
                    if self.paused() {
                        row.online = false;
                        row.stale = true;
                    }
                    return row;
                }
                ProviderHealth {
                    provider: provider.clone(),
                    protocol_version: *version,
                    online: false,
                    stale: true,
                    source_count: 0,
                    last_poll_mono_ns: None,
                    latency_ms: None,
                }
            })
            .collect())
    }
    pub(crate) fn plugin_status(&self, provider: &str) -> IsgResult<ProviderHealth> {
        self.plugins.select(provider)?;
        self.plugin_health()?
            .into_iter()
            .find(|h| h.provider == provider)
            .ok_or_else(|| IsgError::new(ErrorKind::Unavailable, "plugin health unavailable"))
    }
    pub(crate) fn plugin_register(&self, provider: &str) -> IsgResult<ProviderHealth> {
        self.plugins.select(provider)?.send_if_modified(|on| {
            let changed = !*on;
            *on = true;
            changed
        });
        self.plugin_status(provider)
    }
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct DisplayItem {
    key: StreamKey,
    label: String,
}

fn trusted_file(path: &Path) -> io::Result<PathBuf> {
    let mut pending = std::path::absolute(path)?;
    for _ in 0..=40 {
        if pending
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(io::Error::other(
                "plugin file path has an unresolved parent component",
            ));
        }
        let mut prefix = PathBuf::new();
        let mut parts = pending.components().peekable();
        let mut redirect = None;
        while let Some(part) = parts.next() {
            prefix.push(part);
            let m = fs::symlink_metadata(&prefix)?;
            if m.uid() != 0 {
                return Err(io::Error::other(
                    "plugin file path must be controlled by root",
                ));
            }
            if m.file_type().is_symlink() {
                let target = prefix.parent().unwrap().join(fs::read_link(&prefix)?);
                redirect = Some(target.join(parts.collect::<PathBuf>()));
                break;
            }
            if parts.peek().is_none() {
                if m.is_file() && m.mode() & 0o022 == 0 {
                    return Ok(prefix);
                }
                return Err(io::Error::other(
                    "plugin file must be a root-owned regular file",
                ));
            }
            if !m.is_dir()
                || (m.mode() & 0o022 != 0
                    && (m.mode() & 0o1000 == 0 || Some(prefix.as_path()) == pending.parent()))
            {
                return Err(io::Error::other(
                    "plugin file requires a trusted parent directory",
                ));
            }
        }
        pending = redirect.ok_or_else(|| io::Error::other("invalid plugin path"))?;
    }
    Err(io::Error::other(
        "too many symbolic links in plugin file path",
    ))
}

fn unit_path(p: &Path) -> io::Result<&str> {
    p.to_str()
        .filter(|s| {
            s.starts_with('/')
                && (s == &"/" || s[1..].split('/').all(|c| !matches!(c, "" | "." | "..")))
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b))
        })
        .ok_or_else(|| io::Error::other("path cannot be represented as a systemd sandbox property"))
}

fn trusted_executable(path: &Path) -> io::Result<PathBuf> {
    let canonical = trusted_file(path)?;
    unit_path(&canonical)?;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&canonical)?;
    let m = file.metadata()?;
    let mut magic = [0; 4];
    if !m.is_file()
        || m.uid() != 0
        || m.mode() & 0o022 != 0
        || m.mode() & 0o111 == 0
        || file.read_exact(&mut magic).is_err()
        || magic != *b"\x7fELF"
    {
        return Err(io::Error::other(
            "provider executable must be an approved root-owned ELF image",
        ));
    }
    Ok(canonical)
}

pub(crate) fn read_all(paths: &[PathBuf]) -> io::Result<Vec<Manifest>> {
    let mut seen = BTreeSet::new();
    let mut users = BTreeSet::new();
    let mut groups = BTreeSet::new();
    let mut specs = Vec::new();
    for path in paths {
        let p = trusted_file(path)?;
        if fs::metadata(&p)?.len() > 65_536 {
            return Err(io::Error::other("plugin manifest too large"));
        }
        let mut m: Manifest =
            serde_json::from_value(parse_json(&fs::read(p)?, 16)?).map_err(io::Error::other)?;
        m.binding.validate().map_err(io::Error::other)?;
        if !matches!(m.protocol_version, 1 | 2)
            || (m.protocol_version == 2
                && (m.binding.roles != [PluginRole::Telemetry] || !m.display.is_empty()))
            || m.hidraw_index
                .is_some_and(|n| m.protocol_version != 2 || n > 255)
        {
            return Err(io::Error::other(
                "invalid provider version, roles or passive HID grant",
            ));
        }
        if !users.insert(m.binding.uid)
            || !groups.insert(m.gid)
            || !seen.insert(m.binding.provider.clone())
            || m.display.len() > 16
            || m.display
                .iter()
                .any(|d| d.label.is_empty() || d.label.len() > 128)
        {
            return Err(io::Error::other("plugin must have a dedicated unprivileged uid/gid, provider and valid display grants"));
        }
        identity::validate(
            m.binding.uid,
            m.gid,
            &m.binding.uid.to_string(),
            &m.gid.to_string(),
            &[],
        )?;
        m.executable = trusted_executable(&m.executable)?;
        specs.push(m);
    }
    Ok(specs)
}

fn grant_socket_uid(path: &Path, uid: u32, owner_perm: u16, user_perm: u16) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    // Linux POSIX ACL xattr v2, little-endian UAPI. User, mask and all
    // base entries are required. No directory write permission is delegated.
    let mut acl = 2_u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [
        (1_u16, owner_perm, u32::MAX),
        (2, user_perm, uid),
        (4, 0, u32::MAX),
        (16, user_perm, u32::MAX),
        (32, 0, u32::MAX),
    ] {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    let rc = unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"system.posix_acl_access".as_ptr(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        )
    };
    if rc == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

async fn session(
    m: &Manifest,
    root: &Path,
    control: Control,
    mut state: State,
    mut publications: watch::Receiver<Option<Arc<Publication>>>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let dir = root.join(format!("plugin-{}", m.binding.provider));
    let socket = dir.join("provider.sock");
    let sock_path = os::private_parent(&socket)?;
    grant_socket_uid(&dir, m.binding.uid, 7, 1)?;
    let (listener, _guard) = os::SocketPath::bind(&sock_path, 0o600)?;
    grant_socket_uid(&sock_path, m.binding.uid, 6, 6)?;
    let unit = format!("isg-plugin-{}.service", m.binding.provider);
    let epoch = state.borrow_and_update().0;
    let managed = manager::ManagedUnit::open(&unit).await?;
    let running = managed.launch(m, &sock_path).await?;
    let pid = running.pid;
    let result=async {
        let (events,mut input)=mpsc::channel(16);
        let (stop_signal,stop)=watch::channel(false);
        let (display,lines)=watch::channel(Vec::new());
        let mut endpoint=Box::pin(run_plugin_endpoint_versioned_gid(listener,m.binding.clone(),pid,m.gid,epoch,events,stop,lines,m.protocol_version));
        loop {
            tokio::select! {
                biased;
                _=shutdown.changed()=>break,
                _=state.changed()=>break,
                result=&mut endpoint=>{
                    while let Ok(event)=input.try_recv() {control.send(Work::Plugin(event)).await.map_err(io::Error::other)?;}
                    return result.map_err(io::Error::other);
                }
                sample=input.recv()=>match sample {
                    Some(e)=>control.send(Work::Plugin(e)).await.map_err(io::Error::other)?,
                    None=>break,
                },
                update=publications.changed()=>{
                    if update.is_err(){break;}
                    if !m.display.is_empty() {
                        if let Some(p)=publications.borrow().as_ref() {
                            let now=if p.virtual_clock {p.frame.published_at_mono_ns} else {isg_telemetry_bus::boottime_ns().map_err(io::Error::other)?};
                            let rows=m.display.iter().map(|d|{
                                let value=p.frame.samples.iter().find(|s|s.key==d.key && !s.stale && isg_telemetry_bus::sample_is_fresh(s,now)).and_then(|s|s.value);
                                DisplayLine{label:d.label.clone(),text:value.map(|v|format!("{v} {}",d.key.unit)).unwrap_or_else(||"unavailable".into())}
                            }).collect();
                            display.send_replace(rows);
                        }
                    }
                }
            }
        }
        stop_signal.send_replace(true);
        let closing=async {
            loop {
                tokio::select! {
                    _=&mut endpoint=>break,
                    msg=input.recv()=>if let Some(e)=msg {let _=control.send(Work::Plugin(e)).await;} else {break;}
                }
            }
        };
        let _=timeout(Duration::from_millis(2550),closing).await;
        while let Ok(e)=input.try_recv() {let _=control.send(Work::Plugin(e)).await;}
        Ok(())
    }.await;
    let stopped = managed.stop(&running).await;
    result.and(stopped)
}

pub(crate) fn supervise(
    specs: Vec<Manifest>,
    registry: Registry,
    root: PathBuf,
    tx: Control,
    state: State,
    publications: watch::Receiver<Option<Arc<Publication>>>,
) -> (watch::Sender<bool>, Vec<JoinHandle<()>>) {
    let (stop, shutdown) = watch::channel(false);
    let mut jobs = Vec::new();
    for m in specs {
        let mut active = registry.providers[&m.binding.provider].1.subscribe();
        let (mut stop, mut state, tx, root, publications) = (
            shutdown.clone(),
            state.clone(),
            tx.clone(),
            root.clone(),
            publications.clone(),
        );
        jobs.push(tokio::spawn(async move {
            let mut delay=1;
            loop {
                if *stop.borrow_and_update() {break;}
                if !*active.borrow_and_update() {
                    tokio::select! { _=stop.changed()=>break, changed=active.changed()=>if changed.is_err(){break;} }
                    continue;
                }
                if state.borrow_and_update().1 {
                    tokio::select!{_=stop.changed()=>break,_=state.changed()=>continue}
                }
                if let Err(e)=session(&m,&root,tx.clone(),state.clone(),publications.clone(),stop.clone()).await {
                    tracing::warn!(provider=%m.binding.provider,error=%e,"plugin session");
                }
                if *stop.borrow(){break;}
                tokio::select!{_=stop.changed()=>break,_=state.changed()=>delay=1,_=sleep(Duration::from_secs(delay))=>delay=(delay*2).min(30)}
            }
        }));
    }
    (stop, jobs)
}

pub(crate) async fn stop(group: (watch::Sender<bool>, Vec<JoinHandle<()>>)) {
    group.0.send_replace(true);
    for job in group.1 {
        let _ = job.await;
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;
    use isg_amdgpu::{AmdObserver, SimAmd};
    use isg_nvml_hal::GpuBackend;
    use isg_sim::{Program, VirtualHardware};
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn provider_unit_trusted_path_components() {
        let image = fs::canonicalize("/usr/bin/true").unwrap();
        assert_eq!(trusted_executable(Path::new("/bin/true")).unwrap(), image);
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let alias = dir.path().join("meter");
        symlink(&image, &alias).unwrap();
        if nix::unistd::geteuid().is_root() {
            assert_eq!(trusted_executable(&alias).unwrap(), image);
        }
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o775)).unwrap();
        assert!(trusted_executable(&alias).is_err());
    }

    fn mixed_case(name: &str) -> String {
        name.chars()
            .enumerate()
            .map(|(index, ch)| {
                if index % 2 == 0 {
                    ch.to_ascii_uppercase()
                } else {
                    ch.to_ascii_lowercase()
                }
            })
            .collect()
    }

    #[test]
    fn native_providers_from_all_crates_are_denied_by_plugin_binding() {
        let mut emitted = BTreeSet::new();
        // Physical host adapters without live PCI hardware in unit tests.
        emitted.insert("nvml".to_owned());
        emitted.insert("hid-psu".to_owned());
        emitted.insert(crate::drm_display04::PROVIDER.to_owned());

        // Simulated NVML, HID PSU, scanner, tachometer, and PCIe emitters.
        let sim_dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let mut sim = VirtualHardware::open(sim_dir.path(), "modern-pair", 570).unwrap();
        let caps = sim.devices().unwrap();
        let identity = caps[0].identity.clone();
        sim.program(
            &identity.bdf,
            &Program::Capture {
                stream: "fan0.mechanical_rpm".into(),
                value: 1800.0,
            },
        )
        .unwrap();
        for reading in sim.readings(&identity.bdf, 1, 1).unwrap() {
            emitted.insert(reading.key.provider);
        }
        for reading in sim.observe_gpu(&identity, 1, 1).unwrap() {
            emitted.insert(reading.key.provider);
        }

        // Simulated AMD emitter.
        let sim_amd = SimAmd::new(1).observe(1, 1);
        emitted.insert(sim_amd.provider);
        for reading in sim_amd.readings {
            emitted.insert(reading.key.provider);
        }

        // Physical AMD sysfs emitter via synthetic sysfs fixture.
        let sys_dir = tempfile::tempdir().unwrap();
        let sys = sys_dir.path();
        let pci_devices = sys.join("bus/pci/devices");
        let driver = sys.join("bus/pci/drivers/amdgpu");
        let device = sys.join("devices/0000:42:00.0");
        fs::create_dir_all(&pci_devices).unwrap();
        fs::create_dir_all(&driver).unwrap();
        fs::create_dir_all(&device).unwrap();
        fs::write(device.join("vendor"), "0x1002\n").unwrap();
        fs::write(device.join("device"), "0x744c\n").unwrap();
        fs::write(device.join("class"), "0x030000\n").unwrap();
        symlink(&driver, device.join("driver")).unwrap();
        symlink(&device, pci_devices.join("0000:42:00.0")).unwrap();
        let mut amd = AmdObserver::with_root(sys);
        let amd_bindings = amd.enumerate().unwrap();
        assert_eq!(amd_bindings.len(), 1);
        let amd_obs = amd.observe(&amd_bindings[0], 1, 1).unwrap();
        emitted.insert(amd_obs.provider);
        for reading in amd_obs.readings {
            emitted.insert(reading.key.provider);
        }

        for expected in [
            "nvml",
            "hid-psu",
            "sim.nvml",
            "sim.hid-psu",
            "sim.tachometer",
            "sim.scanner",
            "sim.pcie",
            "amdgpu-sysfs",
            "sim-amdgpu",
            "drm-sysfs",
        ] {
            assert!(
                emitted.contains(expected),
                "expected native provider {expected} to be sampled by cross-crate guard"
            );
        }

        for provider in &emitted {
            for candidate in [
                provider.clone(),
                provider.to_ascii_uppercase(),
                mixed_case(provider),
            ] {
                let binding = PluginBinding {
                    provider: candidate.clone(),
                    uid: 1001,
                    roles: vec![PluginRole::Telemetry],
                    sources: Vec::new(),
                };
                let error = binding.validate().expect_err(&format!(
                    "native provider {candidate:?} must be rejected by PluginBinding::validate"
                ));
                assert_eq!(error.kind, ErrorKind::Permission);
            }
        }

        // Manifest deserialization + validation rejects reserved names including sim.scanner.
        let manifest_json = serde_json::json!({
            "executable": "/usr/bin/true",
            "gid": 1001,
            "binding": {
                "provider": "sim.scanner",
                "uid": 1001,
                "roles": ["telemetry"],
                "sources": []
            }
        });
        let manifest: Manifest = serde_json::from_value(manifest_json.clone()).unwrap();
        assert_eq!(
            manifest.binding.validate().unwrap_err().kind,
            ErrorKind::Permission
        );
        if nix::unistd::geteuid().is_root() {
            let manifest_dir = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let manifest_path = manifest_dir.path().join("sim-scanner.json");
            fs::write(&manifest_path, serde_json::to_vec(&manifest_json).unwrap()).unwrap();
            fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(read_all(&[manifest_path]).is_err());
        }

        // Non-native plugin provider names remain accepted.
        for custom in ["lab-psu", "passive.psu"] {
            let binding = PluginBinding {
                provider: custom.into(),
                uid: 1001,
                roles: vec![PluginRole::Telemetry],
                sources: Vec::new(),
            };
            assert!(binding.validate().is_ok());
        }
    }
}
