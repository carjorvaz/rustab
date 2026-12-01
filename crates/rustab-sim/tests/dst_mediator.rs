use rustab_mediator::{
    session_epoch_for_pid, ClientConnId, MediatorAction, MediatorConfig, MediatorCore,
    MediatorEvent, SimTime, MAX_JS_SAFE_INTEGER, MAX_PENDING_REQUESTS,
};
use rustab_protocol::{
    BrowserKind, ClientRequestId, MediatorPid, RpcCall, RpcRequest, TabId, WindowId, WireEnvelope,
    MAX_EXTENSION_WRITE_LEN, MAX_IPC_MESSAGE_LEN,
};
use rustab_sim::{sim_seeds, SimBrowserModel, SimRng};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug, Clone)]
struct InFlightBrowserMessage {
    deliver_at: SimTime,
    payload: Vec<u8>,
}

#[derive(Debug, Clone)]
struct ClientTracker {
    expected_client_id: Option<ClientRequestId>,
    replies_received: usize,
    closed: bool,
    duplicate_rejections_expected: usize,
}

fn build_client_rpc_payload(rng: &mut SimRng, model: &SimBrowserModel, client_id: u64) -> Vec<u8> {
    let tabs = model.all_tab_ids();
    let windows = model.all_window_ids();
    let call = match rng.gen_range_usize(0, 6) {
        0 => RpcCall::ListTabs,
        1 => RpcCall::ListWindows,
        2 => RpcCall::Ping,
        3 => RpcCall::OpenTab {
            url: format!("https://sim.test/{client_id}"),
            window_id: windows.first().copied().map(WindowId),
            active: None,
            index: None,
        },
        4 if !tabs.is_empty() => RpcCall::ActivateTab {
            tab_id: TabId(*rng.choose(&tabs).unwrap()),
        },
        5 if !tabs.is_empty() && !windows.is_empty() => RpcCall::MoveTabs {
            tab_ids: vec![TabId(*rng.choose(&tabs).unwrap())],
            window_id: WindowId(*rng.choose(&windows).unwrap()),
            index: Some(-1),
        },
        _ => RpcCall::CloseTabs {
            tab_ids: vec![TabId(tabs.first().copied().unwrap_or(999_999))],
        },
    };
    serde_json::to_vec(&RpcRequest::with_id(client_id, call)).expect("serialize client request")
}

