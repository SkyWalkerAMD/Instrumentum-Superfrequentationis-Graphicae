use super::{identity, trusted_file, unit, Manifest};
use futures_util::StreamExt;
use std::{fs, io, os::unix::fs::MetadataExt, path::Path, time::Duration};
use tokio::time::timeout;
use zbus::{
    names::OwnedUniqueName,
    proxy::{Builder, CacheProperties},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
    Connection, Proxy,
};

const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const DEADLINE: Duration = Duration::from_secs(4);

pub(super) struct ManagedUnit {
    name: String,
    manager: Proxy<'static>,
    owner: OwnedUniqueName,
    unit: Proxy<'static>,
    service: Proxy<'static>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Running {
    pub(super) pid: u32,
    invocation: [u8; 16],
}

fn verify_root(root: &Path, init_root: &Path) -> io::Result<()> {
    let current = fs::metadata(root)?;
    let init = fs::metadata(init_root)?;
    if !current.is_dir()
        || !init.is_dir()
        || (current.dev(), current.ino()) != (init.dev(), init.ino())
    {
        return Err(io::Error::other(
            "provider control requires the system manager's root",
        ));
    }
    Ok(())
}

async fn bounded<T>(operation: impl std::future::Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(DEADLINE, operation).await.map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "systemd provider operation timed out",
        )
    })?
}

async fn proxy(
    conn: &Connection,
    owner: &OwnedUniqueName,
    path: OwnedObjectPath,
    interface: &'static str,
) -> zbus::Result<Proxy<'static>> {
    Builder::new(conn)
        .destination(owner.clone())?
        .path(path)?
        .interface(interface)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

