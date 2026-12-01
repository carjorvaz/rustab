use crate::client::{discover_sockets_in, send_rpc, BrowserSocket, RpcTransport};
use crate::install::{
    has_browser_profile, manifest_extension_allowlist, manifest_target_dirs, primary_manifest_path,
    validate_chrome_extension_id,
};
use crate::CliError;
use rustab_protocol::{
    is_pid_alive, socket_dir, validate_socket_dir, BrowserKind, BrowserManifestInfo,
    ManifestFamily, ProtocolError, RpcCall, RpcErrorCode, RpcRequest, TabInfo, WindowInfo,
    BROWSERS, CHROME_EXTENSION_ID, NATIVE_HOST_NAME,
};
use serde::Deserialize;
use std::future::Future;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::task::Poll;
use tokio::task::JoinSet;

pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticLevel {
    Ok,
    Warn,
    Error,
}

impl DiagnosticLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticEntry {
    pub level: DiagnosticLevel,
    pub message: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub entries: Vec<DiagnosticEntry>,
}

impl DoctorReport {
    pub fn ok(&mut self, message: impl Into<String>) {
        self.entries.push(DiagnosticEntry {
            level: DiagnosticLevel::Ok,
            message: message.into(),
        });
    }

    pub fn warn(&mut self, message: impl Into<String>) {
        self.entries.push(DiagnosticEntry {
            level: DiagnosticLevel::Warn,
            message: message.into(),
        });
    }

    pub fn error(&mut self, message: impl Into<String>) {
        self.entries.push(DiagnosticEntry {
            level: DiagnosticLevel::Error,
            message: message.into(),
        });
    }

    pub fn extend(&mut self, other: DoctorReport) {
        self.entries.extend(other.entries);
    }

    pub fn ok_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.level == DiagnosticLevel::Ok)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.level == DiagnosticLevel::Warn)
            .count()
    }

    pub fn error_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.level == DiagnosticLevel::Error)
            .count()
    }

    pub fn exit_code(&self) -> ExitCode {
        if self.error_count() > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }

    pub fn write_to(&self, writer: &mut dyn Write) -> io::Result<()> {
        for entry in &self.entries {
            writeln!(writer, "{}: {}", entry.level.as_str(), entry.message)?;
        }
        writeln!(
            writer,
            "summary: {} ok, {} warning(s), {} error(s)",
            self.ok_count(),
            self.warning_count(),
            self.error_count()
        )
    }
}

#[derive(Debug, Clone)]
pub struct DoctorEnv {
    pub socket_dir: PathBuf,
    pub home: Option<PathBuf>,
    pub current_mediator: Option<PathBuf>,
    pub chrome_extension_id: String,
}

