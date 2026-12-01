use crate::CliError;
use rustab_protocol::{
    BrowserKind, BrowserManifestInfo, ManifestFamily, BROWSERS, CHROME_EXTENSION_ID,
    FIREFOX_EXTENSION_ID, NATIVE_HOST_NAME,
};
use serde::Serialize;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const CHROME_EXTENSION_ID_LEN: usize = 32;
const MAX_TEMP_FILE_ATTEMPTS: u64 = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledManifest {
    pub browser: BrowserKind,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromeExtensionIdSource {
    BuiltIn,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallSummary {
    pub installed: Vec<InstalledManifest>,
    pub extension_id_source: ChromeExtensionIdSource,
}

impl InstallSummary {
    pub fn location_count(&self) -> usize {
        self.installed.len()
    }

    pub fn browser_count(&self) -> usize {
        self.browsers().len()
    }

    pub fn has_orion(&self) -> bool {
        self.installed
            .iter()
            .any(|item| item.browser == BrowserKind::Orion)
    }

    pub fn has_non_orion(&self) -> bool {
        self.installed
            .iter()
            .any(|item| item.browser != BrowserKind::Orion)
    }

    fn browsers(&self) -> BTreeSet<BrowserKind> {
        self.installed.iter().map(|item| item.browser).collect()
    }
}

#[derive(Serialize)]
struct ChromiumNativeManifest<'a> {
    name: &'static str,
    description: &'static str,
    path: &'a str,
    #[serde(rename = "type")]
    manifest_type: &'static str,
    allowed_origins: [String; 1],
}

#[derive(Serialize)]
struct FirefoxNativeManifest<'a> {
    name: &'static str,
    description: &'static str,
    path: &'a str,
    #[serde(rename = "type")]
    manifest_type: &'static str,
    allowed_extensions: [&'static str; 1],
}

pub fn validate_chrome_extension_id(id: &str) -> Result<&str, CliError> {
    if id.len() == CHROME_EXTENSION_ID_LEN && id.bytes().all(|byte| matches!(byte, b'a'..=b'p')) {
        Ok(id)
    } else {
        Err(CliError::InvalidChromeExtensionId(id.to_string()))
    }
}

pub fn cmd_install(
    mediator_path: Option<PathBuf>,
    chrome_extension_id: Option<&str>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    let mediator = mediator_path
        .or_else(find_sibling_mediator)
        .or_else(|| find_in_path("rustab-mediator"))
        .ok_or(CliError::MediatorNotFound)?;

    let mediator_abs = std::fs::canonicalize(&mediator).map_err(|error| {
        CliError::InvalidInput(format!(
            "Cannot resolve mediator path {}: {error}",
            mediator.display()
        ))
    })?;

    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or(CliError::MissingHomeDir)?;

    cmd_install_in(&home, &mediator_abs, chrome_extension_id, stdout, stderr)
}

pub fn cmd_install_in(
    home: &Path,
    mediator_path: &Path,
    chrome_extension_id: Option<&str>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    let (chrome_ext_id, extension_id_source) = match chrome_extension_id {
        Some(custom) => (
            validate_chrome_extension_id(custom)?,
            ChromeExtensionIdSource::Custom,
        ),
        None => (CHROME_EXTENSION_ID, ChromeExtensionIdSource::BuiltIn),
    };

    let mut installed = Vec::new();
    let mut temp_counter: u64 = 0;

    for browser in BROWSERS {
        if !has_browser_profile(home, browser) {
            continue;
        }

        let manifest = match build_manifest(browser, mediator_path, chrome_ext_id) {
            Ok(manifest) => manifest,
            Err(error) => {
                writeln!(stderr, "{}: {error}", browser.browser)?;
                continue;
            }
        };

        for manifest_dir in manifest_target_dirs(home, browser) {
            if let Err(error) = std::fs::create_dir_all(&manifest_dir) {
                writeln!(
                    stderr,
                    "{}: failed to create manifest dir {}: {error}",
                    browser.browser,
                    manifest_dir.display()
                )?;
                continue;
            }

            let manifest_path = manifest_dir.join(format!("{NATIVE_HOST_NAME}.json"));
            match write_file_atomic(&manifest_path, manifest.as_bytes(), &mut temp_counter) {
                Ok(()) => {
                    writeln!(
                        stdout,
                        "{}: installed {}",
                        browser.browser,
                        manifest_path.display()
                    )?;
                    installed.push(InstalledManifest {
                        browser: browser.browser,
                        path: manifest_path,
                    });
                }
                Err(error) => {
                    writeln!(
                        stderr,
                        "{}: failed to write manifest: {error}",
                        browser.browser
                    )?;
                }
            }
        }
    }

    let summary = InstallSummary {
        installed,
        extension_id_source,
    };

    if summary.location_count() == 0 {
        return Err(CliError::NoBrowsersDetected);
    }

    write_install_summary(&summary, stdout)?;
    Ok(ExitCode::SUCCESS)
}

fn write_install_summary(summary: &InstallSummary, stdout: &mut dyn Write) -> io::Result<()> {
    writeln!(
        stdout,
        "\nInstalled manifests at {} location(s) across {} browser(s).",
        summary.location_count(),
        summary.browser_count()
    )?;
    if summary.extension_id_source == ChromeExtensionIdSource::BuiltIn {
        writeln!(
            stdout,
            "Using built-in Chromium extension ID: {CHROME_EXTENSION_ID}"
        )?;
        writeln!(
            stdout,
            "Pass --chrome-extension-id to override it for a custom unpacked build."
        )?;
    }
    writeln!(stdout, "Next steps:")?;
    match (summary.has_orion(), summary.has_non_orion()) {
        (true, true) => {
            writeln!(stdout, "  1. Install the browser extension:")?;
            writeln!(
                stdout,
                "     - Chrome/Chromium-family and Orion: build staged packages with `nix build .#chrome-extension .#orion-extension` and load `result` (Chromium) / `result-1` (Orion)"
            )?;
            writeln!(
                stdout,
                "     - Firefox/Zen: open the signed XPI from `extensions/firefox-signed/`"
            )?;
        }
        (true, false) => {
            writeln!(
                stdout,
                "  1. Build the staged Orion extension with `nix build .#orion-extension` (or `nix build .#chrome-extension .#orion-extension`) and load it in Orion"
            )?;
        }
        (false, _) => {
            writeln!(
                stdout,
                "  1. Install the browser extension (build staged Chromium extension with `nix build .#chrome-extension .#orion-extension` and load `result`, or open the signed Firefox XPI from `extensions/firefox-signed/`)"
            )?;
        }
    }
    writeln!(stdout, "  2. Restart your browser")?;
    writeln!(stdout, "  3. Run `rustab clients` to verify the connection")?;
    Ok(())
}

fn write_file_atomic(target: &Path, contents: &[u8], counter: &mut u64) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "manifest path has no parent directory",
        )
    })?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "manifest path has no file name",
            )
        })?;
    let pid = std::process::id();

    let mut attempt = 0;
    let (tmp_path, mut file) = loop {
        if attempt >= MAX_TEMP_FILE_ATTEMPTS {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate unique temporary manifest file",
            ));
        }
        let seq = *counter;
        *counter = counter.wrapping_add(1);
        attempt += 1;

        let candidate = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };

    let write_result = (|| -> io::Result<()> {
        file.write_all(contents)?;
        file.sync_all()?;
        Ok(())
    })();

    drop(file);

    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error);
    }

    if let Err(error) = std::fs::rename(&tmp_path, target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(error);
    }

    Ok(())
}