fn run_mediator_sim_seed(seed: u64) -> Vec<Vec<MediatorAction>> {
    let mut rng = SimRng::new(seed);
    let pid = MediatorPid::new(rng.gen_range_u64(1, 500_000) as u32).unwrap();
    let max_pending = if seed.is_multiple_of(2) {
        rng.gen_range_usize(2, 12)
    } else {
        rng.gen_range_usize(16, 48)
    };
    let timeout_ms = rng.gen_range_u64(50, 400);
    let config = MediatorConfig {
        browser: *rng.choose(BrowserKind::known_browsers()).unwrap(),
        request_timeout: Duration::from_millis(timeout_ms),
        max_pending,
    };

    let mut core = MediatorCore::new(session_epoch_for_pid(pid), config);
    let mut model = SimBrowserModel::from_rng(&mut rng);
    let mut now = SimTime(1_000);
    let mut next_conn_id: u64 = 1;

    let mut in_flight: Vec<InFlightBrowserMessage> = Vec::new();
    let mut stale_replies: Vec<Vec<u8>> = Vec::new();
    let mut clients: BTreeMap<ClientConnId, ClientTracker> = BTreeMap::new();
    let mut active_conns: Vec<ClientConnId> = Vec::new();
    let mut trace: Vec<Vec<MediatorAction>> = Vec::new();

    let steps = rng.gen_range_usize(80, 180);

    for step in 0..steps {
        let advance = rng.gen_range_u64(0, 60);
        now = SimTime(now.as_millis().saturating_add(advance));

        let check_and_process =
            |core: &mut MediatorCore,
             event: MediatorEvent,
             in_flight: &mut Vec<InFlightBrowserMessage>,
             stale_replies: &mut Vec<Vec<u8>>,
             clients: &mut BTreeMap<ClientConnId, ClientTracker>,
             active_conns: &mut Vec<ClientConnId>,
             model: &mut SimBrowserModel,
             rng: &mut SimRng,
             trace: &mut Vec<Vec<MediatorAction>>| {
                let actions = core.handle_event(event);
                assert!(
                    core.pending_len() <= core.config().max_pending,
                    "seed={seed} step={step}: pending_len {} exceeded max_pending {}",
                    core.pending_len(),
                    core.config().max_pending
                );

                for action in &actions {
                    match action {
                        MediatorAction::SendToBrowser(payload) => {
                            assert!(
                                !payload.is_empty() && payload.len() <= MAX_EXTENSION_WRITE_LEN,
                                "seed={seed} step={step}: invalid browser payload len {}",
                                payload.len()
                            );
                            let envelope: WireEnvelope = serde_json::from_slice(payload)
                                .unwrap_or_else(|err| {
                                    panic!("seed={seed} step={step}: forwarded JSON invalid: {err}")
                                });
                            assert!(
                                envelope.id > 0 && envelope.id <= MAX_JS_SAFE_INTEGER,
                                "seed={seed} step={step}: internal_id {} out of safe JS range",
                                envelope.id
                            );

                            if let Some(reply) = model.handle_raw_bytes(payload) {
                                if rng.gen_bool(15, 100) {
                                    stale_replies.push(reply.clone());
                                }
                                if !rng.gen_bool(12, 100) {
                                    let delay = rng.gen_range_u64(0, timeout_ms + 120);
                                    in_flight.push(InFlightBrowserMessage {
                                        deliver_at: SimTime(now.as_millis().saturating_add(delay)),
                                        payload: reply.clone(),
                                    });
                                    if rng.gen_bool(10, 100) {
                                        in_flight.push(InFlightBrowserMessage {
                                            deliver_at: SimTime(
                                                now.as_millis().saturating_add(delay + 25),
                                            ),
                                            payload: reply,
                                        });
                                    }
                                }
                            }
                        }
                        MediatorAction::SendToClient { conn_id, payload } => {
                            assert!(
                                !payload.is_empty() && payload.len() <= MAX_IPC_MESSAGE_LEN,
                                "seed={seed} step={step}: invalid client payload len {}",
                                payload.len()
                            );
                            let value: Value =
                                serde_json::from_slice(payload).unwrap_or_else(|err| {
                                    panic!("seed={seed} step={step}: invalid JSON to client: {err}")
                                });
                            let tracker = clients.get_mut(conn_id).unwrap_or_else(|| {
                                panic!("seed={seed} step={step}: reply to unknown conn {conn_id}")
                            });
                            if let Some(expected) = tracker.expected_client_id {
                                let actual = value.get("id").and_then(Value::as_u64);
                                assert_eq!(
                                actual,
                                Some(expected.0),
                                "seed={seed} step={step}: ClientRequestId isolation violated for conn {conn_id}"
                            );
                            }
                            if tracker.duplicate_rejections_expected > 0
                                && value.get("error").and_then(Value::as_str)
                                    == Some("connection already has a pending request")
                            {
                                tracker.duplicate_rejections_expected -= 1;
                            } else {
                                tracker.replies_received += 1;
                                assert!(
                                    tracker.replies_received <= 1,
                                    "seed={seed} step={step}: conn {conn_id} got {} replies",
                                    tracker.replies_received
                                );
                            }
                        }
                        MediatorAction::CloseClient { conn_id } => {
                            if let Some(tracker) = clients.get_mut(conn_id) {
                                tracker.closed = true;
                            }
                            active_conns.retain(|id| id != conn_id);
                        }
                        MediatorAction::Shutdown => {}
                    }
                }

                trace.push(actions);
            };

        let op = rng.gen_range_usize(0, 100);
        if op < 38 {
            let conn_id = ClientConnId(next_conn_id);
            next_conn_id += 1;
            let client_id = rng.gen_range_u64(1, 500_000);
            let payload = build_client_rpc_payload(&mut rng, &model, client_id);
            clients.insert(
                conn_id,
                ClientTracker {
                    expected_client_id: Some(ClientRequestId(client_id)),
                    replies_received: 0,
                    closed: false,
                    duplicate_rejections_expected: 0,
                },
            );
            active_conns.push(conn_id);
            check_and_process(
                &mut core,
                MediatorEvent::ClientRequest {
                    conn_id,
                    payload,
                    now,
                },
                &mut in_flight,
                &mut stale_replies,
                &mut clients,
                &mut active_conns,
                &mut model,
                &mut rng,
                &mut trace,
            );
        } else if op < 66 && !in_flight.is_empty() {
            let ready_idx = in_flight
                .iter()
                .position(|msg| msg.deliver_at <= now)
                .unwrap_or_else(|| rng.gen_range_usize(0, in_flight.len() - 1));
            let msg = in_flight.remove(ready_idx);
            check_and_process(
                &mut core,
                MediatorEvent::BrowserMessage {
                    payload: msg.payload,
                    now,
                },
                &mut in_flight,
                &mut stale_replies,
                &mut clients,
                &mut active_conns,
                &mut model,
                &mut rng,
                &mut trace,
            );
        } else if op < 76 {
            check_and_process(
                &mut core,
                MediatorEvent::Tick { now },
                &mut in_flight,
                &mut stale_replies,
                &mut clients,
                &mut active_conns,
                &mut model,
                &mut rng,
                &mut trace,
            );
        } else if op < 84 && !active_conns.is_empty() {
            let idx = rng.gen_range_usize(0, active_conns.len() - 1);
            let conn_id = active_conns.remove(idx);
            if let Some(tracker) = clients.get_mut(&conn_id) {
                tracker.closed = true;
            }
            check_and_process(
                &mut core,
                MediatorEvent::ClientDisconnected { conn_id },
                &mut in_flight,
                &mut stale_replies,
                &mut clients,
                &mut active_conns,
                &mut model,
                &mut rng,
                &mut trace,
            );
        } else if op < 90 {
            let conn_id = ClientConnId(next_conn_id);
            next_conn_id += 1;
            let malformed = match rng.gen_range_usize(0, 5) {
                0 => Vec::new(),
                1 => b"{not-json".to_vec(),
                2 => b"[1, 2, 3]".to_vec(),
                3 => b"{\"method\":\"list_tabs\"}".to_vec(),
                _ => b"{\"id\":\"string-id\",\"method\":\"list_tabs\"}".to_vec(),
            };
            clients.insert(
                conn_id,
                ClientTracker {
                    expected_client_id: None,
                    replies_received: 0,
                    closed: false,
                    duplicate_rejections_expected: 0,
                },
            );
            check_and_process(
                &mut core,
                MediatorEvent::ClientRequest {
                    conn_id,
                    payload: malformed,
                    now,
                },
                &mut in_flight,
                &mut stale_replies,
                &mut clients,
                &mut active_conns,
                &mut model,
                &mut rng,
                &mut trace,
            );
        } else if op < 94 && !active_conns.is_empty() {
            let conn_id = *rng.choose(&active_conns).unwrap();
            let existing_id = clients[&conn_id].expected_client_id.unwrap().0;
            let payload = build_client_rpc_payload(&mut rng, &model, existing_id);
            clients
                .get_mut(&conn_id)
                .unwrap()
                .duplicate_rejections_expected += 1;
            check_and_process(
                &mut core,
                MediatorEvent::ClientRequest {
                    conn_id,
                    payload,
                    now,
                },
                &mut in_flight,
                &mut stale_replies,
                &mut clients,
                &mut active_conns,
                &mut model,
                &mut rng,
                &mut trace,
            );
        } else {
            let bogus_browser_payload = if !stale_replies.is_empty() && rng.gen_bool(1, 2) {
                rng.choose(&stale_replies).unwrap().clone()
            } else {
                match rng.gen_range_usize(0, 3) {
                    0 => Vec::new(),
                    1 => b"not-valid-json".to_vec(),
                    _ => serde_json::to_vec(&serde_json::json!({
                        "id": MAX_JS_SAFE_INTEGER - 7,
                        "result": []
                    }))
                    .unwrap(),
                }
            };
            check_and_process(
                &mut core,
                MediatorEvent::BrowserMessage {
                    payload: bogus_browser_payload,
                    now,
                },
                &mut in_flight,
                &mut stale_replies,
                &mut clients,
                &mut active_conns,
                &mut model,
                &mut rng,
                &mut trace,
            );
        }
    }

    if seed.is_multiple_of(2) {
        let drain_time = SimTime(now.as_millis().saturating_add(timeout_ms * 4 + 10));
        let actions = core.handle_event(MediatorEvent::Tick { now: drain_time });
        trace.push(actions);
        assert_eq!(
            core.pending_len(),
            0,
            "seed={seed}: pending requests leaked after timeout drain"
        );
        assert_eq!(
            core.next_deadline(),
            None,
            "seed={seed}: next_deadline not cleared after timeout drain"
        );
    } else {
        let actions = core.handle_event(MediatorEvent::BrowserClosed);
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, MediatorAction::Shutdown)),
            "seed={seed}: BrowserClosed must emit Shutdown"
        );
        trace.push(actions);
        assert!(core.is_shutting_down());
        assert_eq!(
            core.pending_len(),
            0,
            "seed={seed}: pending requests leaked after BrowserClosed"
        );
        assert_eq!(core.next_deadline(), None);

        let late_conn = ClientConnId(next_conn_id);
        let late_id = 424_242;
        let late_payload = build_client_rpc_payload(&mut rng, &model, late_id);
        let late_actions = core.handle_event(MediatorEvent::ClientRequest {
            conn_id: late_conn,
            payload: late_payload,
            now,
        });
        assert_eq!(late_actions.len(), 2);
        match &late_actions[0] {
            MediatorAction::SendToClient { conn_id, payload } => {
                assert_eq!(*conn_id, late_conn);
                let parsed: Value = serde_json::from_slice(payload).unwrap();
                assert_eq!(parsed.get("id").and_then(Value::as_u64), Some(late_id));
                assert_eq!(
                    parsed.get("error").and_then(Value::as_str),
                    Some("browser disconnected")
                );
            }
            other => panic!("seed={seed}: expected SendToClient, got {other:?}"),
        }
        assert!(matches!(
            late_actions[1],
            MediatorAction::CloseClient { conn_id } if conn_id == late_conn
        ));
        trace.push(late_actions);
    }

    trace
}

