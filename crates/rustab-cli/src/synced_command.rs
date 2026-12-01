use crate::cli::OutputFormat;
use crate::output::{write_json, write_tsv_row};
use crate::synced::{self, SyncedSource, SyncedTab};
use crate::CliError;
use rustab_protocol::BrowserKind;
use serde::Serialize;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncedTabJson<'a> {
    pub id: &'a str,
    pub browser: BrowserKind,
    pub kind: &'static str,
    pub source: SyncedSource,
    pub device_id: Option<&'a str>,
    pub window_name: Option<&'a str>,
    pub window_id: Option<&'a str>,
    pub title: &'a str,
    pub url: &'a str,
    pub pinned: bool,
    pub last_synced: Option<&'a str>,
    pub modified: Option<&'a str>,
}

pub fn sort_synced_tabs(tabs: &mut [SyncedTab]) {
    tabs.sort_by(|left, right| {
        right
            .last_synced
            .cmp(&left.last_synced)
            .then_with(|| left.title.cmp(&right.title))
            .then_with(|| left.url.cmp(&right.url))
            .then_with(|| left.id.cmp(&right.id))
    });
}

pub fn write_synced_tabs(
    tabs: &[SyncedTab],
    format: OutputFormat,
    stdout: &mut dyn Write,
) -> Result<(), CliError> {
    match format {
        OutputFormat::Json => {
            let views: Vec<SyncedTabJson<'_>> = tabs
                .iter()
                .map(|tab| SyncedTabJson {
                    id: tab.id.as_str(),
                    browser: tab.browser,
                    kind: "synced",
                    source: tab.source,
                    device_id: tab.device_id.as_deref(),
                    window_name: tab.window_name.as_deref(),
                    window_id: tab.window_id.as_deref(),
                    title: tab.title.as_str(),
                    url: tab.url.as_str(),
                    pinned: tab.pinned,
                    last_synced: tab.last_synced.as_deref(),
                    modified: tab.modified.as_deref(),
                })
                .collect();
            write_json(stdout, &views)
        }
        OutputFormat::Tsv => {
            for tab in tabs {
                let device_id = tab.device_id.as_deref().unwrap_or("");
                let last_synced = tab.last_synced.as_deref().unwrap_or("");
                write_tsv_row(
                    stdout,
                    [
                        tab.id.as_str(),
                        tab.source.as_str(),
                        device_id,
                        last_synced,
                        tab.title.as_str(),
                        tab.url.as_str(),
                    ],
                )?;
            }
            Ok(())
        }
    }
}

pub fn cmd_synced_list(
    format: OutputFormat,
    browser_filter: Option<&str>,
    source: SyncedSource,
    stdout: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    let mut tabs = synced::list_synced_tabs(browser_filter, source)?;
    sort_synced_tabs(&mut tabs);
    write_synced_tabs(&tabs, format, stdout)?;
    Ok(ExitCode::SUCCESS)
}

pub fn cmd_synced_list_from_home(
    home: &Path,
    format: OutputFormat,
    browser_filter: Option<&str>,
    source: SyncedSource,
    stdout: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    let mut tabs = synced::list_synced_tabs_from_home(home, browser_filter, source)?;
    sort_synced_tabs(&mut tabs);
    write_synced_tabs(&tabs, format, stdout)?;
    Ok(ExitCode::SUCCESS)
}