impl DoctorEnv {
    pub fn from_system(chrome_extension_id: Option<&str>) -> Result<Self, CliError> {
        let chrome_extension_id = match chrome_extension_id {
            Some(id) => validate_chrome_extension_id(id)?.to_string(),
            None => CHROME_EXTENSION_ID.to_string(),
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let current_mediator = std::env::current_exe()
            .ok()
            .map(|path| path.with_file_name("rustab-mediator"))
            .filter(|path| path.is_file());
        Ok(Self {
            socket_dir: socket_dir(),
            home,
            current_mediator,
            chrome_extension_id,
        })
    }
}

#[derive(Debug, Deserialize)]
struct NativeHostManifest {
    name: Option<String>,
    path: Option<String>,
    allowed_origins: Option<Vec<String>>,
    allowed_extensions: Option<Vec<String>>,
}

#[cfg(target_os = "macos")]
#[derive(Debug, Deserialize)]
struct OrionExtensionBackground {
    service_worker: Option<String>,
}

#[cfg(target_os = "macos")]
#[derive(Debug, Deserialize)]
struct OrionExtensionManifest {
    manifest_version: Option<u64>,
    background: Option<OrionExtensionBackground>,
}

pub async fn cmd_doctor(
    transport: &dyn RpcTransport,
    browser_filter: Option<BrowserKind>,
    chrome_extension_id: Option<&str>,
    stdout: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    let env = DoctorEnv::from_system(chrome_extension_id)?;
    let report = run_doctor(transport, &env, None, browser_filter).await;
    report.write_to(stdout)?;
    Ok(report.exit_code())
}

pub async fn cmd_doctor_with(
    transport: &dyn RpcTransport,
    env: &DoctorEnv,
    sockets_override: Option<&[BrowserSocket]>,
    browser_filter: Option<BrowserKind>,
    stdout: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    let report = run_doctor(transport, env, sockets_override, browser_filter).await;
    report.write_to(stdout)?;
    Ok(report.exit_code())
}

pub async fn run_doctor(
    transport: &dyn RpcTransport,
    env: &DoctorEnv,
    sockets_override: Option<&[BrowserSocket]>,
    browser_filter: Option<BrowserKind>,
) -> DoctorReport {
    let mut report = DoctorReport::default();

    check_socket_dir(&mut report, &env.socket_dir);
    check_native_manifests(&mut report, env, browser_filter);

    let sockets = match sockets_override {
        Some(provided) => provided
            .iter()
            .filter(|socket| browser_filter.is_none_or(|filter| socket.browser == filter))
            .cloned()
            .collect(),
        None => match discover_sockets_in(&env.socket_dir, browser_filter, is_pid_alive) {
            Ok(sockets) => sockets,
            Err(error) => {
                report.error(format!(
                    "failed to scan connected browser mediators: {error}"
                ));
                return report;
            }
        },
    };

    let connected_report = check_connected_browsers(transport, &sockets, browser_filter).await;
    report.extend(connected_report);
    report
}

fn check_socket_dir(report: &mut DoctorReport, dir: &Path) {
    match validate_socket_dir(dir) {
        Ok(()) => report.ok(format!("socket directory is private: {}", dir.display())),
        Err(ProtocolError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            report.warn(format!(
                "socket directory does not exist yet: {}",
                dir.display()
            ));
        }
        Err(error) => report.error(format!("socket directory {}: {error}", dir.display())),
    }
}

fn check_native_manifests(
    report: &mut DoctorReport,
    env: &DoctorEnv,
    browser_filter: Option<BrowserKind>,
) {
    let Some(home) = env.home.as_deref() else {
        report.warn("$HOME is not set; skipping native messaging manifest checks");
        return;
    };

    let mut detected_browser_configs = 0usize;

    for browser in BROWSERS {
        if let Some(filter) = browser_filter {
            if browser.browser != filter {
                continue;
            }
        }

        let has_profile = has_browser_profile(home, browser);
        let has_existing_manifest = primary_manifest_path(home, browser).exists();
        if !has_profile && !has_existing_manifest {
            continue;
        }
        detected_browser_configs += 1;

        let manifest_paths = manifest_target_dirs(home, browser)
            .into_iter()
            .map(|dir| dir.join(format!("{NATIVE_HOST_NAME}.json")))
            .collect::<Vec<_>>();

        let mut present_manifests = 0usize;
        for manifest_path in manifest_paths {
            if !manifest_path.exists() {
                report.warn(format!(
                    "{} native host manifest is missing: {}",
                    browser.browser,
                    manifest_path.display()
                ));
                continue;
            }

            present_manifests += 1;
            match validate_manifest(
                &manifest_path,
                browser,
                env.current_mediator.as_deref(),
                &env.chrome_extension_id,
            ) {
                Ok(warnings) => {
                    report.ok(format!(
                        "{} native host manifest is readable: {}",
                        browser.browser,
                        manifest_path.display()
                    ));
                    for warning in warnings {
                        report.warn(warning);
                    }
                }
                Err(errors) => {
                    for error in errors {
                        report.error(error);
                    }
                }
            }
        }

        if present_manifests == 0 {
            report.error(format!(
                "{} profile exists, but no rustab native host manifests were found",
                browser.browser
            ));
        }

        #[cfg(target_os = "macos")]
        if browser.browser == BrowserKind::Orion && has_profile {
            check_orion_extension_install(report, home, &env.chrome_extension_id);
        }
    }

    if detected_browser_configs == 0 {
        match browser_filter {
            Some(browser) => report.warn(format!("no local config directory found for {browser}")),
            None => report.warn("no known local browser config directories found"),
        }
    }
}

#[cfg(target_os = "macos")]
fn check_orion_extension_install(
    report: &mut DoctorReport,
    home: &Path,
    chrome_extension_id: &str,
) {
    let manifest_path = home
        .join("Library/Application Support/Orion/Defaults/Extensions")
        .join(chrome_extension_id)
        .join("manifest.json");

    let contents = match read_bounded_string(&manifest_path, MAX_MANIFEST_BYTES) {
        Ok(Some(contents)) => contents,
        Ok(None) => {
            report.warn(format!(
                "orion extension is not installed at {}; build staged extensions with `nix build .#chrome-extension .#orion-extension` and load `result-1` in Orion",
                manifest_path.display()
            ));
            return;
        }
        Err(error) => {
            report.error(format!("{}: {error}", manifest_path.display()));
            return;
        }
    };

    let manifest = match serde_json::from_str::<OrionExtensionManifest>(&contents) {
        Ok(manifest) => manifest,
        Err(error) => {
            report.error(format!(
                "{}: invalid JSON: {error}",
                manifest_path.display()
            ));
            return;
        }
    };

    let uses_service_worker = manifest
        .background
        .as_ref()
        .and_then(|background| background.service_worker.as_ref())
        .is_some();

    match (manifest.manifest_version, uses_service_worker) {
        (Some(2), _) => report.ok(format!(
            "orion extension is the Manifest V2 background-page build: {}",
            manifest_path.display()
        )),
        (Some(3), true) => report.error(format!(
            "orion extension is the Chromium Manifest V3 service-worker build: {}; build the staged Orion extension with `nix build .#chrome-extension .#orion-extension` and load `result-1`, then reload Orion",
            manifest_path.display()
        )),
        (Some(version), _) => report.warn(format!(
            "orion extension has unexpected manifest_version {version}: {}",
            manifest_path.display()
        )),
        (None, _) => report.warn(format!(
            "orion extension manifest has no numeric manifest_version: {}",
            manifest_path.display()
        )),
    }
}

pub async fn check_connected_browsers(
    transport: &dyn RpcTransport,
    sockets: &[BrowserSocket],
    browser_filter: Option<BrowserKind>,
) -> DoctorReport {
    let mut report = DoctorReport::default();

    if sockets.is_empty() {
        match browser_filter {
            Some(browser) => report.error(format!("no connected browser mediators for {browser}")),
            None => report.error("no connected browser mediators"),
        }
        return report;
    }

    report.ok(format!("{} connected browser mediator(s)", sockets.len()));

    let mut join_set = JoinSet::new();
    for socket in sockets {
        let sock = socket.clone();
        let timeout = transport.client_timeout(sock.browser);
        let tabs_fut = transport.send_raw(&sock, RpcRequest::new(RpcCall::ListTabs), timeout);
        let windows_fut = transport.send_raw(&sock, RpcRequest::new(RpcCall::ListWindows), timeout);

        join_set.spawn(async move {
            let (tabs_raw, windows_raw) = join2(tabs_fut, windows_fut).await;
            let entries = build_socket_diagnostics(&sock, tabs_raw, windows_raw);
            (sock, entries)
        });
    }

    let mut per_socket = Vec::with_capacity(sockets.len());
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(outcome) => per_socket.push(outcome),
            Err(join_error) => {
                if join_error.is_panic() {
                    std::panic::resume_unwind(join_error.into_panic());
                }
            }
        }
    }

    per_socket.sort_by(|(left, _), (right, _)| left.cmp(right));

    for (_, entries) in per_socket {
        report.entries.extend(entries);
    }

    report
}

