use super::{Notice, QueuedNotice};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, time::timeout};
use zbus::{
    address::Transport,
    proxy::{CacheProperties, MethodFlags},
    zvariant::Value,
    Address, Proxy,
};

#[cfg(test)]
mod tests;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const CALL_BUDGET: Duration = Duration::from_millis(750);
const RETRY_DELAY: Duration = Duration::from_secs(10);

pub(super) fn start() -> Option<mpsc::Sender<QueuedNotice>> {
    let (sender, receiver) = mpsc::channel(8);
    std::thread::Builder::new()
        .name("isg-notifications".into())
        .spawn(move || {
            if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                runtime.block_on(run(receiver));
            }
        })
        .ok()?;
    Some(sender)
}

async fn run(mut receiver: mpsc::Receiver<QueuedNotice>) {
    let mut proxy = None;
    let mut retry_at = Instant::now();
    while let Some((queued, mut notice)) = receiver.recv().await {
        if Instant::now() < retry_at {
            continue;
        }
        // A watchdog warning can expire while another call is in flight.
        if notice.timeout_ms > 0 {
            let delay_ms = i32::try_from(queued.elapsed().as_millis()).unwrap_or(i32::MAX);
            if delay_ms >= notice.timeout_ms {
                continue;
            }
            notice.timeout_ms -= delay_ms;
        }
        let attempt = async {
            let active = match &mut proxy {
                Some(active) => active,
                None => proxy.insert(connect(Address::session()?).await?),
            };
            send(active, &notice).await
        };
        if !matches!(timeout(CALL_BUDGET, attempt).await, Ok(Ok(()))) {
            proxy = None;
            retry_at = Instant::now() + RETRY_DELAY;
        }
    }
}

async fn connect(address: Address) -> zbus::Result<Proxy<'static>> {
    // Desktop notifications use the local session socket. Other transports can launch helpers.
    if !matches!(address.transport(), Transport::Unix(_)) {
        return Err(zbus::Error::Unsupported);
    }
    let bus = zbus::connection::Builder::address(address)?.build().await?;
    zbus::proxy::Builder::<Proxy>::new(&bus)
        .destination(SERVICE)?
        .path(PATH)?
        .interface(SERVICE)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

async fn send(proxy: &Proxy<'_>, notice: &Notice) -> zbus::Result<()> {
    let hints = HashMap::from([("urgency", Value::U8(notice.urgency))]);
    let actions: &[&str] = &[];
    let _: Option<u32> = proxy
        .call_with_flags(
            "Notify",
            MethodFlags::NoAutoStart.into(),
            &(
                "ISG GPU Control",
                0u32,
                "isg-gui",
                notice.summary,
                notice.body.as_str(),
                actions,
                hints,
                notice.timeout_ms,
            ),
        )
        .await?;
    Ok(())
}
