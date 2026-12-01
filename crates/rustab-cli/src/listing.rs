use crate::client::{decode_rpc_response, BrowserSocket, RpcTransport};
use crate::output::{write_json, write_tsv_field, OUTPUT_BUF_CAPACITY};
use crate::CliError;
use rustab_protocol::{
    format_tab_id, format_window_id, BrowserKind, MediatorPid, RpcCall, RpcRequest, TabId, TabInfo,
    WindowId, WindowInfo, DEFAULT_REQUEST_ID,
};
use serde::ser::SerializeSeq;
use serde::{Serialize, Serializer};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::io::{self, BufWriter, Write};
use tokio::task::JoinSet;

fn cmp_browser_socket(left: &BrowserSocket, right: &BrowserSocket) -> Ordering {
    left.browser
        .cmp(&right.browser)
        .then(left.pid.cmp(&right.pid))
        .then_with(|| {
            if left.path.as_os_str() == right.path.as_os_str() {
                Ordering::Equal
            } else {
                left.path.cmp(&right.path)
            }
        })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabListing {
    pub socket: BrowserSocket,
    pub tab: TabInfo,
}

impl TabListing {
    pub fn new(socket: &BrowserSocket, tab: TabInfo) -> Self {
        Self {
            socket: socket.clone(),
            tab,
        }
    }

    pub fn display_id(&self) -> String {
        format_tab_id(self.socket.browser, self.socket.pid, self.tab.id)
    }

    pub fn display_window_id(&self) -> String {
        format_window_id(self.socket.browser, self.socket.pid, self.tab.window_id)
    }

    fn sort_key_cmp(&self, other: &Self) -> Ordering {
        cmp_browser_socket(&self.socket, &other.socket)
            .then(self.tab.window_id.cmp(&other.tab.window_id))
            .then(self.tab.index.cmp(&other.tab.index))
            .then(self.tab.id.cmp(&other.tab.id))
    }

    pub fn to_json_view(&self) -> TabListingJson<'_> {
        TabListingJson {
            id: self.display_id(),
            browser: self.socket.browser,
            mediator_pid: self.socket.pid,
            window: self.display_window_id(),
            window_id: self.tab.window_id,
            index: self.tab.index,
            title: self.tab.title.as_str(),
            url: self.tab.url.as_str(),
            active: self.tab.active,
            pinned: self.tab.pinned,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TabListingJson<'a> {
    pub id: String,
    pub browser: BrowserKind,
    pub mediator_pid: MediatorPid,
    pub window: String,
    pub window_id: WindowId,
    pub index: i64,
    pub title: &'a str,
    pub url: &'a str,
    pub active: bool,
    pub pinned: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowListing {
    pub socket: BrowserSocket,
    pub window: WindowInfo,
}

impl WindowListing {
    pub fn new(socket: &BrowserSocket, window: WindowInfo) -> Self {
        Self {
            socket: socket.clone(),
            window,
        }
    }

    pub fn display_id(&self) -> String {
        format_window_id(self.socket.browser, self.socket.pid, self.window.id)
    }

    pub fn active_tab_display_id(&self) -> Option<String> {
        self.window
            .active_tab_id
            .map(|tab_id| format_tab_id(self.socket.browser, self.socket.pid, tab_id))
    }

    fn sort_key_cmp(&self, other: &Self) -> Ordering {
        cmp_browser_socket(&self.socket, &other.socket).then(self.window.id.cmp(&other.window.id))
    }

    pub fn to_json_view(&self) -> WindowListingJson<'_> {
        WindowListingJson {
            id: self.display_id(),
            browser: self.socket.browser,
            mediator_pid: self.socket.pid,
            window_id: self.window.id,
            focused: self.window.focused,
            window_type: self.window.window_type.as_str(),
            state: self.window.state.as_str(),
            incognito: self.window.incognito,
            tab_count: self.window.tab_count,
            active_tab_id: self.active_tab_display_id(),
            active_tab_raw_id: self.window.active_tab_id,
            active_tab_title: self.window.active_tab_title.as_str(),
            active_tab_url: self.window.active_tab_url.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowListingJson<'a> {
    pub id: String,
    pub browser: BrowserKind,
    pub mediator_pid: MediatorPid,
    pub window_id: WindowId,
    pub focused: bool,
    #[serde(rename = "type")]
    pub window_type: &'a str,
    pub state: &'a str,
    pub incognito: bool,
    pub tab_count: u64,
    pub active_tab_id: Option<String>,
    pub active_tab_raw_id: Option<TabId>,
    pub active_tab_title: &'a str,
    pub active_tab_url: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventorySnapshot {
    pub tabs: Vec<TabInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryDelta {
    pub before_count: usize,
    pub after_count: usize,
    pub lost: Vec<TabInfo>,
    pub gained: Vec<TabInfo>,
    pub missing_requested: Vec<TabId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyOutcome {
    Clean,
    Discrepancies(InventoryDelta),
}

#[derive(Debug)]
pub struct FetchOutput<T> {
    pub items: Vec<T>,
    pub errors: Vec<(BrowserSocket, CliError)>,
    pub successes: usize,
}

pub fn sort_tab_listings(tabs: &mut [TabListing]) {
    tabs.sort_by(TabListing::sort_key_cmp);
}

pub fn sort_window_listings(windows: &mut [WindowListing]) {
    windows.sort_by(WindowListing::sort_key_cmp);
}

pub fn inventory_delta(
    before: &[TabInfo],
    after: &[TabInfo],
    requested_ids: &[TabId],
) -> InventoryDelta {
    let before_ids: BTreeSet<TabId> = before.iter().map(|tab| tab.id).collect();
    let after_ids: BTreeSet<TabId> = after.iter().map(|tab| tab.id).collect();

    let mut lost: Vec<TabInfo> = before
        .iter()
        .filter(|tab| !after_ids.contains(&tab.id))
        .cloned()
        .collect();
    let mut gained: Vec<TabInfo> = after
        .iter()
        .filter(|tab| !before_ids.contains(&tab.id))
        .cloned()
        .collect();
    lost.sort_by_key(|tab| tab.id);
    gained.sort_by_key(|tab| tab.id);

    let missing_requested: Vec<TabId> = requested_ids
        .iter()
        .copied()
        .filter(|id| !after_ids.contains(id))
        .collect();

    InventoryDelta {
        before_count: before.len(),
        after_count: after.len(),
        lost,
        gained,
        missing_requested,
    }
}

pub async fn fetch_tab_listings(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
) -> FetchOutput<TabListing> {
    let mut join_set = JoinSet::new();

    for socket in sockets {
        let sock = socket.clone();
        let timeout = transport.client_timeout(sock.browser);
        let fut = transport.send_raw(&sock, RpcRequest::new(RpcCall::ListTabs), timeout);
        join_set.spawn(async move {
            let result = match fut.await {
                Ok(frame) => decode_rpc_response::<Vec<TabInfo>>(&frame, &sock, DEFAULT_REQUEST_ID),
                Err(error) => Err(error),
            };
            (sock, result)
        });
    }

    let mut completed = Vec::with_capacity(sockets.len());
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

    completed.sort_by(|(left, _), (right, _)| cmp_browser_socket(left, right));

    let total_tabs: usize = completed
        .iter()
        .filter_map(|(_, result)| result.as_ref().ok().map(Vec::len))
        .sum();
    let mut items = Vec::with_capacity(total_tabs);
    let mut errors = Vec::new();
    let mut successes = 0;

    for (sock, result) in completed {
        match result {
            Ok(tabs) => {
                successes += 1;
                items.extend(tabs.into_iter().map(|tab| TabListing::new(&sock, tab)));
            }
            Err(error) => errors.push((sock, error)),
        }
    }

    sort_tab_listings(&mut items);

    FetchOutput {
        items,
        errors,
        successes,
    }
}

pub async fn fetch_window_listings(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
) -> FetchOutput<WindowListing> {
    let mut join_set = JoinSet::new();

    for socket in sockets {
        let sock = socket.clone();
        let timeout = transport.client_timeout(sock.browser);
        let fut = transport.send_raw(&sock, RpcRequest::new(RpcCall::ListWindows), timeout);
        join_set.spawn(async move {
            let result = match fut.await {
                Ok(frame) => {
                    decode_rpc_response::<Vec<WindowInfo>>(&frame, &sock, DEFAULT_REQUEST_ID)
                }
                Err(error) => Err(error),
            };
            (sock, result)
        });
    }

    let mut completed = Vec::with_capacity(sockets.len());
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

    completed.sort_by(|(left, _), (right, _)| cmp_browser_socket(left, right));

    let total_windows: usize = completed
        .iter()
        .filter_map(|(_, result)| result.as_ref().ok().map(Vec::len))
        .sum();
    let mut items = Vec::with_capacity(total_windows);
    let mut errors = Vec::new();
    let mut successes = 0;

    for (sock, result) in completed {
        match result {
            Ok(windows) => {
                successes += 1;
                items.extend(
                    windows
                        .into_iter()
                        .map(|window| WindowListing::new(&sock, window)),
                );
            }
            Err(error) => errors.push((sock, error)),
        }
    }

    sort_window_listings(&mut items);

    FetchOutput {
        items,
        errors,
        successes,
    }
}

struct TabDisplayId {
    browser: BrowserKind,
    pid: MediatorPid,
    id: TabId,
}

impl Serialize for TabDisplayId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!(
            "{}.{}.{}",
            self.browser.prefix(),
            self.pid,
            self.id
        ))
    }
}

struct WindowDisplayId {
    browser: BrowserKind,
    pid: MediatorPid,
    id: WindowId,
}

impl Serialize for WindowDisplayId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!(
            "{}.{}.w.{}",
            self.browser.prefix(),
            self.pid,
            self.id
        ))
    }
}

#[derive(Serialize)]
struct TabListingJsonRow<'a> {
    id: TabDisplayId,
    browser: BrowserKind,
    mediator_pid: MediatorPid,
    window: WindowDisplayId,
    window_id: WindowId,
    index: i64,
    title: &'a str,
    url: &'a str,
    active: bool,
    pinned: bool,
}

