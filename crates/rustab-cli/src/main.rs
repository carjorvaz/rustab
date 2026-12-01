use rustab_cli::{
    cmd_activate, cmd_clients, cmd_close, cmd_doctor, cmd_install, cmd_list, cmd_move, cmd_open,
    cmd_synced_list, cmd_windows, collect_tab_ids, discover_sockets, parse_browser_filter,
    parse_tab_ids, parse_window_arg, Cli, CliError, Command, MoveTarget, SyncedCommand,
    SyncedSource, UnixRpcTransport,
};
use rustab_protocol::TabRef;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    reset_sigpipe();

    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();

    let cli = match Cli::parse_env() {
        Ok(cli) => cli,
        Err(error) => {
            if error.is_help_or_version() {
                let _ = write!(stdout, "{error}");
            } else {
                let _ = write!(stderr, "{error}");
            }
            return error.exit_code();
        }
    };

    let result = match cli.command {
        Command::Clients => run_clients(&mut stdout),
        Command::Install {
            mediator_path,
            chrome_extension_id,
        } => cmd_install(
            mediator_path,
            chrome_extension_id.as_deref(),
            &mut stdout,
            &mut stderr,
        ),
        Command::Synced { command } => match command {
            SyncedCommand::List {
                format,
                browser,
                archived,
            } => {
                let source = if archived {
                    SyncedSource::Archived
                } else {
                    SyncedSource::Current
                };
                cmd_synced_list(format, browser.as_deref(), source, &mut stdout)
            }
        },
        async_command => run_async_command(async_command, &mut stdout, &mut stderr),
    };

    match result {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            ExitCode::FAILURE
        }
    }
}

fn run_clients(stdout: &mut dyn Write) -> Result<ExitCode, CliError> {
    let sockets = discover_sockets(None)?;
    cmd_clients(&sockets, stdout)
}

fn run_async_command(
    command: Command,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ExitCode, CliError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(CliError::Io)?;
    let transport = UnixRpcTransport;

    runtime.block_on(async move {
        match command {
            Command::List { format, browser } => {
                let filter = parse_browser_filter(browser.as_deref())?;
                let sockets = discover_sockets(filter)?;
                cmd_list(&transport, &sockets, format, filter, stdout, stderr).await
            }
            Command::Windows { format, browser } => {
                let filter = parse_browser_filter(browser.as_deref())?;
                let sockets = discover_sockets(filter)?;
                cmd_windows(&transport, &sockets, format, filter, stdout, stderr).await
            }
            Command::Close { tab_ids } => {
                let raw_ids = collect_tab_ids(tab_ids)?;
                let tab_refs = parse_tab_ids(&raw_ids)?;
                let sockets = discover_sockets(None)?;
                cmd_close(&transport, &sockets, tab_refs, stdout, stderr).await
            }
            Command::Move {
                to_window,
                to_tab,
                index,
                verify,
                tab_ids,
            } => {
                let target = MoveTarget::from_cli_args(to_window.as_deref(), to_tab.as_deref())?;
                let raw_ids = collect_tab_ids(tab_ids)?;
                let tab_refs = parse_tab_ids(&raw_ids)?;
                let sockets = discover_sockets(None)?;
                cmd_move(
                    &transport, &sockets, tab_refs, target, index, verify, stdout, stderr,
                )
                .await
            }
            Command::Activate { tab_id } => {
                let tab_ref = TabRef::parse(&tab_id).map_err(|_| {
                    CliError::InvalidInput(format!(
                        "Invalid tab ID format: {tab_id} (expected prefix.pid.id, e.g. c.4242.123)"
                    ))
                })?;
                let sockets = discover_sockets(None)?;
                cmd_activate(&transport, &sockets, tab_ref).await
            }
            Command::Open {
                url,
                browser,
                window,
                index,
            } => {
                let filter = parse_browser_filter(browser.as_deref())?;
                let window_arg = window.as_deref().map(parse_window_arg).transpose()?;
                let sockets = discover_sockets(filter)?;
                cmd_open(
                    &transport, &sockets, &url, filter, window_arg, index, stdout, stderr,
                )
                .await
            }
            Command::Doctor {
                browser,
                chrome_extension_id,
            } => {
                let filter = parse_browser_filter(browser.as_deref())?;
                cmd_doctor(&transport, filter, chrome_extension_id.as_deref(), stdout).await
            }
            Command::Clients | Command::Install { .. } | Command::Synced { .. } => {
                unreachable!("sync commands are handled before creating the async runtime")
            }
        }
    })
}

#[cfg(unix)]
fn reset_sigpipe() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn reset_sigpipe() {}
