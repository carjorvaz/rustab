pub mod cli;
pub mod client;
pub mod doctor;
pub mod input;
pub mod install;
pub mod listing;
pub mod output;
pub mod plist_codec;
pub mod synced;
pub mod synced_command;

pub use crate::cli::{Cli, CliParseError, CliParseErrorKind, Command, OutputFormat, SyncedCommand};
pub use crate::client::{
    decode_rpc_response, discover_sockets, discover_sockets_in, resolve_socket, send_rpc,
    socket_for_raw_window_id, BoxFuture, BrowserSocket, RpcTransport, UnixRpcTransport,
};
pub use crate::doctor::{
    check_browser_socket, check_connected_browsers, cmd_doctor, cmd_doctor_with, run_doctor,
    validate_manifest, DiagnosticEntry, DiagnosticLevel, DoctorEnv, DoctorReport,
    MAX_MANIFEST_BYTES,
};
pub use crate::input::{
    collect_tab_ids, collect_tab_ids_from_reader, parse_browser_filter, parse_move_index,
    parse_tab_ids, parse_window_arg, MoveIndex, MoveTarget, NonEmpty, WindowArg, MAX_STDIN_BYTES,
};
pub use crate::install::{
    build_manifest, cmd_install, cmd_install_in, has_browser_profile, has_browser_profile_dir,
    manifest_extension_allowlist, manifest_target_dirs, primary_manifest_path,
    validate_chrome_extension_id, ChromeExtensionIdSource, InstallSummary, InstalledManifest,
};
pub use crate::listing::{
    fetch_tab_listings, fetch_window_listings, inventory_delta, sort_tab_listings,
    sort_window_listings, write_tab_listings_json, write_tab_listings_tsv,
    write_window_listings_json, write_window_listings_tsv, FetchOutput, InventoryDelta,
    InventorySnapshot, TabListing, TabListingJson, VerifyOutcome, WindowListing, WindowListingJson,
};
pub use crate::output::{write_json, write_tsv_row};
pub use crate::plist_codec::{
    parse_plist, PlistDate, PlistError, PlistValue, APPLE_EPOCH_UNIX_SECS, MAX_NESTING_DEPTH,
    MAX_OBJECT_COUNT, MAX_PLIST_BYTES,
};
pub use crate::synced::{
    list_synced_tabs, list_synced_tabs_from_home, parse_orion_current_session_state,
    parse_orion_synced_snapshot, SyncedSource, SyncedTab, MAX_SYNCED_FILE_BYTES,
};
pub use crate::synced_command::{
    cmd_synced_list, cmd_synced_list_from_home, sort_synced_tabs, write_synced_tabs, SyncedTabJson,
};

