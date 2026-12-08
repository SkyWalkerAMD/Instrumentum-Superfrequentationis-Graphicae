use super::{trusted_executable, trusted_file, unit_path};
use std::{
    collections::BTreeSet,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use zbus::Proxy;

type Bind = (String, String, bool, u64);
type SystemCallFilter = (bool, Vec<String>);
type LegacyCommand = (String, Vec<String>, bool, u64, u64, u64, u64, u32, i32, i32);
type ServiceCommand = (
    String,
    Vec<String>,
    Vec<String>,
    u64,
    u64,
    u64,
    u64,
    u32,
    i32,
    i32,
);

pub(super) struct View {
    pub(super) executable: PathBuf,
    pub(super) legacy_command: bool,
    pub(super) groups: Vec<String>,
    root: PathBuf,
    tmpfs: Vec<(String, String)>,
    read_only: Vec<Bind>,
    device_policy: String,
    device_allow: Vec<(String, String)>,
    hid_filter: Option<(SystemCallFilter, Vec<String>)>,
}

fn invalid(s: &str) -> io::Error {
    io::Error::other(s)
}

pub(super) fn unknown_property(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::FDO(e) => matches!(e.as_ref(), zbus::fdo::Error::UnknownProperty(_)),
        zbus::Error::MethodError(name, ..) => {
            name.as_str() == "org.freedesktop.DBus.Error.UnknownProperty"
        }
        _ => false,
    }
}

pub(super) async fn command(service: &Proxy<'_>) -> io::Result<(PathBuf, bool)> {
    let (executable, legacy_command) = match service
        .get_property::<Vec<ServiceCommand>>("ExecStartEx")
        .await
    {
        Ok(commands) => match commands.as_slice() {
            [(path, argv, flags, ..)] if flags.is_empty() && argv.first() == Some(path) => {
                (path.clone(), false)
            }
            _ => return Err(invalid("provider requires one ordinary executable command")),
        },
        Err(e) if unknown_property(&e) => {
            let commands: Vec<LegacyCommand> = service
                .get_property("ExecStart")
                .await
                .map_err(io::Error::other)?;
            match commands.as_slice() {
                [(path, argv, false, ..)] if argv.first() == Some(path) => (path.clone(), true),
                _ => return Err(invalid("provider requires one ordinary executable command")),
            }
        }
        Err(e) => return Err(io::Error::other(e)),
    };
    Ok((executable.into(), legacy_command))
}

impl View {
    pub(super) async fn read(service: &Proxy<'_>, physical_hid: bool) -> io::Result<Self> {
        let (allow, families): (bool, Vec<String>) = service
            .get_property("RestrictAddressFamilies")
            .await
            .map_err(io::Error::other)?;
        if !allow
            || !matches!(families.as_slice(), [family] if matches!(family.as_str(),"AF_UNIX"|"AF_LOCAL"))
        {
            return Err(invalid(
                "provider needs an allow-list containing only AF_UNIX",
            ));
        }
        let writable: Vec<Bind> = service
            .get_property("BindPaths")
            .await
            .map_err(io::Error::other)?;
        if !writable.is_empty() {
            return Err(invalid("provider unit includes a writable host binding"));
        }
        let (executable, legacy_command) = command(service).await?;
        let hid_filter = if physical_hid {
            Some((
                service
                    .get_property("SystemCallFilter")
                    .await
                    .map_err(io::Error::other)?,
                service
                    .get_property("SystemCallArchitectures")
                    .await
                    .map_err(io::Error::other)?,
            ))
        } else {
            None
        };
        Ok(Self {
            executable,
            legacy_command,
            groups: service
                .get_property("SupplementaryGroups")
                .await
                .map_err(io::Error::other)?,
            root: PathBuf::from(
                service
                    .get_property::<String>("RootDirectory")
                    .await
                    .map_err(io::Error::other)?,
            ),
            tmpfs: service
                .get_property("TemporaryFileSystem")
                .await
                .map_err(io::Error::other)?,
            read_only: service
                .get_property("BindReadOnlyPaths")
                .await
                .map_err(io::Error::other)?,
            device_policy: service
                .get_property("DevicePolicy")
                .await
                .map_err(io::Error::other)?,
            device_allow: service
                .get_property("DeviceAllow")
                .await
                .map_err(io::Error::other)?,
            hid_filter,
        })
    }

