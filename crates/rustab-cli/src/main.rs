mod cli;
mod client;
mod doctor;
mod input;
mod install;
mod listing;
mod output;
mod synced;
mod synced_command;

use crate::cli::{Cli, Command, OutputFormat, SyncedCommand};
use crate::client::{
    discover_sockets, resolve_socket, send_rpc, socket_for_raw_window_id, BrowserSocket,
};
use crate::doctor::cmd_doctor;
use crate::input::{
    collect_tab_ids, parse_tab_ids, parse_window_arg, validate_move_index, validate_open_index,
    WindowArg,
};
use crate::install::cmd_install;
use crate::output::print_json;
use crate::synced_command::cmd_synced_list;
use clap::Parser;
use rustab_protocol::{
    browser_prefix, format_tab_id, parse_tab_id, RpcRequest, TabInfo, ACTIVATE_TAB_METHOD,
    CLOSE_TABS_METHOD, LIST_TABS_METHOD, MOVE_TABS_METHOD, OPEN_TAB_METHOD,
};
use serde_json::{json, Value};

#[tokio::main]
async fn main() {
    reset_sigpipe();

    let cli = Cli::parse();

    let code = match cli.command {
        Command::List { format, browser } => cmd_list(&format, browser.as_deref()).await,
        Command::Windows { format, browser } => cmd_windows(&format, browser.as_deref()).await,
        Command::Close { tab_ids } => cmd_close(tab_ids).await,
        Command::Move {
            to_window,
            to_tab,
            index,
            verify,
            tab_ids,
        } => {
            cmd_move(
                tab_ids,
                to_window.as_deref(),
                to_tab.as_deref(),
                index,
                verify,
            )
            .await
        }
        Command::Activate { tab_id } => cmd_activate(&tab_id).await,
        Command::Open {
            url,
            browser,
            window,
            index,
        } => cmd_open(&url, browser.as_deref(), window.as_deref(), index).await,
        Command::Clients => cmd_clients(),
        Command::Doctor {
            browser,
            chrome_extension_id,
        } => cmd_doctor(browser.as_deref(), chrome_extension_id.as_deref()).await,
        Command::Synced { command } => match command {
            SyncedCommand::List {
                format,
                browser,
                archived,
            } => cmd_synced_list(&format, browser.as_deref(), archived),
        },
        Command::Install {
            mediator_path,
            chrome_extension_id,
        } => cmd_install(mediator_path, chrome_extension_id),
    };

    std::process::exit(code);
}

fn reset_sigpipe() {
    // Rust ignores SIGPIPE by default. Resetting it lets `rustab list | head`
    // exit quietly instead of panicking when the downstream reader closes.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

async fn tab_window_id(sock: &BrowserSocket, tab_id: u64) -> Result<u64, String> {
    let tabs: Vec<TabInfo> = send_rpc(sock, &RpcRequest::new(LIST_TABS_METHOD, json!({}))).await?;

    tabs.into_iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| tab.window_id)
        .ok_or_else(|| format!("target tab {tab_id} was not found"))
}

async fn cmd_list(format: &OutputFormat, browser_filter: Option<&str>) -> i32 {
    let sockets = discover_sockets(browser_filter);

    if sockets.is_empty() {
        eprintln!("No browsers connected. Is the extension installed and rustab-mediator running?");
        return 1;
    }

    let Some(mut all_tabs) = listing::fetch_tab_listings(&sockets).await else {
        return 1;
    };
    listing::sort_tab_listings(&mut all_tabs);

    match format {
        OutputFormat::Json => {
            if let Err(error) = print_json(&listing::tab_listings_json(&all_tabs)) {
                eprintln!("{error}");
                return 1;
            }
        }
        OutputFormat::Tsv => {
            if let Err(error) = listing::print_tab_listings_tsv(&all_tabs) {
                eprintln!("failed to write TSV: {error}");
                return 1;
            }
        }
    }

    0
}

