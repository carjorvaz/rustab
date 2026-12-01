use rustab_protocol::{
    BrowserKind, ClientRequestId, InternalRequestId, MediatorPid, WireEnvelope, WireErrorReply,
    MAX_EXTENSION_WRITE_LEN, MAX_IPC_MESSAGE_LEN,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path};
use std::time::Duration;

pub const MAX_PENDING_REQUESTS: usize = 256;
pub const MAX_CONCURRENT_CLIENTS: usize = 64;
pub const MAX_JS_SAFE_INTEGER: u64 = (1u64 << 53) - 1;
pub const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(5);

const SESSION_EPOCH_PID_MASK: u64 = 0x3F_FFFF;
const SESSION_EPOCH_SHIFT: u32 = 30;
const MAX_SESSION_SEQ: u64 = (1u64 << SESSION_EPOCH_SHIFT) - 1;

pub const fn session_epoch_for_pid(pid: MediatorPid) -> u64 {
    (pid.get() as u64 & SESSION_EPOCH_PID_MASK) << SESSION_EPOCH_SHIFT
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct SimTime(pub u64);

impl SimTime {
    pub const fn as_millis(self) -> u64 {
        self.0
    }

    pub fn saturating_add_duration(self, duration: Duration) -> Self {
        let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        let step = if duration > Duration::ZERO && millis == 0 {
            1
        } else {
            millis
        };
        Self(self.0.saturating_add(step))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientConnId(pub u64);

impl fmt::Display for ClientConnId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<u64> for ClientConnId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<ClientConnId> for u64 {
    fn from(value: ClientConnId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediatorConfig {
    pub browser: BrowserKind,
    pub request_timeout: Duration,
    pub max_pending: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediatorEvent {
    ClientRequest {
        conn_id: ClientConnId,
        payload: Vec<u8>,
        now: SimTime,
    },
    ClientDisconnected {
        conn_id: ClientConnId,
    },
    BrowserMessage {
        payload: Vec<u8>,
        now: SimTime,
    },
    BrowserClosed,
    Tick {
        now: SimTime,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediatorAction {
    SendToBrowser(Vec<u8>),
    SendToClient {
        conn_id: ClientConnId,
        payload: Vec<u8>,
    },
    CloseClient {
        conn_id: ClientConnId,
    },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingRequest {
    conn_id: ClientConnId,
    client_id: ClientRequestId,
    deadline: SimTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoreLifecycle {
    Running,
    ShuttingDown,
}

#[derive(Debug)]
pub struct MediatorCore {
    config: MediatorConfig,
    session_epoch: u64,
    next_seq: u64,
    lifecycle: CoreLifecycle,
    pending: BTreeMap<InternalRequestId, PendingRequest>,
    by_conn: BTreeMap<ClientConnId, InternalRequestId>,
}

impl MediatorCore {
    pub fn new(session_epoch: u64, config: MediatorConfig) -> Self {
        assert!(
            config.max_pending > 0 && config.max_pending <= MAX_PENDING_REQUESTS,
            "max_pending must be in 1..={MAX_PENDING_REQUESTS}"
        );
        assert!(
            config.request_timeout > Duration::ZERO,
            "request_timeout must be positive"
        );
        assert!(
            session_epoch < MAX_JS_SAFE_INTEGER,
            "session_epoch must be strictly below MAX_JS_SAFE_INTEGER"
        );
        let available_span = (MAX_JS_SAFE_INTEGER - session_epoch).min(MAX_SESSION_SEQ);
        assert!(
            available_span >= config.max_pending as u64,
            "session_epoch leaves insufficient ID space for max_pending"
        );

        Self {
            config,
            session_epoch,
            next_seq: 1,
            lifecycle: CoreLifecycle::Running,
            pending: BTreeMap::new(),
            by_conn: BTreeMap::new(),
        }
    }

    pub const fn config(&self) -> &MediatorConfig {
        &self.config
    }

    pub const fn session_epoch(&self) -> u64 {
        self.session_epoch
    }

    pub const fn is_shutting_down(&self) -> bool {
        matches!(self.lifecycle, CoreLifecycle::ShuttingDown)
    }

    pub fn pending_len(&self) -> usize {
        assert_eq!(self.pending.len(), self.by_conn.len());
        self.pending.len()
    }

    pub fn next_deadline(&self) -> Option<SimTime> {
        self.pending.values().map(|entry| entry.deadline).min()
    }

    pub fn handle_event(&mut self, event: MediatorEvent) -> Vec<MediatorAction> {
        assert_eq!(self.pending.len(), self.by_conn.len());
        assert!(self.pending.len() <= self.config.max_pending);

        let actions = match event {
            MediatorEvent::ClientRequest {
                conn_id,
                payload,
                now,
            } => self.handle_client_request(conn_id, payload, now),
            MediatorEvent::ClientDisconnected { conn_id } => {
                self.handle_client_disconnected(conn_id);
                Vec::new()
            }
            MediatorEvent::BrowserMessage { payload, now } => {
                self.handle_browser_message(payload, now)
            }
            MediatorEvent::BrowserClosed => self.handle_browser_closed(),
            MediatorEvent::Tick { now } => self.handle_tick(now),
        };

        assert_eq!(self.pending.len(), self.by_conn.len());
        assert!(self.pending.len() <= self.config.max_pending);
        actions
    }

    fn handle_client_request(
        &mut self,
        conn_id: ClientConnId,
        payload: Vec<u8>,
        now: SimTime,
    ) -> Vec<MediatorAction> {
        let mut actions = Vec::new();
        if matches!(self.lifecycle, CoreLifecycle::ShuttingDown) {
            let client_id = extract_client_request_id(&payload);
            push_client_error(&mut actions, conn_id, client_id, "browser disconnected");
            return actions;
        }

        let had_pending_conn = self.by_conn.contains_key(&conn_id);
        self.expire_timed_out(now, &mut actions);
        if had_pending_conn {
            if self.by_conn.contains_key(&conn_id) {
                let client_id = extract_client_request_id(&payload);
                actions.push(MediatorAction::SendToClient {
                    conn_id,
                    payload: encode_wire_error(
                        client_id,
                        "connection already has a pending request",
                    ),
                });
            }
            self.assert_client_request_batch_invariants(conn_id, &actions);
            return actions;
        }

        if payload.is_empty() {
            push_client_error(&mut actions, conn_id, None, "empty request");
            self.assert_client_request_batch_invariants(conn_id, &actions);
            return actions;
        }
        if payload.len() > MAX_IPC_MESSAGE_LEN {
            push_client_error(
                &mut actions,
                conn_id,
                None,
                "request exceeds maximum message size",
            );
            self.assert_client_request_batch_invariants(conn_id, &actions);
            return actions;
        }

        let value: Value = match serde_json::from_slice(&payload) {
            Ok(value) => value,
            Err(_) => {
                push_client_error(&mut actions, conn_id, None, "invalid json");
                self.assert_client_request_batch_invariants(conn_id, &actions);
                return actions;
            }
        };

        let Value::Object(mut body) = value else {
            push_client_error(&mut actions, conn_id, None, "missing request id");
            self.assert_client_request_batch_invariants(conn_id, &actions);
            return actions;
        };

        let Some(raw_client_id) = body.remove("id").and_then(|id| id.as_u64()) else {
            push_client_error(&mut actions, conn_id, None, "missing request id");
            self.assert_client_request_batch_invariants(conn_id, &actions);
            return actions;
        };
        let client_id = ClientRequestId(raw_client_id);

        if self.pending.len() >= self.config.max_pending {
            push_client_error(
                &mut actions,
                conn_id,
                Some(client_id),
                "mediator overloaded: too many pending requests",
            );
            self.assert_client_request_batch_invariants(conn_id, &actions);
            return actions;
        }

        let internal_id = self.allocate_internal_id();
        assert!(internal_id.0 <= MAX_JS_SAFE_INTEGER);
        assert!(!self.pending.contains_key(&internal_id));

        let envelope = WireEnvelope {
            id: internal_id.0,
            body,
        };
        let forwarded = match serde_json::to_vec(&envelope) {
            Ok(bytes) => bytes,
            Err(_) => {
                push_client_error(
                    &mut actions,
                    conn_id,
                    Some(client_id),
                    "failed to encode forwarded request",
                );
                self.assert_client_request_batch_invariants(conn_id, &actions);
                return actions;
            }
        };

        if forwarded.len() > MAX_EXTENSION_WRITE_LEN {
            push_client_error(
                &mut actions,
                conn_id,
                Some(client_id),
                "request exceeds 1 MiB browser extension limit",
            );
            self.assert_client_request_batch_invariants(conn_id, &actions);
            return actions;
        }
        assert!(!forwarded.is_empty());
        assert!(forwarded.len() <= MAX_EXTENSION_WRITE_LEN);

        let deadline = now.saturating_add_duration(self.config.request_timeout);
        let prev_pending = self.pending.insert(
            internal_id,
            PendingRequest {
                conn_id,
                client_id,
                deadline,
            },
        );
        assert!(prev_pending.is_none());

        let prev_conn = self.by_conn.insert(conn_id, internal_id);
        assert!(prev_conn.is_none());
        assert!(self.pending.len() <= self.config.max_pending);

        actions.push(MediatorAction::SendToBrowser(forwarded));
        self.assert_client_request_batch_invariants(conn_id, &actions);
        actions
    }

    fn assert_client_request_batch_invariants(
        &self,
        conn_id: ClientConnId,
        actions: &[MediatorAction],
    ) {
        let closed_this_conn = actions.iter().any(|action| {
            matches!(action, MediatorAction::CloseClient { conn_id: closed } if *closed == conn_id)
        });
        let forwarded_to_browser = actions
            .iter()
            .any(|action| matches!(action, MediatorAction::SendToBrowser(_)));
        assert!(
            !(closed_this_conn && forwarded_to_browser),
            "cannot emit both CloseClient({conn_id}) and SendToBrowser in the same batch"
        );
        assert!(
            !(closed_this_conn && self.by_conn.contains_key(&conn_id)),
            "closed connection {conn_id} must not remain in pending state"
        );
    }

    fn handle_client_disconnected(&mut self, conn_id: ClientConnId) {
        if let Some(internal_id) = self.by_conn.remove(&conn_id) {
            let removed = self.pending.remove(&internal_id);
            assert!(removed.is_some());
        }
    }

    fn handle_browser_message(&mut self, payload: Vec<u8>, now: SimTime) -> Vec<MediatorAction> {
        if matches!(self.lifecycle, CoreLifecycle::ShuttingDown) {
            return Vec::new();
        }

        let mut actions = Vec::new();
        self.expire_timed_out(now, &mut actions);

        if payload.is_empty() || payload.len() > MAX_IPC_MESSAGE_LEN {
            return actions;
        }

        let Ok(mut envelope) = serde_json::from_slice::<WireEnvelope>(&payload) else {
            return actions;
        };

        let internal_id = InternalRequestId(envelope.id);
        let Some(entry) = self.pending.remove(&internal_id) else {
            return actions;
        };

        let removed_conn = self.by_conn.remove(&entry.conn_id);
        assert_eq!(removed_conn, Some(internal_id));

        envelope.id = entry.client_id.0;
        let reply = match serde_json::to_vec(&envelope) {
            Ok(bytes) if !bytes.is_empty() && bytes.len() <= MAX_IPC_MESSAGE_LEN => bytes,
            Ok(_) => encode_wire_error(
                Some(entry.client_id),
                "response exceeds 64 MiB maximum message size",
            ),
            Err(_) => encode_wire_error(Some(entry.client_id), "failed to encode browser response"),
        };
        assert!(!reply.is_empty() && reply.len() <= MAX_IPC_MESSAGE_LEN);

        actions.push(MediatorAction::SendToClient {
            conn_id: entry.conn_id,
            payload: reply,
        });
        actions.push(MediatorAction::CloseClient {
            conn_id: entry.conn_id,
        });
        actions
    }

    fn handle_browser_closed(&mut self) -> Vec<MediatorAction> {
        if matches!(self.lifecycle, CoreLifecycle::ShuttingDown) {
            return Vec::new();
        }

        self.lifecycle = CoreLifecycle::ShuttingDown;
        let drained = std::mem::take(&mut self.pending);
        self.by_conn.clear();

        let mut actions = Vec::with_capacity(drained.len() * 2 + 1);
        for (_, entry) in drained {
            push_client_error(
                &mut actions,
                entry.conn_id,
                Some(entry.client_id),
                "browser disconnected",
            );
        }
        actions.push(MediatorAction::Shutdown);
        assert!(self.pending.is_empty());
        assert!(self.by_conn.is_empty());
        actions
    }

    fn handle_tick(&mut self, now: SimTime) -> Vec<MediatorAction> {
        if matches!(self.lifecycle, CoreLifecycle::ShuttingDown) {
            return Vec::new();
        }

        let mut actions = Vec::new();
        self.expire_timed_out(now, &mut actions);
        actions
    }

    fn expire_timed_out(&mut self, now: SimTime, actions: &mut Vec<MediatorAction>) {
        let expired: Vec<InternalRequestId> = self
            .pending
            .iter()
            .filter_map(|(&id, entry)| (entry.deadline <= now).then_some(id))
            .collect();

        for internal_id in expired {
            let entry = self
                .pending
                .remove(&internal_id)
                .expect("expired entry exists in pending");
            let removed_conn = self.by_conn.remove(&entry.conn_id);
            assert_eq!(removed_conn, Some(internal_id));
            push_client_error(
                actions,
                entry.conn_id,
                Some(entry.client_id),
                "request timed out",
            );
        }
    }

    fn allocate_internal_id(&mut self) -> InternalRequestId {
        assert!(self.pending.len() < self.config.max_pending);
        let span = (MAX_JS_SAFE_INTEGER - self.session_epoch).min(MAX_SESSION_SEQ);
        assert!(span >= self.config.max_pending as u64);

        for _ in 0..=self.config.max_pending {
            let seq = self.next_seq;
            self.next_seq = if self.next_seq >= span {
                1
            } else {
                self.next_seq + 1
            };
            let raw = self.session_epoch + seq;
            assert!(raw > 0 && raw <= MAX_JS_SAFE_INTEGER);
            let id = InternalRequestId(raw);
            if !self.pending.contains_key(&id) {
                return id;
            }
        }

        unreachable!("pending map size is strictly smaller than available ID span")
    }
}

fn extract_client_request_id(payload: &[u8]) -> Option<ClientRequestId> {
    if payload.is_empty() || payload.len() > MAX_IPC_MESSAGE_LEN {
        return None;
    }
    let value: Value = serde_json::from_slice(payload).ok()?;
    value.get("id").and_then(Value::as_u64).map(ClientRequestId)
}

fn encode_wire_error(client_id: Option<ClientRequestId>, message: &str) -> Vec<u8> {
    let payload = serde_json::to_vec(&WireErrorReply::new(client_id.map(u64::from), message))
        .expect("WireErrorReply serialization is infallible");
    assert!(!payload.is_empty() && payload.len() <= MAX_IPC_MESSAGE_LEN);
    payload
}

fn push_client_error(
    actions: &mut Vec<MediatorAction>,
    conn_id: ClientConnId,
    client_id: Option<ClientRequestId>,
    message: &str,
) {
    actions.push(MediatorAction::SendToClient {
        conn_id,
        payload: encode_wire_error(client_id, message),
    });
    actions.push(MediatorAction::CloseClient { conn_id });
}

pub fn detect_browser_from_launch_context(
    args: &[String],
    parent_executables: &[String],
) -> BrowserKind {
    let basenames: Vec<String> = parent_executables
        .iter()
        .filter_map(|exe| executable_basename(exe))
        .collect();

    if args.iter().any(|arg| is_zen_arg(arg)) || basenames.iter().any(|base| is_zen_basename(base))
    {
        return BrowserKind::Zen;
    }

    if args.iter().any(|arg| is_firefox_arg(arg))
        || basenames.iter().any(|base| is_firefox_basename(base))
    {
        return BrowserKind::Firefox;
    }

    if args.iter().any(|arg| arg.contains("chrome-extension://")) {
        for base in &basenames {
            if let Some(browser) = chromium_browser_from_basename(base) {
                return browser;
            }
        }
        return BrowserKind::Chrome;
    }

    BrowserKind::Unknown
}

fn executable_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let name = Path::new(trimmed).file_name()?.to_str()?;
    if name.is_empty() {
        return None;
    }
    Some(name.to_ascii_lowercase())
}

fn path_has_component(arg: &str, expected: &str) -> bool {
    Path::new(arg)
        .components()
        .any(|component| match component {
            Component::Normal(part) => part.to_str() == Some(expected),
            _ => false,
        })
}

fn path_has_component_ci(arg: &str, expected: &str) -> bool {
    Path::new(arg)
        .components()
        .any(|component| match component {
            Component::Normal(part) => part
                .to_str()
                .is_some_and(|value| value.eq_ignore_ascii_case(expected)),
            _ => false,
        })
}

fn is_zen_arg(arg: &str) -> bool {
    path_has_component(arg, ".zen")
        || (path_has_component_ci(arg, "zen")
            && (path_has_component_ci(arg, "NativeMessagingHosts")
                || path_has_component_ci(arg, "native-messaging-hosts")))
}

fn is_firefox_arg(arg: &str) -> bool {
    path_has_component(arg, ".mozilla")
        || (path_has_component_ci(arg, "mozilla")
            && (path_has_component_ci(arg, "NativeMessagingHosts")
                || path_has_component_ci(arg, "native-messaging-hosts")))
}

fn has_token(basename: &str, needle: &str) -> bool {
    basename
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token == needle)
}

fn is_zen_basename(basename: &str) -> bool {
    has_token(basename, "zen")
}

fn is_firefox_basename(basename: &str) -> bool {
    has_token(basename, "firefox") || basename.starts_with("firefox")
}

fn chromium_browser_from_basename(basename: &str) -> Option<BrowserKind> {
    if has_token(basename, "brave") {
        Some(BrowserKind::Brave)
    } else if has_token(basename, "orion") {
        Some(BrowserKind::Orion)
    } else if has_token(basename, "edge") || has_token(basename, "msedge") {
        Some(BrowserKind::Edge)
    } else if has_token(basename, "vivaldi") {
        Some(BrowserKind::Vivaldi)
    } else if has_token(basename, "chromium") || basename.starts_with("chromium") {
        Some(BrowserKind::Chromium)
    } else {
        None
    }
}
