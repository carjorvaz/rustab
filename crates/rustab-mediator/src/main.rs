use rustab_mediator::{
    detect_browser_from_launch_context, session_epoch_for_pid, ClientConnId, MediatorAction,
    MediatorConfig, MediatorCore, MediatorEvent, SimTime, CLIENT_IO_TIMEOUT,
    MAX_CONCURRENT_CLIENTS, MAX_PENDING_REQUESTS,
};
use rustab_protocol::{
    current_pid, encode_frame, is_pid_alive, prepare_socket_dir, socket_path, BrowserKind,
    FrameDecoder, FramingMode, ProtocolError, SocketDescriptor, TimeoutConfig,
    MAX_EXTENSION_WRITE_LEN, MAX_IPC_MESSAGE_LEN,
};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

const STDIN_BUF_CAPACITY: usize = 64 * 1024;
const CLIENT_BUF_CAPACITY: usize = 8 * 1024;
const ACTOR_QUEUE_CAPACITY: usize = MAX_CONCURRENT_CLIENTS * 2;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("[rustab-mediator] {}", format_args!($($arg)*))
    };
}

enum ActorMsg {
    ClientRequest {
        conn_id: ClientConnId,
        payload: Vec<u8>,
        reply_tx: oneshot::Sender<Vec<u8>>,
    },
    ClientDisconnected {
        conn_id: ClientConnId,
    },
    BrowserMessage {
        payload: Vec<u8>,
    },
    BrowserClosed,
}

struct SocketFileGuard {
    path: PathBuf,
}

impl SocketFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for SocketFileGuard {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            if error.kind() != io::ErrorKind::NotFound {
                log!(
                    "failed to remove socket file {}: {error}",
                    self.path.display()
                );
            }
        }
    }
}

struct DisconnectGuard {
    conn_id: ClientConnId,
    actor_tx: Option<mpsc::Sender<ActorMsg>>,
}

impl DisconnectGuard {
    fn new(conn_id: ClientConnId, actor_tx: mpsc::Sender<ActorMsg>) -> Self {
        Self {
            conn_id,
            actor_tx: Some(actor_tx),
        }
    }

    fn disarm(&mut self) {
        self.actor_tx = None;
    }
}

impl Drop for DisconnectGuard {
    fn drop(&mut self) {
        if let Some(actor_tx) = self.actor_tx.take() {
            if let Err(mpsc::error::TrySendError::Full(_)) =
                actor_tx.try_send(ActorMsg::ClientDisconnected {
                    conn_id: self.conn_id,
                })
            {
                log!(
                    "actor queue full while notifying disconnect for client {}",
                    self.conn_id
                );
            }
        }
    }
}

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            log!("failed to initialize tokio runtime: {error}");
            return ExitCode::FAILURE;
        }
    };

    let exit_code = runtime.block_on(run_mediator());
    runtime.shutdown_background();
    exit_code
}

