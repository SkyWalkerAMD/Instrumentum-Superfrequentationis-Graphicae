use super::*;
use std::{io::ErrorKind, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
};
use zbus::{
    message::{Flags, Header},
    zvariant::OwnedValue,
};

struct Receiver(mpsc::Sender<bool>);

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Receiver {
    // The freedesktop Notify wire signature has eight positional arguments.
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
        #[zbus(header)] header: Header<'_>,
    ) -> u32 {
        let valid = app_name == "ISG GPU Control"
            && replaces_id == 0
            && app_icon == "isg-gui"
            && summary == "Test notice"
            && body == "In-process fixture"
            && actions.is_empty()
            && hints.get("urgency").and_then(|v| u8::try_from(v).ok()) == Some(2)
            && expire_timeout == 1000
            && header.primary().flags().contains(Flags::NoAutoStart);
        let _ = self.0.try_send(valid);
        1
    }
}

#[tokio::test]
async fn private_session_bus_receives_notify_and_returns_promptly_without_a_service() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
        .arg(format!("--address=unix:tmpdir={}", dir.path().display()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut daemon = match daemon {
        Ok(daemon) => daemon,
        // Minimal headless builders can still run all dispatch and missing-socket tests.
        Err(error) if error.kind() == ErrorKind::NotFound => return,
        Err(error) => panic!("starting private test bus: {error}"),
    };
    let mut printed = String::new();
    timeout(
        Duration::from_secs(5),
        BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut printed),
    )
    .await
    .unwrap()
    .unwrap();
    let address: Address = printed.trim().parse().unwrap();
    let client = connect(address.clone()).await.unwrap();
    let notice = Notice {
        summary: "Test notice",
        body: "In-process fixture".into(),
        urgency: 2,
        timeout_ms: 1000,
    };
    assert!(timeout(CALL_BUDGET, send(&client, &notice))
        .await
        .unwrap()
        .is_err());
    let (tx, mut rx) = mpsc::channel(1);
    let service = zbus::connection::Builder::address(address)
        .unwrap()
        .serve_at(PATH, Receiver(tx))
        .unwrap()
        .name(SERVICE)
        .unwrap()
        .build()
        .await
        .unwrap();
    timeout(CALL_BUDGET, send(&client, &notice))
        .await
        .unwrap()
        .unwrap();
    assert!(rx.try_recv().unwrap());
    drop(service);
    drop(client);
    daemon.kill().await.unwrap();
}

#[tokio::test]
async fn missing_session_socket_and_nonlocal_transport_do_not_launch_a_helper() {
    let dir = tempfile::tempdir().unwrap();
    let address = format!("unix:path={}", dir.path().join("absent").display())
        .parse()
        .unwrap();
    assert!(timeout(CALL_BUDGET, connect(address))
        .await
        .unwrap()
        .is_err());
    let other = "tcp:host=127.0.0.1,port=1".parse().unwrap();
    assert!(matches!(
        connect(other).await,
        Err(zbus::Error::Unsupported)
    ));
}