async fn cmd_windows(format: &OutputFormat, browser_filter: Option<&str>) -> i32 {
    let sockets = discover_sockets(browser_filter);

    if sockets.is_empty() {
        eprintln!("No browsers connected. Is the extension installed and rustab-mediator running?");
        return 1;
    }

    let Some(mut all_windows) = listing::fetch_window_listings(&sockets).await else {
        return 1;
    };

    listing::sort_window_listings(&mut all_windows);

    match format {
        OutputFormat::Json => {
            if let Err(error) = print_json(&listing::window_listings_json(&all_windows)) {
                eprintln!("{error}");
                return 1;
            }
        }
        OutputFormat::Tsv => {
            if let Err(error) = listing::print_window_listings_tsv(&all_windows) {
                eprintln!("failed to write TSV: {error}");
                return 1;
            }
        }
    }

    0
}

async fn cmd_close(tab_ids: Vec<String>) -> i32 {
    let tab_ids = collect_tab_ids(tab_ids);

    if tab_ids.is_empty() {
        eprintln!("No tab IDs provided. Pass as arguments or pipe from `rustab list`.");
        return 1;
    }

    let tab_refs = match parse_tab_ids(&tab_ids) {
        Ok(tab_refs) => tab_refs,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };

    let mut by_socket: std::collections::BTreeMap<(String, Option<u32>), Vec<u64>> =
        std::collections::BTreeMap::new();

    for tab_ref in tab_refs {
        by_socket
            .entry((tab_ref.prefix.to_string(), tab_ref.mediator_pid))
            .or_default()
            .push(tab_ref.tab_id);
    }

    let sockets = discover_sockets(None);
    let mut failed = false;
    let mut total_closed = 0u64;
    let mut total_requested = 0u64;
    let mut close_failures: Vec<(u64, String)> = Vec::new();

    for ((prefix, mediator_pid), ids) in &by_socket {
        total_requested += ids.len() as u64;
        let sock = match resolve_socket(&sockets, prefix, *mediator_pid) {
            Ok(sock) => sock,
            Err(err) => {
                eprintln!("{err}");
                failed = true;
                continue;
            }
        };

        let request = RpcRequest::new(CLOSE_TABS_METHOD, json!({"tab_ids": ids}));
        match send_rpc::<Value>(sock, &request).await {
            Ok(result) => {
                total_closed += result
                    .get("closed")
                    .and_then(Value::as_u64)
                    .unwrap_or(ids.len() as u64);
                close_failures.extend(batch_failures(&result));
            }
            Err(error) => {
                eprintln!("{} (pid {}): {error}", sock.browser, sock.pid);
                failed = true;
            }
        }
    }

    println!("closed {total_closed}/{total_requested}");
    for (id, error) in &close_failures {
        eprintln!("failed {id}: {error}");
    }

    i32::from(failed || !close_failures.is_empty())
}

fn require_same_browser_instance(
    source: &BrowserSocket,
    target: &BrowserSocket,
) -> Result<(), &'static str> {
    if source == target {
        Ok(())
    } else {
        Err("Cannot move tabs across browser instances.")
    }
}

/// Resolve the target window ID for a move operation from `--to-window` or `--to-tab`.
async fn resolve_target_window_id(
    sockets: &[BrowserSocket],
    source_socket: &BrowserSocket,
    to_window: Option<&str>,
    to_tab: Option<&str>,
) -> Result<u64, String> {
    match (to_window, to_tab) {
        (Some(window_arg), _) => match parse_window_arg(window_arg)? {
            WindowArg::Raw(window_id) => Ok(window_id),
            WindowArg::Scoped(window_ref) => {
                let target_socket =
                    resolve_socket(sockets, window_ref.prefix, window_ref.mediator_pid)
                        .map_err(|e| e.to_string())?;
                require_same_browser_instance(source_socket, target_socket)
                    .map_err(|e| e.to_string())?;
                Ok(window_ref.window_id)
            }
        },
        (_, Some(tab_id)) => {
            let target_tab_ref = parse_tab_id(tab_id).ok_or_else(|| {
                format!("Invalid tab ID format: {tab_id} (expected prefix.pid.id, e.g. c.4242.123)")
            })?;
            let target_socket =
                resolve_socket(sockets, target_tab_ref.prefix, target_tab_ref.mediator_pid)
                    .map_err(|e| e.to_string())?;
            require_same_browser_instance(source_socket, target_socket)
                .map_err(|e| e.to_string())?;
            tab_window_id(target_socket, target_tab_ref.tab_id)
                .await
                .map_err(|error| {
                    format!(
                        "{} (pid {}): {error}",
                        target_socket.browser, target_socket.pid
                    )
                })
        }
        _ => Err("A target is required. Pass --to-window or --to-tab.".to_string()),
    }
}