#[test]
fn mediator_core_discrete_event_simulation_invariants_and_determinism() {
    for seed in sim_seeds(64) {
        let trace_a = run_mediator_sim_seed(seed);
        let trace_b = run_mediator_sim_seed(seed);
        assert_eq!(
            trace_a, trace_b,
            "seed={seed}: MediatorCore simulation was not byte-for-byte deterministic"
        );
    }
}

#[test]
fn mediator_cross_session_restart_rejects_stale_replies() {
    for seed in sim_seeds(32) {
        let mut rng = SimRng::new(seed);
        let raw_pid1 = rng.gen_range_u64(1, 0x3F_FFFE) as u32;
        let offset = rng.gen_range_u64(1, 1000) as u32;
        let raw_pid2 = ((raw_pid1 - 1 + offset) % 0x3F_FFFE) + 1;
        assert_ne!(raw_pid1, raw_pid2);

        let pid1 = MediatorPid::new(raw_pid1).unwrap();
        let pid2 = MediatorPid::new(raw_pid2).unwrap();
        let epoch1 = session_epoch_for_pid(pid1);
        let epoch2 = session_epoch_for_pid(pid2);
        assert_ne!(epoch1, epoch2, "seed={seed}: distinct PIDs collided epochs");

        let config = MediatorConfig {
            browser: BrowserKind::Chrome,
            request_timeout: Duration::from_secs(10),
            max_pending: MAX_PENDING_REQUESTS,
        };

        let mut mediator1 = MediatorCore::new(epoch1, config);
        let req1 = serde_json::to_vec(&RpcRequest::with_id(101, RpcCall::ListTabs)).unwrap();
        let actions1 = mediator1.handle_event(MediatorEvent::ClientRequest {
            conn_id: ClientConnId(1),
            payload: req1,
            now: SimTime(100),
        });
        let forwarded1 = match &actions1[0] {
            MediatorAction::SendToBrowser(payload) => payload.clone(),
            other => panic!("seed={seed}: expected SendToBrowser, got {other:?}"),
        };
        let env1: WireEnvelope = serde_json::from_slice(&forwarded1).unwrap();
        assert!(env1.id <= MAX_JS_SAFE_INTEGER);

        let mut mediator2 = MediatorCore::new(epoch2, config);
        let req2 = serde_json::to_vec(&RpcRequest::with_id(202, RpcCall::ListWindows)).unwrap();
        let actions2 = mediator2.handle_event(MediatorEvent::ClientRequest {
            conn_id: ClientConnId(1),
            payload: req2,
            now: SimTime(500),
        });
        let forwarded2 = match &actions2[0] {
            MediatorAction::SendToBrowser(payload) => payload.clone(),
            other => panic!("seed={seed}: expected SendToBrowser, got {other:?}"),
        };
        let env2: WireEnvelope = serde_json::from_slice(&forwarded2).unwrap();
        assert_ne!(
            env1.id, env2.id,
            "seed={seed}: cross-session internal IDs must not collide"
        );
        assert!(env2.id <= MAX_JS_SAFE_INTEGER);

        let stale_browser_reply = serde_json::to_vec(&serde_json::json!({
            "id": env1.id,
            "result": [{"id": 999}]
        }))
        .unwrap();
        let stale_actions = mediator2.handle_event(MediatorEvent::BrowserMessage {
            payload: stale_browser_reply,
            now: SimTime(600),
        });
        assert!(
            stale_actions.is_empty(),
            "seed={seed}: stale reply from previous mediator session must be ignored"
        );
        assert_eq!(mediator2.pending_len(), 1);

        let fresh_browser_reply = serde_json::to_vec(&serde_json::json!({
            "id": env2.id,
            "result": [{"id": 10, "focused": true}]
        }))
        .unwrap();
        let fresh_actions = mediator2.handle_event(MediatorEvent::BrowserMessage {
            payload: fresh_browser_reply,
            now: SimTime(650),
        });
        assert_eq!(fresh_actions.len(), 2);
        match &fresh_actions[0] {
            MediatorAction::SendToClient { conn_id, payload } => {
                assert_eq!(*conn_id, ClientConnId(1));
                let parsed: Value = serde_json::from_slice(payload).unwrap();
                assert_eq!(parsed.get("id").and_then(Value::as_u64), Some(202));
            }
            other => panic!("seed={seed}: expected SendToClient, got {other:?}"),
        }
        assert_eq!(mediator2.pending_len(), 0);
    }
}