fn find_sibling_mediator() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let sibling = exe.with_file_name("rustab-mediator");
    sibling.is_file().then_some(sibling)
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    })
}

pub fn build_manifest(
    browser: &BrowserManifestInfo,
    mediator_path: &Path,
    chrome_extension_id: &str,
) -> Result<String, CliError> {
    validate_chrome_extension_id(chrome_extension_id)?;
    let mediator_path = manifest_path_string(mediator_path)?;

    match browser.family {
        ManifestFamily::Firefox => {
            let manifest = FirefoxNativeManifest {
                name: NATIVE_HOST_NAME,
                description: "rustab native messaging host",
                path: mediator_path,
                manifest_type: "stdio",
                allowed_extensions: [FIREFOX_EXTENSION_ID],
            };
            serde_json::to_string_pretty(&manifest).map_err(|error| {
                CliError::InvalidInput(format!("failed to render Firefox manifest: {error}"))
            })
        }
        ManifestFamily::Chromium => {
            let manifest = ChromiumNativeManifest {
                name: NATIVE_HOST_NAME,
                description: "rustab native messaging host",
                path: mediator_path,
                manifest_type: "stdio",
                allowed_origins: [format!("chrome-extension://{chrome_extension_id}/")],
            };
            serde_json::to_string_pretty(&manifest).map_err(|error| {
                CliError::InvalidInput(format!("failed to render Chromium manifest: {error}"))
            })
        }
    }
}

pub fn manifest_extension_allowlist(
    browser: &BrowserManifestInfo,
    chrome_extension_id: &str,
) -> (&'static str, String) {
    match browser.family {
        ManifestFamily::Firefox => ("allowed_extensions", FIREFOX_EXTENSION_ID.to_string()),
        ManifestFamily::Chromium => (
            "allowed_origins",
            format!("chrome-extension://{chrome_extension_id}/"),
        ),
    }
}

pub fn has_browser_profile_dir(config_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(config_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        !is_ignored_profile_entry(&name)
    })
}

pub fn has_browser_profile(home: &Path, browser: &BrowserManifestInfo) -> bool {
    if has_browser_profile_dir(&home.join(browser.config_dir)) {
        return true;
    }

    #[cfg(target_os = "macos")]
    if browser.browser == BrowserKind::Firefox {
        return has_browser_profile_dir(&home.join("Library/Application Support/Firefox"));
    }

    false
}

pub fn primary_manifest_path(home: &Path, browser: &BrowserManifestInfo) -> PathBuf {
    home.join(browser.config_dir)
        .join(browser.manifest_subdir)
        .join(format!("{NATIVE_HOST_NAME}.json"))
}

fn is_ignored_profile_entry(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    name.eq_ignore_ascii_case("NativeMessagingHosts")
        || name.eq_ignore_ascii_case("native-messaging-hosts")
        || name.eq_ignore_ascii_case(".DS_Store")
}

pub fn manifest_target_dirs(home: &Path, browser: &BrowserManifestInfo) -> Vec<PathBuf> {
    let mut dirs = vec![home.join(browser.config_dir).join(browser.manifest_subdir)];

    #[cfg(target_os = "macos")]
    if browser.browser == BrowserKind::Brave && browser.family == ManifestFamily::Chromium {
        dirs.push(home.join("Library/Application Support/Chromium/NativeMessagingHosts"));
        dirs.push(home.join("Library/Application Support/Google/Chrome/NativeMessagingHosts"));
    }

    dirs.sort();
    dirs.dedup();
    dirs
}

fn manifest_path_string(path: &Path) -> Result<&str, CliError> {
    path.to_str().ok_or_else(|| {
        CliError::InvalidInput(format!(
            "manifest path is not valid UTF-8: {}",
            path.display()
        ))
    })
}
