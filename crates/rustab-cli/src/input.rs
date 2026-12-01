use crate::CliError;
use rustab_protocol::{BrowserKind, ProtocolError, TabRef, WindowId, WindowRef};
use std::fmt;
use std::io::{BufRead, IsTerminal};
use std::str::FromStr;

pub const MAX_STDIN_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonEmpty<T> {
    pub head: T,
    pub tail: Vec<T>,
}

impl<T> NonEmpty<T> {
    pub fn new(head: T, tail: Vec<T>) -> Self {
        Self { head, tail }
    }

    pub fn from_vec(items: Vec<T>) -> Option<Self> {
        let mut iter = items.into_iter();
        let head = iter.next()?;
        Some(Self {
            head,
            tail: iter.collect(),
        })
    }

    pub fn len(&self) -> usize {
        1 + self.tail.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        std::iter::once(&self.head).chain(self.tail.iter())
    }

    pub fn into_vec(self) -> Vec<T> {
        let mut out = Vec::with_capacity(self.len());
        out.push(self.head);
        out.extend(self.tail);
        out
    }

    pub fn try_map<U, E>(self, mut f: impl FnMut(T) -> Result<U, E>) -> Result<NonEmpty<U>, E> {
        let head = f(self.head)?;
        let mut tail = Vec::with_capacity(self.tail.len());
        for item in self.tail {
            tail.push(f(item)?);
        }
        Ok(NonEmpty { head, tail })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowArg {
    Scoped(WindowRef),
    Raw(WindowId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveTarget {
    Window(WindowArg),
    Tab(TabRef),
}

impl MoveTarget {
    pub fn from_cli_args(to_window: Option<&str>, to_tab: Option<&str>) -> Result<Self, CliError> {
        match (to_window, to_tab) {
            (Some(window_arg), None) => Ok(Self::Window(parse_window_arg(window_arg)?)),
            (None, Some(tab_arg)) => {
                let tab_ref = TabRef::parse(tab_arg).map_err(|_| {
                    CliError::InvalidInput(format!(
                        "Invalid tab ID format: {tab_arg} (expected prefix.pid.id, e.g. c.4242.123)"
                    ))
                })?;
                Ok(Self::Tab(tab_ref))
            }
            (Some(_), Some(_)) => Err(CliError::InvalidInput(
                "Pass either --to-window or --to-tab, not both.".to_string(),
            )),
            (None, None) => Err(CliError::InvalidInput(
                "A target is required. Pass --to-window or --to-tab.".to_string(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveIndex {
    Append,
    At(usize),
}

impl MoveIndex {
    pub fn to_wire_index(self) -> Result<i64, CliError> {
        match self {
            Self::Append => Ok(-1),
            Self::At(index) => i64::try_from(index)
                .map_err(|_| CliError::InvalidInput(format!("move index out of range: {index}"))),
        }
    }
}

impl fmt::Display for MoveIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Append => f.write_str("-1"),
            Self::At(index) => write!(f, "{index}"),
        }
    }
}

impl FromStr for MoveIndex {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        parse_move_index(raw)
    }
}

pub fn parse_move_index(raw: &str) -> Result<MoveIndex, String> {
    let parsed = raw
        .parse::<i64>()
        .map_err(|_| format!("invalid move index: {raw}"))?;
    if parsed == -1 {
        return Ok(MoveIndex::Append);
    }
    if parsed < -1 {
        return Err("move index must be -1 or greater".to_string());
    }
    let index = usize::try_from(parsed).map_err(|_| format!("move index out of range: {raw}"))?;
    Ok(MoveIndex::At(index))
}

pub fn parse_browser_filter(browser: Option<&str>) -> Result<Option<BrowserKind>, CliError> {
    match browser {
        Some(raw) => match BrowserKind::from_str(raw) {
            Ok(kind) => Ok(Some(kind)),
            Err(ProtocolError::UnknownBrowser(name)) => Err(CliError::UnknownBrowser(name)),
            Err(error) => Err(CliError::Protocol(error)),
        },
        None => Ok(None),
    }
}

pub fn collect_tab_ids(args: Vec<String>) -> Result<Vec<String>, CliError> {
    if !args.is_empty() || std::io::stdin().is_terminal() {
        return Ok(args);
    }

    let stdin = std::io::stdin();
    collect_tab_ids_from_reader(args, stdin.lock(), MAX_STDIN_BYTES)
}

pub fn collect_tab_ids_from_reader<R: BufRead>(
    mut args: Vec<String>,
    reader: R,
    max_bytes: usize,
) -> Result<Vec<String>, CliError> {
    assert!(max_bytes > 0, "stdin read limit must be positive");
    if !args.is_empty() {
        return Ok(args);
    }

    let mut limited = reader.take((max_bytes as u64).saturating_add(1));
    let mut total_bytes: usize = 0;
    let mut line = String::new();

    loop {
        line.clear();
        let read = limited.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        total_bytes = total_bytes.saturating_add(read);
        if total_bytes > max_bytes {
            return Err(CliError::InputLimitExceeded { max_bytes });
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(id) = trimmed.split('\t').next() {
            let id = id.trim();
            if !id.is_empty() {
                args.push(id.to_string());
            }
        }
    }

    Ok(args)
}

pub fn parse_window_arg(value: &str) -> Result<WindowArg, CliError> {
    if let Ok(window_id) = value.parse::<u64>() {
        return Ok(WindowArg::Raw(WindowId(window_id)));
    }

    WindowRef::parse(value).map(WindowArg::Scoped).map_err(|_| {
        CliError::InvalidInput(format!(
            "Invalid window ID format: {value} (expected prefix.pid.w.id, prefix.w.id, or raw browser window id)"
        ))
    })
}

pub fn parse_tab_ids(tab_ids: &[String]) -> Result<NonEmpty<TabRef>, CliError> {
    let mut parsed = Vec::with_capacity(tab_ids.len());
    for id_str in tab_ids {
        let tab_ref = TabRef::parse(id_str).map_err(|_| {
            CliError::InvalidInput(format!(
                "Invalid tab ID format: {id_str} (expected prefix.pid.id, e.g. c.4242.123)"
            ))
        })?;
        parsed.push(tab_ref);
    }

    NonEmpty::from_vec(parsed).ok_or_else(|| {
        CliError::InvalidInput(
            "No tab IDs provided. Pass as arguments or pipe from `rustab list`.".to_string(),
        )
    })
}