#[test]
fn mediator_max_pending_saturation_and_oversized_limits() {
    let pid = MediatorPid::new(4242).unwrap();
    let mut core = MediatorCore::new(
        session_epoch_for_pid(pid),
        MediatorConfig {
            browser: BrowserKind::Brave,
            request_timeout: Duration::from_secs(10),
            max_pending: MAX_PENDING_REQUESTS,
        },
    );

    let mut first_internal_id = None;
    for i in 1..=(MAX_PENDING_REQUESTS as u64) {
        let payload = serde_json::to_vec(&RpcRequest::with_id(i, RpcCall::ListTabs)).unwrap();
        let actions = core.handle_event(MediatorEvent::ClientRequest {
            conn_id: ClientConnId(i),
            payload,
            now: SimTime(100),
        });
        assert_eq!(actions.len(), 1);
        if i == 1 {
            if let MediatorAction::SendToBrowser(bytes) = &actions[0] {
                let env: WireEnvelope = serde_json::from_slice(bytes).unwrap();
                first_internal_id = Some(env.id);
            }
        }
    }
    assert_eq!(core.pending_len(), MAX_PENDING_REQUESTS);

    let overflow_conn = ClientConnId(MAX_PENDING_REQUESTS as u64 + 1);
    let overflow_payload =
        serde_json::to_vec(&RpcRequest::with_id(9999, RpcCall::ListTabs)).unwrap();
    let overflow_actions = core.handle_event(MediatorEvent::ClientRequest {
        conn_id: overflow_conn,
        payload: overflow_payload,
        now: SimTime(101),
    });
    assert_eq!(overflow_actions.len(), 2);
    match &overflow_actions[0] {
        MediatorAction::SendToClient { conn_id, payload } => {
            assert_eq!(*conn_id, overflow_conn);
            let parsed: Value = serde_json::from_slice(payload).unwrap();
            assert_eq!(parsed.get("id").and_then(Value::as_u64), Some(9999));
            assert_eq!(
                parsed.get("error").and_then(Value::as_str),
                Some("mediator overloaded: too many pending requests")
            );
        }
        other => panic!("expected SendToClient overload error, got {other:?}"),
    }
    assert_eq!(core.pending_len(), MAX_PENDING_REQUESTS);

    let huge_reply_blob = "B".repeat(MAX_EXTENSION_WRITE_LEN + 250_000);
    let huge_reply = serde_json::to_vec(&serde_json::json!({
        "id": first_internal_id.unwrap(),
        "result": huge_reply_blob
    }))
    .unwrap();
    assert!(huge_reply.len() > MAX_EXTENSION_WRITE_LEN);
    assert!(huge_reply.len() < MAX_IPC_MESSAGE_LEN);

    let reply_actions = core.handle_event(MediatorEvent::BrowserMessage {
        payload: huge_reply,
        now: SimTime(120),
    });
    assert_eq!(reply_actions.len(), 2);
    match &reply_actions[0] {
        MediatorAction::SendToClient { conn_id, payload } => {
            assert_eq!(*conn_id, ClientConnId(1));
            assert!(payload.len() > MAX_EXTENSION_WRITE_LEN);
            let parsed: Value = serde_json::from_slice(payload).unwrap();
            assert_eq!(parsed.get("id").and_then(Value::as_u64), Some(1));
            assert_eq!(
                parsed.get("result").and_then(Value::as_str).map(str::len),
                Some(MAX_EXTENSION_WRITE_LEN + 250_000)
            );
        }
        other => panic!("expected >1 MiB SendToClient, got {other:?}"),
    }
    assert_eq!(core.pending_len(), MAX_PENDING_REQUESTS - 1);

    let huge_client_req = serde_json::to_vec(&serde_json::json!({
        "id": 7777,
        "method": "open_tab",
        "params": { "url": format!("https://example.test/{}", "x".repeat(MAX_EXTENSION_WRITE_LEN)) }
    }))
    .unwrap();
    let huge_req_conn = ClientConnId(99_999);
    let huge_req_actions = core.handle_event(MediatorEvent::ClientRequest {
        conn_id: huge_req_conn,
        payload: huge_client_req,
        now: SimTime(130),
    });
    assert_eq!(huge_req_actions.len(), 2);
    match &huge_req_actions[0] {
        MediatorAction::SendToClient { conn_id, payload } => {
            assert_eq!(*conn_id, huge_req_conn);
            let parsed: Value = serde_json::from_slice(payload).unwrap();
            assert_eq!(parsed.get("id").and_then(Value::as_u64), Some(7777));
            assert_eq!(
                parsed.get("error").and_then(Value::as_str),
                Some("request exceeds 1 MiB browser extension limit")
            );
        }
        other => panic!("expected 1 MiB limit rejection, got {other:?}"),
    }
    assert_eq!(core.pending_len(), MAX_PENDING_REQUESTS - 1);
}