async fn run_mediator() -> ExitCode {
    let browser = detect_browser();
    let timeouts = TimeoutConfig::from_env(browser);
    let request_timeout = timeouts.browser_request;
    let pid = current_pid();

    log!(
        "starting (browser={browser}, pid={pid}, request_timeout={}s)",
        request_timeout.as_secs()
    );

    let sock_dir = match prepare_socket_dir() {
        Ok(dir) => dir,
        Err(error) => {
            log!("failed to prepare socket dir: {error}");
            return ExitCode::FAILURE;
        }
    };

    cleanup_stale_sockets(&sock_dir);

    let descriptor = SocketDescriptor { browser, pid };
    let sock_path = socket_path(&sock_dir, descriptor);
    if let Err(error) = std::fs::remove_file(&sock_path) {
        if error.kind() != io::ErrorKind::NotFound {
            log!(
                "failed to remove preexisting socket {}: {error}",
                sock_path.display()
            );
            return ExitCode::FAILURE;
        }
    }

    let listener = match UnixListener::bind(&sock_path) {
        Ok(listener) => listener,
        Err(error) => {
            log!("failed to bind socket {}: {error}", sock_path.display());
            return ExitCode::FAILURE;
        }
    };
    let _socket_guard = SocketFileGuard::new(sock_path.clone());

    if let Err(error) = harden_socket_permissions(&sock_path) {
        log!(
            "failed to set permissions on socket {}: {error}",
            sock_path.display()
        );
        return ExitCode::FAILURE;
    }

    log!("listening on {}", sock_path.display());

    let core = MediatorCore::new(
        session_epoch_for_pid(pid),
        MediatorConfig {
            browser,
            request_timeout,
            max_pending: MAX_PENDING_REQUESTS,
        },
    );

    let (actor_tx, actor_rx) = mpsc::channel::<ActorMsg>(ACTOR_QUEUE_CAPACITY);
    let (browser_out_tx, browser_out_rx) = mpsc::channel::<Vec<u8>>(MAX_PENDING_REQUESTS);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let mut actor_handle = tokio::spawn(run_actor(
        core,
        actor_rx,
        browser_out_tx,
        shutdown_rx,
        Instant::now(),
    ));

    let stdout_handle = tokio::spawn(run_stdout_writer(browser_out_rx, actor_tx.clone()));
    let stdin_handle = tokio::spawn(run_stdin_reader(browser.framing_mode(), actor_tx.clone()));

    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CLIENTS));
    let mut accept_handle = tokio::spawn(run_accept_loop(
        listener,
        actor_tx,
        semaphore,
        expected_peer_uid(),
    ));

    let mut shutdown_tx = Some(shutdown_tx);
    let exit_code =
        wait_for_shutdown(&mut actor_handle, &mut accept_handle, &mut shutdown_tx).await;

    accept_handle.abort();
    stdin_handle.abort();
    stdout_handle.abort();

    if let Some(tx) = shutdown_tx.take() {
        if tx.send(()).is_ok() {
            match tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, &mut actor_handle).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => log!("actor task join error during shutdown: {error}"),
                Err(_) => {
                    log!("actor shutdown drain timed out");
                    actor_handle.abort();
                }
            }
        }
    }

    exit_code
}

