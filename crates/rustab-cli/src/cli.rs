use crate::input::{parse_move_index, MoveIndex};
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;

const TOP_HELP: &str = "\
Browser tab management from the terminal

Usage: rustab <COMMAND>

Commands:
  list      List open tabs across all browsers
  windows   List browser windows
  close     Close tabs by ID (`prefix.pid.id`, or legacy `prefix.id`)
  move      Move tabs to another window
  activate  Activate (focus) a tab by ID
  open      Open a URL in a new tab
  clients   Show connected browsers
  doctor    Diagnose native messaging, extension, and mediator connectivity
  synced    List read-only synced tabs discovered from local browser state
  install   Install native messaging manifests for detected browsers
  help      Print this message or the help of the given subcommand(s)

Options:
  -h, --help     Print help
  -V, --version  Print version
";

const TOP_USAGE: &str = "Usage: rustab <COMMAND>\n\nFor more information, try '--help'.\n";

const LIST_HELP: &str = "\
List open tabs across all browsers

Usage: rustab list [OPTIONS]

Options:
  -f, --format <FORMAT>    Output format [default: tsv] [possible values: tsv, json]
  -b, --browser <BROWSER>  Filter by browser (e.g. chrome, firefox, brave, orion)
  -h, --help               Print help
";

const LIST_USAGE: &str = "Usage: rustab list [OPTIONS]\n\nFor more information, try '--help'.\n";

const WINDOWS_HELP: &str = "\
List browser windows

Usage: rustab windows [OPTIONS]

Options:
  -f, --format <FORMAT>    Output format [default: tsv] [possible values: tsv, json]
  -b, --browser <BROWSER>  Filter by browser (e.g. chrome, firefox, brave, orion)
  -h, --help               Print help
";

const WINDOWS_USAGE: &str =
    "Usage: rustab windows [OPTIONS]\n\nFor more information, try '--help'.\n";

const CLOSE_HELP: &str = "\
Close tabs by ID (`prefix.pid.id`, or legacy `prefix.id`)

Usage: rustab close [TAB_IDS]...

Arguments:
  [TAB_IDS]...  Tab IDs to close; reads from stdin if none given

Options:
  -h, --help  Print help
";

const CLOSE_USAGE: &str =
    "Usage: rustab close [TAB_IDS]...\n\nFor more information, try '--help'.\n";

const MOVE_HELP: &str = "\
Move tabs to another window

Usage: rustab move [OPTIONS] <--to-window <WINDOW_ID>|--to-tab <TAB_ID>> [TAB_IDS]...

Arguments:
  [TAB_IDS]...  Tab IDs to move; reads from stdin if none given

Options:
      --to-window <WINDOW_ID>  Target window ID (`prefix.pid.w.id`, `prefix.w.id`, or raw browser window ID)
      --to-tab <TAB_ID>        Move tabs to the window containing this tab ID
      --index <INDEX>          Target index in the destination window (`-1` appends) [default: -1]
      --verify                 Diff the source browser's full tab inventory around the move and report changes
  -h, --help                   Print help
";

const MOVE_USAGE: &str = "\
Usage: rustab move [OPTIONS] <--to-window <WINDOW_ID>|--to-tab <TAB_ID>> [TAB_IDS]...

For more information, try '--help'.
";

const ACTIVATE_HELP: &str = "\
Activate (focus) a tab by ID

Usage: rustab activate <TAB_ID>

Arguments:
  <TAB_ID>  Tab ID (`prefix.pid.id`, or legacy `prefix.id`)

Options:
  -h, --help  Print help
";

const ACTIVATE_USAGE: &str =
    "Usage: rustab activate <TAB_ID>\n\nFor more information, try '--help'.\n";

const OPEN_HELP: &str = "\
Open a URL in a new tab

Usage: rustab open [OPTIONS] <URL>

Arguments:
  <URL>  URL to open

Options:
  -b, --browser <BROWSER>   Target browser (uses first responsive connected browser if not specified)
      --window <WINDOW_ID>  Target window ID (`prefix.pid.w.id`, `prefix.w.id`, or raw browser window ID)
      --index <INDEX>       Target index in the destination window
  -h, --help                Print help
";

const OPEN_USAGE: &str =
    "Usage: rustab open [OPTIONS] <URL>\n\nFor more information, try '--help'.\n";

const CLIENTS_HELP: &str = "\
Show connected browsers

Usage: rustab clients

Options:
  -h, --help  Print help
";

const CLIENTS_USAGE: &str = "Usage: rustab clients\n\nFor more information, try '--help'.\n";

const DOCTOR_HELP: &str = "\
Diagnose native messaging, extension, and mediator connectivity

Usage: rustab doctor [OPTIONS]

Options:
  -b, --browser <BROWSER>
          Filter by browser (e.g. chrome, firefox, brave, orion)
      --chrome-extension-id <CHROME_EXTENSION_ID>
          Chrome extension ID expected in Chromium native messaging manifests
  -h, --help
          Print help
";