struct TabListingStream<'a>(&'a [TabListing]);

impl Serialize for TabListingStream<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for item in self.0 {
            seq.serialize_element(&TabListingJsonRow {
                id: TabDisplayId {
                    browser: item.socket.browser,
                    pid: item.socket.pid,
                    id: item.tab.id,
                },
                browser: item.socket.browser,
                mediator_pid: item.socket.pid,
                window: WindowDisplayId {
                    browser: item.socket.browser,
                    pid: item.socket.pid,
                    id: item.tab.window_id,
                },
                window_id: item.tab.window_id,
                index: item.tab.index,
                title: item.tab.title.as_str(),
                url: item.tab.url.as_str(),
                active: item.tab.active,
                pinned: item.tab.pinned,
            })?;
        }
        seq.end()
    }
}

#[derive(Serialize)]
struct WindowListingJsonRow<'a> {
    id: WindowDisplayId,
    browser: BrowserKind,
    mediator_pid: MediatorPid,
    window_id: WindowId,
    focused: bool,
    #[serde(rename = "type")]
    window_type: &'a str,
    state: &'a str,
    incognito: bool,
    tab_count: u64,
    active_tab_id: Option<TabDisplayId>,
    active_tab_raw_id: Option<TabId>,
    active_tab_title: &'a str,
    active_tab_url: &'a str,
}