async fn wait_for_shutdown(
    actor_handle: &mut tokio::task::JoinHandle<()>,
    accept_handle: &mut tokio::task::JoinHandle<()>,
    shutdown_tx: &mut Option<oneshot::Sender<()>>,
) -> ExitCode {
    #[cfg(unix)]
    let mut sigterm = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        Ok(signal) => Some(signal),
        Err(error) => {
            log!("failed to install SIGTERM handler: {error}");
            None
        }
    };

    #[cfg(unix)]
    let sigterm_fut = async {
        match sigterm.as_mut() {
            Some(signal) => {
                signal.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let sigterm_fut = std::future::pending::<()>();

    tokio::select! {
        biased;
        ctrl_c = tokio::signal::ctrl_c() => {
            if let Err(error) = ctrl_c {
                log!("ctrl_c listener failed: {error}");
            } else {
                log!("interrupted, shutting down");
            }
            ExitCode::SUCCESS
        }
        _ = sigterm_fut => {
            log!("received SIGTERM, shutting down");
            ExitCode::SUCCESS
        }
        result = actor_handle => {
            *shutdown_tx = None;
            match result {
                Ok(()) => {
                    log!("browser disconnected, shutting down");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    log!("actor task failed: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        result = accept_handle => {
            match result {
                Ok(()) => log!("socket accept loop stopped, shutting down"),
                Err(error) => log!("accept task failed: {error}"),
            }
            ExitCode::FAILURE
        }
    }
}

async fn run_actor(
    mut core: MediatorCore,
    mut actor_rx: mpsc::Receiver<ActorMsg>,
    browser_out_tx: mpsc::Sender<Vec<u8>>,
    mut shutdown_rx: oneshot::Receiver<()>,
    started_at: Instant,
) {
    let mut clients: BTreeMap<ClientConnId, oneshot::Sender<Vec<u8>>> = BTreeMap::new();

    loop {
        assert_eq!(clients.len(), core.pending_len());
        let next_deadline = core.next_deadline();
        let sleep_fut = async {
            match next_deadline {
                Some(deadline) => {
                    let target = started_at + Duration::from_millis(deadline.as_millis());
                    tokio::time::sleep_until(target).await;
                }
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            _ = &mut shutdown_rx => {
                let actions = core.handle_event(MediatorEvent::BrowserClosed);
                dispatch_actions(&mut core, &mut clients, &browser_out_tx, actions);
                assert_eq!(clients.len(), core.pending_len());
                break;
            }
            maybe_msg = actor_rx.recv() => {
                let Some(msg) = maybe_msg else {
                    let actions = core.handle_event(MediatorEvent::BrowserClosed);
                    dispatch_actions(&mut core, &mut clients, &browser_out_tx, actions);
                    assert_eq!(clients.len(), core.pending_len());
                    break;
                };

                let now = now_sim(started_at);
                let actions = match msg {
                    ActorMsg::ClientRequest {
                        conn_id,
                        payload,
                        reply_tx,
                    } => {
                        let prev = clients.insert(conn_id, reply_tx);
                        assert!(prev.is_none(), "duplicate client connection id {conn_id}");
                        core.handle_event(MediatorEvent::ClientRequest {
                            conn_id,
                            payload,
                            now,
                        })
                    }
                    ActorMsg::ClientDisconnected { conn_id } => {
                        clients.remove(&conn_id);
                        core.handle_event(MediatorEvent::ClientDisconnected { conn_id })
                    }
                    ActorMsg::BrowserMessage { payload } => {
                        core.handle_event(MediatorEvent::BrowserMessage { payload, now })
                    }
                    ActorMsg::BrowserClosed => core.handle_event(MediatorEvent::BrowserClosed),
                };

                let should_stop =
                    dispatch_actions(&mut core, &mut clients, &browser_out_tx, actions);
                assert_eq!(clients.len(), core.pending_len());
                if should_stop {
                    break;
                }
            }
            _ = sleep_fut => {
                let deadline = next_deadline.expect("deadline sleep fired without deadline");
                let now = now_sim(started_at).max(deadline);
                let actions = core.handle_event(MediatorEvent::Tick { now });
                let should_stop =
                    dispatch_actions(&mut core, &mut clients, &browser_out_tx, actions);
                assert_eq!(clients.len(), core.pending_len());
                if should_stop {
                    break;
                }
            }
        }
    }
}

fn dispatch_actions(
    core: &mut MediatorCore,
    clients: &mut BTreeMap<ClientConnId, oneshot::Sender<Vec<u8>>>,
    browser_out_tx: &mpsc::Sender<Vec<u8>>,
    actions: Vec<MediatorAction>,
) -> bool {
    let mut should_stop = false;
    let mut browser_broken = false;

    for action in actions {
        match action {
            MediatorAction::SendToBrowser(payload) => {
                assert!(!payload.is_empty() && payload.len() <= MAX_EXTENSION_WRITE_LEN);
                match browser_out_tx.try_send(payload) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        log!("browser stdout queue full; triggering shutdown");
                        browser_broken = true;
                        should_stop = true;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        log!("browser stdout channel closed; triggering shutdown");
                        browser_broken = true;
                        should_stop = true;
                    }
                }
            }
            MediatorAction::SendToClient { conn_id, payload } => {
                assert!(!payload.is_empty() && payload.len() <= MAX_IPC_MESSAGE_LEN);
                if let Some(sender) = clients.remove(&conn_id) {
                    if sender.send(payload).is_err() {
                        log!("client {conn_id}: response receiver dropped before delivery");
                    }
                }
            }
            MediatorAction::CloseClient { conn_id } => {
                drop(clients.remove(&conn_id));
            }
            MediatorAction::Shutdown => {
                should_stop = true;
            }
        }
    }

    if browser_broken && !core.is_shutting_down() {
        let cleanup_actions = core.handle_event(MediatorEvent::BrowserClosed);
        for action in cleanup_actions {
            match action {
                MediatorAction::SendToClient { conn_id, payload } => {
                    assert!(!payload.is_empty() && payload.len() <= MAX_IPC_MESSAGE_LEN);
                    if let Some(sender) = clients.remove(&conn_id) {
                        if sender.send(payload).is_err() {
                            log!("client {conn_id}: response receiver dropped during shutdown");
                        }
                    }
                }
                MediatorAction::CloseClient { conn_id } => {
                    drop(clients.remove(&conn_id));
                }
                MediatorAction::Shutdown | MediatorAction::SendToBrowser(_) => {}
            }
        }
    }

    should_stop
}

async fn run_stdout_writer(
    mut browser_out_rx: mpsc::Receiver<Vec<u8>>,
    actor_tx: mpsc::Sender<ActorMsg>,
) {
    let mut stdout = tokio::io::stdout();
    while let Some(payload) = browser_out_rx.recv().await {
        let framed = match encode_frame(&payload, MAX_EXTENSION_WRITE_LEN) {
            Ok(framed) => framed,
            Err(error) => {
                log!("stdout frame encoding error: {error}");
                if actor_tx.send(ActorMsg::BrowserClosed).await.is_err() {
                    log!("actor already stopped after stdout frame error");
                }
                break;
            }
        };

        if let Err(error) = write_all_and_flush(&mut stdout, &framed).await {
            log!("stdout write error: {error}");
            if actor_tx.send(ActorMsg::BrowserClosed).await.is_err() {
                log!("actor already stopped after stdout write error");
            }
            break;
        }
    }
}

async fn run_stdin_reader(mode: FramingMode, actor_tx: mpsc::Sender<ActorMsg>) {
    let mut reader = BufReader::with_capacity(STDIN_BUF_CAPACITY, tokio::io::stdin());
    let mut decoder = FrameDecoder::new(mode, MAX_IPC_MESSAGE_LEN);

    loop {
        match read_next_frame(&mut reader, &mut decoder).await {
            Ok(payload) => {
                if actor_tx
                    .send(ActorMsg::BrowserMessage { payload })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Err(error) => {
                log!("stdin closed: {error}");
                if actor_tx.send(ActorMsg::BrowserClosed).await.is_err() {
                    log!("actor already stopped after stdin close");
                }
                break;
            }
        }
    }
}

async fn run_accept_loop(
    listener: UnixListener,
    actor_tx: mpsc::Sender<ActorMsg>,
    semaphore: Arc<Semaphore>,
    expected_uid: Option<u32>,
) {
    let mut next_conn_id: u64 = 0;

    loop {
        let permit = match Arc::clone(&semaphore).acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => {
                log!("client semaphore closed");
                break;
            }
        };

        match listener.accept().await {
            Ok((stream, _)) => {
                if let Some(uid) = expected_uid {
                    if let Err(reason) = verify_peer_uid(&stream, uid) {
                        log!("rejecting client connection: {reason}");
                        drop(stream);
                        drop(permit);
                        continue;
                    }
                }

                next_conn_id = next_conn_id.checked_add(1).expect("connection id overflow");
                let conn_id = ClientConnId(next_conn_id);
                let tx = actor_tx.clone();
                tokio::spawn(handle_client(conn_id, stream, tx, permit));
            }
            Err(error) => {
                log!("accept error: {error}");
                drop(permit);
                break;
            }
        }
    }
}

async fn handle_client(
    conn_id: ClientConnId,
    stream: UnixStream,
    actor_tx: mpsc::Sender<ActorMsg>,
    _permit: OwnedSemaphorePermit,
) {
    let (reader, mut writer) = stream.into_split();
    let mut buf_reader = BufReader::with_capacity(CLIENT_BUF_CAPACITY, reader);
    let mut decoder = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);

    let payload = match tokio::time::timeout(
        CLIENT_IO_TIMEOUT,
        read_next_frame(&mut buf_reader, &mut decoder),
    )
    .await
    {
        Ok(Ok(payload)) => payload,
        Ok(Err(ProtocolError::UnexpectedEof)) if decoder.is_idle() => {
            log!("client {conn_id} disconnected before sending request");
            return;
        }
        Ok(Err(error)) => {
            log!("client {conn_id} read error: {error}");
            return;
        }
        Err(_) => {
            log!("client {conn_id} timed out reading request");
            return;
        }
    };

    let (reply_tx, reply_rx) = oneshot::channel();
    if actor_tx
        .send(ActorMsg::ClientRequest {
            conn_id,
            payload,
            reply_tx,
        })
        .await
        .is_err()
    {
        log!("client {conn_id}: actor closed before accepting request");
        return;
    }

    let mut disconnect_guard = DisconnectGuard::new(conn_id, actor_tx);
    let reply_result = reply_rx.await;
    disconnect_guard.disarm();

    let reply_payload = match reply_result {
        Ok(payload) => payload,
        Err(_) => {
            log!("client {conn_id}: response channel closed without reply");
            return;
        }
    };

    let framed = match encode_frame(&reply_payload, MAX_IPC_MESSAGE_LEN) {
        Ok(framed) => framed,
        Err(error) => {
            log!("client {conn_id}: failed to frame response: {error}");
            return;
        }
    };

    match tokio::time::timeout(CLIENT_IO_TIMEOUT, write_all_and_flush(&mut writer, &framed)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log!("client {conn_id}: write error: {error}"),
        Err(_) => log!("client {conn_id}: timed out writing response"),
    }
}

async fn read_next_frame<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    decoder: &mut FrameDecoder,
) -> Result<Vec<u8>, ProtocolError> {
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return Err(ProtocolError::UnexpectedEof);
        }
        let (consumed, frame) = decoder.push_one(buf)?;
        assert!(consumed > 0 && consumed <= buf.len());
        reader.consume(consumed);
        if let Some(frame) = frame {
            return Ok(frame);
        }
    }
}