const DOCTOR_USAGE: &str =
    "Usage: rustab doctor [OPTIONS]\n\nFor more information, try '--help'.\n";

const INSTALL_HELP: &str = "\
Install native messaging manifests for detected browsers

Usage: rustab install [OPTIONS]

Options:
      --mediator-path <MEDIATOR_PATH>
          Path to rustab-mediator binary (auto-detected if not specified)
      --chrome-extension-id <CHROME_EXTENSION_ID>
          Chrome extension ID (for development/sideloaded extensions)
  -h, --help
          Print help
";

const INSTALL_USAGE: &str =
    "Usage: rustab install [OPTIONS]\n\nFor more information, try '--help'.\n";

const SYNCED_HELP: &str = "\
List read-only synced tabs discovered from local browser state

Usage: rustab synced <COMMAND>

Commands:
  list  List synced tabs
  help  Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
";

const SYNCED_USAGE: &str =
    "Usage: rustab synced <COMMAND>\n\nFor more information, try '--help'.\n";

const SYNCED_LIST_HELP: &str = "\
List synced tabs

Usage: rustab synced list [OPTIONS]

Options:
  -f, --format <FORMAT>    Output format [default: tsv] [possible values: tsv, json]
  -b, --browser <BROWSER>  Filter by browser (currently: orion)
      --archived           Read the newest non-empty archived sync snapshot instead of current state
  -h, --help               Print help
";

const SYNCED_LIST_USAGE: &str =
    "Usage: rustab synced list [OPTIONS]\n\nFor more information, try '--help'.\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliParseErrorKind {
    DisplayHelp,
    DisplayVersion,
    UsageError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliParseError {
    kind: CliParseErrorKind,
    message: String,
}

impl CliParseError {
    fn help(text: &'static str) -> Self {
        Self {
            kind: CliParseErrorKind::DisplayHelp,
            message: text.to_string(),
        }
    }

    fn version() -> Self {
        Self {
            kind: CliParseErrorKind::DisplayVersion,
            message: format!("rustab {}\n", env!("CARGO_PKG_VERSION")),
        }
    }

    fn usage(message: impl Into<String>) -> Self {
        Self {
            kind: CliParseErrorKind::UsageError,
            message: message.into(),
        }
    }

    pub const fn kind(&self) -> CliParseErrorKind {
        self.kind
    }

    pub const fn is_help_or_version(&self) -> bool {
        matches!(
            self.kind,
            CliParseErrorKind::DisplayHelp | CliParseErrorKind::DisplayVersion
        )
    }

