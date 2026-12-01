use crate::framing::FramingMode;
use crate::ProtocolError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

pub const REQUEST_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_BROWSER_REQUEST_TIMEOUT_SECS: u64 = REQUEST_TIMEOUT_SECS;
pub const DEFAULT_CLIENT_REQUEST_TIMEOUT_HEADROOM_SECS: u64 = 5;
pub const ORION_BROWSER_REQUEST_TIMEOUT_SECS: u64 = 60;
pub const ORION_CLIENT_REQUEST_TIMEOUT_HEADROOM_SECS: u64 = 10;
pub const MAX_TIMEOUT_SECS: u64 = 3600;
pub const BROWSER_REQUEST_TIMEOUT_ENV: &str = "RUSTAB_BROWSER_REQUEST_TIMEOUT_SECS";
pub const CLIENT_REQUEST_TIMEOUT_ENV: &str = "RUSTAB_CLIENT_REQUEST_TIMEOUT_SECS";
pub const NATIVE_HOST_NAME: &str = "rustab_mediator";
pub const CHROME_EXTENSION_ID: &str = "nddbmnpippfilnjoebpcnfbpebnllbgo";
pub const FIREFOX_EXTENSION_ID: &str = "rustab@rustab.dev";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManifestFamily {
    Chromium,
    Firefox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BrowserKind {
    Brave,
    Chrome,
    Chromium,
    Edge,
    Firefox,
    Orion,
    Unknown,
    Vivaldi,
    Zen,
}

const KNOWN_BROWSERS: [BrowserKind; 8] = [
    BrowserKind::Chrome,
    BrowserKind::Brave,
    BrowserKind::Chromium,
    BrowserKind::Orion,
    BrowserKind::Edge,
    BrowserKind::Vivaldi,
    BrowserKind::Firefox,
    BrowserKind::Zen,
];

impl BrowserKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Brave => "brave",
            Self::Chrome => "chrome",
            Self::Chromium => "chromium",
            Self::Edge => "edge",
            Self::Firefox => "firefox",
            Self::Orion => "orion",
            Self::Unknown => "unknown",
            Self::Vivaldi => "vivaldi",
            Self::Zen => "zen",
        }
    }

    pub fn from_name(name: &str) -> Self {
        Self::parse_known(name).unwrap_or(Self::Unknown)
    }

    pub fn parse_known(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("brave") {
            Some(Self::Brave)
        } else if name.eq_ignore_ascii_case("chrome") {
            Some(Self::Chrome)
        } else if name.eq_ignore_ascii_case("chromium") {
            Some(Self::Chromium)
        } else if name.eq_ignore_ascii_case("edge") {
            Some(Self::Edge)
        } else if name.eq_ignore_ascii_case("firefox") {
            Some(Self::Firefox)
        } else if name.eq_ignore_ascii_case("orion") {
            Some(Self::Orion)
        } else if name.eq_ignore_ascii_case("vivaldi") {
            Some(Self::Vivaldi)
        } else if name.eq_ignore_ascii_case("zen") {
            Some(Self::Zen)
        } else {
            None
        }
    }

    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Brave => "b",
            Self::Chrome => "c",
            Self::Chromium => "cr",
            Self::Edge => "e",
            Self::Firefox => "f",
            Self::Orion => "or",
            Self::Unknown => "u",
            Self::Vivaldi => "v",
            Self::Zen => "z",
        }
    }

    pub fn from_prefix(prefix: &str) -> Option<Self> {
        match prefix {
            "b" => Some(Self::Brave),
            "c" => Some(Self::Chrome),
            "cr" => Some(Self::Chromium),
            "e" => Some(Self::Edge),
            "f" => Some(Self::Firefox),
            "or" => Some(Self::Orion),
            "u" => Some(Self::Unknown),
            "v" => Some(Self::Vivaldi),
            "z" => Some(Self::Zen),
            _ => None,
        }
    }

    pub const fn manifest_family(self) -> ManifestFamily {
        match self {
            Self::Firefox | Self::Zen => ManifestFamily::Firefox,
            Self::Brave
            | Self::Chrome
            | Self::Chromium
            | Self::Edge
            | Self::Orion
            | Self::Unknown
            | Self::Vivaldi => ManifestFamily::Chromium,
        }
    }

    pub const fn framing_mode(self) -> FramingMode {
        match self {
            Self::Orion => FramingMode::OrionLenient,
            Self::Brave
            | Self::Chrome
            | Self::Chromium
            | Self::Edge
            | Self::Firefox
            | Self::Unknown
            | Self::Vivaldi
            | Self::Zen => FramingMode::Strict,
        }
    }

    pub const fn default_browser_timeout(self) -> Duration {
        match self {
            Self::Orion => Duration::from_secs(ORION_BROWSER_REQUEST_TIMEOUT_SECS),
            Self::Brave
            | Self::Chrome
            | Self::Chromium
            | Self::Edge
            | Self::Firefox
            | Self::Unknown
            | Self::Vivaldi
            | Self::Zen => Duration::from_secs(DEFAULT_BROWSER_REQUEST_TIMEOUT_SECS),
        }
    }

    pub const fn client_timeout_headroom(self) -> Duration {
        match self {
            Self::Orion => Duration::from_secs(ORION_CLIENT_REQUEST_TIMEOUT_HEADROOM_SECS),
            Self::Brave
            | Self::Chrome
            | Self::Chromium
            | Self::Edge
            | Self::Firefox
            | Self::Unknown
            | Self::Vivaldi
            | Self::Zen => Duration::from_secs(DEFAULT_CLIENT_REQUEST_TIMEOUT_HEADROOM_SECS),
        }
    }

    pub const fn known_browsers() -> &'static [Self] {
        &KNOWN_BROWSERS
    }

    pub fn manifest_spec(self) -> Option<&'static BrowserManifestInfo> {
        BROWSERS.iter().find(|info| info.browser == self)
    }
}