async fn write_all_and_flush<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
) -> io::Result<()> {
    writer.write_all(bytes).await?;
    writer.flush().await
}

fn now_sim(started_at: Instant) -> SimTime {
    let millis = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    SimTime(millis)
}

fn harden_socket_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn expected_peer_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        Some(rustab_protocol::effective_uid())
    }

    #[cfg(not(unix))]
    {
        None
    }
}

fn verify_peer_uid(stream: &UnixStream, expected_uid: u32) -> Result<(), String> {
    let actual_uid =
        peer_uid(stream).map_err(|error| format!("peer credential check failed: {error}"))?;
    if actual_uid != expected_uid {
        return Err(format!(
            "peer uid {actual_uid} does not match expected uid {expected_uid}"
        ));
    }
    Ok(())
}

#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;

    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(euid)
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;

    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short SO_PEERCRED payload",
        ));
    }
    Ok(cred.uid)
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    stream.peer_cred().map(|cred| cred.uid())
}

fn detect_browser() -> BrowserKind {
    let args: Vec<String> = std::env::args().collect();
    let parents = parent_executables();
    detect_browser_from_launch_context(&args, &parents)
}

#[cfg(target_os = "linux")]
fn parent_executables() -> Vec<String> {
    let ppid = unsafe { libc::getppid() };
    if ppid <= 0 {
        return Vec::new();
    }

    let mut names = Vec::new();
    if let Ok(exe) = std::fs::read_link(format!("/proc/{ppid}/exe")) {
        if let Some(value) = exe.to_str() {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                names.push(trimmed.to_string());
            }
        }
    }
    if let Ok(comm) = std::fs::read_to_string(format!("/proc/{ppid}/comm")) {
        let trimmed = comm.trim();
        if !trimmed.is_empty() {
            names.push(trimmed.to_string());
        }
    }
    names
}