use crate::output::{write_tsv_field, OUTPUT_BUF_CAPACITY};
use rustab_protocol::{
    format_tab_id, ActivateTabResult, BatchItemFailure, BrowserKind, CloseTabsResult,
    InstanceScope, MediatorPid, MoveTabsResult, OpenTabResult, ProtocolError, RpcCall, RpcError,
    RpcErrorCode, RpcRequest, TabId, TabInfo, TabRef, WindowId, DEFAULT_REQUEST_ID,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use tokio::task::JoinSet;

#[derive(Debug)]
pub enum CliError {
    Protocol(ProtocolError),
    Rpc {
        browser: BrowserKind,
        pid: MediatorPid,
        error: RpcError,
    },
    Transport {
        browser: BrowserKind,
        pid: MediatorPid,
        reason: String,
    },
    Timeout {
        browser: BrowserKind,
        pid: MediatorPid,
        timeout: Duration,
    },
    NoBrowsersConnected {
        filter: Option<BrowserKind>,
    },
    UnknownBrowser(String),
    SocketNotFound {
        browser: BrowserKind,
        scope: InstanceScope,
    },
    AmbiguousBrowser {
        browser: BrowserKind,
    },
    AmbiguousRawWindowId,
    CrossBrowserMove,
    InvalidInput(String),
    TargetTabNotFound(TabId),
    InputLimitExceeded {
        max_bytes: usize,
    },
    FileTooLarge {
        path: PathBuf,
        len: u64,
        max: u64,
    },
    UnsupportedSyncedBrowser(String),
    UnsupportedPlatform(&'static str),
    MissingHomeDir,
    MediatorNotFound,
    NoBrowsersDetected,
    InvalidChromeExtensionId(String),
    SyncedParse {
        path: PathBuf,
        reason: String,
    },
    Io(io::Error),
}

impl CliError {
    pub fn rpc_error_code(&self) -> Option<RpcErrorCode> {
        match self {
            Self::Rpc { error, .. } => Some(error.code),
            Self::Protocol(ProtocolError::Rpc(error)) => Some(error.code),
            _ => None,
        }
    }

    pub fn short_reason(&self) -> String {
        match self {
            Self::Rpc { error, .. } => error.to_string(),
            Self::Transport { reason, .. } => reason.clone(),
            Self::Timeout { .. } => "timeout".to_string(),
            other => other.to_string(),
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(error) => write!(f, "{error}"),
            Self::Rpc {
                browser,
                pid,
                error,
            } => write!(f, "{browser} (pid {pid}): {error}"),
            Self::Transport {
                browser,
                pid,
                reason,
            } => write!(f, "{browser} (pid {pid}): {reason}"),
            Self::Timeout { browser, pid, .. } => write!(f, "{browser} (pid {pid}): timeout"),
            Self::NoBrowsersConnected {
                filter: Some(browser),
            } => write!(f, "No browsers connected matching '{browser}'"),
            Self::NoBrowsersConnected { filter: None } => write!(
                f,
                "No browsers connected. Is the extension installed and rustab-mediator running?"
            ),
            Self::UnknownBrowser(name) => write!(f, "Unknown browser: '{name}'"),
            Self::SocketNotFound {
                browser,
                scope: InstanceScope::Pinned(pid),
            } => write!(
                f,
                "No browser connected for prefix '{}' with pid {pid}",
                browser.prefix()
            ),
            Self::SocketNotFound {
                browser,
                scope: InstanceScope::LegacySingleInstance,
            } => write!(f, "No browser connected for prefix '{}'", browser.prefix()),
            Self::AmbiguousBrowser { browser } => write!(
                f,
                "Multiple browsers connected for prefix '{}'. Use the full tab ID from `rustab list`.",
                browser.prefix()
            ),
            Self::AmbiguousRawWindowId => write!(
                f,
                "Raw window IDs are ambiguous across multiple browser instances. Use a scoped window ID from `rustab windows`."
            ),
            Self::CrossBrowserMove => write!(f, "Cannot move tabs across browser instances."),
            Self::InvalidInput(message) => f.write_str(message),
            Self::TargetTabNotFound(tab_id) => write!(f, "target tab {tab_id} was not found"),
            Self::InputLimitExceeded { max_bytes } => {
                write!(f, "stdin input exceeded maximum limit of {max_bytes} bytes")
            }
            Self::FileTooLarge { path, len, max } => write!(
                f,
                "file {} size {len} exceeds maximum {max} bytes",
                path.display()
            ),
            Self::UnsupportedSyncedBrowser(name) => {
                write!(f, "Synced tabs are not supported for browser '{name}' yet")
            }
            Self::UnsupportedPlatform(message) => f.write_str(message),
            Self::MissingHomeDir => f.write_str("$HOME not set"),
            Self::MediatorNotFound => {
                f.write_str("Could not find rustab-mediator. Use --mediator-path to specify.")
            }
            Self::NoBrowsersDetected => {
                f.write_str("No browsers detected. Check that browser config directories exist.")
            }
            Self::InvalidChromeExtensionId(id) => write!(
                f,
                "Invalid Chrome extension ID '{id}': expected 32 lowercase characters in 'a'..='p'"
            ),
            Self::SyncedParse { path, reason } => {
                write!(f, "{}: {reason}", path.display())
            }
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol(error) => Some(error),
            Self::Rpc { error, .. } => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for CliError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ProtocolError> for CliError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenTarget<'a> {
    SpecificWindow(&'a BrowserSocket, WindowId),
    FirstResponsive(&'a [BrowserSocket]),
}

pub async fn cmd_list(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
    format: OutputFormat,
    browser_filter: Option<BrowserKind>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    if sockets.is_empty() {
        return Err(CliError::NoBrowsersConnected {
            filter: browser_filter,
        });
    }

    let output = fetch_tab_listings(transport, sockets).await;
    for (_, error) in &output.errors {
        writeln!(stderr, "{error}")?;
    }
    if output.successes == 0 {
        return Ok(ExitCode::FAILURE);
    }

    match format {
        OutputFormat::Json => write_tab_listings_json(stdout, &output.items)?,
        OutputFormat::Tsv => write_tab_listings_tsv(stdout, &output.items)?,
    }

    Ok(ExitCode::SUCCESS)
}

pub async fn cmd_windows(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
    format: OutputFormat,
    browser_filter: Option<BrowserKind>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    if sockets.is_empty() {
        return Err(CliError::NoBrowsersConnected {
            filter: browser_filter,
        });
    }

    let output = fetch_window_listings(transport, sockets).await;
    for (_, error) in &output.errors {
        writeln!(stderr, "{error}")?;
    }
    if output.successes == 0 {
        return Ok(ExitCode::FAILURE);
    }

    match format {
        OutputFormat::Json => write_window_listings_json(stdout, &output.items)?,
        OutputFormat::Tsv => write_window_listings_tsv(stdout, &output.items)?,
    }

    Ok(ExitCode::SUCCESS)
}

pub async fn cmd_close(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
    tab_refs: NonEmpty<TabRef>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    let mut by_socket: BTreeMap<(BrowserKind, MediatorPid), (BrowserSocket, Vec<TabId>)> =
        BTreeMap::new();
    let mut reported_unresolved: BTreeSet<(BrowserKind, InstanceScope)> = BTreeSet::new();
    let mut total_requested = 0u64;
    let mut had_error = false;

    for tab_ref in tab_refs.iter() {
        total_requested = total_requested.saturating_add(1);
        match resolve_socket(sockets, tab_ref.browser, tab_ref.scope) {
            Ok(sock) => {
                by_socket
                    .entry((sock.browser, sock.pid))
                    .or_insert_with(|| (sock.clone(), Vec::new()))
                    .1
                    .push(tab_ref.tab_id);
            }
            Err(error) => {
                had_error = true;
                if reported_unresolved.insert((tab_ref.browser, tab_ref.scope)) {
                    writeln!(stderr, "{error}")?;
                }
            }
        }
    }

    let mut join_set = JoinSet::new();
    for (_, (sock, ids)) in by_socket {
        let timeout = transport.client_timeout(sock.browser);
        let request = RpcRequest::new(RpcCall::CloseTabs { tab_ids: ids });
        let fut = transport.send_raw(&sock, request, timeout);
        join_set.spawn(async move {
            let result = match fut.await {
                Ok(frame) => {
                    decode_rpc_response::<CloseTabsResult>(&frame, &sock, DEFAULT_REQUEST_ID)
                }
                Err(error) => Err(error),
            };
            (sock, result)
        });
    }

    let mut completed = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(outcome) => completed.push(outcome),
            Err(join_error) => {
                if join_error.is_panic() {
                    std::panic::resume_unwind(join_error.into_panic());
                }
            }
        }
    }

    completed.sort_by(|(left, _), (right, _)| left.cmp(right));

    let mut total_closed = 0u64;
    let mut close_failures: Vec<BatchItemFailure> = Vec::new();

    for (_, result) in completed {
        match result {
            Ok(close_result) => {
                total_closed = total_closed.saturating_add(close_result.closed);
                close_failures.extend(close_result.failed);
            }
            Err(error) => {
                writeln!(stderr, "{error}")?;
                had_error = true;
            }
        }
    }

    writeln!(stdout, "closed {total_closed}/{total_requested}")?;
    if !close_failures.is_empty() {
        let mut err_buf = BufWriter::with_capacity(OUTPUT_BUF_CAPACITY, stderr);
        for failure in &close_failures {
            writeln!(&mut err_buf, "failed {}: {}", failure.id, failure.error)?;
        }
        err_buf.flush()?;
    }

    if had_error || !close_failures.is_empty() {
        Ok(ExitCode::FAILURE)
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn require_same_browser_instance(
    source: &BrowserSocket,
    target: &BrowserSocket,
) -> Result<(), CliError> {
    if source == target {
        Ok(())
    } else {
        Err(CliError::CrossBrowserMove)
    }
}

async fn tab_window_id(
    transport: &dyn RpcTransport,
    sock: &BrowserSocket,
    tab_id: TabId,
) -> Result<WindowId, CliError> {
    let tabs: Vec<TabInfo> = send_rpc(transport, sock, RpcRequest::new(RpcCall::ListTabs)).await?;
    tabs.into_iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| tab.window_id)
        .ok_or(CliError::TargetTabNotFound(tab_id))
}

pub async fn resolve_target_window_id(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
    source_socket: &BrowserSocket,
    target: MoveTarget,
) -> Result<WindowId, CliError> {
    match target {
        MoveTarget::Window(WindowArg::Raw(window_id)) => Ok(window_id),
        MoveTarget::Window(WindowArg::Scoped(window_ref)) => {
            let target_socket = resolve_socket(sockets, window_ref.browser, window_ref.scope)?;
            require_same_browser_instance(source_socket, target_socket)?;
            Ok(window_ref.window_id)
        }
        MoveTarget::Tab(target_tab_ref) => {
            let target_socket =
                resolve_socket(sockets, target_tab_ref.browser, target_tab_ref.scope)?;
            require_same_browser_instance(source_socket, target_socket)?;
            tab_window_id(transport, target_socket, target_tab_ref.tab_id).await
        }
    }
}

pub async fn verify_move_inventory(
    transport: &dyn RpcTransport,
    sock: &BrowserSocket,
    before: &InventorySnapshot,
    requested_ids: &[TabId],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<VerifyOutcome, CliError> {
    let after: Vec<TabInfo> = send_rpc(transport, sock, RpcRequest::new(RpcCall::ListTabs)).await?;
    let delta = inventory_delta(&before.tabs, &after, requested_ids);

    writeln!(
        stdout,
        "verify: inventory {} -> {} (lost {}, gained {})",
        delta.before_count,
        delta.after_count,
        delta.lost.len(),
        delta.gained.len()
    )?;
    if !delta.lost.is_empty() || !delta.gained.is_empty() || !delta.missing_requested.is_empty() {
        let mut err_buf = BufWriter::with_capacity(OUTPUT_BUF_CAPACITY, stderr);
        for tab in &delta.lost {
            write!(
                &mut err_buf,
                "verify: lost {}.{}.{}\t",
                sock.browser.prefix(),
                sock.pid,
                tab.id
            )?;
            write_tsv_field(&mut err_buf, tab.title.as_str())?;
            err_buf.write_all(b"\t")?;
            write_tsv_field(&mut err_buf, tab.url.as_str())?;
            err_buf.write_all(b"\n")?;
        }
        for tab in &delta.gained {
            write!(
                &mut err_buf,
                "verify: gained {}.{}.{}\t",
                sock.browser.prefix(),
                sock.pid,
                tab.id
            )?;
            write_tsv_field(&mut err_buf, tab.title.as_str())?;
            err_buf.write_all(b"\t")?;
            write_tsv_field(&mut err_buf, tab.url.as_str())?;
            err_buf.write_all(b"\n")?;
        }
        if !delta.missing_requested.is_empty() {
            writeln!(
                &mut err_buf,
                "verify: {} requested tab(s) missing after move",
                delta.missing_requested.len()
            )?;
        }
        err_buf.flush()?;
        if !delta.missing_requested.is_empty() {
            return Ok(VerifyOutcome::Discrepancies(delta));
        }
    }

    Ok(VerifyOutcome::Clean)
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_move(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
    tab_refs: NonEmpty<TabRef>,
    target: MoveTarget,
    index: MoveIndex,
    verify: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    let wire_index = index.to_wire_index()?;
    let source_socket = resolve_socket(sockets, tab_refs.head.browser, tab_refs.head.scope)?;

    let mut raw_tab_ids = Vec::with_capacity(tab_refs.len());
    raw_tab_ids.push(tab_refs.head.tab_id);

    for tab_ref in &tab_refs.tail {
        let sock = resolve_socket(sockets, tab_ref.browser, tab_ref.scope)?;
        require_same_browser_instance(source_socket, sock)?;
        raw_tab_ids.push(tab_ref.tab_id);
    }

    let target_window_id =
        resolve_target_window_id(transport, sockets, source_socket, target).await?;

    let pre_move_snapshot = if verify {
        let tabs: Vec<TabInfo> =
            send_rpc(transport, source_socket, RpcRequest::new(RpcCall::ListTabs)).await?;
        Some(InventorySnapshot { tabs })
    } else {
        None
    };

    let request = RpcRequest::new(RpcCall::MoveTabs {
        tab_ids: raw_tab_ids.clone(),
        window_id: target_window_id,
        index: Some(wire_index),
    });

    match send_rpc::<MoveTabsResult>(transport, source_socket, request).await {
        Ok(result) => {
            writeln!(stdout, "moved {}/{}", result.moved, raw_tab_ids.len())?;
            if !result.failed.is_empty() {
                let mut err_buf = BufWriter::with_capacity(OUTPUT_BUF_CAPACITY, &mut *stderr);
                for failure in &result.failed {
                    writeln!(&mut err_buf, "failed {}: {}", failure.id, failure.error)?;
                }
                err_buf.flush()?;
            }

            let mut failed = !result.failed.is_empty();
            if let Some(before) = &pre_move_snapshot {
                match verify_move_inventory(
                    transport,
                    source_socket,
                    before,
                    &raw_tab_ids,
                    stdout,
                    stderr,
                )
                .await
                {
                    Ok(VerifyOutcome::Clean) => {}
                    Ok(VerifyOutcome::Discrepancies(_)) => failed = true,
                    Err(error) => {
                        writeln!(stderr, "{error}")?;
                        failed = true;
                    }
                }
            }

            if failed {
                Ok(ExitCode::FAILURE)
            } else {
                Ok(ExitCode::SUCCESS)
            }
        }
        Err(error) => {
            writeln!(stderr, "{error}")?;
            if let Some(before) = &pre_move_snapshot {
                if let Err(verify_error) = verify_move_inventory(
                    transport,
                    source_socket,
                    before,
                    &raw_tab_ids,
                    stdout,
                    stderr,
                )
                .await
                {
                    writeln!(stderr, "{verify_error}")?;
                }
            }
            Ok(ExitCode::FAILURE)
        }
    }
}

pub async fn cmd_activate(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
    tab_ref: TabRef,
) -> Result<ExitCode, CliError> {
    let sock = resolve_socket(sockets, tab_ref.browser, tab_ref.scope)?;
    let request = RpcRequest::new(RpcCall::ActivateTab {
        tab_id: tab_ref.tab_id,
    });
    let _result: ActivateTabResult = send_rpc(transport, sock, request).await?;
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_open(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
    url: &str,
    browser_filter: Option<BrowserKind>,
    window: Option<WindowArg>,
    index: Option<usize>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    if sockets.is_empty() {
        return Err(CliError::NoBrowsersConnected {
            filter: browser_filter,
        });
    }

    let target = match window {
        Some(WindowArg::Raw(window_id)) => {
            let sock = socket_for_raw_window_id(sockets)?;
            OpenTarget::SpecificWindow(sock, window_id)
        }
        Some(WindowArg::Scoped(window_ref)) => {
            let sock = resolve_socket(sockets, window_ref.browser, window_ref.scope)?;
            OpenTarget::SpecificWindow(sock, window_ref.window_id)
        }
        None => OpenTarget::FirstResponsive(sockets),
    };

    match target {
        OpenTarget::SpecificWindow(sock, window_id) => {
            let request = RpcRequest::new(RpcCall::OpenTab {
                url: url.to_string(),
                window_id: Some(window_id),
                active: None,
                index,
            });
            let tab: OpenTabResult = send_rpc(transport, sock, request).await?;
            writeln!(stdout, "{}", format_tab_id(sock.browser, sock.pid, tab.id))?;
            Ok(ExitCode::SUCCESS)
        }
        OpenTarget::FirstResponsive(candidates) => {
            let mut errors = Vec::new();
            for sock in candidates {
                let request = RpcRequest::new(RpcCall::OpenTab {
                    url: url.to_string(),
                    window_id: None,
                    active: None,
                    index,
                });
                match send_rpc::<OpenTabResult>(transport, sock, request).await {
                    Ok(tab) => {
                        writeln!(stdout, "{}", format_tab_id(sock.browser, sock.pid, tab.id))?;
                        return Ok(ExitCode::SUCCESS);
                    }
                    Err(error) => errors.push(error),
                }
            }

            for error in errors {
                writeln!(stderr, "{error}")?;
            }
            Ok(ExitCode::FAILURE)
        }
    }
}

pub fn cmd_clients(
    sockets: &[BrowserSocket],
    stdout: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    if sockets.is_empty() {
        return Err(CliError::NoBrowsersConnected { filter: None });
    }

    let mut out_buf = BufWriter::with_capacity(OUTPUT_BUF_CAPACITY, stdout);
    for sock in sockets {
        writeln!(
            &mut out_buf,
            "{}\t{}\t{}\t{}",
            sock.browser.prefix(),
            sock.browser,
            sock.pid,
            sock.path.display()
        )?;
    }
    out_buf.flush()?;

    Ok(ExitCode::SUCCESS)
}
