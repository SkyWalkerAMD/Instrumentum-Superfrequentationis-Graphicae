#[cfg(target_os = "linux")]
mod commands;
#[cfg(target_os = "linux")]
mod delta;
#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
mod drm_display04;
#[cfg(target_os = "linux")]
mod gpu04;
#[cfg(target_os = "linux")]
mod gpu_nv04;
#[cfg(target_os = "linux")]
mod ipc;
#[cfg(target_os = "linux")]
mod lifecycle;
#[cfg(target_os = "linux")]
mod logind;
#[cfg(target_os = "linux")]
mod os;
#[cfg(target_os = "linux")]
mod plugins;
#[cfg(target_os = "linux")]
mod recording;
#[cfg(target_os = "linux")]
mod scanner;
#[cfg(target_os = "linux")]
mod scenario;
#[cfg(target_os = "linux")]
mod service;
#[cfg(target_os = "linux")]
mod sim_amd04;
#[cfg(target_os = "linux")]
mod stress04;
#[cfg(target_os = "linux")]
mod stress_physical04;
#[cfg(target_os = "linux")]
mod stress_transport04;
#[cfg(target_os = "linux")]
mod systemd_bus;
#[cfg(all(test, target_os = "linux"))]
mod tests;
#[cfg(target_os = "linux")]
mod trials;

use clap::Parser;
use isg_protocol::{PciBdf, DEFAULT_SIM_SOCKET, DEFAULT_STATE};
use std::path::PathBuf;