#[cfg(target_os = "macos")]
const MAX_PARENT_CHAIN_DEPTH: usize = 16;

#[cfg(target_os = "macos")]
fn parent_executables() -> Vec<String> {
    parent_executables_macos()
}

#[cfg(target_os = "macos")]
fn parent_executables_macos() -> Vec<String> {
    let mut pid = unsafe { libc::getppid() };
    let mut names = Vec::with_capacity(MAX_PARENT_CHAIN_DEPTH);
    let mut seen: [libc::pid_t; MAX_PARENT_CHAIN_DEPTH] = [0; MAX_PARENT_CHAIN_DEPTH];
    let mut path_buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let bsd_info_size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>())
        .expect("proc_bsdinfo size fits in c_int");
    let path_buf_len = u32::try_from(path_buf.len()).expect("PROC_PIDPATHINFO_MAXSIZE fits in u32");

    for seen_len in 0..MAX_PARENT_CHAIN_DEPTH {
        if pid <= 1 || seen[..seen_len].contains(&pid) {
            break;
        }
        seen[seen_len] = pid;

        let path_len = unsafe {
            libc::proc_pidpath(
                pid,
                path_buf.as_mut_ptr().cast::<libc::c_void>(),
                path_buf_len,
            )
        };

        let mut recorded_path = false;
        if path_len > 0 {
            let len = (path_len as usize).min(path_buf.len());
            let slice = &path_buf[..len];
            let nul_end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            let text = String::from_utf8_lossy(&slice[..nul_end]);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                names.push(trimmed.to_owned());
                recorded_path = true;
            }
        }

        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let rc = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast::<libc::c_void>(),
                bsd_info_size,
            )
        };
        if rc != bsd_info_size {
            break;
        }

        let info = unsafe { info.assume_init() };
        if !recorded_path {
            if let Some(name) =
                c_char_slice_to_str(&info.pbi_name).or_else(|| c_char_slice_to_str(&info.pbi_comm))
            {
                names.push(name.to_owned());
            }
        }

        let Ok(next_pid) = libc::pid_t::try_from(info.pbi_ppid) else {
            break;
        };
        if next_pid <= 1 || next_pid == pid {
            break;
        }
        pid = next_pid;
    }

    names
}

