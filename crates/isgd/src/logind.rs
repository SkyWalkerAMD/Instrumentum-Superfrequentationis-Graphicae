use crate::ipc::{Control, Work};
use futures_util::StreamExt;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;
use zbus::{zvariant::OwnedFd, Connection, Proxy};

async fn inhibitor(proxy: &Proxy<'_>) -> Option<OwnedFd> {
    let call = proxy.call(
        "Inhibit",
        &(
            "sleep",
            "isgd",
            "Return GPU tuning trials and owned fans",
            "delay",
        ),
    );
    match timeout(Duration::from_secs(1), call).await {
        Ok(Ok(fd)) => Some(fd),
        _ => None,
    }
}

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

async fn subscribe(
    tx: &Control,
    gate: &AtomicBool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let bus = if let Some(address) = std::env::var_os("DBUS_SYSTEM_BUS_ADDRESS") {
        zbus::connection::Builder::address(address.to_str().ok_or("invalid system bus address")?)?
            .build()
            .await?
    } else {
        Connection::system().await?
    };
    subscribe_on(bus, tx, gate).await
}

pub(crate) async fn subscribe_on(
    bus: Connection,
    tx: &Control,
    gate: &AtomicBool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let proxy = Proxy::new(
        &bus,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let mut signals = proxy.receive_signal("PrepareForSleep").await?;
    let mut hold = inhibitor(&proxy).await;
    if let Ok(Ok(preparing)) = timeout(
        Duration::from_secs(1),
        proxy.get_property::<bool>("PreparingForSleep"),
    )
    .await
    {
        let (a, b) = oneshot::channel();
        if preparing {
            gate.store(true, Ordering::Release);
        }
        tx.send(Work::Sleep(preparing, a)).await?;
        let _ = timeout(Duration::from_secs(3), b).await;
        if preparing {
            hold.take();
        }
    }
    tracing::info!("listening to logind PrepareForSleep");
    while let Some(signal) = signals.next().await {
        let (preparing,) = signal.body().deserialize::<(bool,)>()?;
        if preparing {
            gate.store(true, Ordering::Release);
        }
        let (a, b) = oneshot::channel();
        tx.send(Work::Sleep(preparing, a)).await?;
        match timeout(Duration::from_secs(3), b).await {
            Ok(Ok(Err(e))) => tracing::warn!(error=%e,"sleep transition"),
            Err(_) => tracing::warn!("sleep cleanup exceeded inhibitor deadline; journal retained"),
            _ => (),
        }
        if preparing {
            hold.take();
        } else if hold.is_none() {
            hold = inhibitor(&proxy).await;
        }
    }
    Ok(())
}

pub(crate) async fn run(tx: Control, gate: Arc<AtomicBool>) {
    let mut backoff = 1;
    while !tx.is_closed() {
        if let Err(e) = subscribe(&tx, &gate).await {
            tracing::warn!(error=%e,"logind subscription");
        }
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(30);
    }
}