    pub fn exit_code(&self) -> ExitCode {
        if self.is_help_or_version() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(2)
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for CliParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliParseError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Tsv,
    Json,
}

impl FromStr for OutputFormat {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "tsv" => Ok(Self::Tsv),
            "json" => Ok(Self::Json),
            other => Err(format!(
                "invalid value '{other}' for '--format <FORMAT>' [possible values: tsv, json]"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    List {
        format: OutputFormat,
        browser: Option<String>,
    },
    Windows {
        format: OutputFormat,
        browser: Option<String>,
    },
    Close {
        tab_ids: Vec<String>,
    },
    Move {
        to_window: Option<String>,
        to_tab: Option<String>,
        index: MoveIndex,
        verify: bool,
        tab_ids: Vec<String>,
    },
    Activate {
        tab_id: String,
    },
    Open {
        url: String,
        browser: Option<String>,
        window: Option<String>,
        index: Option<usize>,
    },
    Clients,
    Doctor {
        browser: Option<String>,
        chrome_extension_id: Option<String>,
    },
    Synced {
        command: SyncedCommand,
    },
    Install {
        mediator_path: Option<PathBuf>,
        chrome_extension_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncedCommand {
    List {
        format: OutputFormat,
        browser: Option<String>,
        archived: bool,
    },
}

impl Cli {
    pub fn parse_env() -> Result<Self, CliParseError> {
        Self::try_parse_from(std::env::args_os())
    }

    pub fn try_parse_from<I, T>(args: I) -> Result<Self, CliParseError>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        let mut iter = args.into_iter().map(Into::into);
        if iter.next().is_none() {
            return Err(CliParseError::usage(TOP_HELP));
        }

        let remaining: Vec<OsString> = iter.collect();
        if remaining.is_empty() {
            return Err(CliParseError::usage(TOP_HELP));
        }

        let mut cursor = ArgCursor::new(remaining);
        let first = cursor.next_str(TOP_USAGE)?;

        match first.as_str() {
            "-h" | "--help" => Err(CliParseError::help(TOP_HELP)),
            "-V" | "--version" => Err(CliParseError::version()),
            "help" => parse_top_help(&mut cursor),
            "list" => parse_list(&mut cursor, LIST_HELP, LIST_USAGE).map(|(format, browser)| Cli {
                command: Command::List { format, browser },
            }),
            "windows" => {
                parse_list(&mut cursor, WINDOWS_HELP, WINDOWS_USAGE).map(|(format, browser)| Cli {
                    command: Command::Windows { format, browser },
                })
            }
            "close" => parse_close(&mut cursor).map(|tab_ids| Cli {
                command: Command::Close { tab_ids },
            }),
            "move" => parse_move(&mut cursor).map(|command| Cli { command }),
            "activate" => parse_activate(&mut cursor).map(|tab_id| Cli {
                command: Command::Activate { tab_id },
            }),
            "open" => parse_open(&mut cursor).map(|command| Cli { command }),
            "clients" => parse_clients(&mut cursor).map(|()| Cli {
                command: Command::Clients,
            }),
            "doctor" => parse_doctor(&mut cursor).map(|command| Cli { command }),
            "synced" => parse_synced(&mut cursor).map(|command| Cli {
                command: Command::Synced { command },
            }),
            "install" => parse_install(&mut cursor).map(|command| Cli { command }),
            other if other.starts_with('-') => Err(unexpected_arg(other, TOP_USAGE)),
            other => Err(unrecognized_subcommand(other, TOP_USAGE)),
        }
    }
}

struct ArgCursor {
    args: Vec<OsString>,
    pos: usize,
    end_of_options: bool,
}

impl ArgCursor {
    fn new(args: Vec<OsString>) -> Self {
        Self {
            args,
            pos: 0,
            end_of_options: false,
        }
    }

    fn peek(&self) -> Option<&OsString> {
        self.args.get(self.pos)
    }

    fn next_os(&mut self) -> Option<OsString> {
        if self.pos < self.args.len() {
            let value = std::mem::take(&mut self.args[self.pos]);
            self.pos += 1;
            Some(value)
        } else {
            None
        }
    }

    fn next_str(&mut self, usage: &str) -> Result<String, CliParseError> {
        let os = self
            .next_os()
            .ok_or_else(|| CliParseError::usage(usage.to_string()))?;
        os_to_utf8(os, usage)
    }

    fn take_value_str(
        &mut self,
        flag: &str,
        inline: Option<&str>,
        allow_negative: bool,
        usage: &str,
    ) -> Result<String, CliParseError> {
        if let Some(value) = inline {
            return Ok(value.to_string());
        }
        let Some(peeked) = self.peek() else {
            return Err(missing_value(flag, usage));
        };
        if let Some(text) = peeked.to_str() {
            if is_option_like(text) && !(allow_negative && is_negative_number(text)) {
                return Err(missing_value(flag, usage));
            }
        }
        let os = self.next_os().expect("peeked argument exists");
        os_to_utf8(os, usage)
    }

    fn take_value_path(
        &mut self,
        flag: &str,
        inline: Option<&str>,
        usage: &str,
    ) -> Result<PathBuf, CliParseError> {
        if let Some(value) = inline {
            return Ok(PathBuf::from(value));
        }
        let Some(peeked) = self.peek() else {
            return Err(missing_value(flag, usage));
        };
        if let Some(text) = peeked.to_str() {
            if is_option_like(text) {
                return Err(missing_value(flag, usage));
            }
        }
        let os = self.next_os().expect("peeked argument exists");
        Ok(PathBuf::from(os))
    }
}

enum ParsedToken {
    Long {
        name: String,
        inline: Option<String>,
    },
    Short {
        flag: char,
        inline: Option<String>,
    },
    Positional(String),
}

fn next_token(cursor: &mut ArgCursor, usage: &str) -> Result<Option<ParsedToken>, CliParseError> {
    loop {
        let Some(os) = cursor.next_os() else {
            return Ok(None);
        };
        let text = os_to_utf8(os, usage)?;
        if cursor.end_of_options {
            return Ok(Some(ParsedToken::Positional(text)));
        }
        if text == "--" {
            cursor.end_of_options = true;
            continue;
        }
        if let Some(rest) = text.strip_prefix("--") {
            let (name, inline) = match rest.split_once('=') {
                Some((flag_name, value)) => (format!("--{flag_name}"), Some(value.to_string())),
                None => (text, None),
            };
            return Ok(Some(ParsedToken::Long { name, inline }));
        }
        if let Some(rest) = text.strip_prefix('-') {
            let mut chars = rest.chars();
            if let Some(flag) = chars.next() {
                let tail = chars.as_str();
                let inline = if tail.is_empty() {
                    None
                } else if let Some(after_eq) = tail.strip_prefix('=') {
                    Some(after_eq.to_string())
                } else {
                    Some(tail.to_string())
                };
                return Ok(Some(ParsedToken::Short { flag, inline }));
            }
        }
        return Ok(Some(ParsedToken::Positional(text)));
    }
}

fn is_option_like(text: &str) -> bool {
    text.starts_with('-') && text.len() > 1
}

fn is_negative_number(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'-' && bytes[1].is_ascii_digit()
}

fn os_to_utf8(value: OsString, usage: &str) -> Result<String, CliParseError> {
    value.into_string().map_err(|raw| {
        CliParseError::usage(format!(
            "error: invalid UTF-8 argument '{}'\n\n{usage}",
            raw.to_string_lossy()
        ))
    })
}

fn unexpected_arg(arg: &str, usage: &str) -> CliParseError {
    CliParseError::usage(format!(
        "error: unexpected argument '{arg}' found\n\n{usage}"
    ))
}

fn unrecognized_subcommand(sub: &str, usage: &str) -> CliParseError {
    CliParseError::usage(format!("error: unrecognized subcommand '{sub}'\n\n{usage}"))
}

fn missing_value(flag: &str, usage: &str) -> CliParseError {
    CliParseError::usage(format!(
        "error: a value is required for '{flag}' but none was supplied\n\n{usage}"
    ))
}

fn unexpected_flag_value(flag: &str, usage: &str) -> CliParseError {
    CliParseError::usage(format!("error: unexpected value for '{flag}'\n\n{usage}"))
}

fn duplicate_arg(flag: &str, usage: &str) -> CliParseError {
    CliParseError::usage(format!(
        "error: the argument '{flag}' cannot be used multiple times\n\n{usage}"
    ))
}

fn missing_required(arg: &str, usage: &str) -> CliParseError {
    CliParseError::usage(format!(
        "error: the following required arguments were not provided:\n  {arg}\n\n{usage}"
    ))
}

fn invalid_value(flag: &str, value: &str, reason: &str, usage: &str) -> CliParseError {
    CliParseError::usage(format!(
        "error: invalid value '{value}' for '{flag}': {reason}\n\n{usage}"
    ))
}

fn reject_inline_for_bool(
    flag: &str,
    inline: Option<&str>,
    usage: &str,
) -> Result<(), CliParseError> {
    if inline.is_some() {
        return Err(unexpected_flag_value(flag, usage));
    }
    Ok(())
}

fn parse_top_help(cursor: &mut ArgCursor) -> Result<Cli, CliParseError> {
    let Some(first) = cursor.next_os() else {
        return Err(CliParseError::help(TOP_HELP));
    };
    let name = os_to_utf8(first, TOP_USAGE)?;
    match name.as_str() {
        "-h" | "--help" | "help" => Err(CliParseError::help(TOP_HELP)),
        "list" => ensure_no_more_help_args(cursor, LIST_HELP),
        "windows" => ensure_no_more_help_args(cursor, WINDOWS_HELP),
        "close" => ensure_no_more_help_args(cursor, CLOSE_HELP),
        "move" => ensure_no_more_help_args(cursor, MOVE_HELP),
        "activate" => ensure_no_more_help_args(cursor, ACTIVATE_HELP),
        "open" => ensure_no_more_help_args(cursor, OPEN_HELP),
        "clients" => ensure_no_more_help_args(cursor, CLIENTS_HELP),
        "doctor" => ensure_no_more_help_args(cursor, DOCTOR_HELP),
        "install" => ensure_no_more_help_args(cursor, INSTALL_HELP),
        "synced" => match cursor.next_os() {
            None => Err(CliParseError::help(SYNCED_HELP)),
            Some(second) => {
                let sub = os_to_utf8(second, SYNCED_USAGE)?;
                match sub.as_str() {
                    "list" => ensure_no_more_help_args(cursor, SYNCED_LIST_HELP),
                    "help" => Err(CliParseError::help(SYNCED_HELP)),
                    other => Err(unrecognized_subcommand(other, SYNCED_USAGE)),
                }
            }
        },
        other => Err(unrecognized_subcommand(other, TOP_USAGE)),
    }
}

fn ensure_no_more_help_args(
    cursor: &mut ArgCursor,
    help: &'static str,
) -> Result<Cli, CliParseError> {
    if let Some(extra) = cursor.next_os() {
        let extra = os_to_utf8(extra, TOP_USAGE)?;
        return Err(unrecognized_subcommand(&extra, TOP_USAGE));
    }
    Err(CliParseError::help(help))
}

fn parse_list(
    cursor: &mut ArgCursor,
    help: &'static str,
    usage: &'static str,
) -> Result<(OutputFormat, Option<String>), CliParseError> {
    let mut format: Option<OutputFormat> = None;
    let mut browser: Option<String> = None;

    while let Some(token) = next_token(cursor, usage)? {
        match token {
            ParsedToken::Long { name, inline } => match name.as_str() {
                "--help" => {
                    reject_inline_for_bool("--help", inline.as_deref(), usage)?;
                    return Err(CliParseError::help(help));
                }
                "--format" => {
                    if format.is_some() {
                        return Err(duplicate_arg("--format <FORMAT>", usage));
                    }
                    let raw = cursor.take_value_str(
                        "--format <FORMAT>",
                        inline.as_deref(),
                        false,
                        usage,
                    )?;
                    let parsed = OutputFormat::from_str(&raw).map_err(|reason| {
                        CliParseError::usage(format!("error: {reason}\n\n{usage}"))
                    })?;
                    format = Some(parsed);
                }
                "--browser" => {
                    if browser.is_some() {
                        return Err(duplicate_arg("--browser <BROWSER>", usage));
                    }
                    let raw = cursor.take_value_str(
                        "--browser <BROWSER>",
                        inline.as_deref(),
                        false,
                        usage,
                    )?;
                    browser = Some(raw);
                }
                _ => return Err(unexpected_arg(&name, usage)),
            },
            ParsedToken::Short { flag, inline } => match flag {
                'h' => {
                    reject_inline_for_bool("-h", inline.as_deref(), usage)?;
                    return Err(CliParseError::help(help));
                }
                'f' => {
                    if format.is_some() {
                        return Err(duplicate_arg("--format <FORMAT>", usage));
                    }
                    let raw = cursor.take_value_str(
                        "--format <FORMAT>",
                        inline.as_deref(),
                        false,
                        usage,
                    )?;
                    let parsed = OutputFormat::from_str(&raw).map_err(|reason| {
                        CliParseError::usage(format!("error: {reason}\n\n{usage}"))
                    })?;
                    format = Some(parsed);
                }
                'b' => {
                    if browser.is_some() {
                        return Err(duplicate_arg("--browser <BROWSER>", usage));
                    }
                    let raw = cursor.take_value_str(
                        "--browser <BROWSER>",
                        inline.as_deref(),
                        false,
                        usage,
                    )?;
                    browser = Some(raw);
                }
                other => return Err(unexpected_arg(&format!("-{other}"), usage)),
            },
            ParsedToken::Positional(arg) => return Err(unexpected_arg(&arg, usage)),
        }
    }

    Ok((format.unwrap_or(OutputFormat::Tsv), browser))
}

fn parse_close(cursor: &mut ArgCursor) -> Result<Vec<String>, CliParseError> {
    let mut tab_ids = Vec::new();

    while let Some(token) = next_token(cursor, CLOSE_USAGE)? {
        match token {
            ParsedToken::Long { name, inline } => match name.as_str() {
                "--help" => {
                    reject_inline_for_bool("--help", inline.as_deref(), CLOSE_USAGE)?;
                    return Err(CliParseError::help(CLOSE_HELP));
                }
                _ => return Err(unexpected_arg(&name, CLOSE_USAGE)),
            },
            ParsedToken::Short { flag, inline } => match flag {
                'h' => {
                    reject_inline_for_bool("-h", inline.as_deref(), CLOSE_USAGE)?;
                    return Err(CliParseError::help(CLOSE_HELP));
                }
                other => return Err(unexpected_arg(&format!("-{other}"), CLOSE_USAGE)),
            },
            ParsedToken::Positional(arg) => tab_ids.push(arg),
        }
    }

    Ok(tab_ids)
}

fn parse_move(cursor: &mut ArgCursor) -> Result<Command, CliParseError> {
    let mut to_window: Option<String> = None;
    let mut to_tab: Option<String> = None;
    let mut index: Option<MoveIndex> = None;
    let mut verify = false;
    let mut tab_ids = Vec::new();

    while let Some(token) = next_token(cursor, MOVE_USAGE)? {
        match token {
            ParsedToken::Long { name, inline } => match name.as_str() {
                "--help" => {
                    reject_inline_for_bool("--help", inline.as_deref(), MOVE_USAGE)?;
                    return Err(CliParseError::help(MOVE_HELP));
                }
                "--to-window" => {
                    if to_window.is_some() {
                        return Err(duplicate_arg("--to-window <WINDOW_ID>", MOVE_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--to-window <WINDOW_ID>",
                        inline.as_deref(),
                        false,
                        MOVE_USAGE,
                    )?;
                    to_window = Some(raw);
                }
                "--to-tab" => {
                    if to_tab.is_some() {
                        return Err(duplicate_arg("--to-tab <TAB_ID>", MOVE_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--to-tab <TAB_ID>",
                        inline.as_deref(),
                        false,
                        MOVE_USAGE,
                    )?;
                    to_tab = Some(raw);
                }
                "--index" => {
                    if index.is_some() {
                        return Err(duplicate_arg("--index <INDEX>", MOVE_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--index <INDEX>",
                        inline.as_deref(),
                        true,
                        MOVE_USAGE,
                    )?;
                    let parsed = parse_move_index(&raw).map_err(|reason| {
                        invalid_value("--index <INDEX>", &raw, &reason, MOVE_USAGE)
                    })?;
                    index = Some(parsed);
                }
                "--verify" => {
                    reject_inline_for_bool("--verify", inline.as_deref(), MOVE_USAGE)?;
                    if verify {
                        return Err(duplicate_arg("--verify", MOVE_USAGE));
                    }
                    verify = true;
                }
                _ => return Err(unexpected_arg(&name, MOVE_USAGE)),
            },
            ParsedToken::Short { flag, inline } => match flag {
                'h' => {
                    reject_inline_for_bool("-h", inline.as_deref(), MOVE_USAGE)?;
                    return Err(CliParseError::help(MOVE_HELP));
                }
                other => return Err(unexpected_arg(&format!("-{other}"), MOVE_USAGE)),
            },
            ParsedToken::Positional(arg) => tab_ids.push(arg),
        }
    }

    match (&to_window, &to_tab) {
        (Some(_), Some(_)) => {
            return Err(CliParseError::usage(format!(
                "error: the argument '--to-window <WINDOW_ID>' cannot be used with '--to-tab <TAB_ID>'\n\n{MOVE_USAGE}"
            )));
        }
        (None, None) => {
            return Err(missing_required(
                "<--to-window <WINDOW_ID>|--to-tab <TAB_ID>>",
                MOVE_USAGE,
            ));
        }
        _ => {}
    }

    Ok(Command::Move {
        to_window,
        to_tab,
        index: index.unwrap_or(MoveIndex::Append),
        verify,
        tab_ids,
    })
}

fn parse_activate(cursor: &mut ArgCursor) -> Result<String, CliParseError> {
    let mut tab_id: Option<String> = None;

    while let Some(token) = next_token(cursor, ACTIVATE_USAGE)? {
        match token {
            ParsedToken::Long { name, inline } => match name.as_str() {
                "--help" => {
                    reject_inline_for_bool("--help", inline.as_deref(), ACTIVATE_USAGE)?;
                    return Err(CliParseError::help(ACTIVATE_HELP));
                }
                _ => return Err(unexpected_arg(&name, ACTIVATE_USAGE)),
            },
            ParsedToken::Short { flag, inline } => match flag {
                'h' => {
                    reject_inline_for_bool("-h", inline.as_deref(), ACTIVATE_USAGE)?;
                    return Err(CliParseError::help(ACTIVATE_HELP));
                }
                other => return Err(unexpected_arg(&format!("-{other}"), ACTIVATE_USAGE)),
            },
            ParsedToken::Positional(arg) => {
                if tab_id.is_some() {
                    return Err(unexpected_arg(&arg, ACTIVATE_USAGE));
                }
                tab_id = Some(arg);
            }
        }
    }

    tab_id.ok_or_else(|| missing_required("<TAB_ID>", ACTIVATE_USAGE))
}

fn parse_open(cursor: &mut ArgCursor) -> Result<Command, CliParseError> {
    let mut url: Option<String> = None;
    let mut browser: Option<String> = None;
    let mut window: Option<String> = None;
    let mut index: Option<usize> = None;

    while let Some(token) = next_token(cursor, OPEN_USAGE)? {
        match token {
            ParsedToken::Long { name, inline } => match name.as_str() {
                "--help" => {
                    reject_inline_for_bool("--help", inline.as_deref(), OPEN_USAGE)?;
                    return Err(CliParseError::help(OPEN_HELP));
                }
                "--browser" => {
                    if browser.is_some() {
                        return Err(duplicate_arg("--browser <BROWSER>", OPEN_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--browser <BROWSER>",
                        inline.as_deref(),
                        false,
                        OPEN_USAGE,
                    )?;
                    browser = Some(raw);
                }
                "--window" => {
                    if window.is_some() {
                        return Err(duplicate_arg("--window <WINDOW_ID>", OPEN_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--window <WINDOW_ID>",
                        inline.as_deref(),
                        false,
                        OPEN_USAGE,
                    )?;
                    window = Some(raw);
                }
                "--index" => {
                    if index.is_some() {
                        return Err(duplicate_arg("--index <INDEX>", OPEN_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--index <INDEX>",
                        inline.as_deref(),
                        true,
                        OPEN_USAGE,
                    )?;
                    let parsed = raw.parse::<usize>().map_err(|err| {
                        invalid_value("--index <INDEX>", &raw, &err.to_string(), OPEN_USAGE)
                    })?;
                    index = Some(parsed);
                }
                _ => return Err(unexpected_arg(&name, OPEN_USAGE)),
            },
            ParsedToken::Short { flag, inline } => match flag {
                'h' => {
                    reject_inline_for_bool("-h", inline.as_deref(), OPEN_USAGE)?;
                    return Err(CliParseError::help(OPEN_HELP));
                }
                'b' => {
                    if browser.is_some() {
                        return Err(duplicate_arg("--browser <BROWSER>", OPEN_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--browser <BROWSER>",
                        inline.as_deref(),
                        false,
                        OPEN_USAGE,
                    )?;
                    browser = Some(raw);
                }
                other => return Err(unexpected_arg(&format!("-{other}"), OPEN_USAGE)),
            },
            ParsedToken::Positional(arg) => {
                if url.is_some() {
                    return Err(unexpected_arg(&arg, OPEN_USAGE));
                }
                url = Some(arg);
            }
        }
    }

    let url = url.ok_or_else(|| missing_required("<URL>", OPEN_USAGE))?;
    Ok(Command::Open {
        url,
        browser,
        window,
        index,
    })
}

fn parse_clients(cursor: &mut ArgCursor) -> Result<(), CliParseError> {
    if let Some(token) = next_token(cursor, CLIENTS_USAGE)? {
        match token {
            ParsedToken::Long { name, inline } => match name.as_str() {
                "--help" => {
                    reject_inline_for_bool("--help", inline.as_deref(), CLIENTS_USAGE)?;
                    return Err(CliParseError::help(CLIENTS_HELP));
                }
                _ => return Err(unexpected_arg(&name, CLIENTS_USAGE)),
            },
            ParsedToken::Short { flag, inline } => match flag {
                'h' => {
                    reject_inline_for_bool("-h", inline.as_deref(), CLIENTS_USAGE)?;
                    return Err(CliParseError::help(CLIENTS_HELP));
                }
                other => return Err(unexpected_arg(&format!("-{other}"), CLIENTS_USAGE)),
            },
            ParsedToken::Positional(arg) => return Err(unexpected_arg(&arg, CLIENTS_USAGE)),
        }
    }

    Ok(())
}

fn parse_doctor(cursor: &mut ArgCursor) -> Result<Command, CliParseError> {
    let mut browser: Option<String> = None;
    let mut chrome_extension_id: Option<String> = None;

    while let Some(token) = next_token(cursor, DOCTOR_USAGE)? {
        match token {
            ParsedToken::Long { name, inline } => match name.as_str() {
                "--help" => {
                    reject_inline_for_bool("--help", inline.as_deref(), DOCTOR_USAGE)?;
                    return Err(CliParseError::help(DOCTOR_HELP));
                }
                "--browser" => {
                    if browser.is_some() {
                        return Err(duplicate_arg("--browser <BROWSER>", DOCTOR_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--browser <BROWSER>",
                        inline.as_deref(),
                        false,
                        DOCTOR_USAGE,
                    )?;
                    browser = Some(raw);
                }
                "--chrome-extension-id" => {
                    if chrome_extension_id.is_some() {
                        return Err(duplicate_arg(
                            "--chrome-extension-id <CHROME_EXTENSION_ID>",
                            DOCTOR_USAGE,
                        ));
                    }
                    let raw = cursor.take_value_str(
                        "--chrome-extension-id <CHROME_EXTENSION_ID>",
                        inline.as_deref(),
                        false,
                        DOCTOR_USAGE,
                    )?;
                    chrome_extension_id = Some(raw);
                }
                _ => return Err(unexpected_arg(&name, DOCTOR_USAGE)),
            },
            ParsedToken::Short { flag, inline } => match flag {
                'h' => {
                    reject_inline_for_bool("-h", inline.as_deref(), DOCTOR_USAGE)?;
                    return Err(CliParseError::help(DOCTOR_HELP));
                }
                'b' => {
                    if browser.is_some() {
                        return Err(duplicate_arg("--browser <BROWSER>", DOCTOR_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--browser <BROWSER>",
                        inline.as_deref(),
                        false,
                        DOCTOR_USAGE,
                    )?;
                    browser = Some(raw);
                }
                other => return Err(unexpected_arg(&format!("-{other}"), DOCTOR_USAGE)),
            },
            ParsedToken::Positional(arg) => return Err(unexpected_arg(&arg, DOCTOR_USAGE)),
        }
    }

    Ok(Command::Doctor {
        browser,
        chrome_extension_id,
    })
}

fn parse_install(cursor: &mut ArgCursor) -> Result<Command, CliParseError> {
    let mut mediator_path: Option<PathBuf> = None;
    let mut chrome_extension_id: Option<String> = None;

    while let Some(token) = next_token(cursor, INSTALL_USAGE)? {
        match token {
            ParsedToken::Long { name, inline } => match name.as_str() {
                "--help" => {
                    reject_inline_for_bool("--help", inline.as_deref(), INSTALL_USAGE)?;
                    return Err(CliParseError::help(INSTALL_HELP));
                }
                "--mediator-path" => {
                    if mediator_path.is_some() {
                        return Err(duplicate_arg(
                            "--mediator-path <MEDIATOR_PATH>",
                            INSTALL_USAGE,
                        ));
                    }
                    let path = cursor.take_value_path(
                        "--mediator-path <MEDIATOR_PATH>",
                        inline.as_deref(),
                        INSTALL_USAGE,
                    )?;
                    mediator_path = Some(path);
                }
                "--chrome-extension-id" => {
                    if chrome_extension_id.is_some() {
                        return Err(duplicate_arg(
                            "--chrome-extension-id <CHROME_EXTENSION_ID>",
                            INSTALL_USAGE,
                        ));
                    }
                    let raw = cursor.take_value_str(
                        "--chrome-extension-id <CHROME_EXTENSION_ID>",
                        inline.as_deref(),
                        false,
                        INSTALL_USAGE,
                    )?;
                    chrome_extension_id = Some(raw);
                }
                _ => return Err(unexpected_arg(&name, INSTALL_USAGE)),
            },
            ParsedToken::Short { flag, inline } => match flag {
                'h' => {
                    reject_inline_for_bool("-h", inline.as_deref(), INSTALL_USAGE)?;
                    return Err(CliParseError::help(INSTALL_HELP));
                }
                other => return Err(unexpected_arg(&format!("-{other}"), INSTALL_USAGE)),
            },
            ParsedToken::Positional(arg) => return Err(unexpected_arg(&arg, INSTALL_USAGE)),
        }
    }

    Ok(Command::Install {
        mediator_path,
        chrome_extension_id,
    })
}

fn parse_synced(cursor: &mut ArgCursor) -> Result<SyncedCommand, CliParseError> {
    let Some(first) = cursor.next_os() else {
        return Err(CliParseError::usage(SYNCED_HELP));
    };
    let name = os_to_utf8(first, SYNCED_USAGE)?;
    match name.as_str() {
        "-h" | "--help" => Err(CliParseError::help(SYNCED_HELP)),
        "help" => match cursor.next_os() {
            None => Err(CliParseError::help(SYNCED_HELP)),
            Some(second) => {
                let sub = os_to_utf8(second, SYNCED_USAGE)?;
                match sub.as_str() {
                    "list" => {
                        if let Some(extra) = cursor.next_os() {
                            let extra = os_to_utf8(extra, SYNCED_USAGE)?;
                            return Err(unrecognized_subcommand(&extra, SYNCED_USAGE));
                        }
                        Err(CliParseError::help(SYNCED_LIST_HELP))
                    }
                    "help" | "-h" | "--help" => Err(CliParseError::help(SYNCED_HELP)),
                    other => Err(unrecognized_subcommand(other, SYNCED_USAGE)),
                }
            }
        },
        "list" => parse_synced_list(cursor),
        other if other.starts_with('-') => Err(unexpected_arg(other, SYNCED_USAGE)),
        other => Err(unrecognized_subcommand(other, SYNCED_USAGE)),
    }
}

fn parse_synced_list(cursor: &mut ArgCursor) -> Result<SyncedCommand, CliParseError> {
    let mut format: Option<OutputFormat> = None;
    let mut browser: Option<String> = None;
    let mut archived = false;

    while let Some(token) = next_token(cursor, SYNCED_LIST_USAGE)? {
        match token {
            ParsedToken::Long { name, inline } => match name.as_str() {
                "--help" => {
                    reject_inline_for_bool("--help", inline.as_deref(), SYNCED_LIST_USAGE)?;
                    return Err(CliParseError::help(SYNCED_LIST_HELP));
                }
                "--format" => {
                    if format.is_some() {
                        return Err(duplicate_arg("--format <FORMAT>", SYNCED_LIST_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--format <FORMAT>",
                        inline.as_deref(),
                        false,
                        SYNCED_LIST_USAGE,
                    )?;
                    let parsed = OutputFormat::from_str(&raw).map_err(|reason| {
                        CliParseError::usage(format!("error: {reason}\n\n{SYNCED_LIST_USAGE}"))
                    })?;
                    format = Some(parsed);
                }
                "--browser" => {
                    if browser.is_some() {
                        return Err(duplicate_arg("--browser <BROWSER>", SYNCED_LIST_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--browser <BROWSER>",
                        inline.as_deref(),
                        false,
                        SYNCED_LIST_USAGE,
                    )?;
                    browser = Some(raw);
                }
                "--archived" => {
                    reject_inline_for_bool("--archived", inline.as_deref(), SYNCED_LIST_USAGE)?;
                    if archived {
                        return Err(duplicate_arg("--archived", SYNCED_LIST_USAGE));
                    }
                    archived = true;
                }
                _ => return Err(unexpected_arg(&name, SYNCED_LIST_USAGE)),
            },
            ParsedToken::Short { flag, inline } => match flag {
                'h' => {
                    reject_inline_for_bool("-h", inline.as_deref(), SYNCED_LIST_USAGE)?;
                    return Err(CliParseError::help(SYNCED_LIST_HELP));
                }
                'f' => {
                    if format.is_some() {
                        return Err(duplicate_arg("--format <FORMAT>", SYNCED_LIST_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--format <FORMAT>",
                        inline.as_deref(),
                        false,
                        SYNCED_LIST_USAGE,
                    )?;
                    let parsed = OutputFormat::from_str(&raw).map_err(|reason| {
                        CliParseError::usage(format!("error: {reason}\n\n{SYNCED_LIST_USAGE}"))
                    })?;
                    format = Some(parsed);
                }
                'b' => {
                    if browser.is_some() {
                        return Err(duplicate_arg("--browser <BROWSER>", SYNCED_LIST_USAGE));
                    }
                    let raw = cursor.take_value_str(
                        "--browser <BROWSER>",
                        inline.as_deref(),
                        false,
                        SYNCED_LIST_USAGE,
                    )?;
                    browser = Some(raw);
                }
                other => return Err(unexpected_arg(&format!("-{other}"), SYNCED_LIST_USAGE)),
            },
            ParsedToken::Positional(arg) => return Err(unexpected_arg(&arg, SYNCED_LIST_USAGE)),
        }
    }

    Ok(SyncedCommand::List {
        format: format.unwrap_or(OutputFormat::Tsv),
        browser,
        archived,
    })
}