#[cfg(target_os = "macos")]
fn c_char_slice_to_str(buf: &[libc::c_char]) -> Option<&str> {
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len()) };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let trimmed = std::str::from_utf8(&bytes[..end]).ok()?.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn parent_executables() -> Vec<String> {
    let ppid = unsafe { libc::getppid() };
    if ppid <= 0 {
        return Vec::new();
    }

    let ppid = ppid.to_string();
    for ps in ["/bin/ps", "/usr/bin/ps", "ps"] {
        let output = match std::process::Command::new(ps)
            .args(["-o", "comm=", "-p"])
            .arg(&ppid)
            .output()
        {
            Ok(output) if output.status.success() => output,
            _ => continue,
        };

        let command = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !command.is_empty() {
            return vec![command];
        }
    }

    Vec::new()
}

#[cfg(not(unix))]
fn parent_executables() -> Vec<String> {
    Vec::new()
}

fn cleanup_stale_sockets(dir: &Path) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            log!(
                "failed to read socket dir {} for stale cleanup: {error}",
                dir.display()
            );
            return;
        }
    };

    for entry_result in entries {
        let entry = match entry_result {
            Ok(entry) => entry,
            Err(error) => {
                log!("failed to read socket dir entry: {error}");
                continue;
            }
        };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Some(descriptor) = SocketDescriptor::parse_filename(name) {
            if !is_pid_alive(descriptor.pid) {
                log!("removing stale socket for pid {}", descriptor.pid);
                if let Err(error) = std::fs::remove_file(&path) {
                    if error.kind() != io::ErrorKind::NotFound {
                        log!("failed to remove stale socket {}: {error}", path.display());
                    }
                }
            }
        }
    }
}
