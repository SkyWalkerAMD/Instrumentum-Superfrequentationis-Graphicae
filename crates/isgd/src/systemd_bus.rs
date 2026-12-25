//! Authenticate the host system D-Bus peer and pin systemd proxies to PID 1's unique name.
use std::io;
use std::path::Path;
use tokio::net::UnixStream;
use zbus::names::OwnedUniqueName;
use zbus::proxy::{Builder, CacheProperties};
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

pub(crate) const SYSTEMD: &str = "org.freedesktop.systemd1";
pub(crate) const MANAGER: &str = "org.freedesktop.systemd1.Manager";
pub(crate) const UNIT: &str = "org.freedesktop.systemd1.Unit";
pub(crate) const SERVICE: &str = "org.freedesktop.systemd1.Service";
pub(crate) const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
pub(crate) const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEM_BUS_SOCKET: &str = "/run/dbus/system_bus_socket";

fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

pub(crate) async fn proxy(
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

pub(crate) async fn connect_systemd() -> io::Result<(Connection, OwnedUniqueName, Proxy<'static>)> {
    connect_systemd_at(Path::new(SYSTEM_BUS_SOCKET), 1, 1, 0).await
}

pub(crate) async fn connect_systemd_at(
    socket_path: &Path,
    expected_bus_pid: i32,
    expected_owner_pid: u32,
    expected_owner_uid: u32,
) -> io::Result<(Connection, OwnedUniqueName, Proxy<'static>)> {
    let socket = UnixStream::connect(socket_path).await?;
    // All supported systems use PID 1's socket-activated system bus.
    // Authenticate this descriptor before trusting the broker's replies.
    let peer = socket.peer_cred()?;
    if peer.pid() != Some(expected_bus_pid) || peer.uid() != expected_owner_uid {
        return Err(denied(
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
    if (pid, uid) != (expected_owner_pid, expected_owner_uid) {
        return Err(denied("systemd bus owner is not system PID 1"));
    }
    let manager = proxy(
        &conn,
        &owner,
        MANAGER_PATH.try_into().map_err(io::Error::other)?,
        MANAGER,
    )
    .await
    .map_err(io::Error::other)?;
    Ok((conn, owner, manager))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    struct ManagerFixture(u32);

    #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
    impl ManagerFixture {
        #[zbus(name = "Tag")]
        fn tag(&self) -> u32 {
            self.0
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connect_systemd_at_authenticates_bus_peer_owner_and_pins_unique_name() {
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
        timeout(Duration::from_secs(4), async {
            while !socket.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let daemon_pid = daemon.id().unwrap() as i32;
        let my_pid = std::process::id();
        let my_uid = nix::unistd::geteuid().as_raw();

        let legit = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .serve_at(MANAGER_PATH, ManagerFixture(1))
            .unwrap()
            .build()
            .await
            .unwrap();
        legit.request_name(SYSTEMD).await.unwrap();

        let wrong_bus_pid = connect_systemd_at(&socket, daemon_pid.wrapping_add(1), my_pid, my_uid)
            .await
            .unwrap_err();
        assert_eq!(wrong_bus_pid.kind(), io::ErrorKind::PermissionDenied);

        let wrong_owner_pid =
            connect_systemd_at(&socket, daemon_pid, my_pid.wrapping_add(1), my_uid)
                .await
                .unwrap_err();
        assert_eq!(wrong_owner_pid.kind(), io::ErrorKind::PermissionDenied);

        let wrong_uid = connect_systemd_at(&socket, daemon_pid, my_pid, my_uid.wrapping_add(1))
            .await
            .unwrap_err();
        assert_eq!(wrong_uid.kind(), io::ErrorKind::PermissionDenied);

        let (conn, owner, manager) = connect_systemd_at(&socket, daemon_pid, my_pid, my_uid)
            .await
            .unwrap();
        assert_eq!(owner.as_str(), legit.unique_name().unwrap().as_str());
        assert_eq!(manager.call::<_, _, u32>("Tag", &()).await.unwrap(), 1);

        let impostor = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .serve_at(MANAGER_PATH, ManagerFixture(2))
            .unwrap()
            .build()
            .await
            .unwrap();
        impostor.request_name(SYSTEMD).await.unwrap();

        let broker = zbus::fdo::DBusProxy::new(&conn).await.unwrap();
        let current_owner = broker
            .get_name_owner(SYSTEMD.try_into().unwrap())
            .await
            .unwrap();
        assert_eq!(
            current_owner.as_str(),
            impostor.unique_name().unwrap().as_str()
        );
        assert_ne!(current_owner.as_str(), owner.as_str());

        // The pinned proxy continues routing strictly to the original unique name.
        assert_eq!(manager.call::<_, _, u32>("Tag", &()).await.unwrap(), 1);

        legit.close().await.unwrap();
        timeout(Duration::from_secs(4), async {
            while broker.name_has_owner((&owner).into()).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(manager.call::<_, _, u32>("Tag", &()).await.is_err());

        daemon.kill().await.unwrap();
    }
}
