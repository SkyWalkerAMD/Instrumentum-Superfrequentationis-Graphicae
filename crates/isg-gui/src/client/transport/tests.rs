use super::*;
use crate::state::{Route, RpcCall};
use std::sync::{atomic::AtomicBool, Arc};
use tokio::io::DuplexStream;

const GPU: &str = "0000:01:00.0";

fn work(epoch: u64, key: &str, method: &str, params: Value) -> Queued {
    Queued {
        call: RpcCall {
            key: key.into(),
            method: method.into(),
            params,
            write: false,
        },
        route: Route::View,
        connection: epoch,
        selection: 4,
        device: Some(DraftKey {
            bdf: GPU.parse().unwrap(),
            uuid: "GPU-A".into(),
            generation: 1,
        }),
        cancelled: Arc::new(AtomicBool::new(false)),
        readonly: false,
        queued_at: Instant::now(),
    }
}

fn role(admin: bool, sim: bool) -> WhoAmI {
    WhoAmI {
        can_write: admin,
        effective_role: if admin {
            EffectiveRole::Administrator
        } else {
            EffectiveRole::Monitor
        },
        sim_mode: sim,
    }
}

fn identity(generation: u64) -> Value {
    json!({"bdf":GPU,"uuid":"GPU-A","generation":generation,"name":"Test adapter"})
}

fn caps(generation: u64) -> Value {
    json!({"mode":"sim","devices":[{
        "identity":identity(generation),"driver":"test","offsets":[],"power":null,"locked_clocks":null,
        "fans":[],"temperature_limit_c":null,"locked_clock_step_mhz":null,"locked_clock_readback":false,"capabilities":{}
    }]})
}

fn events() -> (Events, mpsc::Receiver<Event>) {
    let (sender, receiver) = mpsc::channel(16);
    (
        Events {
            sender,
            context: egui::Context::default(),
        },
        receiver,
    )
}

async fn no_scenario() -> io::Result<DuplexStream> {
    panic!("Unexpected scenario connection")
}

async fn request<S: AsyncRead + Unpin>(peer: &mut S) -> Request {
    serde_json::from_slice(&read_frame(peer).await.unwrap().expect("request frame")).unwrap()
}