impl fmt::Display for BrowserKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BrowserKind {
    type Err = ProtocolError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(known) = Self::parse_known(s) {
            return Ok(known);
        }
        if s.eq_ignore_ascii_case("unknown") {
            return Ok(Self::Unknown);
        }
        Err(ProtocolError::UnknownBrowser(s.to_string()))
    }
}

impl Serialize for BrowserKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for BrowserKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::from_name(&raw))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeoutConfig {
    pub browser_request: Duration,
    pub client_request: Duration,
}

impl TimeoutConfig {
    pub fn resolve(
        browser: BrowserKind,
        env_browser: Option<&str>,
        env_client: Option<&str>,
    ) -> Self {
        let browser_secs = parse_bounded_timeout_secs(env_browser)
            .unwrap_or_else(|| browser.default_browser_timeout().as_secs());
        let headroom_secs = browser.client_timeout_headroom().as_secs();
        let client_secs = match parse_bounded_timeout_secs(env_client) {
            Some(explicit) => explicit.max(browser_secs.saturating_add(1)),
            None => browser_secs.saturating_add(headroom_secs),
        };

        assert!((1..=MAX_TIMEOUT_SECS).contains(&browser_secs));
        assert!(client_secs > browser_secs);
        assert!(client_secs <= MAX_TIMEOUT_SECS + ORION_CLIENT_REQUEST_TIMEOUT_HEADROOM_SECS);

        Self {
            browser_request: Duration::from_secs(browser_secs),
            client_request: Duration::from_secs(client_secs),
        }
    }

    pub fn from_env(browser: BrowserKind) -> Self {
        let env_browser = std::env::var(BROWSER_REQUEST_TIMEOUT_ENV).ok();
        let env_client = std::env::var(CLIENT_REQUEST_TIMEOUT_ENV).ok();
        Self::resolve(browser, env_browser.as_deref(), env_client.as_deref())
    }
}

fn parse_bounded_timeout_secs(value: Option<&str>) -> Option<u64> {
    value
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|&seconds| seconds > 0)
        .map(|seconds| seconds.min(MAX_TIMEOUT_SECS))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserManifestInfo {
    pub browser: BrowserKind,
    pub config_dir: &'static str,
    pub manifest_subdir: &'static str,
    pub family: ManifestFamily,
}

pub const BROWSERS: &[BrowserManifestInfo] = &[
    #[cfg(target_os = "linux")]
    BrowserManifestInfo {
        browser: BrowserKind::Chrome,
        config_dir: ".config/google-chrome",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "macos")]
    BrowserManifestInfo {
        browser: BrowserKind::Chrome,
        config_dir: "Library/Application Support/Google/Chrome",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "linux")]
    BrowserManifestInfo {
        browser: BrowserKind::Brave,
        config_dir: ".config/BraveSoftware/Brave-Browser",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "macos")]
    BrowserManifestInfo {
        browser: BrowserKind::Brave,
        config_dir: "Library/Application Support/BraveSoftware/Brave-Browser",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "linux")]
    BrowserManifestInfo {
        browser: BrowserKind::Chromium,
        config_dir: ".config/chromium",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "macos")]
    BrowserManifestInfo {
        browser: BrowserKind::Chromium,
        config_dir: "Library/Application Support/Chromium",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "macos")]
    BrowserManifestInfo {
        browser: BrowserKind::Orion,
        config_dir: "Library/Application Support/Orion",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "linux")]
    BrowserManifestInfo {
        browser: BrowserKind::Edge,
        config_dir: ".config/microsoft-edge",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "macos")]
    BrowserManifestInfo {
        browser: BrowserKind::Edge,
        config_dir: "Library/Application Support/Microsoft Edge",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "linux")]
    BrowserManifestInfo {
        browser: BrowserKind::Vivaldi,
        config_dir: ".config/vivaldi",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "macos")]
    BrowserManifestInfo {
        browser: BrowserKind::Vivaldi,
        config_dir: "Library/Application Support/Vivaldi",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Chromium,
    },
    #[cfg(target_os = "linux")]
    BrowserManifestInfo {
        browser: BrowserKind::Firefox,
        config_dir: ".mozilla",
        manifest_subdir: "native-messaging-hosts",
        family: ManifestFamily::Firefox,
    },
    #[cfg(target_os = "macos")]
    BrowserManifestInfo {
        browser: BrowserKind::Firefox,
        config_dir: "Library/Application Support/Mozilla",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Firefox,
    },
    #[cfg(target_os = "linux")]
    BrowserManifestInfo {
        browser: BrowserKind::Zen,
        config_dir: ".zen",
        manifest_subdir: "native-messaging-hosts",
        family: ManifestFamily::Firefox,
    },
    #[cfg(target_os = "macos")]
    BrowserManifestInfo {
        browser: BrowserKind::Zen,
        config_dir: "Library/Application Support/zen",
        manifest_subdir: "NativeMessagingHosts",
        family: ManifestFamily::Firefox,
    },
];