pub async fn check_browser_socket(
    transport: &dyn RpcTransport,
    socket: &BrowserSocket,
) -> Vec<DiagnosticEntry> {
    let tabs_fut = send_rpc::<Vec<TabInfo>>(transport, socket, RpcRequest::new(RpcCall::ListTabs));
    let windows_fut =
        send_rpc::<Vec<WindowInfo>>(transport, socket, RpcRequest::new(RpcCall::ListWindows));
    let (tabs_result, windows_result) = join2(tabs_fut, windows_fut).await;
    format_socket_diagnostics(socket, tabs_result, windows_result)
}

async fn join2<A, B, FA, FB>(fut_a: FA, fut_b: FB) -> (A, B)
where
    FA: Future<Output = A>,
    FB: Future<Output = B>,
{
    let mut fut_a = std::pin::pin!(fut_a);
    let mut fut_b = std::pin::pin!(fut_b);
    let mut out_a: Option<A> = None;
    let mut out_b: Option<B> = None;

    std::future::poll_fn(|cx| {
        if out_a.is_none() {
            if let Poll::Ready(value) = fut_a.as_mut().poll(cx) {
                out_a = Some(value);
            }
        }
        if out_b.is_none() {
            if let Poll::Ready(value) = fut_b.as_mut().poll(cx) {
                out_b = Some(value);
            }
        }
        match (out_a.is_some(), out_b.is_some()) {
            (true, true) => Poll::Ready((
                out_a.take().expect("first future completed"),
                out_b.take().expect("second future completed"),
            )),
            _ => Poll::Pending,
        }
    })
    .await
}

