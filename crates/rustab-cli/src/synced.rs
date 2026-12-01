use crate::CliError;
#[cfg(target_os = "macos")]
use plist::{Dictionary, Value};
use rustab_protocol::BrowserKind;
use serde::Serialize;
#[cfg(target_os = "macos")]
use serde_json::Value as JsonValue;
use std::fmt;
#[cfg(target_os = "macos")]
use std::io::{self, Cursor, Read};
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

pub const MAX_SYNCED_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncedSource {
    Current,
    Archived,
}

impl SyncedSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Archived => "archived",
        }
    }
}

impl fmt::Display for SyncedSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedTab {
    pub id: String,
    pub browser: BrowserKind,
    pub source: SyncedSource,
    pub device_id: Option<String>,
    pub window_name: Option<String>,
    pub window_id: Option<String>,
    pub title: String,
    pub url: String,
    pub pinned: bool,
    pub last_synced: Option<String>,
    pub modified: Option<String>,
}

pub fn list_synced_tabs(
    browser_filter: Option<&str>,
    source: SyncedSource,
) -> Result<Vec<SyncedTab>, CliError> {
    let home = std::env::var_os("HOME").ok_or(CliError::MissingHomeDir)?;
    list_synced_tabs_from_home(Path::new(&home), browser_filter, source)
}

pub fn list_synced_tabs_from_home(
    home: &Path,
    browser_filter: Option<&str>,
    source: SyncedSource,
) -> Result<Vec<SyncedTab>, CliError> {
    match browser_filter {
        Some(filter) if filter.eq_ignore_ascii_case("orion") => {
            list_orion_synced_tabs(home, source)
        }
        None => list_orion_synced_tabs(home, source),
        Some(other) => Err(CliError::UnsupportedSyncedBrowser(other.to_string())),
    }
}

#[cfg(not(target_os = "macos"))]
fn list_orion_synced_tabs(home: &Path, source: SyncedSource) -> Result<Vec<SyncedTab>, CliError> {
    let _ = (home, source);
    Err(CliError::UnsupportedPlatform(
        "Orion synced tabs are only supported on macOS",
    ))
}

#[cfg(target_os = "macos")]
fn list_orion_synced_tabs(home: &Path, source: SyncedSource) -> Result<Vec<SyncedTab>, CliError> {
    let defaults_dir = home.join("Library/Application Support/Orion/Defaults");
    let current_session_path = defaults_dir.join("browser_session_state.plist");
    let current_snapshot_path = defaults_dir.join(".local_named_windows.plist");

    match source {
        SyncedSource::Current => {
            if let Some(bytes) = read_bounded_file(&current_session_path, MAX_SYNCED_FILE_BYTES)? {
                let tabs = parse_orion_current_session_state(&current_session_path, &bytes)?;
                if !tabs.is_empty() {
                    return Ok(tabs);
                }
            }

            if let Some(bytes) = read_bounded_file(&current_snapshot_path, MAX_SYNCED_FILE_BYTES)? {
                return parse_orion_synced_snapshot(
                    &current_snapshot_path,
                    &bytes,
                    SyncedSource::Current,
                );
            }

            Ok(Vec::new())
        }
        SyncedSource::Archived => latest_non_empty_orion_snapshot(&defaults_dir)
            .map(|result| result.map(|(_, tabs)| tabs).unwrap_or_default()),
    }
}

#[cfg(target_os = "macos")]
fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Option<Vec<u8>>, CliError> {
    assert!(max_bytes > 0, "file read limit must be positive");
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(CliError::SyncedParse {
                path: path.to_path_buf(),
                reason: format!("failed to open: {error}"),
            });
        }
    };

    if let Ok(metadata) = file.metadata() {
        if !metadata.is_file() {
            return Ok(None);
        }
        if metadata.len() > max_bytes {
            return Err(CliError::FileTooLarge {
                path: path.to_path_buf(),
                len: metadata.len(),
                max: max_bytes,
            });
        }
    }

    let mut limited = file.take(max_bytes.saturating_add(1));
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .map_err(|error| CliError::SyncedParse {
            path: path.to_path_buf(),
            reason: format!("failed to read: {error}"),
        })?;

    if bytes.len() as u64 > max_bytes {
        return Err(CliError::FileTooLarge {
            path: path.to_path_buf(),
            len: bytes.len() as u64,
            max: max_bytes,
        });
    }

    Ok(Some(bytes))
}

