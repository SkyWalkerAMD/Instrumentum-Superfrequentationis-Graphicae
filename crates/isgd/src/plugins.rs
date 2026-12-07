use crate::ipc::{Control, Publication, State, Work};
use crate::os;
use isg_protocol::{parse_json, DisplayLine, StreamKey};
use isg_telemetry_bus::{run_plugin_endpoint_with_display_gid, PluginBinding};
mod identity;
mod unit;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs, io,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    process::Command,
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
    #[serde(default)]
    display: Vec<DisplayItem>,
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

async fn system(program: &str, args: &[String]) -> io::Result<String> {
    let mut c = Command::new(program);
    c.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .kill_on_drop(true);
    let output = timeout(Duration::from_secs(4), c.output())
        .await
        .map_err(|_| io::Error::other("systemd command timed out"))??;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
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

async fn properties(unit: &str) -> io::Result<std::collections::BTreeMap<String, String>> {
    const KEYS: &str = concat!(
        "Id,FragmentPath,DropInPaths,LoadState,ActiveState,MainPID,InvocationID,NeedDaemonReload,",
        "User,Group,DynamicUser,Type,NoNewPrivileges,PrivateDevices,PrivateNetwork,ProtectSystem,",
        "ProtectHome,CapabilityBoundingSet,AmbientCapabilities,TasksMax,",
        "MemoryMax,CPUQuotaPerSecUSec,ExecCondition,ExecStartPre,ExecStartPost,ExecReload,ExecReloadPost,",
        "ExecStop,ExecStopPre,ExecStopPost,RootImage,MountImages,ExtensionImages,ExtensionDirectories,",
        "ReadWritePaths,RuntimeDirectory,StateDirectory,CacheDirectory,LogsDirectory,ConfigurationDirectory,",
        "PAMName,TriggeredBy,OpenFile,ExtraFileDescriptorNames,FileDescriptorStoreMax,",
        "StandardInput,StandardOutput,StandardError"
    );
    let data = system(
        "/usr/bin/systemctl",
        &[
            "show".into(),
            "--all".into(),
            format!("--property={KEYS}"),
            unit.into(),
        ],
    )
    .await?;
    Ok(data
        .lines()
        .filter_map(|line| {
            line.split_once('=')
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
        })
        .collect())
}

async fn validate_unit(
    unit: &str,
    m: &Manifest,
    socket: &Path,
    props: &std::collections::BTreeMap<String, String>,
) -> io::Result<()> {
    let get = |k: &str| props.get(k).map(String::as_str).unwrap_or("");
    if get("Id") != unit
        || get("LoadState") != "loaded"
        || get("FragmentPath").is_empty()
        || get("NeedDaemonReload") != "no"
    {
        return Err(io::Error::other(
            "administrator-installed provider unit unavailable",
        ));
    }
    let mut files = Vec::new();
    for f in std::iter::once(get("FragmentPath")).chain(get("DropInPaths").split_ascii_whitespace())
    {
        let p = trusted_file(Path::new(f))?;
        if ![
            "/etc/systemd/system",
            "/usr/lib/systemd/system",
            "/lib/systemd/system",
        ]
        .iter()
        .any(|base| p.starts_with(base))
        {
            return Err(io::Error::other(
                "provider unit is not installed in a system unit directory",
            ));
        }
        files.push(p);
    }
    if get("DynamicUser") != "no"
        || !matches!(get("Type"), "exec" | "simple")
        || !["NoNewPrivileges", "PrivateDevices", "PrivateNetwork"]
            .iter()
            .all(|k| get(k) == "yes")
        || get("ProtectSystem") != "strict"
        || !matches!(get("ProtectHome"), "yes" | "tmpfs")
        || !props.contains_key("CapabilityBoundingSet")
        || !matches!(get("CapabilityBoundingSet"), "" | "0")
        || !props.contains_key("AmbientCapabilities")
        || !matches!(get("AmbientCapabilities"), "" | "0")
        || get("TasksMax") != "1"
        || get("MemoryMax")
            .parse::<u64>()
            .ok()
            .is_none_or(|n| n == 0 || n == u64::MAX)
        || matches!(get("CPUQuotaPerSecUSec"), "" | "infinity" | "0")
        || get("FileDescriptorStoreMax") != "0"
        || get("StandardInput") != "null"
        || !["StandardOutput", "StandardError"]
            .iter()
            .all(|k| matches!(get(k), "null" | "journal" | "inherit"))
    {
        return Err(io::Error::other("provider unit lacks the required filesystem, device, identity or resource restrictions"));
    }
    for key in [
        "ExecCondition",
        "ExecStartPre",
        "ExecStartPost",
        "ExecReload",
        "ExecReloadPost",
        "ExecStop",
        "ExecStopPre",
        "ExecStopPost",
        "RootImage",
        "MountImages",
        "ExtensionImages",
        "ExtensionDirectories",
        "ReadWritePaths",
        "RuntimeDirectory",
        "StateDirectory",
        "CacheDirectory",
        "LogsDirectory",
        "ConfigurationDirectory",
        "PAMName",
        "TriggeredBy",
        "OpenFile",
        "ExtraFileDescriptorNames",
    ] {
        if !get(key).is_empty() {
            return Err(io::Error::other(format!(
                "provider unit has an unapproved {key} setting"
            )));
        }
    }
    let view = timeout(Duration::from_secs(4), unit::View::read(unit))
        .await
        .map_err(io::Error::other)??;
    identity::validate(
        m.binding.uid,
        m.gid,
        get("User"),
        get("Group"),
        &view.groups,
    )?;
    view.validate(&m.executable, socket)?;
    if view.legacy_command {
        unit::legacy_start(&files, &view.executable)?;
    }
    Ok(())
}

async fn launch(unit: &str, m: &Manifest, socket: &Path) -> io::Result<(u32, String)> {
    let prior = properties(unit).await?;
    validate_unit(unit, m, socket, &prior).await?;
    if prior
        .get("ActiveState")
        .is_none_or(|s| s != "inactive" && s != "failed")
    {
        return Err(io::Error::other("provider unit is already in use"));
    }
    system("/usr/bin/systemctl", &["start".into(), unit.into()]).await?;
    let running = properties(unit).await?;
    let pid = running
        .get("MainPID")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|p| *p > 0);
    let invocation = running
        .get("InvocationID")
        .filter(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()));
    let verified = validate_unit(unit, m, socket, &running)
        .await
        .and_then(|_| {
            let pid = pid.ok_or_else(|| io::Error::other("provider has no main PID"))?;
            let invocation = invocation
                .ok_or_else(|| io::Error::other("provider has no invocation identity"))?;
            Ok((pid, invocation.clone()))
        });
    if verified.is_err() {
        if let Some(id) = invocation {
            stop_invocation(unit, id).await;
        }
    }
    verified
}

async fn stop_invocation(unit: &str, id: &str) {
    if properties(unit)
        .await
        .is_ok_and(|p| p.get("InvocationID").is_some_and(|v| v == id))
    {
        let _ = system("/usr/bin/systemctl", &["stop".into(), unit.into()]).await;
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
    let (pid, invocation) = launch(&unit, m, &sock_path).await?;
    let result=async {
        let (events,mut input)=mpsc::channel(16);
        let (stop_signal,stop)=watch::channel(false);
        let (display,lines)=watch::channel(Vec::new());
        let mut endpoint=Box::pin(run_plugin_endpoint_with_display_gid(listener,m.binding.clone(),pid,m.gid,epoch,events,stop,lines));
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
    stop_invocation(&unit, &invocation).await;
    result
}

pub(crate) fn supervise(
    specs: Vec<Manifest>,
    root: PathBuf,
    tx: Control,
    state: State,
    publications: watch::Receiver<Option<Arc<Publication>>>,
) -> (watch::Sender<bool>, Vec<JoinHandle<()>>) {
    let (stop, shutdown) = watch::channel(false);
    let mut jobs = Vec::new();
    for m in specs {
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
}