async fn field<T>(proxy: &Proxy<'_>, key: &str) -> io::Result<T>
where
    T: TryFrom<OwnedValue>,
    T::Error: Into<zbus::Error>,
{
    proxy
        .get_property(key)
        .await
        .map_err(|error| io::Error::other(format!("systemd {key}: {error}")))
}

// Only an explicit UnknownProperty permits a version-specific setting to be
// absent. Transport failures, access denials, and unexpected types fail closed.
async fn empty(proxy: &Proxy<'_>, key: &str, signature: &str, optional: bool) -> io::Result<()> {
    let value: OwnedValue = match proxy.get_property(key).await {
        Ok(value) => value,
        Err(e) if optional && unit::unknown_property(&e) => return Ok(()),
        Err(e) => return Err(io::Error::other(format!("systemd {key}: {e}"))),
    };
    let is_empty = match &*value {
        Value::Str(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    };
    if !is_empty || value.value_signature().to_string() != signature {
        return Err(io::Error::other(format!(
            "provider unit has an unapproved {key} setting"
        )));
    }
    Ok(())
}

async fn fragments(unit: &Proxy<'_>) -> io::Result<Vec<std::path::PathBuf>> {
    let fragment: String = field(unit, "FragmentPath").await?;
    let drop_ins: Vec<String> = field(unit, "DropInPaths").await?;
    let mut files = Vec::new();
    for filename in std::iter::once(fragment).chain(drop_ins) {
        if !Path::new(&filename).is_absolute() {
            return Err(io::Error::other("systemd fragment has no absolute path"));
        }
        let file = trusted_file(Path::new(&filename))?;
        let installed = [
            "/etc/systemd/system",
            "/usr/lib/systemd/system",
            "/lib/systemd/system",
        ]
        .iter()
        .any(|base| file.starts_with(base));
        if !installed {
            return Err(io::Error::other(
                "unit fragment is outside trusted system directories",
            ));
        }
        files.push(file);
    }
    Ok(files)
}

async fn host_root(
    conn: &Connection,
    owner: &OwnedUniqueName,
    manager: &Proxy<'_>,
) -> io::Result<()> {
    match verify_root(Path::new("/"), Path::new("/proc/1/root")) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
        Err(error) => return Err(error),
    }
    // Linux restricts /proc/1/root even for uid 0 when the service has dropped
    // its capabilities. Ask the authenticated manager about this exact process.
    let pid = std::process::id();
    let path: OwnedObjectPath = manager
        .call("GetUnitByPID", &(pid,))
        .await
        .map_err(io::Error::other)?;
    let unit = proxy(conn, owner, path.clone(), UNIT)
        .await
        .map_err(io::Error::other)?;
    let service = proxy(conn, owner, path, SERVICE)
        .await
        .map_err(io::Error::other)?;
    if field::<String>(&unit, "Id").await? != "isgd.service"
        || field::<String>(&unit, "LoadState").await? != "loaded"
        || field::<bool>(&unit, "NeedDaemonReload").await?
        || field::<u32>(&service, "MainPID").await? != pid
        || !matches!(
            field::<String>(&service, "Type").await?.as_str(),
            "exec" | "simple"
        )
    {
        return Err(io::Error::other(
            "PID 1 could not attest the installed isgd main process",
        ));
    }
    let fragment: String = field(&unit, "FragmentPath").await?;
    if !matches!(
        fragment.as_str(),
        "/usr/lib/systemd/system/isgd.service"
            | "/lib/systemd/system/isgd.service"
            | "/etc/systemd/system/isgd.service"
    ) {
        return Err(io::Error::other(
            "PID 1 does not identify an installed isgd unit fragment",
        ));
    }
    let (image, _) = unit::command(&service).await?;
    let installed = super::trusted_executable(Path::new("/usr/sbin/isgd"))?;
    if super::trusted_executable(&image)? != installed {
        return Err(io::Error::other(
            "PID 1 did not directly launch the installed isgd image",
        ));
    }
    let executable = fs::metadata("/proc/self/exe")?;
    let installed = fs::metadata(installed)?;
    if (executable.dev(), executable.ino()) != (installed.dev(), installed.ino()) {
        return Err(io::Error::other(
            "the current process is not the installed isgd executable",
        ));
    }
    for (key, sig, optional) in [
        ("RootDirectory", "s", false),
        ("RootImage", "s", false),
        ("BindPaths", "a(ssbt)", false),
        ("BindReadOnlyPaths", "a(ssbt)", false),
        ("TemporaryFileSystem", "a(ss)", false),
        ("MountImages", "a(ssba(ss))", true),
        ("ExtensionImages", "a(sba(ss))", true),
        ("ExtensionDirectories", "as", true),
    ] {
        empty(&service, key, sig, optional).await?;
    }
    empty(&unit, "JoinsNamespaceOf", "as", false).await?;
    Ok(())
}

impl ManagedUnit {
    pub(super) async fn open(name: &str) -> io::Result<Self> {
        bounded(async {
            let socket = tokio::net::UnixStream::connect("/run/dbus/system_bus_socket").await?;
            // All supported systems use PID 1's socket-activated system bus.
            // Authenticate this descriptor before trusting the broker's replies.
            let peer = socket.peer_cred()?;
            if peer.pid() != Some(1) || peer.uid() != 0 {
                return Err(io::Error::other(
                    "system bus listener does not belong to system PID 1",
                ));
            }
            let conn = zbus::connection::Builder::unix_stream(socket)
                .build()
                .await
                .map_err(io::Error::other)?;
            let broker = zbus::fdo::DBusProxy::new(&conn)
                .await
                .map_err(io::Error::other)?;
            let owner = broker
                .get_name_owner(SYSTEMD.try_into().map_err(io::Error::other)?)
                .await
                .map_err(io::Error::other)?;
            let pid = broker
                .get_connection_unix_process_id((&owner).into())
                .await
                .map_err(io::Error::other)?;
            let uid = broker
                .get_connection_unix_user((&owner).into())
                .await
                .map_err(io::Error::other)?;
            if (pid, uid) != (1, 0) {
                return Err(io::Error::other("systemd bus owner is not system PID 1"));
            }
            let manager = proxy(
                &conn,
                &owner,
                "/org/freedesktop/systemd1"
                    .try_into()
                    .map_err(io::Error::other)?,
                MANAGER,
            )
            .await
            .map_err(io::Error::other)?;
            host_root(&conn, &owner, &manager).await?;
            // This reference outlives both validations, the accepted provider
            // socket, and the final stop. The private connection releases it on drop.
            let (): () = manager
                .call("RefUnit", &(name,))
                .await
                .map_err(io::Error::other)?;
            let path: OwnedObjectPath = manager
                .call("GetUnit", &(name,))
                .await
                .map_err(io::Error::other)?;
            let unit = proxy(&conn, &owner, path.clone(), UNIT)
                .await
                .map_err(io::Error::other)?;
            let service = proxy(&conn, &owner, path, SERVICE)
                .await
                .map_err(io::Error::other)?;
            let (): () = manager
                .call("Subscribe", &())
                .await
                .map_err(io::Error::other)?;
            Ok(Self {
                name: name.into(),
                manager,
                owner,
                unit,
                service,
            })
        })
        .await
    }

    async fn validate(&self, manifest: &Manifest, socket: &Path) -> io::Result<()> {
        let service = &self.service;
        if field::<String>(&self.unit, "Id").await? != self.name
            || field::<String>(&self.unit, "LoadState").await? != "loaded"
            || field::<bool>(&self.unit, "NeedDaemonReload").await?
        {
            return Err(io::Error::other(
                "administrator-installed provider unit unavailable",
            ));
        }
        let files = fragments(&self.unit).await?;
        for (key, expected) in [
            ("DynamicUser", false),
            ("NoNewPrivileges", true),
            ("PrivateDevices", true),
            ("PrivateNetwork", true),
        ] {
            if field::<bool>(service, key).await? != expected {
                return Err(io::Error::other(format!(
                    "provider unit has an unapproved {key} setting"
                )));
            }
        }
        for (key, expected) in [
            ("Type", &["simple", "exec"][..]),
            ("ProtectSystem", &["strict"]),
            ("ProtectHome", &["yes", "tmpfs"]),
            ("StandardInput", &["null"]),
            ("StandardOutput", &["null", "journal", "inherit"]),
            ("StandardError", &["null", "journal", "inherit"]),
        ] {
            if !expected.contains(&field::<String>(service, key).await?.as_str()) {
                return Err(io::Error::other(format!(
                    "provider unit has an unapproved {key} setting"
                )));
            }
        }
        for (key, expected) in [
            ("CapabilityBoundingSet", 0),
            ("AmbientCapabilities", 0),
            ("TasksMax", 1),
        ] {
            if field::<u64>(service, key).await? != expected {
                return Err(io::Error::other(format!(
                    "provider unit has an unapproved {key} setting"
                )));
            }
        }
        for key in ["MemoryMax", "CPUQuotaPerSecUSec"] {
            if matches!(field::<u64>(service, key).await?, 0 | u64::MAX) {
                return Err(io::Error::other(format!(
                    "provider unit requires a finite {key}"
                )));
            }
        }
        if field::<u32>(service, "FileDescriptorStoreMax").await? != 0 {
            return Err(io::Error::other(
                "provider unit has a file descriptor store",
            ));
        }
        empty(&self.unit, "TriggeredBy", "as", false).await?;
        for key in [
            "ExecStartPre",
            "ExecStartPost",
            "ExecReload",
            "ExecStop",
            "ExecStopPost",
        ] {
            empty(service, key, "a(sasbttttuii)", false).await?;
        }
        for key in ["ExecCondition", "ExecReloadPost", "ExecStopPre"] {
            empty(service, key, "a(sasbttttuii)", true).await?;
        }
        for key in ["RootImage", "PAMName"] {
            empty(service, key, "s", false).await?;
        }
        for key in [
            "ReadWritePaths",
            "RuntimeDirectory",
            "StateDirectory",
            "CacheDirectory",
            "LogsDirectory",
            "ConfigurationDirectory",
        ] {
            empty(service, key, "as", false).await?;
        }
        for (key, sig) in [
            ("MountImages", "a(ssba(ss))"),
            ("ExtensionImages", "a(sba(ss))"),
            ("ExtensionDirectories", "as"),
            ("OpenFile", "a(sst)"),
            ("ExtraFileDescriptorNames", "as"),
        ] {
            empty(service, key, sig, true).await?;
        }
        let view = unit::View::read(service, manifest.hidraw_index.is_some()).await?;
        identity::validate(
            manifest.binding.uid,
            manifest.gid,
            &field::<String>(service, "User").await?,
            &field::<String>(service, "Group").await?,
            &view.groups,
        )?;
        view.validate(&manifest.executable, socket, manifest.hidraw_index)?;
        if view.legacy_command {
            unit::legacy_start(&files, &view.executable)?;
        }
        Ok(())
    }

    async fn invocation(&self) -> io::Result<Option<[u8; 16]>> {
        invocation_id(&field::<Vec<u8>>(&self.unit, "InvocationID").await?)
    }

    async fn running(&self) -> io::Result<Running> {
        let state: String = field(&self.unit, "ActiveState").await?;
        let pid: u32 = field(&self.service, "MainPID").await?;
        let invocation = self
            .invocation()
            .await?
            .ok_or_else(|| io::Error::other("provider has no invocation identity"))?;
        if state != "active" || pid == 0 {
            return Err(io::Error::other("provider has no active main PID"));
        }
        Ok(Running { pid, invocation })
    }

    async fn job(&self) -> io::Result<(u32, OwnedObjectPath)> {
        field(&self.unit, "Job").await
    }

    async fn submit(
        &self,
        method: &str,
    ) -> io::Result<(zbus::proxy::SignalStream<'static>, OwnedObjectPath)> {
        let events = self
            .manager
            .receive_signal("JobRemoved")
            .await
            .map_err(io::Error::other)?;
        // Do not displace another controller's queued job.
        let job = self
            .manager
            .call(method, &(self.name.as_str(), "fail"))
            .await
            .map_err(io::Error::other)?;
        Ok((events, job))
    }

    async fn completed(
        &self,
        mut events: zbus::proxy::SignalStream<'static>,
        job: &OwnedObjectPath,
    ) -> io::Result<()> {
        let expected = job_number(job)?;
        while let Some(event) = events.next().await {
            let (number, path, name, result): (u32, OwnedObjectPath, String, String) =
                event.body().deserialize().map_err(io::Error::other)?;
            if number == expected && path == *job && name == self.name {
                return if result == "done" {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "systemd provider job {number} finished with {result}"
                    )))
                };
            }
        }
        Err(io::Error::other(
            "systemd provider job signal stream closed",
        ))
    }

    pub(super) async fn launch(&self, manifest: &Manifest, socket: &Path) -> io::Result<Running> {
        let previous = bounded(async {
            self.validate(manifest, socket).await?;
            let state: String = field(&self.unit, "ActiveState").await?;
            if !matches!(state.as_str(), "inactive" | "failed") || self.job().await?.0 != 0 {
                return Err(io::Error::other("provider unit is already in use"));
            }
            self.invocation().await
        })
        .await?;
        let (events, job) = bounded(self.submit("StartUnit")).await?;
        let expected = job_number(&job)?;
        let mut captured = None;
        let completed = bounded(async {
            let finished = self.completed(events, &job);
            tokio::pin!(finished);
            let mut poll = tokio::time::interval(Duration::from_millis(40));
            loop {
                tokio::select! {
                    biased;
                    result = &mut finished => return result,
                    _ = poll.tick(), if captured.is_none() => {
                        let (number,path) = self.job().await?;
                        if number == expected && path == job {
                            let id = self.invocation().await?.filter(|id|Some(*id) != previous);
                            if self.job().await? == (number,path) { captured = id; }
                        }
                    }
                }
            }
        })
        .await;
        if let Err(error) = completed {
            let cleanup = bounded(async {
                let (number, current) = self.job().await?;
                if number == expected && current == job {
                    let id = self.invocation().await?.filter(|id| Some(*id) != previous);
                    if self.job().await? == (number, current) {
                        if captured.is_none() {
                            captured = id;
                        }
                        let (): () = self
                            .manager
                            .call("CancelJob", &(number,))
                            .await
                            .map_err(io::Error::other)?;
                    }
                }
                Ok(())
            })
            .await;
            if let Err(e) = cleanup {
                tracing::warn!(unit=%self.name,error=%e,"provider job cleanup");
            }
            if let Some(id) = captured {
                if let Err(e) = self.stop_invocation(id).await {
                    tracing::warn!(unit=%self.name,error=%e,"provider invocation cleanup");
                }
            }
            return Err(error);
        }
        let id = bounded(self.invocation())
            .await?
            .filter(|id| Some(*id) != previous && captured.is_none_or(|known| known == *id))
            .ok_or_else(|| io::Error::other("systemd start produced no new provider invocation"))?;
        let validated = bounded(async {
            let running = self.running().await?;
            if running.invocation != id {
                return Err(io::Error::other(
                    "provider invocation changed after startup",
                ));
            }
            self.validate(manifest, socket).await?;
            if manifest.hidraw_index.is_some() {
                unit::verify_hid_process(running.pid)?;
            }
            if self.running().await? != running {
                return Err(io::Error::other(
                    "provider main process changed during admission",
                ));
            }
            Ok(running)
        })
        .await;
        if validated.is_err() {
            self.stop_invocation(id).await?;
        }
        validated
    }

    async fn stop_invocation(&self, id: [u8; 16]) -> io::Result<()> {
        bounded(async {
            host_root(self.manager.connection(), &self.owner, &self.manager).await?;
            if self.invocation().await? != Some(id) {
                return Ok(());
            }
            let state: String = field(&self.unit, "ActiveState").await?;
            if matches!(state.as_str(), "inactive" | "failed") {
                return Ok(());
            }
            // Install the match before the final identity read and before StopUnit.
            let events = self
                .manager
                .receive_signal("JobRemoved")
                .await
                .map_err(io::Error::other)?;
            if self.invocation().await? != Some(id) {
                return Ok(());
            }
            let job: OwnedObjectPath = self
                .manager
                .call("StopUnit", &(self.name.as_str(), "fail"))
                .await
                .map_err(io::Error::other)?;
            self.completed(events, &job).await?;
            let after: String = field(&self.unit, "ActiveState").await?;
            if !matches!(after.as_str(), "inactive" | "failed")
                && self.invocation().await? == Some(id)
            {
                return Err(io::Error::other(
                    "systemd stop left the provider invocation active",
                ));
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn stop(&self, running: &Running) -> io::Result<()> {
        self.stop_invocation(running.invocation).await
    }
}

fn invocation_id(bytes: &[u8]) -> io::Result<Option<[u8; 16]>> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let id: [u8; 16] = bytes
        .try_into()
        .map_err(|_| io::Error::other("invalid systemd invocation ID length"))?;
    Ok((id != [0; 16]).then_some(id))
}

fn job_number(path: &OwnedObjectPath) -> io::Result<u32> {
    path.as_str()
        .strip_prefix("/org/freedesktop/systemd1/job/")
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| *n != 0 && path.as_str() == format!("/org/freedesktop/systemd1/job/{n}"))
        .ok_or_else(|| io::Error::other("invalid systemd job object path"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    };

    struct ServiceFixture(Arc<AtomicU32>);

    #[zbus::interface(name = "org.freedesktop.systemd1.Service")]
    impl ServiceFixture {
        #[zbus(property, name = "MainPID")]
        fn main_pid(&self) -> u32 {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn uncached_unit_readbacks_and_exact_job_completion() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus");
        let address = format!("unix:path={}", socket.display());
        let mut daemon = tokio::process::Command::new("dbus-daemon")
            .args([
                "--session",
                "--nofork",
                "--nopidfile",
                "--address",
                &address,
            ])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        timeout(DEADLINE, async {
            while !socket.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let pid = Arc::new(AtomicU32::new(42));
        let source = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .serve_at(
                "/org/freedesktop/systemd1/unit/test",
                ServiceFixture(pid.clone()),
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let owner: OwnedUniqueName = source.unique_name().unwrap().to_owned();
        let manager = proxy(
            &client,
            &owner,
            "/org/freedesktop/systemd1".try_into().unwrap(),
            MANAGER,
        )
        .await
        .unwrap();
        let service = proxy(
            &client,
            &owner,
            "/org/freedesktop/systemd1/unit/test".try_into().unwrap(),
            SERVICE,
        )
        .await
        .unwrap();
        let handle = ManagedUnit {
            name: "test.service".into(),
            unit: service.clone(),
            service,
            manager,
            owner,
        };
        assert_eq!(field::<u32>(&handle.service, "MainPID").await.unwrap(), 42);
        pid.store(43, Ordering::SeqCst);
        assert_eq!(field::<u32>(&handle.service, "MainPID").await.unwrap(), 43);
        assert!(empty(&handle.service, "OpenFile", "a(sst)", true)
            .await
            .is_ok());
        assert!(empty(&handle.service, "MainPID", "as", false)
            .await
            .is_err());
        let expected: OwnedObjectPath = "/org/freedesktop/systemd1/job/3".try_into().unwrap();
        for outcome in ["failed", "done"] {
            let events = handle.manager.receive_signal("JobRemoved").await.unwrap();
            for (id, path, unit, result) in [
                (
                    2,
                    "/org/freedesktop/systemd1/job/2",
                    "other.service",
                    "done",
                ),
                (3, expected.as_str(), "test.service", outcome),
            ] {
                let path: OwnedObjectPath = path.try_into().unwrap();
                source
                    .emit_signal(
                        None::<&str>,
                        "/org/freedesktop/systemd1",
                        MANAGER,
                        "JobRemoved",
                        &(id as u32, path, unit, result),
                    )
                    .await
                    .unwrap();
            }
            assert_eq!(
                bounded(handle.completed(events, &expected)).await.is_ok(),
                outcome == "done"
            );
        }
        daemon.kill().await.unwrap();
    }

    #[test]
    fn system_root_and_job_and_invocation_identities_are_exact() {
        let dir = tempfile::tempdir().unwrap();
        let different = dir.path().join("different");
        fs::create_dir(&different).unwrap();
        assert!(verify_root(dir.path(), dir.path()).is_ok());
        assert!(verify_root(dir.path(), &different).is_err());
        assert!(verify_root(dir.path(), &dir.path().join("missing")).is_err());
        assert_eq!(invocation_id(&[]).unwrap(), None);
        assert_eq!(invocation_id(&[0; 16]).unwrap(), None);
        assert_eq!(invocation_id(&[7; 16]).unwrap(), Some([7; 16]));
        assert!(invocation_id(&[1; 15]).is_err());
        assert_eq!(
            job_number(&"/org/freedesktop/systemd1/job/42".try_into().unwrap()).unwrap(),
            42
        );
        for p in [
            "/org/freedesktop/systemd1/job/0",
            "/org/freedesktop/systemd1/job/042",
            "/elsewhere/job/42",
        ] {
            assert!(job_number(&p.try_into().unwrap()).is_err());
        }
    }
}