#[cfg(target_os = "macos")]
fn parse_orion_current_session_state(
    path: &Path,
    bytes: &[u8],
) -> Result<Vec<SyncedTab>, CliError> {
    let value = Value::from_reader(Cursor::new(bytes)).map_err(|error| CliError::SyncedParse {
        path: path.to_path_buf(),
        reason: format!("failed to read Orion current synced tabs: {error}"),
    })?;
    let sessions = value.as_dictionary().ok_or_else(|| CliError::SyncedParse {
        path: path.to_path_buf(),
        reason: "unexpected Orion current synced tabs format".to_string(),
    })?;

    let mut tabs = Vec::new();

    for (session_key, session_value) in sessions {
        let Some(session_dict) = session_value.as_dictionary() else {
            continue;
        };
        let Some(window_dict) = dict_at(session_dict, "window") else {
            continue;
        };
        let Some(window_json) = string_at(window_dict, "window") else {
            continue;
        };

        let inner_window: JsonValue =
            serde_json::from_str(&window_json).map_err(|error| CliError::SyncedParse {
                path: path.to_path_buf(),
                reason: format!("failed to parse Orion current synced window JSON: {error}"),
            })?;

        let window_name = preferred_window_name(window_dict, &inner_window);
        let window_id = json_string_at(&inner_window, "sessionId")
            .filter(|value| !value.is_empty())
            .or_else(|| non_null_string(string_at(window_dict, "namedWindowID")))
            .or_else(|| Some(session_key.clone()));

        let Some(tab_values) = inner_window.get("tabs").and_then(|tabs| tabs.as_array()) else {
            continue;
        };

        for tab_value in tab_values {
            let Some(tab) = tab_value.as_object() else {
                continue;
            };

            let title = tab.get("title").and_then(json_string).unwrap_or_default();
            let url = tab.get("url").and_then(json_string).unwrap_or_default();
            if title.is_empty() && url.is_empty() {
                continue;
            }

            let tab_id = tab
                .get("id")
                .map(json_scalar_string)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "unknown".to_string());

            tabs.push(SyncedTab {
                id: format!("{session_key}.{tab_id}"),
                browser: BrowserKind::Orion,
                source: SyncedSource::Current,
                device_id: None,
                window_name: window_name.clone(),
                window_id: window_id.clone(),
                title,
                url,
                pinned: tab
                    .get("pinned")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false),
                last_synced: None,
                modified: None,
            });
        }
    }

    Ok(tabs)
}