async fn answer<S: AsyncRead + AsyncWrite + Unpin>(peer: &mut S, method: &str, value: Value) {
    let request = request(peer).await;
    assert_eq!(request.method, method);
    write_frame(peer, &Response::ok(request.id, value))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_false_write_hint_never_authorizes_a_mutation_on_a_monitor_socket() {
    let (socket, mut peer) = tokio::io::duplex(8192);
    let (tx, mut rx) = mpsc::channel(8);
    let (out, mut received) = events();
    tx.try_send(work(
        1,
        "hidden-write",
        "fan",
        json!({"op":"auto","device":GPU,"index":0}),
    ))
    .unwrap();
    tx.try_send(work(1, "read", "fan", json!({"op":"status","device":GPU})))
        .unwrap();
    drop(tx);
    let result = async {
        let (transport, _) = tokio::join!(session(socket, 1, &mut rx, &out, no_scenario), async {
            answer(&mut peer, "whoami", json!(role(false, true))).await;
            let read = request(&mut peer).await;
            assert_eq!(read.method, "fan");
            assert_eq!(read.params["op"], "status");
            write_frame(&mut peer, &Response::ok(read.id, json!({"device":GPU})))
                .await
                .unwrap();
        });
        transport.unwrap();
    };
    timeout(Duration::from_secs(2), result).await.unwrap();
    assert!(matches!(received.try_recv(), Ok(Event::Online(1, Ok(id))) if !id.can_write));
    assert!(
        matches!(received.try_recv(), Ok(Event::Reply(work, Err(error), _)) if work.call.key == "hidden-write" && error.code == -32003)
    );
    assert!(
        matches!(received.try_recv(), Ok(Event::Reply(work, Ok(_), _)) if work.call.key == "read")
    );
}

#[tokio::test]
async fn write_requires_current_generation_and_selection_after_the_preflight_reply() {
    for cancel in [false, true] {
        let (socket, mut peer) = tokio::io::duplex(8192);
        let change = work(1, "change", "reset", json!({"device":GPU}));
        let ticket = change.cancelled.clone();
        let operation = async move {
            let mut wire = Wire {
                stream: socket,
                next_id: 1,
            };
            wire.dispatch(&change, Some(&role(true, true)))
                .await
                .unwrap()
        };
        let server = async move {
            let check = request(&mut peer).await;
            assert_eq!(check.method, "probe-caps");
            assert_eq!(check.params["device"], GPU);
            ticket.store(cancel, Ordering::Release);
            write_frame(
                &mut peer,
                &Response::ok(check.id, caps(if cancel { 1 } else { 2 })),
            )
            .await
            .unwrap();
            assert!(
                read_frame(&mut peer).await.unwrap().is_none(),
                "unexpected mutation"
            );
        };
        let (reply, _) = timeout(Duration::from_secs(2), async {
            tokio::join!(operation, server)
        })
        .await
        .unwrap();
        assert_eq!(
            reply.unwrap_err().code,
            if cancel { -32011 } else { -32005 }
        );
    }
}

#[tokio::test]
async fn standalone_stress_checks_the_filtered_amd_binding_before_sending_the_write() {
    use crate::state::{GpuMethod, GpuResponse, Store};
    use isg_protocol::{GpuBinding, GpuVendor, StressPlan, StressStatus, StressWorkload};

    for (generation, change_selection) in [(9, false), (10, false), (9, true)] {
        let mut store = Store::new(false);
        store.online(1, Ok(role(true, true)));
        let binding = GpuBinding {
            bdf: GPU.parse().unwrap(),
            uuid: None,
            generation: 9,
            vendor: GpuVendor::Amd,
        };
        store.select_gpu(Some(&binding));
        let plan = StressPlan {
            binding: binding.clone(),
            workload: StressWorkload::Interconnect,
            expected_min_work: 100,
            timeout_ms: 5_000,
            seed: 7,
            require_sim: true,
        };
        let dispatch = store.request_gpu(GpuRequest::Start(plan.clone())).unwrap();
        let command = store.next_call(Instant::now()).unwrap();
        let cancelled = command.cancelled.clone();
        let (socket, mut peer) = tokio::io::duplex(8192);
        let client = async {
            let mut wire = Wire {
                stream: socket,
                next_id: 1,
            };
            wire.dispatch(&command, Some(&role(true, true)))
                .await
                .unwrap()
        };
        let daemon =
            async {
                let check = request(&mut peer).await;
                assert_eq!(check.method, "gpu.observations");
                assert_eq!(check.params, json!({"device": GPU, "require_sim": true}));
                let observed = GpuBinding {
                    generation,
                    ..binding
                };
                if change_selection {
                    cancelled.store(true, Ordering::Release);
                }
                write_frame(&mut peer, &Response::ok(check.id, json!({
                "simulated": true,
                "devices": [{"binding": observed, "provider": "sim.amd", "readings": []}]
            }))).await.unwrap();
                if generation != 9 || change_selection {
                    assert!(read_frame(&mut peer).await.unwrap().is_none());
                } else {
                    let start = request(&mut peer).await;
                    assert_eq!(start.method, "stress.start");
                    assert_eq!(start.params, json!(plan));
                    write_frame(
                        &mut peer,
                        &Response::ok(start.id, json!(StressStatus::new(u64::MAX, &plan, true))),
                    )
                    .await
                    .unwrap();
                }
            };
        let (reply, ()) = timeout(Duration::from_secs(3), async {
            tokio::join!(client, daemon)
        })
        .await
        .unwrap();
        assert_eq!(dispatch.attempted(), generation == 9 && !change_selection);
        if generation == 9 && !change_selection {
            store.complete(command, reply, Instant::now());
            assert!(
                matches!(store.take_gpu_reply(GpuMethod::Start), Some(Ok(GpuResponse::Stress(status))) if status.run_id == u64::MAX && status.binding.uuid.is_none())
            );
        } else {
            assert_eq!(
                reply.unwrap_err().code,
                if change_selection { -32011 } else { -32010 }
            );
        }
    }
}

#[tokio::test]
async fn expired_stress_in_the_session_queue_never_attempts_transmission() {
    use crate::state::Store;
    use isg_protocol::{GpuBinding, GpuVendor, StressPlan, StressWorkload};
    let mut store = Store::new(false);
    store.online(1, Ok(role(true, true)));
    let binding = GpuBinding {
        bdf: GPU.parse().unwrap(),
        uuid: None,
        generation: 9,
        vendor: GpuVendor::Amd,
    };
    store.select_gpu(Some(&binding));
    let dispatch = store
        .request_gpu(GpuRequest::Start(StressPlan {
            binding,
            workload: StressWorkload::Vram,
            expected_min_work: 100,
            timeout_ms: 1000,
            seed: 1,
            require_sim: true,
        }))
        .unwrap();
    let mut queued = store.next_call(Instant::now()).unwrap();
    queued.queued_at = Instant::now() - QUEUE_WAIT;
    let (tx, mut rx) = mpsc::channel(1);
    tx.try_send(queued).unwrap();
    drop(tx);
    let (out, mut received) = events();
    let (socket, mut peer) = tokio::io::duplex(8192);
    let (done, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(session(socket, 1, &mut rx, &out, no_scenario), async {
            answer(&mut peer, "whoami", json!(role(true, true))).await;
            assert!(read_frame(&mut peer).await.unwrap().is_none());
        })
    })
    .await
    .unwrap();
    done.unwrap();
    assert!(matches!(received.try_recv(), Ok(Event::Online(..))));
    assert!(matches!(received.try_recv(), Ok(Event::Reply(_, Err(e), _)) if e.code == -32011));
    assert!(!dispatch.attempted());
}