#[derive(Clone, Debug, Parser)]
#[command(version, about = "Physical GPU control and telemetry service")]
pub(crate) struct Options {
    /// Public RPC socket. Defaults to isgd.sock in the runtime directory.
    #[arg(long)]
    socket: Option<PathBuf>,
    #[arg(long, default_value = "/run/isg")]
    runtime_dir: PathBuf,
    #[arg(long,default_value=DEFAULT_STATE)]
    state_dir: PathBuf,
    /// Use an independent virtual device service.
    #[arg(long)]
    sim: bool,
    #[arg(long,default_value=DEFAULT_SIM_SOCKET)]
    sim_socket: PathBuf,
    /// Maximum age of a cached current V/F table in milliseconds.
    #[arg(long, default_value_t = 2000)]
    vf_cache_ms: u64,
    /// Reconcile persisted fan, unconfirmed trial and clock-cap ownership, then exit.
    #[arg(long)]
    recover_fans: bool,
    /// Abort a trial on a fresh core temperature at or above this threshold.
    /// Defaults to the fresh NVML slowdown temperature, or 88 degrees C in simulation.
    #[arg(long)]
    trial_temperature_c: Option<f64>,
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "13,31,43,48,63,64,79,109,119,120"
    )]
    abort_xid: Vec<u32>,
    /// Real card exclusively managed by ISG, eligible for explicitly selected ACK-only clocks.
    #[arg(long, value_name = "BDF")]
    exclusive_device: Vec<PciBdf>,
    /// Administrator-owned JSON manifest for a dedicated systemd-managed local provider.
    #[arg(long, value_name = "PATH")]
    plugin_manifest: Vec<PathBuf>,
}

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "isgd=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    match run(Options::parse()).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("isgd: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
async fn run(opts: Options) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use ipc::Work;
    use isg_config::ConfigStore;
    use std::{io, sync::Arc};
    use tokio::{
        signal::unix::{signal, SignalKind},
        sync::{mpsc, oneshot, watch, Semaphore},
    };
    if opts
        .trial_temperature_c
        .is_some_and(|t| !t.is_finite() || !(-40.0..=150.0).contains(&t))
    {
        return Err("invalid trial temperature threshold".into());
    }
    let socket = opts
        .socket
        .clone()
        .unwrap_or_else(|| opts.runtime_dir.join("isgd.sock"));
    let _socket_lease = os::socket_lease(&socket)?;
    let store = ConfigStore::open(&opts.state_dir)?;
    let _controller = store.acquire_controller()?;
    if opts.recover_fans {
        if store.trials()?.is_empty()
            && store.owned_fans()?.is_empty()
            && store.optional_caps()?.is_empty()
            && scanner::journal::read(&opts.state_dir)?.is_empty()
        {
            return Ok(());
        }
        let mut service = service::Service::new(opts, store)?;
        if let Err(e) = service.connect() {
            tracing::warn!(error=%e,"recovery backend");
        }
        let done = service.cleanup()?;
        if !done {
            return Err("device ownership remains pending; inspect service diagnostics and persistent records".into());
        }
        return Ok(());
    }
    let manifests = plugins::read_all(&opts.plugin_manifest)?;
    let plugin_root = socket.parent().unwrap_or(&opts.runtime_dir).to_path_buf();
    let manifest_paths = opts.plugin_manifest.clone();
    let (listener, _socket_guard) = os::SocketPath::bind(&socket, 0o666)?;
    let mut service = service::Service::new(opts, store)?;
    let registry = plugins::Registry::new(&manifests);
    service.plugins = registry.clone();
    let scan_activity = service.scan_activity.subscribe();
    let gate = service.suspend_gate.clone();
    let (control, rx) = mpsc::channel(40);
    let (frames, publications) = watch::channel(None);
    let (state, transitions) = watch::channel((service.bus.epoch(), false));
    let (ready, initialized) = oneshot::channel();
    let worker = std::thread::Builder::new()
        .name("isg-gpu-coordinator".into())
        .spawn(move || ipc::worker(service, rx, frames, state, ready))?;
    initialized.await?;
    let mut gid = os::admin_gid()?;
    let slots = Arc::new(Semaphore::new(32));
    let mut clients = tokio::task::JoinSet::new();
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut hup = signal(SignalKind::hangup())?;
    let poll = tokio::spawn(ipc::polling(control.clone()));
    let scan_poll = tokio::spawn(ipc::scan_polling(control.clone(), scan_activity));
    let dbus = tokio::spawn(logind::run(control.clone(), gate.clone()));
    let mut providers = plugins::supervise(
        manifests,
        registry,
        plugin_root.clone(),
        control.clone(),
        transitions.clone(),
        publications.clone(),
    );
    tracing::info!(socket=%socket.display(),"controller ready");
    loop {
        tokio::select! {
            biased;
            _=term.recv()=>break,
            _=int.recv()=>break,
            _=hup.recv()=>{
                match plugins::read_all(&manifest_paths).and_then(|m|os::admin_gid().map(|g|(m,g)).map_err(io::Error::other)) {
                    Ok((m,g))=>{
                        clients.abort_all();
                        while clients.join_next().await.is_some() {}
                        let(a,b)=oneshot::channel();
                        let registry = plugins::Registry::new(&m);
                        if control.send(Work::Reload(registry.clone(),a)).await.is_err(){break;}
                        match b.await?{
                            Ok(())=>{
                                plugins::stop(providers).await;
                                providers=plugins::supervise(m,registry,plugin_root.clone(),control.clone(),transitions.clone(),publications.clone());
                                gid=g;
                            }
                            Err(e)=>tracing::warn!(error=%e,"reload failed"),
                        }
                    }
                    Err(e)=>tracing::warn!(error=%e,"reload rejected"),
                }
            }
            Some(_)=clients.join_next(),if !clients.is_empty()=>(),
            connection=listener.accept()=>{
                let (stream,_)=connection?;
                let Ok(permit)=slots.clone().try_acquire_owned() else {drop(stream);continue;};
                let (tx,snapshot)=(control.clone(),publications.clone());
                clients.spawn(async move {let _permit=permit;let _=ipc::connection(stream,gid,tx,snapshot).await;});
            }
        }
    }
    drop(listener);
    gate.store(true, std::sync::atomic::Ordering::Release);
    clients.abort_all();
    poll.abort();
    scan_poll.abort();
    dbus.abort();
    let (a, b) = oneshot::channel();
    control
        .send(Work::Shutdown(a))
        .await
        .map_err(io::Error::other)?;
    let result = b.await?;
    plugins::stop(providers).await;
    worker
        .join()
        .map_err(|_| io::Error::other("GPU worker panicked"))?;
    if !result? {
        return Err("unresolved device ownership retained for independent recovery".into());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("isgd requires Linux Unix sockets, peer credentials and CLOCK_BOOTTIME");
    std::process::exit(1);
}