/// Resolve a window argument to (socket, window_id).
fn resolve_window_socket<'a>(
    sockets: &'a [BrowserSocket],
    window_arg: &str,
) -> Result<(&'a BrowserSocket, u64), String> {
    match parse_window_arg(window_arg)? {
        WindowArg::Raw(window_id) => {
            socket_for_raw_window_id(sockets).map(|sock| (sock, window_id))
        }
        WindowArg::Scoped(window_ref) => {
            resolve_socket(sockets, window_ref.prefix, window_ref.mediator_pid)
                .map(|sock| (sock, window_ref.window_id))
        }
    }
}

/// Extract per-item `{id, error}` failures from a batch move/close result.
///
/// Tolerant of older extensions that omit the `failed` field and of malformed
/// individual entries.
fn batch_failures(result: &Value) -> Vec<(u64, String)> {
    result
        .get("failed")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|failure| {
            let id = failure.get("id").and_then(Value::as_u64)?;
            let error = failure.get("error").and_then(Value::as_str)?;
            Some((id, error.to_string()))
        })
        .collect()
}

/// Diff the browser inventory around a move and print the result.
///
/// Returns `true` when verification could not complete (after-list fetch
/// error) or a requested tab is missing from the after-list.
async fn verify_move_inventory(
    sock: &BrowserSocket,
    before: &[TabInfo],
    requested_ids: &[u64],
) -> bool {
    let after: Vec<TabInfo> =
        match send_rpc(sock, &RpcRequest::new(LIST_TABS_METHOD, json!({}))).await {
            Ok(after) => after,
            Err(error) => {
                eprintln!("{} (pid {}): {error}", sock.browser, sock.pid);
                return true;
            }
        };

    let (lost, gained) = listing::inventory_delta(before, &after);
    println!(
        "verify: inventory {} -> {} (lost {}, gained {})",
        before.len(),
        after.len(),
        lost.len(),
        gained.len()
    );
    let prefix = browser_prefix(&sock.browser);
    for tab in &lost {
        eprintln!(
            "verify: lost {}\t{}\t{}",
            format_tab_id(prefix, sock.pid, tab.id),
            tab.title,
            tab.url
        );
    }
    for tab in &gained {
        eprintln!(
            "verify: gained {}\t{}\t{}",
            format_tab_id(prefix, sock.pid, tab.id),
            tab.title,
            tab.url
        );
    }

    let after_ids: std::collections::HashSet<u64> = after.iter().map(|tab| tab.id).collect();
    let missing = requested_ids
        .iter()
        .filter(|id| !after_ids.contains(*id))
        .count();
    if missing > 0 {
        eprintln!("verify: {missing} requested tab(s) missing after move");
        return true;
    }

    false
}