#[test]
fn mediator_does_not_reopen_expired_conn_or_close_pending_on_duplicate_request() {
    let pid = MediatorPid::new(777).unwrap();
    let mut core = MediatorCore::new(
        session_epoch_for_pid(pid),
        MediatorConfig {
            browser: BrowserKind::Chrome,
            request_timeout: Duration::from_millis(100),
            max_pending: 8,
        },
    );

    let req1 = serde_json::to_vec(&RpcRequest::with_id(10, RpcCall::ListTabs)).unwrap();
    let first = core.handle_event(MediatorEvent::ClientRequest {
        conn_id: ClientConnId(1),
        payload: req1,
        now: SimTime(100),
    });
    assert_eq!(first.len(), 1);
    assert!(matches!(first[0], MediatorAction::SendToBrowser(_)));

    let malformed_dup = core.handle_event(MediatorEvent::ClientRequest {
        conn_id: ClientConnId(1),
        payload: b"{not-json".to_vec(),
        now: SimTime(150),
    });
    assert_eq!(malformed_dup.len(), 1);
    assert!(matches!(
        &malformed_dup[0],
        MediatorAction::SendToClient { conn_id, .. } if *conn_id == ClientConnId(1)
    ));
    assert_eq!(core.pending_len(), 1);

    let req2 = serde_json::to_vec(&RpcRequest::with_id(11, RpcCall::ListWindows)).unwrap();
    let expired_dup = core.handle_event(MediatorEvent::ClientRequest {
        conn_id: ClientConnId(1),
        payload: req2,
        now: SimTime(200),
    });
    assert_eq!(expired_dup.len(), 2);
    assert!(matches!(
        &expired_dup[0],
        MediatorAction::SendToClient { conn_id, .. } if *conn_id == ClientConnId(1)
    ));
    assert!(matches!(
        &expired_dup[1],
        MediatorAction::CloseClient { conn_id } if *conn_id == ClientConnId(1)
    ));
    assert_eq!(core.pending_len(), 0);
}

#[test]
fn sim_time_saturating_add_duration_properties() {
    assert_eq!(
        SimTime(10).saturating_add_duration(Duration::ZERO),
        SimTime(10)
    );
    assert_eq!(
        SimTime(10).saturating_add_duration(Duration::from_nanos(1)),
        SimTime(11)
    );
    assert_eq!(
        SimTime(10).saturating_add_duration(Duration::from_millis(250)),
        SimTime(260)
    );
    assert_eq!(
        SimTime(u64::MAX - 5).saturating_add_duration(Duration::from_secs(10)),
        SimTime(u64::MAX)
    );
}
