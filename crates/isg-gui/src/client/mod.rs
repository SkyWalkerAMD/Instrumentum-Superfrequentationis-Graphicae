mod transport;

use crate::state::{Queued, Store};
use isg_protocol::{RpcError, WhoAmI};
use serde_json::Value;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

const COMMANDS: usize = 8;
const EVENTS: usize = 16;

enum Event {
    Online(u64, Result<WhoAmI, String>),
    Offline(u64, String),
    Reply(Box<Queued>, Result<Value, RpcError>, Instant),
}

struct Events {
    sender: mpsc::Sender<Event>,
    context: egui::Context,
}

impl Events {
    async fn send(&self, event: Event) -> std::io::Result<()> {
        self.sender
            .send(event)
            .await
            .map_err(std::io::Error::other)?;
        self.context.request_repaint();
        Ok(())
    }
}

pub struct Client {
    socket: PathBuf,
    commands: mpsc::Sender<Queued>,
    events: mpsc::Receiver<Event>,
    context: egui::Context,
    _shutdown: oneshot::Sender<()>,
    startup_error: Option<String>,
}

impl Client {
    pub fn new(socket: PathBuf, context: egui::Context) -> Self {
        let (commands, input) = mpsc::channel(COMMANDS);
        let (sender, events) = mpsc::channel(EVENTS);
        let (shutdown, stopped) = oneshot::channel();
        let background = Events {
            sender,
            context: context.clone(),
        };
        let path = socket.clone();
        let thread = std::thread::Builder::new()
            .name("isg-desktop-ipc".into())
            .spawn(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(async {
                        tokio::select! {
                            _ = stopped => {},
                            _ = transport::run(&path, input, &background) => {},
                        }
                    }),
                    Err(e) => {
                        let _ = background
                            .sender
                            .blocking_send(Event::Offline(0, format!("Starting IPC runtime: {e}")));
                        background.context.request_repaint();
                    }
                }
            });
        Self {
            socket,
            commands,
            events,
            context,
            _shutdown: shutdown,
            startup_error: thread.err().map(|e| format!("Starting IPC worker: {e}")),
        }
    }

    /// The UI only takes ready events and fills available queue slots. No socket I/O or joins.
    pub fn pump(&mut self, store: &mut Store) {
        if let Some(message) = self.startup_error.take() {
            store.offline(0, message);
        }
        for _ in 0..EVENTS {
            match self.events.try_recv() {
                Ok(Event::Online(epoch, peer)) => store.online(epoch, peer),
                Ok(Event::Offline(epoch, reason)) => store.offline(epoch, reason),
                Ok(Event::Reply(work, result, at)) => store.complete(*work, result, at),
                Err(mpsc::error::TryRecvError::Disconnected) if store.connected => {
                    store.offline(store.connection_epoch(), "IPC worker stopped.".into());
                    break;
                }
                Err(_) => break,
            }
        }
        if !store.connected && store.notice.is_empty() {
            store.notice = format!("Waiting for {}", self.socket.display());
        }
        while let Ok(slot) = self.commands.try_reserve() {
            let Some(work) = store.next_call(Instant::now()) else {
                break;
            };
            slot.send(work);
        }
        if store.connected {
            self.context
                .request_repaint_after(Duration::from_millis(200));
        }
    }
}