    pub(super) fn validate(
        &self,
        approved: &Path,
        socket: &Path,
        hidraw_index: Option<u16>,
    ) -> io::Result<()> {
        let cmd = &self.executable;
        unit_path(cmd)?;
        unit_path(approved)?;
        unit_path(socket)?;
        if trusted_executable(approved)? != approved {
            return Err(invalid("provider host image changed"));
        }
        let root = (!self.root.as_os_str().is_empty()).then_some(self.root.as_path());
        if let Some(r) = root {
            unit_path(r)?;
            if r == Path::new("/") || fs::canonicalize(r)? != r || !trusted_directory(r)? {
                return Err(invalid(
                    "provider RootDirectory must be a dedicated root-owned directory",
                ));
            }
        }
        // systemd supplies or replaces these mounts independently of the
        // explicit bind list. The program must live in a stable image path.
        if [
            "/proc",
            "/sys",
            "/dev",
            "/run",
            "/tmp",
            "/var/tmp",
            "/var/lib",
            "/var/cache",
            "/var/log",
            "/home",
            "/root",
        ]
        .iter()
        .any(|p| cmd.starts_with(p))
        {
            return Err(invalid(
                "provider executable overlaps an implicit systemd mount",
            ));
        }
        let mut hidden = BTreeSet::new();
        for (dir, opts) in &self.tmpfs {
            if !matches!(dir.as_str(), "/run" | "/sys")
                || !hidden.insert(dir.as_str())
                || !opts
                    .split(',')
                    .all(|o| matches!(o, "" | "ro" | "nosuid" | "nodev" | "noexec"))
            {
                return Err(invalid("unapproved or ambiguous temporary filesystem"));
            }
        }
        if root.is_none() && hidden.len() != 2 {
            return Err(invalid(
                "provider must hide both /run and /sys with exact temporary mounts",
            ));
        }
        let mut bound_socket = false;
        let mut bound_exe = false;
        let mut hid_binds = BTreeSet::new();
        if !matches!(self.device_policy.as_str(), "closed" | "strict") {
            return Err(invalid(
                "provider requires a closed or strict device policy",
            ));
        }
        if let Some(n) = hidraw_index {
            let node = format!("/dev/hidraw{n}");
            if !matches!(self.device_allow.as_slice(), [(path, rights)] if *path == node && rights == "r")
            {
                return Err(invalid(
                    "passive HID requires one read-only cgroup device rule",
                ));
            }
            // PID 1 returns the effective seccomp filter as (allow-list, names).
            // Restricting the syscall ABI prevents a compatibility entry point
            // from operating outside the verified native filter.
            if !matches!(&self.hid_filter, Some(((false, names), arch))
                if names.iter().any(|s| s == "ioctl") && arch.as_slice() == ["native"])
            {
                return Err(invalid("passive HID requires SystemCallFilter=~ioctl and SystemCallArchitectures=native"));
            }
            let parent = socket
                .parent()
                .ok_or_else(|| invalid("missing plugin socket directory"))?;
            hid_binds.insert((PathBuf::from(&node), PathBuf::from(&node)));
            for (attribute, target) in [
                ("uevent", "hid-identity"),
                ("report_descriptor", "hid-descriptor"),
            ] {
                hid_binds.insert((
                    PathBuf::from(format!("/sys/class/hidraw/hidraw{n}/device/{attribute}")),
                    parent.join(target),
                ));
            }
        } else if !self.device_allow.is_empty() {
            // PrivateDevices supplies standard pseudo-devices separately from
            // the administrator's DeviceAllow list.
            return Err(invalid(
                "provider without a HID grant has an extra device rule",
            ));
        }
        for (src, dest, optional, flags) in &self.read_only {
            let source = Path::new(src);
            let target = Path::new(dest);
            unit_path(source)?;
            unit_path(target)?;
            if *optional || (*flags != 0 && u128::from(*flags) != u128::from(libc::MS_REC)) {
                return Err(invalid("provider binds must be mandatory and read-only"));
            }
            if source == socket && target == socket && !bound_socket {
                bound_socket = true;
            } else if source == approved && target == cmd && !bound_exe {
                bound_exe = true;
            } else if hid_binds.remove(&(source.to_owned(), target.to_owned())) {
                // These three files are fixed by the numeric administrator grant.
            } else {
                return Err(invalid(
                    "provider bind does not match its authorized file or socket",
                ));
            }
        }
        if !bound_socket {
            return Err(invalid("provider socket has no matching read-only binding"));
        }
        if !hid_binds.is_empty() {
            return Err(invalid("incomplete passive HID read-only bindings"));
        }
        if let Some(root) = root {
            let image = root.join(cmd.strip_prefix("/").map_err(io::Error::other)?);
            check_destination(root, &image)?;
            if !bound_exe && (image != approved || trusted_file(&image)? != image) {
                return Err(invalid(
                    "provider executable cannot be mapped to its manifest in RootDirectory",
                ));
            }
        } else {
            if !bound_exe {
                return Err(invalid(
                    "provider executable requires an explicit read-only binding",
                ));
            }
            check_destination(Path::new("/"), cmd)?;
        }
        Ok(())
    }
}