struct WindowListingStream<'a>(&'a [WindowListing]);

impl Serialize for WindowListingStream<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for item in self.0 {
            seq.serialize_element(&WindowListingJsonRow {
                id: WindowDisplayId {
                    browser: item.socket.browser,
                    pid: item.socket.pid,
                    id: item.window.id,
                },
                browser: item.socket.browser,
                mediator_pid: item.socket.pid,
                window_id: item.window.id,
                focused: item.window.focused,
                window_type: item.window.window_type.as_str(),
                state: item.window.state.as_str(),
                incognito: item.window.incognito,
                tab_count: item.window.tab_count,
                active_tab_id: item.window.active_tab_id.map(|tab_id| TabDisplayId {
                    browser: item.socket.browser,
                    pid: item.socket.pid,
                    id: tab_id,
                }),
                active_tab_raw_id: item.window.active_tab_id,
                active_tab_title: item.window.active_tab_title.as_str(),
                active_tab_url: item.window.active_tab_url.as_str(),
            })?;
        }
        seq.end()
    }
}

pub fn write_tab_listings_json<W: Write + ?Sized>(
    writer: &mut W,
    tabs: &[TabListing],
) -> Result<(), CliError> {
    write_json(writer, &TabListingStream(tabs))
}

pub fn write_window_listings_json<W: Write + ?Sized>(
    writer: &mut W,
    windows: &[WindowListing],
) -> Result<(), CliError> {
    write_json(writer, &WindowListingStream(windows))
}

pub fn write_tab_listings_tsv<W: Write + ?Sized>(
    writer: &mut W,
    tabs: &[TabListing],
) -> io::Result<()> {
    let mut buffered = BufWriter::with_capacity(OUTPUT_BUF_CAPACITY, writer);
    for tab in tabs {
        write!(
            &mut buffered,
            "{}.{}.{}\t",
            tab.socket.browser.prefix(),
            tab.socket.pid,
            tab.tab.id
        )?;
        write_tsv_field(&mut buffered, tab.tab.title.as_str())?;
        buffered.write_all(b"\t")?;
        write_tsv_field(&mut buffered, tab.tab.url.as_str())?;
        buffered.write_all(b"\n")?;
    }
    buffered.flush()
}

pub fn write_window_listings_tsv<W: Write + ?Sized>(
    writer: &mut W,
    windows: &[WindowListing],
) -> io::Result<()> {
    let mut buffered = BufWriter::with_capacity(OUTPUT_BUF_CAPACITY, writer);
    for window in windows {
        write!(
            &mut buffered,
            "{}.{}.w.{}\t{}\t{}\t",
            window.socket.browser.prefix(),
            window.socket.pid,
            window.window.id,
            window.window.tab_count,
            window.window.focused
        )?;
        write_tsv_field(&mut buffered, window.window.active_tab_title.as_str())?;
        buffered.write_all(b"\t")?;
        write_tsv_field(&mut buffered, window.window.active_tab_url.as_str())?;
        buffered.write_all(b"\n")?;
    }
    buffered.flush()
}
