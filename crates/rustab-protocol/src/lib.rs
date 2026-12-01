pub mod browser;
pub mod framing;
pub mod ids;
pub mod paths;
pub mod process;
pub mod rpc;

use std::fmt;
use std::io;
use std::path::PathBuf;

pub use browser::{
    BrowserKind, BrowserManifestInfo, ManifestFamily, TimeoutConfig, BROWSERS,
    BROWSER_REQUEST_TIMEOUT_ENV, CHROME_EXTENSION_ID, CLIENT_REQUEST_TIMEOUT_ENV,
    DEFAULT_BROWSER_REQUEST_TIMEOUT_SECS, DEFAULT_CLIENT_REQUEST_TIMEOUT_HEADROOM_SECS,
    FIREFOX_EXTENSION_ID, MAX_TIMEOUT_SECS, NATIVE_HOST_NAME, ORION_BROWSER_REQUEST_TIMEOUT_SECS,
    ORION_CLIENT_REQUEST_TIMEOUT_HEADROOM_SECS, REQUEST_TIMEOUT_SECS,
};
pub use framing::{
    decode_json, encode_frame, encode_json, read_frame, read_frame_buffered, read_json_frame,
    write_frame, write_json_frame, FrameDecoder, FramingMode, FRAME_HEADER_LEN,
    MAX_EXTENSION_WRITE_LEN, MAX_IPC_MESSAGE_LEN,
};
pub use ids::{
    format_tab_id, format_window_id, ClientRequestId, InstanceScope, InternalRequestId,
    MediatorPid, SocketDescriptor, TabId, TabRef, WindowId, WindowRef,
};
pub use paths::{
    prepare_socket_dir, prepare_socket_dir_at, socket_dir, socket_dir_from_env, socket_path,
    validate_socket_dir, SOCKET_DIR_ENV,
};
#[cfg(unix)]
pub use process::effective_uid;
pub use process::{current_pid, is_pid_alive};
pub use rpc::{
    ActivateTabResult, BatchItemFailure, CloseTabsResult, MoveTabsResult, OpenTabResult,
    PingResult, RpcCall, RpcError, RpcErrorCode, RpcOutcome, RpcRequest, RpcResponse, TabInfo,
    WindowInfo, WireEnvelope, WireErrorReply, DEFAULT_REQUEST_ID,
};

#[derive(Debug)]
pub enum ProtocolError {
    EmptyMessage,
    MessageTooLarge { len: usize, max: usize },
    FrameRecoveryLimitExceeded { declared_len: usize, limit: usize },
    StreamCorrupted,
    UnexpectedEof,
    InvalidJson(String),
    InvalidIdentifier { kind: &'static str, value: String },
    UnknownBrowser(String),
    ResponseIdMismatch { expected: u64, actual: u64 },
    Rpc(RpcError),
    UnsafeSocketDir { path: PathBuf, reason: String },
    Io(io::Error),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyMessage => write!(f, "empty message"),
            Self::MessageTooLarge { len, max } => {
                write!(f, "message length {len} exceeds maximum {max} bytes")
            }
            Self::FrameRecoveryLimitExceeded {
                declared_len,
                limit,
            } => write!(
                f,
                "frame recovery exceeded limit {limit} bytes for declared length {declared_len}"
            ),
            Self::StreamCorrupted => write!(f, "frame stream is corrupted after prior error"),
            Self::UnexpectedEof => write!(f, "unexpected end of stream"),
            Self::InvalidJson(message) => write!(f, "invalid JSON: {message}"),
            Self::InvalidIdentifier { kind, value } => {
                write!(f, "invalid {kind}: {value}")
            }
            Self::UnknownBrowser(name) => write!(f, "unknown browser: {name}"),
            Self::ResponseIdMismatch { expected, actual } => {
                write!(
                    f,
                    "response id {actual} did not match request id {expected}"
                )
            }
            Self::Rpc(error) => write!(f, "{error}"),
            Self::UnsafeSocketDir { path, reason } => {
                write!(f, "unsafe socket directory {}: {reason}", path.display())
            }
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ProtocolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Rpc(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ProtocolError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ProtocolError {
    fn from(error: serde_json::Error) -> Self {
        Self::InvalidJson(error.to_string())
    }
}

impl From<RpcError> for ProtocolError {
    fn from(error: RpcError) -> Self {
        Self::Rpc(error)
    }
}
