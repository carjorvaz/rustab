use crate::browser::BrowserKind;
use crate::ProtocolError;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TabId(pub u64);

impl fmt::Display for TabId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<u64> for TabId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<TabId> for u64 {
    fn from(value: TabId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WindowId(pub u64);

impl fmt::Display for WindowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<u64> for WindowId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<WindowId> for u64 {
    fn from(value: WindowId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClientRequestId(pub u64);

impl fmt::Display for ClientRequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<u64> for ClientRequestId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<ClientRequestId> for u64 {
    fn from(value: ClientRequestId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InternalRequestId(pub u64);

impl fmt::Display for InternalRequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<u64> for InternalRequestId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<InternalRequestId> for u64 {
    fn from(value: InternalRequestId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MediatorPid(NonZeroU32);

impl MediatorPid {
    pub fn new(pid: u32) -> Option<Self> {
        NonZeroU32::new(pid).map(Self)
    }

    pub const fn from_non_zero(pid: NonZeroU32) -> Self {
        Self(pid)
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }

    pub const fn as_non_zero(self) -> NonZeroU32 {
        self.0
    }
}

impl fmt::Display for MediatorPid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<NonZeroU32> for MediatorPid {
    fn from(pid: NonZeroU32) -> Self {
        Self(pid)
    }
}

impl From<MediatorPid> for u32 {
    fn from(pid: MediatorPid) -> Self {
        pid.get()
    }
}

impl FromStr for MediatorPid {
    type Err = ProtocolError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let raw = s
            .parse::<NonZeroU32>()
            .map_err(|_| ProtocolError::InvalidIdentifier {
                kind: "mediator_pid",
                value: s.to_string(),
            })?;
        Ok(Self(raw))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InstanceScope {
    Pinned(MediatorPid),
    LegacySingleInstance,
}

impl InstanceScope {
    pub const fn pid(self) -> Option<MediatorPid> {
        match self {
            Self::Pinned(pid) => Some(pid),
            Self::LegacySingleInstance => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TabRef {
    pub browser: BrowserKind,
    pub scope: InstanceScope,
    pub tab_id: TabId,
}

impl TabRef {
    pub fn parse(value: &str) -> Result<Self, ProtocolError> {
        let invalid = || ProtocolError::InvalidIdentifier {
            kind: "tab_id",
            value: value.to_string(),
        };

        let mut parts = value.split('.');
        let prefix = parts.next().ok_or_else(invalid)?;
        let second = parts.next().ok_or_else(invalid)?;
        let third = parts.next();
        if parts.next().is_some() {
            return Err(invalid());
        }

        let browser = BrowserKind::from_prefix(prefix).ok_or_else(invalid)?;
        let (scope, tab_id) = match third {
            Some(tab_id_str) => {
                let pid = second.parse::<MediatorPid>().map_err(|_| invalid())?;
                let tab_id = tab_id_str.parse::<u64>().map_err(|_| invalid())?;
                (InstanceScope::Pinned(pid), TabId(tab_id))
            }
            None => {
                let tab_id = second.parse::<u64>().map_err(|_| invalid())?;
                (InstanceScope::LegacySingleInstance, TabId(tab_id))
            }
        };

        Ok(Self {
            browser,
            scope,
            tab_id,
        })
    }
}

impl FromStr for TabRef {
    type Err = ProtocolError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for TabRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.scope {
            InstanceScope::Pinned(pid) => {
                write!(f, "{}.{}.{}", self.browser.prefix(), pid, self.tab_id)
            }
            InstanceScope::LegacySingleInstance => {
                write!(f, "{}.{}", self.browser.prefix(), self.tab_id)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowRef {
    pub browser: BrowserKind,
    pub scope: InstanceScope,
    pub window_id: WindowId,
}

impl WindowRef {
    pub fn parse(value: &str) -> Result<Self, ProtocolError> {
        let invalid = || ProtocolError::InvalidIdentifier {
            kind: "window_id",
            value: value.to_string(),
        };

        let mut parts = value.split('.');
        let prefix = parts.next().ok_or_else(invalid)?;
        let browser = BrowserKind::from_prefix(prefix).ok_or_else(invalid)?;

        let second = parts.next().ok_or_else(invalid)?;
        let third = parts.next().ok_or_else(invalid)?;
        let fourth = parts.next();
        if parts.next().is_some() {
            return Err(invalid());
        }

        match (second, third, fourth) {
            (pid_str, "w", Some(window_id_str)) => {
                let pid = pid_str.parse::<MediatorPid>().map_err(|_| invalid())?;
                let window_id = window_id_str.parse::<u64>().map_err(|_| invalid())?;
                Ok(Self {
                    browser,
                    scope: InstanceScope::Pinned(pid),
                    window_id: WindowId(window_id),
                })
            }
            ("w", window_id_str, None) => {
                let window_id = window_id_str.parse::<u64>().map_err(|_| invalid())?;
                Ok(Self {
                    browser,
                    scope: InstanceScope::LegacySingleInstance,
                    window_id: WindowId(window_id),
                })
            }
            _ => Err(invalid()),
        }
    }
}

impl FromStr for WindowRef {
    type Err = ProtocolError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for WindowRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.scope {
            InstanceScope::Pinned(pid) => {
                write!(f, "{}.{}.w.{}", self.browser.prefix(), pid, self.window_id)
            }
            InstanceScope::LegacySingleInstance => {
                write!(f, "{}.w.{}", self.browser.prefix(), self.window_id)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SocketDescriptor {
    pub browser: BrowserKind,
    pub pid: MediatorPid,
}

impl SocketDescriptor {
    pub fn parse_filename(filename: &str) -> Option<Self> {
        let stem = filename.strip_suffix(".sock")?;
        let (browser_name, pid_str) = stem.rsplit_once('-')?;
        if browser_name.is_empty() {
            return None;
        }
        let pid = pid_str.parse::<MediatorPid>().ok()?;
        let browser = BrowserKind::from_name(browser_name);
        Some(Self { browser, pid })
    }

    pub fn filename(self) -> String {
        format!("{}-{}.sock", self.browser.as_str(), self.pid)
    }
}

impl fmt::Display for SocketDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}.sock", self.browser.as_str(), self.pid)
    }
}

pub fn format_tab_id(browser: BrowserKind, pid: MediatorPid, tab_id: TabId) -> String {
    format!("{}.{}.{}", browser.prefix(), pid, tab_id)
}

pub fn format_window_id(browser: BrowserKind, pid: MediatorPid, window_id: WindowId) -> String {
    format!("{}.{}.w.{}", browser.prefix(), pid, window_id)
}
