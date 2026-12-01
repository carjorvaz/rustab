use crate::CliError;
use rustab_protocol::{
    decode_json, encode_json, is_pid_alive, socket_dir, validate_socket_dir, BrowserKind,
    FrameDecoder, FramingMode, InstanceScope, MediatorPid, ProtocolError, RpcRequest, RpcResponse,
    SocketDescriptor, TimeoutConfig, MAX_IPC_MESSAGE_LEN,
};
use serde::de::DeserializeOwned;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

const READ_CHUNK_LEN: usize = 8192;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct BrowserSocket {
    pub browser: BrowserKind,
    pub pid: MediatorPid,
    pub path: PathBuf,
}

impl BrowserSocket {
    pub fn descriptor(&self) -> SocketDescriptor {
        SocketDescriptor {
            browser: self.browser,
            pid: self.pid,
        }
    }
}

pub trait RpcTransport: Send + Sync {
    fn send_raw(
        &self,
        socket: &BrowserSocket,
        request: RpcRequest,
        timeout: Duration,
    ) -> BoxFuture<'static, Result<Vec<u8>, CliError>>;

    fn client_timeout(&self, browser: BrowserKind) -> Duration {
        TimeoutConfig::from_env(browser).client_request
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct UnixRpcTransport;

impl RpcTransport for UnixRpcTransport {
    fn send_raw(
        &self,
        socket: &BrowserSocket,
        request: RpcRequest,
        timeout: Duration,
    ) -> BoxFuture<'static, Result<Vec<u8>, CliError>> {
        let socket = socket.clone();
        Box::pin(async move { send_unix_raw(&socket, request, timeout).await })
    }
}

async fn send_unix_raw(
    socket: &BrowserSocket,
    request: RpcRequest,
    timeout: Duration,
) -> Result<Vec<u8>, CliError> {
    let encoded = encode_json(&request, MAX_IPC_MESSAGE_LEN)?;
    let path = socket.path.clone();
    let browser = socket.browser;
    let pid = socket.pid;

    let io_future = async move {
        let mut stream = UnixStream::connect(&path)
            .await
            .map_err(|error| CliError::Transport {
                browser,
                pid,
                reason: format!("connect: {error}"),
            })?;

        stream
            .write_all(&encoded)
            .await
            .map_err(|error| CliError::Transport {
                browser,
                pid,
                reason: format!("write: {error}"),
            })?;
        stream.flush().await.map_err(|error| CliError::Transport {
            browser,
            pid,
            reason: format!("write: {error}"),
        })?;

        let mut decoder = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);
        let mut buf = [0u8; READ_CHUNK_LEN];
        loop {
            let to_read = decoder.next_read_hint().min(buf.len());
            assert!(to_read > 0);
            let read_len = loop {
                match stream.read(&mut buf[..to_read]).await {
                    Ok(n) => break n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        return Err(CliError::Transport {
                            browser,
                            pid,
                            reason: format!("read: {error}"),
                        });
                    }
                }
            };
            if read_len == 0 {
                return Err(CliError::Protocol(ProtocolError::UnexpectedEof));
            }
            let (consumed, frame) = decoder.push_one(&buf[..read_len])?;
            assert_eq!(consumed, read_len);
            if let Some(frame) = frame {
                return Ok(frame);
            }
        }
    };

    tokio::time::timeout(timeout, io_future)
        .await
        .map_err(|_| CliError::Timeout {
            browser,
            pid,
            timeout,
        })?
}

pub fn decode_rpc_response<T: DeserializeOwned>(
    frame: &[u8],
    socket: &BrowserSocket,
    expected_id: u64,
) -> Result<T, CliError> {
    let response: RpcResponse<T> = decode_json(frame)?;
    response
        .into_result_for_request(expected_id)
        .map_err(|error| match error {
            ProtocolError::Rpc(rpc_error) => CliError::Rpc {
                browser: socket.browser,
                pid: socket.pid,
                error: rpc_error,
            },
            other => CliError::Protocol(other),
        })
}

pub async fn send_rpc<T: DeserializeOwned>(
    transport: &dyn RpcTransport,
    socket: &BrowserSocket,
    request: RpcRequest,
) -> Result<T, CliError> {
    let expected_id = request.id;
    let timeout = transport.client_timeout(socket.browser);
    let frame = transport.send_raw(socket, request, timeout).await?;
    decode_rpc_response(&frame, socket, expected_id)
}

pub fn discover_sockets(
    browser_filter: Option<BrowserKind>,
) -> Result<Vec<BrowserSocket>, CliError> {
    discover_sockets_in(&socket_dir(), browser_filter, is_pid_alive)
}

pub fn discover_sockets_in(
    dir: &Path,
    browser_filter: Option<BrowserKind>,
    is_alive: impl Fn(MediatorPid) -> bool,
) -> Result<Vec<BrowserSocket>, CliError> {
    match validate_socket_dir(dir) {
        Ok(()) => {}
        Err(ProtocolError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(CliError::Protocol(error)),
    }

    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(CliError::Io(error)),
    };

    let mut sockets = Vec::new();
    for entry_result in entries {
        let entry = entry_result?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(descriptor) = SocketDescriptor::parse_filename(name_str) else {
            continue;
        };
        if !is_alive(descriptor.pid) {
            continue;
        }
        if let Some(filter) = browser_filter {
            if descriptor.browser != filter {
                continue;
            }
        }
        sockets.push(BrowserSocket {
            browser: descriptor.browser,
            pid: descriptor.pid,
            path: entry.path(),
        });
    }

    sockets.sort();
    Ok(sockets)
}

pub fn resolve_socket(
    sockets: &[BrowserSocket],
    browser: BrowserKind,
    scope: InstanceScope,
) -> Result<&BrowserSocket, CliError> {
    let mut matching = sockets.iter().filter(|socket| socket.browser == browser);

    match scope {
        InstanceScope::Pinned(mediator_pid) => matching
            .find(|socket| socket.pid == mediator_pid)
            .ok_or(CliError::SocketNotFound { browser, scope }),
        InstanceScope::LegacySingleInstance => {
            let Some(first_match) = matching.next() else {
                return Err(CliError::SocketNotFound { browser, scope });
            };
            if matching.next().is_some() {
                return Err(CliError::AmbiguousBrowser { browser });
            }
            Ok(first_match)
        }
    }
}

pub fn socket_for_raw_window_id(sockets: &[BrowserSocket]) -> Result<&BrowserSocket, CliError> {
    match sockets {
        [] => Err(CliError::NoBrowsersConnected { filter: None }),
        [socket] => Ok(socket),
        _ => Err(CliError::AmbiguousRawWindowId),
    }
}