async fn cmd_move(
    tab_ids: Vec<String>,
    to_window: Option<&str>,
    to_tab: Option<&str>,
    index: i64,
    verify: bool,
) -> i32 {
    if let Err(error) = validate_move_index(index) {
        eprintln!("{error}");
        return 1;
    }

    let tab_ids = collect_tab_ids(tab_ids);

    if tab_ids.is_empty() {
        eprintln!("No tab IDs provided. Pass as arguments or pipe from `rustab list`.");
        return 1;
    }

    let tab_refs = match parse_tab_ids(&tab_ids) {
        Ok(tab_refs) => tab_refs,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };

    let sockets = discover_sockets(None);
    let (first_tab_ref, remaining_tab_refs) = tab_refs
        .split_first()
        .expect("parse_tab_ids preserves non-empty input");
    let source_socket =
        match resolve_socket(&sockets, first_tab_ref.prefix, first_tab_ref.mediator_pid) {
            Ok(sock) => sock,
            Err(error) => {
                eprintln!("{error}");
                return 1;
            }
        };
    let mut raw_tab_ids = Vec::with_capacity(tab_refs.len());
    raw_tab_ids.push(first_tab_ref.tab_id);

    for tab_ref in remaining_tab_refs {
        let sock = match resolve_socket(&sockets, tab_ref.prefix, tab_ref.mediator_pid) {
            Ok(sock) => sock,
            Err(error) => {
                eprintln!("{error}");
                return 1;
            }
        };

        if let Err(error) = require_same_browser_instance(source_socket, sock) {
            eprintln!("{error}");
            return 1;
        }

        raw_tab_ids.push(tab_ref.tab_id);
    }

    let target_window_id =
        match resolve_target_window_id(&sockets, source_socket, to_window, to_tab).await {
            Ok(id) => id,
            Err(error) => {
                eprintln!("{error}");
                return 1;
            }
        };
    let before: Vec<TabInfo> = if verify {
        match send_rpc(source_socket, &RpcRequest::new(LIST_TABS_METHOD, json!({}))).await {
            Ok(tabs) => tabs,
            Err(error) => {
                eprintln!(
                    "{} (pid {}): {error}",
                    source_socket.browser, source_socket.pid
                );
                return 1;
            }
        }
    } else {
        Vec::new()
    };

    let request = RpcRequest::new(
        MOVE_TABS_METHOD,
        json!({
            "tab_ids": raw_tab_ids,
            "window_id": target_window_id,
            "index": index,
        }),
    );

    match send_rpc::<Value>(source_socket, &request).await {
        Ok(result) => {
            let moved = result
                .get("moved")
                .and_then(Value::as_u64)
                .unwrap_or(raw_tab_ids.len() as u64);
            let failures = batch_failures(&result);

            println!("moved {moved}/{}", raw_tab_ids.len());
            for (id, error) in &failures {
                eprintln!("failed {id}: {error}");
            }

            let mut code = i32::from(!failures.is_empty());
            if verify && verify_move_inventory(source_socket, &before, &raw_tab_ids).await {
                code = 1;
            }
            code
        }
        Err(error) => {
            eprintln!(
                "{} (pid {}): {error}",
                source_socket.browser, source_socket.pid
            );
            if verify {
                verify_move_inventory(source_socket, &before, &raw_tab_ids).await;
            }
            1
        }
    }
}

