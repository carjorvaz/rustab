use crate::browser_model::{SimBrowserModel, SimBrowserSpec};
use crate::rng::SimRng;
use rustab_cli::{BoxFuture, BrowserSocket, CliError, RpcTransport};
use rustab_mediator::{
    session_epoch_for_pid, ClientConnId, MediatorAction, MediatorConfig, MediatorCore,
    MediatorEvent, SimTime, MAX_PENDING_REQUESTS,
};
use rustab_protocol::{
    encode_frame, encode_json, BrowserKind, FrameDecoder, FramingMode, MediatorPid, ProtocolError,
    RpcRequest, SocketDescriptor, TimeoutConfig, MAX_EXTENSION_WRITE_LEN, MAX_IPC_MESSAGE_LEN,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub fn run_paused_async<F, T>(future: F) -> T
where
    F: Future<Output = T>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("failed to build paused tokio runtime");
    runtime.block_on(future)
}

pub fn encode_orion_short_frame(payload: &[u8]) -> Vec<u8> {
    let text = std::str::from_utf8(payload).expect("Orion payload must be valid UTF-8");
    let char_count = u32::try_from(text.chars().count()).expect("char count fits in u32");
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&char_count.to_le_bytes());
    framed.extend_from_slice(payload);
    framed
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserFault {
    Healthy,
    Hang,
    Delayed(Duration),
    BrowserDisconnect,
    DropConnection(String),
    CorruptResponseFrame,
    InvalidJsonReply,
    OversizedListTabsReply { target_bytes: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultProfile {
    pub random_chunk_splits: bool,
    pub orion_short_utf8_headers: bool,
    pub max_chunk_len: usize,
}

impl Default for FaultProfile {
    fn default() -> Self {
        Self {
            random_chunk_splits: true,
            orion_short_utf8_headers: true,
            max_chunk_len: 128,
        }
    }
}

#[derive(Debug, Clone)]
pub enum MoveHook {
    CloseTab(u64),
    OpenTab {
        window_id: u64,
        title: String,
        url: String,
    },
    CloseAndOpen {
        close_tab_id: u64,
        open_window_id: u64,
        open_title: String,
        open_url: String,
    },
}

#[derive(Debug, Clone)]
pub enum BrowserMutation {
    CloseTab(u64),
    OpenTab {
        window_id: u64,
        title: String,
        url: String,
    },
    AddUnsupportedMethod(String),
    SetMoveHook(Option<MoveHook>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportEventKind {
    Started,
    Completed,
    TimedOut,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportEvent {
    pub browser: BrowserKind,
    pub pid: MediatorPid,
    pub method: String,
    pub kind: TransportEventKind,
    pub elapsed_ms: u64,
}

pub struct SimBrowserNode {
    pub socket: BrowserSocket,
    pub model: SimBrowserModel,
    pub fault: BrowserFault,
    pub move_hook: Option<MoveHook>,
    pub core: MediatorCore,
}

impl SimBrowserNode {
    pub fn new(browser: BrowserKind, pid: MediatorPid, model: SimBrowserModel) -> Self {
        let descriptor = SocketDescriptor { browser, pid };
        let socket = BrowserSocket {
            browser,
            pid,
            path: PathBuf::from(format!("/sim/{}", descriptor.filename())),
        };
        let timeouts = TimeoutConfig::resolve(browser, None, None);
        let core = MediatorCore::new(
            session_epoch_for_pid(pid),
            MediatorConfig {
                browser,
                request_timeout: timeouts.browser_request,
                max_pending: MAX_PENDING_REQUESTS,
            },
        );
        Self {
            socket,
            model,
            fault: BrowserFault::Healthy,
            move_hook: None,
            core,
        }
    }
}

pub struct SimNetwork {
    nodes: BTreeMap<(BrowserKind, MediatorPid), SimBrowserNode>,
    seed: u64,
    profile: FaultProfile,
    client_timeouts: BTreeMap<BrowserKind, Duration>,
    default_client_timeout: Option<Duration>,
}

impl SimNetwork {
    pub fn new(seed: u64) -> Self {
        Self {
            nodes: BTreeMap::new(),
            seed,
            profile: FaultProfile::default(),
            client_timeouts: BTreeMap::new(),
            default_client_timeout: None,
        }
    }

    pub fn with_profile(mut self, profile: FaultProfile) -> Self {
        self.profile = profile;
        self
    }

    pub fn with_default_client_timeout(mut self, timeout: Duration) -> Self {
        self.default_client_timeout = Some(timeout);
        self
    }

    pub fn with_browser_client_timeout(mut self, browser: BrowserKind, timeout: Duration) -> Self {
        self.client_timeouts.insert(browser, timeout);
        self
    }

    pub fn add_node(&mut self, node: SimBrowserNode) -> BrowserSocket {
        let key = (node.socket.browser, node.socket.pid);
        let socket = node.socket.clone();
        let prev = self.nodes.insert(key, node);
        assert!(prev.is_none(), "duplicate sim browser node {key:?}");
        socket
    }

    pub fn sockets(&self) -> Vec<BrowserSocket> {
        self.nodes
            .values()
            .map(|node| node.socket.clone())
            .collect()
    }

    pub fn start(self) -> (SimTransport, SimTransportHandle) {
        let (tx, rx) = mpsc::unbounded_channel();
        let actor_tx = tx.clone();
        let started_at = tokio::time::Instant::now();
        let actor = SimActor {
            nodes: self.nodes,
            rng: SimRng::new(self.seed),
            profile: self.profile,
            next_conn_id: 1,
            trace: Vec::new(),
            started_at,
        };
        tokio::spawn(run_sim_actor(actor, actor_tx, rx));
        let transport = SimTransport {
            tx: tx.clone(),
            client_timeouts: self.client_timeouts,
            default_client_timeout: self.default_client_timeout,
        };
        let handle = SimTransportHandle { tx };
        (transport, handle)
    }
}

enum ActorCommand {
    Rpc {
        socket: BrowserSocket,
        request: RpcRequest,
        timeout: Duration,
        reply_tx: oneshot::Sender<Result<Vec<u8>, CliError>>,
    },
    FinishTimeout {
        browser: BrowserKind,
        pid: MediatorPid,
        method: String,
        timeout: Duration,
        reply_tx: oneshot::Sender<Result<Vec<u8>, CliError>>,
    },
    FinishDelayed {
        socket: BrowserSocket,
        request: RpcRequest,
        reply_tx: oneshot::Sender<Result<Vec<u8>, CliError>>,
    },
    SetFault {
        browser: BrowserKind,
        pid: MediatorPid,
        fault: BrowserFault,
        done: oneshot::Sender<()>,
    },
    MutateBrowser {
        browser: BrowserKind,
        pid: MediatorPid,
        mutation: BrowserMutation,
        done: oneshot::Sender<()>,
    },
    Snapshot {
        browser: BrowserKind,
        pid: MediatorPid,
        reply_tx: oneshot::Sender<SimBrowserSpec>,
    },
    Trace {
        reply_tx: oneshot::Sender<Vec<TransportEvent>>,
    },
}

#[derive(Clone)]
pub struct SimTransport {
    tx: mpsc::UnboundedSender<ActorCommand>,
    client_timeouts: BTreeMap<BrowserKind, Duration>,
    default_client_timeout: Option<Duration>,
}

impl RpcTransport for SimTransport {
    fn send_raw(
        &self,
        socket: &BrowserSocket,
        request: RpcRequest,
        timeout: Duration,
    ) -> BoxFuture<'static, Result<Vec<u8>, CliError>> {
        let tx = self.tx.clone();
        let socket = socket.clone();
        Box::pin(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            tx.send(ActorCommand::Rpc {
                socket: socket.clone(),
                request,
                timeout,
                reply_tx,
            })
            .map_err(|_| CliError::Transport {
                browser: socket.browser,
                pid: socket.pid,
                reason: "simulation actor stopped".to_string(),
            })?;
            reply_rx.await.map_err(|_| CliError::Transport {
                browser: socket.browser,
                pid: socket.pid,
                reason: "simulation reply channel dropped".to_string(),
            })?
        })
    }

    fn client_timeout(&self, browser: BrowserKind) -> Duration {
        if let Some(timeout) = self.client_timeouts.get(&browser) {
            return *timeout;
        }
        if let Some(default) = self.default_client_timeout {
            return default;
        }
        TimeoutConfig::resolve(browser, None, None).client_request
    }
}

#[derive(Clone)]
pub struct SimTransportHandle {
    tx: mpsc::UnboundedSender<ActorCommand>,
}

impl SimTransportHandle {
    pub async fn set_fault(&self, browser: BrowserKind, pid: MediatorPid, fault: BrowserFault) {
        let (done, rx) = oneshot::channel();
        self.tx
            .send(ActorCommand::SetFault {
                browser,
                pid,
                fault,
                done,
            })
            .expect("sim actor running");
        rx.await.expect("set_fault ack");
    }

    pub async fn mutate_browser(
        &self,
        browser: BrowserKind,
        pid: MediatorPid,
        mutation: BrowserMutation,
    ) {
        let (done, rx) = oneshot::channel();
        self.tx
            .send(ActorCommand::MutateBrowser {
                browser,
                pid,
                mutation,
                done,
            })
            .expect("sim actor running");
        rx.await.expect("mutate_browser ack");
    }

    pub async fn snapshot(&self, browser: BrowserKind, pid: MediatorPid) -> SimBrowserSpec {
        let (reply_tx, rx) = oneshot::channel();
        self.tx
            .send(ActorCommand::Snapshot {
                browser,
                pid,
                reply_tx,
            })
            .expect("sim actor running");
        rx.await.expect("snapshot reply")
    }

    pub async fn trace(&self) -> Vec<TransportEvent> {
        let (reply_tx, rx) = oneshot::channel();
        self.tx
            .send(ActorCommand::Trace { reply_tx })
            .expect("sim actor running");
        rx.await.expect("trace reply")
    }
}

struct SimActor {
    nodes: BTreeMap<(BrowserKind, MediatorPid), SimBrowserNode>,
    rng: SimRng,
    profile: FaultProfile,
    next_conn_id: u64,
    trace: Vec<TransportEvent>,
    started_at: tokio::time::Instant,
}

impl SimActor {
    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn execute_rpc(
        &mut self,
        socket: &BrowserSocket,
        request: &RpcRequest,
    ) -> Result<Vec<u8>, CliError> {
        let key = (socket.browser, socket.pid);
        let now = SimTime(self.elapsed_ms());
        let method = request.call.method_name().unwrap_or("ping").to_string();

        let fault = match self.nodes.get(&key) {
            Some(node) => node.fault.clone(),
            None => {
                return Err(CliError::Transport {
                    browser: socket.browser,
                    pid: socket.pid,
                    reason: "connect: No such file or directory".to_string(),
                });
            }
        };

        if let BrowserFault::DropConnection(reason) = fault {
            return Err(CliError::Transport {
                browser: socket.browser,
                pid: socket.pid,
                reason,
            });
        }

        let client_framed = encode_json(request, MAX_IPC_MESSAGE_LEN)?;
        let client_payload = decode_with_chunks(
            &client_framed,
            FramingMode::Strict,
            MAX_IPC_MESSAGE_LEN,
            &mut self.rng,
            self.profile,
        )?;

        let conn_id = ClientConnId(self.next_conn_id);
        self.next_conn_id += 1;

        let node = self.nodes.get_mut(&key).expect("node exists");
        let actions = node.core.handle_event(MediatorEvent::ClientRequest {
            conn_id,
            payload: client_payload,
            now,
        });

        let mut forwarded_to_browser: Option<Vec<u8>> = None;
        let mut immediate_client_reply: Option<Vec<u8>> = None;

        for action in actions {
            match action {
                MediatorAction::SendToBrowser(payload) => {
                    assert!(payload.len() <= MAX_EXTENSION_WRITE_LEN);
                    forwarded_to_browser = Some(payload);
                }
                MediatorAction::SendToClient {
                    conn_id: target_conn,
                    payload,
                } if target_conn == conn_id => {
                    immediate_client_reply = Some(payload);
                }
                MediatorAction::SendToClient { .. }
                | MediatorAction::CloseClient { .. }
                | MediatorAction::Shutdown => {}
            }
        }

        if let Some(reply) = immediate_client_reply {
            let reply_framed = encode_frame(&reply, MAX_IPC_MESSAGE_LEN)?;
            return Ok(decode_with_chunks(
                &reply_framed,
                FramingMode::Strict,
                MAX_IPC_MESSAGE_LEN,
                &mut self.rng,
                self.profile,
            )?);
        }

        let forwarded = forwarded_to_browser.ok_or_else(|| CliError::Transport {
            browser: socket.browser,
            pid: socket.pid,
            reason: "mediator dropped request without reply".to_string(),
        })?;

        let host_to_ext_framed = encode_frame(&forwarded, MAX_EXTENSION_WRITE_LEN)?;
        let ext_received = decode_with_chunks(
            &host_to_ext_framed,
            FramingMode::Strict,
            MAX_EXTENSION_WRITE_LEN,
            &mut self.rng,
            self.profile,
        )?;

        let node = self.nodes.get_mut(&key).expect("node exists");
        let reply_actions = match &fault {
            BrowserFault::BrowserDisconnect => node.core.handle_event(MediatorEvent::BrowserClosed),
            BrowserFault::CorruptResponseFrame => {
                return Err(CliError::Protocol(ProtocolError::StreamCorrupted));
            }
            BrowserFault::InvalidJsonReply => {
                return Err(CliError::Protocol(ProtocolError::InvalidJson(
                    "injected malformed JSON".to_string(),
                )));
            }
            BrowserFault::OversizedListTabsReply { target_bytes } if method == "list_tabs" => {
                let req_val: Value = serde_json::from_slice(&ext_received).map_err(|err| {
                    CliError::Protocol(ProtocolError::InvalidJson(err.to_string()))
                })?;
                let req_id = req_val.get("id").and_then(Value::as_u64).unwrap_or(1);
                let mut tabs = Vec::new();
                let filler = "x".repeat(4096);
                let count = (*target_bytes / filler.len()).max(1) + 1;
                for idx in 0..count {
                    tabs.push(serde_json::json!({
                        "id": 1000 + idx,
                        "title": format!("Large-{idx}-{filler}"),
                        "url": format!("https://large.test/{idx}"),
                        "active": idx == 0,
                        "window_id": 10,
                        "index": idx,
                        "pinned": false
                    }));
                }
                let browser_reply = serde_json::to_vec(&serde_json::json!({
                    "id": req_id,
                    "result": tabs
                }))
                .expect("oversized reply json serializes");
                assert!(browser_reply.len() > MAX_EXTENSION_WRITE_LEN);
                let browser_framed = encode_frame(&browser_reply, MAX_IPC_MESSAGE_LEN)?;
                let mediator_received = decode_with_chunks(
                    &browser_framed,
                    socket.browser.framing_mode(),
                    MAX_IPC_MESSAGE_LEN,
                    &mut self.rng,
                    self.profile,
                )?;
                node.core.handle_event(MediatorEvent::BrowserMessage {
                    payload: mediator_received,
                    now,
                })
            }
            _ => {
                let browser_reply = node
                    .model
                    .handle_raw_bytes(&ext_received)
                    .ok_or(CliError::Protocol(ProtocolError::UnexpectedEof))?;

                if method == "move_tabs" {
                    if let Some(hook) = node.move_hook.take() {
                        apply_move_hook(&mut node.model, hook);
                    }
                }

                let browser_framed = if socket.browser == BrowserKind::Orion
                    && self.profile.orion_short_utf8_headers
                {
                    encode_orion_short_frame(&browser_reply)
                } else {
                    encode_frame(&browser_reply, MAX_IPC_MESSAGE_LEN)?
                };

                let mediator_received = decode_with_chunks(
                    &browser_framed,
                    socket.browser.framing_mode(),
                    MAX_IPC_MESSAGE_LEN,
                    &mut self.rng,
                    self.profile,
                )?;

                node.core.handle_event(MediatorEvent::BrowserMessage {
                    payload: mediator_received,
                    now,
                })
            }
        };

        let mut final_reply: Option<Vec<u8>> = None;
        for action in reply_actions {
            if let MediatorAction::SendToClient {
                conn_id: target_conn,
                payload,
            } = action
            {
                if target_conn == conn_id {
                    final_reply = Some(payload);
                }
            }
        }

        let payload = final_reply.ok_or(CliError::Protocol(ProtocolError::UnexpectedEof))?;
        let client_framed_reply = encode_frame(&payload, MAX_IPC_MESSAGE_LEN)?;
        Ok(decode_with_chunks(
            &client_framed_reply,
            FramingMode::Strict,
            MAX_IPC_MESSAGE_LEN,
            &mut self.rng,
            self.profile,
        )?)
    }
}

async fn run_sim_actor(
    mut actor: SimActor,
    actor_tx: mpsc::UnboundedSender<ActorCommand>,
    mut rx: mpsc::UnboundedReceiver<ActorCommand>,
) {
    while let Some(command) = rx.recv().await {
        match command {
            ActorCommand::Rpc {
                socket,
                request,
                timeout,
                reply_tx,
            } => {
                let method = request.call.method_name().unwrap_or("ping").to_string();
                actor.trace.push(TransportEvent {
                    browser: socket.browser,
                    pid: socket.pid,
                    method: method.clone(),
                    kind: TransportEventKind::Started,
                    elapsed_ms: actor.elapsed_ms(),
                });

                let fault = actor
                    .nodes
                    .get(&(socket.browser, socket.pid))
                    .map(|node| node.fault.clone());

                match fault {
                    Some(BrowserFault::Hang) => {
                        let tx = actor_tx.clone();
                        let browser = socket.browser;
                        let pid = socket.pid;
                        tokio::spawn(async move {
                            tokio::time::sleep(timeout).await;
                            let _ = tx.send(ActorCommand::FinishTimeout {
                                browser,
                                pid,
                                method,
                                timeout,
                                reply_tx,
                            });
                        });
                    }
                    Some(BrowserFault::Delayed(delay)) => {
                        let tx = actor_tx.clone();
                        if delay >= timeout {
                            let browser = socket.browser;
                            let pid = socket.pid;
                            tokio::spawn(async move {
                                tokio::time::sleep(timeout).await;
                                let _ = tx.send(ActorCommand::FinishTimeout {
                                    browser,
                                    pid,
                                    method,
                                    timeout,
                                    reply_tx,
                                });
                            });
                        } else {
                            tokio::spawn(async move {
                                tokio::time::sleep(delay).await;
                                let _ = tx.send(ActorCommand::FinishDelayed {
                                    socket,
                                    request,
                                    reply_tx,
                                });
                            });
                        }
                    }
                    _ => {
                        let result = actor.execute_rpc(&socket, &request);
                        let kind = if result.is_ok() {
                            TransportEventKind::Completed
                        } else {
                            TransportEventKind::Failed
                        };
                        actor.trace.push(TransportEvent {
                            browser: socket.browser,
                            pid: socket.pid,
                            method,
                            kind,
                            elapsed_ms: actor.elapsed_ms(),
                        });
                        let _ = reply_tx.send(result);
                    }
                }
            }
            ActorCommand::FinishTimeout {
                browser,
                pid,
                method,
                timeout,
                reply_tx,
            } => {
                actor.trace.push(TransportEvent {
                    browser,
                    pid,
                    method,
                    kind: TransportEventKind::TimedOut,
                    elapsed_ms: actor.elapsed_ms(),
                });
                let _ = reply_tx.send(Err(CliError::Timeout {
                    browser,
                    pid,
                    timeout,
                }));
            }
            ActorCommand::FinishDelayed {
                socket,
                request,
                reply_tx,
            } => {
                let method = request.call.method_name().unwrap_or("ping").to_string();
                let result = actor.execute_rpc(&socket, &request);
                let kind = if result.is_ok() {
                    TransportEventKind::Completed
                } else {
                    TransportEventKind::Failed
                };
                actor.trace.push(TransportEvent {
                    browser: socket.browser,
                    pid: socket.pid,
                    method,
                    kind,
                    elapsed_ms: actor.elapsed_ms(),
                });
                let _ = reply_tx.send(result);
            }
            ActorCommand::SetFault {
                browser,
                pid,
                fault,
                done,
            } => {
                if let Some(node) = actor.nodes.get_mut(&(browser, pid)) {
                    node.fault = fault;
                }
                let _ = done.send(());
            }
            ActorCommand::MutateBrowser {
                browser,
                pid,
                mutation,
                done,
            } => {
                if let Some(node) = actor.nodes.get_mut(&(browser, pid)) {
                    match mutation {
                        BrowserMutation::CloseTab(tab_id) => {
                            node.model.force_close_tab(tab_id);
                        }
                        BrowserMutation::OpenTab {
                            window_id,
                            title,
                            url,
                        } => {
                            node.model.force_open_tab(window_id, title, url);
                        }
                        BrowserMutation::AddUnsupportedMethod(method) => {
                            node.model.unsupported_methods.insert(method);
                        }
                        BrowserMutation::SetMoveHook(hook) => {
                            node.move_hook = hook;
                        }
                    }
                }
                let _ = done.send(());
            }
            ActorCommand::Snapshot {
                browser,
                pid,
                reply_tx,
            } => {
                let spec = actor
                    .nodes
                    .get(&(browser, pid))
                    .expect("snapshot requested for existing node")
                    .model
                    .to_spec();
                let _ = reply_tx.send(spec);
            }
            ActorCommand::Trace { reply_tx } => {
                let _ = reply_tx.send(actor.trace.clone());
            }
        }
    }
}

fn apply_move_hook(model: &mut SimBrowserModel, hook: MoveHook) {
    match hook {
        MoveHook::CloseTab(tab_id) => {
            model.force_close_tab(tab_id);
        }
        MoveHook::OpenTab {
            window_id,
            title,
            url,
        } => {
            model.force_open_tab(window_id, title, url);
        }
        MoveHook::CloseAndOpen {
            close_tab_id,
            open_window_id,
            open_title,
            open_url,
        } => {
            model.force_close_tab(close_tab_id);
            model.force_open_tab(open_window_id, open_title, open_url);
        }
    }
}

fn decode_with_chunks(
    framed: &[u8],
    mode: FramingMode,
    max_len: usize,
    rng: &mut SimRng,
    profile: FaultProfile,
) -> Result<Vec<u8>, ProtocolError> {
    let mut decoder = FrameDecoder::new(mode, max_len);
    let mut frames = Vec::new();
    let mut offset = 0;

    while offset < framed.len() {
        let remaining = framed.len() - offset;
        let chunk_len = if profile.random_chunk_splits {
            let max_chunk = profile.max_chunk_len.max(1).min(remaining);
            rng.gen_range_usize(1, max_chunk)
        } else {
            remaining
        };
        let chunk = &framed[offset..offset + chunk_len];
        offset += chunk_len;
        frames.extend(decoder.push(chunk)?);
    }

    assert_eq!(frames.len(), 1, "expected exactly one decoded frame");
    assert!(decoder.is_idle(), "decoder should return to idle state");
    Ok(frames.remove(0))
}