pub(super) fn verify_hid_process(pid: u32) -> io::Result<()> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    if !["NoNewPrivs:\t1", "Seccomp:\t2"]
        .iter()
        .all(|field| status.lines().any(|line| line == *field))
    {
        return Err(invalid("provider kernel seccomp filter is unavailable"));
    }
    Ok(())
}

fn trusted_directory(p: &Path) -> io::Result<bool> {
    for dir in p.ancestors() {
        let m = fs::symlink_metadata(dir)?;
        if !m.is_dir()
            || m.uid() != 0
            || (m.mode() & 0o022 != 0 && (dir == p || m.mode() & 0o1000 == 0))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn check_destination(root: &Path, destination: &Path) -> io::Result<()> {
    let mut path = root.to_path_buf();
    let relative = destination.strip_prefix(root).map_err(io::Error::other)?;
    for part in relative.components() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(m)
                if m.uid() == 0
                    && m.mode() & 0o022 == 0
                    && (m.is_dir() || (path == destination && m.is_file())) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            _ => {
                return Err(invalid(
                    "provider executable has an untrusted namespace destination",
                ))
            }
        }
    }
    Ok(())
}

// systemd 239 exposes the executable but omits its privilege-prefix flags.
// Its root-owned fragments must therefore also declare an ordinary literal
// ExecStart. Unsupported include or continuation syntax is ambiguous here.
pub(super) fn legacy_start(files: &[PathBuf], executable: &Path) -> io::Result<()> {
    let approved = unit_path(executable)?;
    let mut found = false;
    for p in files {
        if fs::metadata(p)?.len() > 262144 {
            return Err(invalid("provider unit fragment is too large"));
        }
        let body = fs::read_to_string(p)?;
        let mut service = false;
        for line in body.lines().map(str::trim) {
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            if line.ends_with('\\') || line.starts_with(".include") {
                return Err(invalid(
                    "legacy provider requires verifiable literal unit directives",
                ));
            }
            if line.starts_with('[') {
                service = line == "[Service]";
                continue;
            }
            if !service {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() == "ExecStart" {
                let mut words = value.split_ascii_whitespace();
                match words.next() {
                    None => found = false,
                    Some(path) if path == approved && !found && !words.any(|w| w == ";") => {
                        found = true
                    }
                    _ => {
                        return Err(invalid(
                            "legacy ExecStart must name the approved executable directly",
                        ))
                    }
                }
            }
        }
    }
    if found {
        Ok(())
    } else {
        Err(invalid("legacy provider has no verifiable ExecStart"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn provider_unit_exact_read_only_mounts() {
        let exe = fs::canonicalize("/usr/bin/true").unwrap();
        let file = exe.to_str().unwrap();
        let sock = "/run/isg/plugin-meter/provider.sock";
        let binding = |source: &str, dest: &str| (source.to_owned(), dest.to_owned(), false, 0);
        let mut view = View {
            executable: exe.clone(),
            legacy_command: false,
            groups: Vec::new(),
            root: PathBuf::new(),
            tmpfs: vec![("/run".into(), "ro".into()), ("/sys".into(), "ro".into())],
            read_only: vec![binding(sock, sock), binding(file, file)],
            device_policy: "closed".into(),
            device_allow: Vec::new(),
            hid_filter: None,
        };
        view.validate(&exe, Path::new(sock), None).unwrap();
        for (path, rights) in [("/dev/null", "r"), ("char-*", "rwm"), ("/dev/hidraw2", "r")] {
            view.device_allow = vec![(path.into(), rights.into())];
            assert!(view.validate(&exe, Path::new(sock), None).is_err());
        }
        view.device_allow = vec![("/dev/hidraw2".into(), "r".into())];
        view.read_only.extend([
            binding("/dev/hidraw2", "/dev/hidraw2"),
            binding(
                "/sys/class/hidraw/hidraw2/device/uevent",
                "/run/isg/plugin-meter/hid-identity",
            ),
            binding(
                "/sys/class/hidraw/hidraw2/device/report_descriptor",
                "/run/isg/plugin-meter/hid-descriptor",
            ),
        ]);
        assert!(view.validate(&exe, Path::new(sock), Some(2)).is_err());
        for (allow, names, arch) in [
            (true, vec!["ioctl"], vec!["native"]),
            (false, vec!["@raw-io"], vec!["native"]),
            (false, vec!["ioctl"], vec![]),
            (false, vec!["ioctl"], vec!["native", "x86"]),
            (false, vec![], vec!["native"]),
        ] {
            view.hid_filter = Some((
                (allow, names.into_iter().map(String::from).collect()),
                arch.into_iter().map(String::from).collect(),
            ));
            assert!(view.validate(&exe, Path::new(sock), Some(2)).is_err());
        }
        view.hid_filter = Some(((false, vec!["ioctl".into()]), vec!["native".into()]));
        view.validate(&exe, Path::new(sock), Some(2)).unwrap();
        view.device_allow.push(("char-hidraw".into(), "r".into()));
        assert!(view.validate(&exe, Path::new(sock), Some(2)).is_err());
        view.device_allow.pop();
        assert!(view.validate(&exe, Path::new(sock), None).is_err());
        assert!(view.validate(&exe, Path::new(sock), Some(7)).is_err());
        view.device_allow[0].1 = "rw".into();
        assert!(view.validate(&exe, Path::new(sock), Some(2)).is_err());
        view.device_allow[0].1 = "r".into();
        view.read_only[3].1 = "/run/isg/plugin-meter/other".into();
        assert!(view.validate(&exe, Path::new(sock), Some(2)).is_err());
        view.read_only.truncate(2);
        view.device_allow.clear();
        view.read_only[1].2 = true;
        assert!(view.validate(&exe, Path::new(sock), None).is_err());
        view.read_only[1] = binding(file, "/opt/another-meter");
        assert!(view.validate(&exe, Path::new(sock), None).is_err());
        view.read_only[1] = binding(file, file);
        view.tmpfs[0].0 = "/run/unit-private".into();
        assert!(view.validate(&exe, Path::new(sock), None).is_err());
        view.tmpfs[0].0 = "/run".into();
        view.read_only.pop();
        assert!(view.validate(&exe, Path::new(sock), None).is_err());
        view.root = "/usr/share".into();
        assert!(view.validate(&exe, Path::new(sock), None).is_err());
    }

    #[test]
    fn provider_unit_legacy_plain_command() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"[Service]\nExecStart=/opt/meter --telemetry\n")
            .unwrap();
        let fragments = vec![file.path().to_owned()];
        legacy_start(&fragments, Path::new("/opt/meter")).unwrap();
        assert!(legacy_start(&fragments, Path::new("/opt/example")).is_err());
        let mut extra = tempfile::NamedTempFile::new().unwrap();
        extra
            .write_all(b"[Service]\nExecStart=\nExecStart=/opt/second-meter\n")
            .unwrap();
        assert!(legacy_start(
            &[file.path().into(), extra.path().into()],
            Path::new("/opt/meter")
        )
        .is_err());
    }
}
