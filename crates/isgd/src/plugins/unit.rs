use super::{trusted_executable, trusted_file, unit_path};
use std::{
    collections::BTreeSet,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use zbus::zvariant::OwnedObjectPath;

type Bind = (String, String, bool, u64);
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
}

fn invalid(s: &str) -> io::Error {
    io::Error::other(s)
}

fn unknown_property(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::FDO(e) => matches!(e.as_ref(), zbus::fdo::Error::UnknownProperty(_)),
        zbus::Error::MethodError(name, ..) => {
            name.as_str() == "org.freedesktop.DBus.Error.UnknownProperty"
        }
        _ => false,
    }
}

impl View {
    pub(super) async fn read(unit: &str) -> io::Result<Self> {
        // The provider unit must belong to system PID 1, including when logind
        // is connected to a private test bus.
        let conn = zbus::connection::Builder::address("unix:path=/run/dbus/system_bus_socket")
            .map_err(io::Error::other)?
            .build()
            .await
            .map_err(io::Error::other)?;
        let name = "org.freedesktop.systemd1";
        let manager = zbus::Proxy::new(
            &conn,
            name,
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
        )
        .await
        .map_err(io::Error::other)?;
        // RefUnit loads an installed, inactive unit and pins its object until
        // this connection closes. PID 1 can collect an unreferenced unit
        // immediately after the independent systemctl show call.
        let (): () = manager
            .call("RefUnit", &(unit,))
            .await
            .map_err(io::Error::other)?;
        let path: OwnedObjectPath = manager
            .call("GetUnit", &(unit,))
            .await
            .map_err(io::Error::other)?;
        let service = zbus::Proxy::new(
            &conn,
            name,
            path.as_str(),
            "org.freedesktop.systemd1.Service",
        )
        .await
        .map_err(io::Error::other)?;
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
        Ok(Self {
            executable: executable.into(),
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
        })
    }

    pub(super) fn validate(&self, approved: &Path, socket: &Path) -> io::Result<()> {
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
            } else {
                return Err(invalid(
                    "provider bind does not match its authorized file or socket",
                ));
            }
        }
        if !bound_socket {
            return Err(invalid("provider socket has no matching read-only binding"));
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
        };
        view.validate(&exe, Path::new(sock)).unwrap();
        view.read_only[1].2 = true;
        assert!(view.validate(&exe, Path::new(sock)).is_err());
        view.read_only[1] = binding(file, "/opt/another-meter");
        assert!(view.validate(&exe, Path::new(sock)).is_err());
        view.read_only[1] = binding(file, file);
        view.tmpfs[0].0 = "/run/unit-private".into();
        assert!(view.validate(&exe, Path::new(sock)).is_err());
        view.tmpfs[0].0 = "/run".into();
        view.read_only.pop();
        assert!(view.validate(&exe, Path::new(sock)).is_err());
        view.root = "/usr/share".into();
        assert!(view.validate(&exe, Path::new(sock)).is_err());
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