#[tokio::test]
async fn reconnect_never_replays_unanswered_or_waiting_writes_and_reauthenticates() {
    let (tx, mut rx) = mpsc::channel(8);
    let (out, mut received) = events();
    tx.try_send(work(1, "sent", "reset", json!({"device":GPU})))
        .unwrap();
    tx.try_send(work(1, "waiting", "reset", json!({"device":GPU})))
        .unwrap();
    let (one, mut peer) = tokio::io::duplex(8192);
    let first = async {
        tokio::join!(session(one, 1, &mut rx, &out, no_scenario), async move {
            answer(&mut peer, "whoami", json!(role(true, true))).await;
            answer(&mut peer, "probe-caps", caps(1)).await;
            assert_eq!(request(&mut peer).await.method, "reset");
            // The daemon may already have applied the write.
            drop(peer);
        })
    };
    let (closed, _) = timeout(Duration::from_secs(2), first).await.unwrap();
    assert_eq!(closed.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    tx.try_send(work(2, "new-write", "reset", json!({"device":GPU})))
        .unwrap();
    tx.try_send(work(
        2,
        "new-read",
        "fan",
        json!({"op":"status","device":GPU}),
    ))
    .unwrap();
    drop(tx);
    let (two, mut peer) = tokio::io::duplex(8192);
    let second = async {
        tokio::join!(session(two, 2, &mut rx, &out, no_scenario), async {
            answer(&mut peer, "whoami", json!(role(false, false))).await;
            answer(&mut peer, "fan", json!({"device":GPU})).await;
        })
    };
    let (done, _) = timeout(Duration::from_secs(2), second).await.unwrap();
    done.unwrap();
    assert!(matches!(received.try_recv(), Ok(Event::Online(1, Ok(id))) if id.can_write));
    assert!(matches!(received.try_recv(), Ok(Event::Online(2, Ok(id))) if !id.can_write));
    assert!(
        matches!(received.try_recv(), Ok(Event::Reply(work, Err(e), _)) if work.call.key == "new-write" && e.code == -32003)
    );
    assert!(
        matches!(received.try_recv(), Ok(Event::Reply(work, Ok(_), _)) if work.call.key == "new-read")
    );
    assert!(received.try_recv().is_err());
}

#[tokio::test]
async fn unexpected_cursor_reset_checks_the_gpu_generation_before_publishing() {
    use isg_protocol::TelemetryCursor;
    let (socket, mut peer) = tokio::io::duplex(8192);
    let base = TelemetryCursor {
        bus_epoch: 9,
        frame_seq: 4,
    };
    let mut poll = work(
        1,
        "",
        "telemetry-delta",
        json!({"device":GPU,"cursor":base}),
    );
    poll.route = Route::Poll(Poll::Telemetry, Some(base));
    let request = async move {
        Wire {
            stream: socket,
            next_id: 1,
        }
        .dispatch(&poll, Some(&role(false, true)))
        .await
        .unwrap()
    };
    let server = async {
        answer(&mut peer, "telemetry-delta", json!({"reset":true})).await;
        answer(&mut peer, "probe-caps", caps(2)).await;
    };
    let (reply, _) = timeout(Duration::from_secs(2), async {
        tokio::join!(request, server)
    })
    .await
    .unwrap();
    assert_eq!(reply.unwrap_err().code, -32005);
}

#[tokio::test]
async fn monitor_reads_complete_while_the_authenticated_scenario_is_running() {
    let (main_socket, mut main_peer) = tokio::io::duplex(8192);
    let (side_socket, mut side_peer) = tokio::io::duplex(8192);
    let side = std::sync::Mutex::new(Some(side_socket));
    let dial = || {
        std::future::ready(Ok(side
            .lock()
            .unwrap()
            .take()
            .expect("one scenario connection")))
    };
    let (tx, mut input) = mpsc::channel(8);
    let (out, mut received) = events();
    let (started, running) = tokio::sync::oneshot::channel();
    let (finish, monitor_done) = tokio::sync::oneshot::channel();
    let main_server = async {
        answer(&mut main_peer, "whoami", json!(role(true, true))).await;
        answer(
            &mut main_peer,
            "watchdog-status",
            json!({"device":GPU,"transaction":"trial"}),
        )
        .await;
    };
    let scenario_server = async {
        answer(&mut side_peer, "whoami", json!(role(true, true))).await;
        answer(&mut side_peer, "probe-caps", caps(1)).await;
        let run = request(&mut side_peer).await;
        assert_eq!(run.method, "sim-scenario");
        started.send(()).unwrap();
        monitor_done.await.unwrap();
        write_frame(
            &mut side_peer,
            &Response::ok(run.id, json!({"device":GPU,"applied_steps":8})),
        )
        .await
        .unwrap();
    };
    let ui = async {
        assert!(matches!(
            received.recv().await,
            Some(Event::Online(1, Ok(_)))
        ));
        tx.send(work(
            1,
            "scenario",
            "sim-scenario",
            json!({"device":GPU,"scenario":"thermal-cycle"}),
        ))
        .await
        .unwrap();
        running.await.unwrap();
        tx.send(work(
            1,
            "watchdog",
            "watchdog-status",
            json!({"device":GPU}),
        ))
        .await
        .unwrap();
        assert!(
            matches!(received.recv().await, Some(Event::Reply(call, Ok(_), _)) if call.call.key == "watchdog")
        );
        finish.send(()).unwrap();
        assert!(
            matches!(received.recv().await, Some(Event::Reply(call, Ok(value), _))
            if call.call.key == "scenario" && value["applied_steps"] == 8)
        );
        drop(tx);
    };
    timeout(Duration::from_secs(2), async {
        let (result, _, _, _) = tokio::join!(
            session(main_socket, 1, &mut input, &out, dial),
            main_server,
            scenario_server,
            ui
        );
        result.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn independently_denied_scenario_socket_sends_no_device_mutation() {
    let (socket, mut peer) = tokio::io::duplex(8192);
    let change = work(
        1,
        "scenario",
        "sim-scenario",
        json!({"device":GPU,"scenario":"thermal-cycle"}),
    );
    let operation = run_scenario(std::future::ready(Ok(socket)), &change);
    let server = async {
        answer(&mut peer, "whoami", json!(role(false, true))).await;
        assert!(read_frame(&mut peer).await.unwrap().is_none());
    };
    let (reply, _) = timeout(Duration::from_secs(2), async {
        tokio::join!(operation, server)
    })
    .await
    .unwrap();
    assert_eq!(reply.unwrap_err().code, -32003);
}

#[tokio::test]
async fn rpc_rejects_wrong_id_version_and_bounds_an_unresponsive_peer() {
    async fn query(socket: DuplexStream, wait: Duration) -> io::Result<Reply> {
        Wire {
            stream: socket,
            next_id: 3,
        }
        .rpc("whoami", json!({}), wait)
        .await
    }
    for invalid in [
        json!({"jsonrpc":"2.0","id":4,"result":{}}),
        json!({"jsonrpc":"1.0","id":3,"result":{}}),
        json!({"jsonrpc":"2.0","id":3,"error":{"code":-1,"message":"bad"},"result":{}}),
    ] {
        let (socket, mut peer) = tokio::io::duplex(8192);
        let (reply, _) = tokio::join!(query(socket, Duration::from_secs(1)), async {
            assert_eq!(request(&mut peer).await.id, 3);
            write_frame(&mut peer, &invalid).await.unwrap();
        });
        assert_eq!(reply.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
    let (socket, _peer) = tokio::io::duplex(8192);
    assert_eq!(
        query(socket, Duration::from_millis(20))
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
}

#[cfg(unix)]
#[tokio::test]
async fn real_unix_client_reconnects_refreshes_the_card_and_drops_queued_mutations() {
    use crate::{client::Client, state::Store};
    use std::sync::atomic::AtomicUsize;
    use tokio::net::UnixListener;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("isgd.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    let (finish, mut finished) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        for epoch in 1..=2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            loop {
                let frame = tokio::select! {
                    _ = &mut finished => return,
                    frame = read_frame(&mut stream) => frame.unwrap(),
                };
                let Some(raw) = frame else { break };
                let req: Request = serde_json::from_slice(&raw).unwrap();
                let result = match req.method.as_str() {
                    "whoami" => json!(role(epoch == 1, true)),
                    "probe-caps" => caps(1),
                    "telemetry-delta" => json!({"cursor":{"bus_epoch":epoch,"frame_seq":1},
                        "published_at_mono_ns":200,"reset":req.params["cursor"].is_null(),"samples":[],"removed":[]}),
                    "watchdog-status" => {
                        json!({"device":GPU,"transaction":null,"phase":null,"observed_mono_ns":200,
                        "deadline_mono_ns":null,"remaining_ms":null})
                    }
                    "safeguard-detail" => {
                        json!({"device":GPU,"connectors":[],"events":[],"acknowledged":false,
                        "device_min_mw":null,"default_mw":null,"protection_ceiling_mw":null})
                    }
                    "bootguard-status" => {
                        json!({"device":GPU,"startup_profile":null,"maintenance":false,
                        "pending_transaction":null,"inhibited":false})
                    }
                    "scan-status" => {
                        write_frame(
                            &mut stream,
                            &Response::error(Some(req.id), RpcError::new(-32601, "unknown method")),
                        )
                        .await
                        .unwrap();
                        continue;
                    }
                    "status" => {
                        json!({"mode":"sim","sleeping":false,"devices":[{"identity":identity(1),
                        "settings":[],"pending_transaction":null,"maintenance":false,"diagnostics":[]}],
                        "telemetry":{"bus_epoch":epoch,"frame_seq":1,"published_at_mono_ns":200,"samples":[]}})
                    }
                    "reset" => {
                        observed.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                    other => panic!("unexpected request {other}"),
                };
                write_frame(&mut stream, &Response::ok(req.id, result))
                    .await
                    .unwrap();
            }
        }
    });
    let mut client = Client::new(path, egui::Context::default());
    let mut s = Store::new(false);
    timeout(Duration::from_secs(6), async {
        while s.bootguard.is_none() {
            client.pump(&mut s);
            sleep(Duration::from_millis(10)).await;
        }
        assert!(s.can_write());
        assert!(s.request("first", "reset", json!({"device":GPU}), false));
        assert!(s.request("second", "reset", json!({"device":GPU}), false));
        while s.connection_epoch() < 2 || s.bootguard.is_none() {
            client.pump(&mut s);
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(s.connected && !s.can_write());
    assert_eq!(s.telemetry.unwrap().bus_epoch, 2);
    assert_eq!(count.load(Ordering::Relaxed), 1);
    // Stop the fixture before dropping a client which may be mid-poll.
    finish.send(()).unwrap();
    server.await.unwrap();
}