fn build_socket_diagnostics(
    socket: &BrowserSocket,
    tabs_raw: Result<Vec<u8>, CliError>,
    windows_raw: Result<Vec<u8>, CliError>,
) -> Vec<DiagnosticEntry> {
    let tabs_result = tabs_raw.and_then(|frame| {
        crate::client::decode_rpc_response::<Vec<TabInfo>>(
            &frame,
            socket,
            rustab_protocol::DEFAULT_REQUEST_ID,
        )
    });
    let windows_result = windows_raw.and_then(|frame| {
        crate::client::decode_rpc_response::<Vec<WindowInfo>>(
            &frame,
            socket,
            rustab_protocol::DEFAULT_REQUEST_ID,
        )
    });
    format_socket_diagnostics(socket, tabs_result, windows_result)
}

fn format_socket_diagnostics(
    socket: &BrowserSocket,
    tabs_result: Result<Vec<TabInfo>, CliError>,
    windows_result: Result<Vec<WindowInfo>, CliError>,
) -> Vec<DiagnosticEntry> {
    let label = format!(
        "{} ({}, pid {}, prefix {})",
        socket.browser,
        socket.path.display(),
        socket.pid,
        socket.browser.prefix()
    );
    let mut entries = Vec::with_capacity(2);

    match tabs_result {
        Ok(tabs) => entries.push(DiagnosticEntry {
            level: DiagnosticLevel::Ok,
            message: format!("{label}: list_tabs returned {} tab(s)", tabs.len()),
        }),
        Err(error) => entries.push(DiagnosticEntry {
            level: DiagnosticLevel::Error,
            message: format!("{label}: list_tabs failed: {}", error.short_reason()),
        }),
    }

    match windows_result {
        Ok(windows) => entries.push(DiagnosticEntry {
            level: DiagnosticLevel::Ok,
            message: format!("{label}: list_windows returned {} window(s)", windows.len()),
        }),
        Err(CliError::Rpc { error, .. }) if error.code == RpcErrorCode::UnknownMethod => {
            entries.push(DiagnosticEntry {
                level: DiagnosticLevel::Error,
                message: format!(
                    "{label}: list_windows is unsupported; update or reload the rustab browser extension"
                ),
            });
        }
        Err(error) => entries.push(DiagnosticEntry {
            level: DiagnosticLevel::Error,
            message: format!("{label}: list_windows failed: {}", error.short_reason()),
        }),
    }

    entries
}