#[cfg(target_os = "macos")]
fn latest_non_empty_orion_snapshot(
    defaults_dir: &Path,
) -> Result<Option<(PathBuf, Vec<SyncedTab>)>, CliError> {
    let entries = match std::fs::read_dir(defaults_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(CliError::Io(error)),
    };

    let mut snapshots: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry_result in entries {
        let entry = entry_result?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("bk_") {
            continue;
        }

        let path = entry.path().join(".local_named_windows.plist");
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }

        let modified = metadata
            .modified()
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        snapshots.push((modified, path));
    }

    snapshots.sort_by(|(left_time, left_path), (right_time, right_path)| {
        right_time
            .cmp(left_time)
            .then_with(|| right_path.cmp(left_path))
    });

    let mut first_error: Option<CliError> = None;
    let mut parsed_any = false;

    for (_, snapshot) in snapshots {
        let bytes = match read_bounded_file(&snapshot, MAX_SYNCED_FILE_BYTES) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
        };

        match parse_orion_synced_snapshot(&snapshot, &bytes, SyncedSource::Archived) {
            Ok(tabs) => {
                parsed_any = true;
                if !tabs.is_empty() {
                    return Ok(Some((snapshot, tabs)));
                }
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }

    if parsed_any {
        Ok(None)
    } else if let Some(error) = first_error {
        Err(error)
    } else {
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
fn parse_orion_synced_snapshot(
    path: &Path,
    bytes: &[u8],
    source: SyncedSource,
) -> Result<Vec<SyncedTab>, CliError> {
    let value = Value::from_reader(Cursor::new(bytes)).map_err(|error| CliError::SyncedParse {
        path: path.to_path_buf(),
        reason: format!("failed to read Orion synced tabs: {error}"),
    })?;
    let windows = value.as_array().ok_or_else(|| CliError::SyncedParse {
        path: path.to_path_buf(),
        reason: "unexpected Orion synced tabs format".to_string(),
    })?;

    let mut tabs = Vec::new();

    for window in windows {
        let Some(window_dict) = window.as_dictionary() else {
            continue;
        };

        let window_info = dict_at(window_dict, "windowInfo");
        let window_name = window_info.and_then(|info| string_at(info, "name"));
        let window_id = window_info.and_then(|info| string_at(info, "namedWindowID"));

        let Some(tab_values) = array_at(window_dict, "tabsInfo") else {
            continue;
        };

        for (index, tab_value) in tab_values.iter().enumerate() {
            let Some(tab) = tab_value.as_dictionary() else {
                continue;
            };

            let title = string_at(tab, "title").unwrap_or_default();
            let url = string_at(tab, "url").unwrap_or_default();
            if title.is_empty() && url.is_empty() {
                continue;
            }

            let id = string_at(tab, "iCloudTabIdentifier")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| format!("orion-sync-{}", index + 1));

            tabs.push(SyncedTab {
                id,
                browser: BrowserKind::Orion,
                source,
                device_id: string_at(tab, "lastDeviceID"),
                window_name: window_name.clone(),
                window_id: window_id.clone(),
                title,
                url,
                pinned: bool_at(tab, "isPinned").unwrap_or(false),
                last_synced: date_string_at(tab, "lastSynced"),
                modified: date_string_at(tab, "modified"),
            });
        }
    }

    Ok(tabs)
}

#[cfg(target_os = "macos")]
fn dict_at<'a>(dict: &'a Dictionary, key: &str) -> Option<&'a Dictionary> {
    dict.get(key)?.as_dictionary()
}

#[cfg(target_os = "macos")]
fn array_at<'a>(dict: &'a Dictionary, key: &str) -> Option<&'a [Value]> {
    Some(dict.get(key)?.as_array()?.as_slice())
}

#[cfg(target_os = "macos")]
fn bool_at(dict: &Dictionary, key: &str) -> Option<bool> {
    dict.get(key)?.as_boolean()
}

#[cfg(target_os = "macos")]
fn string_at(dict: &Dictionary, key: &str) -> Option<String> {
    match dict.get(key)? {
        Value::String(value) => Some(value.clone()),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn json_string_at(value: &JsonValue, key: &str) -> Option<String> {
    json_string(value.get(key)?)
}

#[cfg(target_os = "macos")]
fn json_string(value: &JsonValue) -> Option<String> {
    match value {
        JsonValue::String(string) => Some(string.clone()),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn json_scalar_string(value: &JsonValue) -> String {
    match value {
        JsonValue::String(string) => string.clone(),
        JsonValue::Number(number) => number.to_string(),
        JsonValue::Bool(boolean) => boolean.to_string(),
        JsonValue::Null => "null".to_string(),
        JsonValue::Array(_) | JsonValue::Object(_) => value.to_string(),
    }
}

#[cfg(target_os = "macos")]
fn non_null_string(value: Option<String>) -> Option<String> {
    match value.as_deref() {
        Some("") | Some("$null") => None,
        _ => value,
    }
}

#[cfg(target_os = "macos")]
fn preferred_window_name(window_dict: &Dictionary, inner_window: &JsonValue) -> Option<String> {
    let outer_name = non_null_string(string_at(window_dict, "windowName"));
    if let Some(name) = outer_name {
        if name != "window" {
            return Some(name);
        }
    }

    non_null_string(json_string_at(inner_window, "title"))
}

#[cfg(target_os = "macos")]
fn date_string_at(dict: &Dictionary, key: &str) -> Option<String> {
    match dict.get(key)? {
        Value::Date(value) => Some(value.to_xml_format()),
        Value::String(value) => Some(value.clone()),
        _ => None,
    }
}