async fn cmd_activate(tab_id: &str) -> i32 {
    let Some(tab_ref) = parse_tab_id(tab_id) else {
        eprintln!("Invalid tab ID format: {tab_id} (expected prefix.pid.id, e.g. c.4242.123)");
        return 1;
    };

    let sockets = discover_sockets(None);
    let sock = match resolve_socket(&sockets, tab_ref.prefix, tab_ref.mediator_pid) {
        Ok(sock) => sock,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let request = RpcRequest::new(ACTIVATE_TAB_METHOD, json!({"tab_id": tab_ref.tab_id}));
    match send_rpc::<Value>(sock, &request).await {
        Ok(_) => 0,
        Err(error) => {
            eprintln!("{} (pid {}): {error}", sock.browser, sock.pid);
            1
        }
    }
}

async fn cmd_open(
    url: &str,
    browser_filter: Option<&str>,
    window: Option<&str>,
    index: Option<i64>,
) -> i32 {
    if let Err(error) = validate_open_index(index) {
        eprintln!("{error}");
        return 1;
    }

    let sockets = discover_sockets(browser_filter);

    if sockets.is_empty() {
        match browser_filter {
            Some(browser) => eprintln!("No browsers connected matching '{browser}'"),
            None => eprintln!("No browsers connected"),
        }
        return 1;
    }

    let (target_sockets, window_id) = match window {
        Some(window_arg) => {
            let (sock, id) = match resolve_window_socket(&sockets, window_arg) {
                Ok(pair) => pair,
                Err(error) => {
                    eprintln!("{error}");
                    return 1;
                }
            };
            (vec![sock], Some(id))
        }
        None => (sockets.iter().collect::<Vec<_>>(), None),
    };

    let mut params = serde_json::Map::new();
    params.insert("url".to_string(), json!(url));
    if let Some(window_id) = window_id {
        params.insert("window_id".to_string(), json!(window_id));
    }
    if let Some(index) = index {
        params.insert("index".to_string(), json!(index));
    }

    let request = RpcRequest::new(OPEN_TAB_METHOD, Value::Object(params));
    let mut errors = Vec::new();

    for sock in target_sockets {
        match send_rpc::<TabInfo>(sock, &request).await {
            Ok(tab) => {
                println!(
                    "{}",
                    format_tab_id(browser_prefix(&sock.browser), sock.pid, tab.id)
                );
                return 0;
            }
            Err(error) => errors.push(format!("{} (pid {}): {error}", sock.browser, sock.pid)),
        }
    }

    for error in errors {
        eprintln!("{error}");
    }

    1
}

fn cmd_clients() -> i32 {
    let sockets = discover_sockets(None);

    if sockets.is_empty() {
        eprintln!("No browsers connected.");
        return 1;
    }

    for sock in &sockets {
        let prefix = browser_prefix(&sock.browser);
        println!(
            "{prefix}\t{}\t{}\t{}",
            sock.browser,
            sock.pid,
            sock.path.display()
        );
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn socket(browser: &str, pid: u32) -> BrowserSocket {
        BrowserSocket {
            browser: browser.to_string(),
            pid,
            path: PathBuf::from(format!("/tmp/{browser}-{pid}.sock")),
        }
    }

    #[tokio::test]
    async fn raw_move_target_uses_source_socket_without_global_disambiguation() {
        let source_socket = socket("brave", 7);
        let other_socket = socket("firefox", 9);
        let sockets = vec![source_socket.clone(), other_socket];

        let window_id = resolve_target_window_id(&sockets, &source_socket, Some("7"), None)
            .await
            .expect("raw window target should resolve within the source socket");

        assert_eq!(window_id, 7);
    }

    #[test]
    fn batch_failures_extracts_id_and_error_pairs_in_order() {
        let result = json!({
            "moved": 2,
            "failed": [
                {"id": 42, "error": "No tab with id: 42."},
                {"id": 7, "error": "Cannot move a pinned tab."},
            ],
        });

        assert_eq!(
            batch_failures(&result),
            vec![
                (42u64, "No tab with id: 42.".to_string()),
                (7u64, "Cannot move a pinned tab.".to_string()),
            ]
        );
    }

    #[test]
    fn batch_failures_returns_empty_when_failed_field_omitted() {
        assert_eq!(batch_failures(&json!({"moved": 3})), vec![]);
    }

    #[test]
    fn batch_failures_returns_empty_for_empty_failed_array() {
        assert_eq!(batch_failures(&json!({"moved": 3, "failed": []})), vec![]);
    }

    #[test]
    fn batch_failures_skips_malformed_entries_but_keeps_valid_ones() {
        let result = json!({
            "failed": [
                {"id": 1},
                {"error": "missing id"},
                {"id": -5, "error": "negative id"},
                {"id": "12", "error": "string id"},
                {"id": 12, "error": 99},
                null,
                {"id": 12, "error": "No tab with id: 12."},
            ],
        });

        assert_eq!(
            batch_failures(&result),
            vec![(12u64, "No tab with id: 12.".to_string())]
        );
    }

    #[test]
    fn batch_failures_returns_empty_when_failed_is_not_an_array() {
        assert_eq!(batch_failures(&json!({"failed": "oops"})), vec![]);
        assert_eq!(batch_failures(&json!({"failed": {"id": 1}})), vec![]);
    }
}