pub fn validate_manifest(
    manifest_path: &Path,
    browser: &BrowserManifestInfo,
    current_mediator: Option<&Path>,
    chrome_extension_id: &str,
) -> Result<Vec<String>, Vec<String>> {
    let mut warnings = Vec::new();
    let mut errors = Vec::new();

    let contents = match read_bounded_string(manifest_path, MAX_MANIFEST_BYTES) {
        Ok(Some(contents)) => contents,
        Ok(None) => {
            return Err(vec![format!(
                "{}: manifest file does not exist",
                manifest_path.display()
            )]);
        }
        Err(error) => {
            return Err(vec![format!(
                "{}: failed to read: {error}",
                manifest_path.display()
            )]);
        }
    };

    let manifest = match serde_json::from_str::<NativeHostManifest>(&contents) {
        Ok(manifest) => manifest,
        Err(error) => {
            return Err(vec![format!(
                "{}: invalid JSON: {error}",
                manifest_path.display()
            )]);
        }
    };

    if manifest.name.as_deref() != Some(NATIVE_HOST_NAME) {
        errors.push(format!(
            "{}: native host name is not {NATIVE_HOST_NAME:?}",
            manifest_path.display()
        ));
    }

    match manifest.path.as_deref().map(Path::new) {
        Some(path) if path.is_file() => {
            if let Some(current_mediator) = current_mediator {
                match (
                    std::fs::canonicalize(path).ok(),
                    std::fs::canonicalize(current_mediator).ok(),
                ) {
                    (Some(manifest_mediator), Some(current_mediator))
                        if manifest_mediator != current_mediator =>
                    {
                        warnings.push(format!(
                            "{}: points to {}, but the current rustab-mediator sibling is {}",
                            manifest_path.display(),
                            manifest_mediator.display(),
                            current_mediator.display()
                        ));
                    }
                    _ => {}
                }
            }
        }
        Some(path) => errors.push(format!(
            "{}: mediator path does not exist: {}",
            manifest_path.display(),
            path.display()
        )),
        None => errors.push(format!(
            "{}: native host manifest has no string path",
            manifest_path.display()
        )),
    }

    let (allowlist_key, allowed_extension) =
        manifest_extension_allowlist(browser, chrome_extension_id);
    let allowlist = match browser.family {
        ManifestFamily::Firefox => manifest.allowed_extensions.as_deref(),
        ManifestFamily::Chromium => manifest.allowed_origins.as_deref(),
    };
    let contains_expected =
        allowlist.is_some_and(|entries| entries.iter().any(|entry| entry == &allowed_extension));

    if !contains_expected {
        errors.push(format!(
            "{}: {allowlist_key} does not include {allowed_extension}",
            manifest_path.display()
        ));
    }

    if errors.is_empty() {
        Ok(warnings)
    } else {
        Err(errors)
    }
}

fn read_bounded_string(path: &Path, max_bytes: u64) -> Result<Option<String>, String> {
    assert!(max_bytes > 0, "manifest read limit must be positive");
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };

    if let Ok(metadata) = file.metadata() {
        if metadata.len() > max_bytes {
            return Err(format!(
                "file size {} exceeds maximum {} bytes",
                metadata.len(),
                max_bytes
            ));
        }
    }

    let mut limited = file.take(max_bytes.saturating_add(1));
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "file size {} exceeds maximum {} bytes",
            bytes.len(),
            max_bytes
        ));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| error.to_string())
}
