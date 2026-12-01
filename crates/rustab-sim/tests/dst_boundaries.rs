use rustab_cli::{
    build_manifest, cmd_doctor_with, cmd_install_in, collect_tab_ids_from_reader,
    discover_sockets_in, has_browser_profile, has_browser_profile_dir, manifest_target_dirs,
    primary_manifest_path, run_doctor, validate_chrome_extension_id, validate_manifest, Cli,
    CliError, CliParseErrorKind, Command, DiagnosticLevel, DoctorEnv, MoveIndex, OutputFormat,
    SyncedCommand, SyncedSource,
};
use rustab_mediator::detect_browser_from_launch_context;
use rustab_protocol::{
    current_pid, is_pid_alive, prepare_socket_dir_at, validate_socket_dir, BrowserKind,
    FramingMode, InstanceScope, ManifestFamily, MediatorPid, ProtocolError, RpcCall, RpcError,
    RpcErrorCode, RpcRequest, RpcResponse, SocketDescriptor, TabId, TabRef, TimeoutConfig,
    WindowId, WindowRef, BROWSERS, CHROME_EXTENSION_ID, FIREFOX_EXTENSION_ID, MAX_TIMEOUT_SECS,
    NATIVE_HOST_NAME, ORION_CLIENT_REQUEST_TIMEOUT_HEADROOM_SECS,
};
use rustab_sim::{
    run_paused_async, sim_seeds, SimBrowserModel, SimBrowserNode, SimBrowserSpec, SimNetwork,
    SimRng, SimTabSpec, SimWindowSpec, TempDir,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{self, BufRead, Read};
use std::process::ExitCode;
use std::str::FromStr;

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "injected read error",
        ))
    }
}

impl BufRead for FailingReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "injected fill_buf error",
        ))
    }

    fn consume(&mut self, _amt: usize) {}
}

#[test]
fn browser_kind_bijection_and_properties() {
    let all = [
        BrowserKind::Brave,
        BrowserKind::Chrome,
        BrowserKind::Chromium,
        BrowserKind::Edge,
        BrowserKind::Firefox,
        BrowserKind::Orion,
        BrowserKind::Unknown,
        BrowserKind::Vivaldi,
        BrowserKind::Zen,
    ];

    let mut prefixes = BTreeSet::new();
    let mut names = BTreeSet::new();
    for kind in all {
        let prefix = kind.prefix();
        assert!(prefixes.insert(prefix), "duplicate prefix {prefix}");
        assert_eq!(BrowserKind::from_prefix(prefix), Some(kind));

        let name = kind.as_str();
        assert!(names.insert(name), "duplicate name {name}");
        assert_eq!(BrowserKind::from_str(name).unwrap(), kind);
        assert_eq!(
            BrowserKind::from_str(&name.to_ascii_uppercase()).unwrap(),
            kind
        );
        assert_eq!(BrowserKind::from_name(name), kind);

        let json = serde_json::to_string(&kind).unwrap();
        let decoded: BrowserKind = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, kind);

        match kind {
            BrowserKind::Orion => assert_eq!(kind.framing_mode(), FramingMode::OrionLenient),
            _ => assert_eq!(kind.framing_mode(), FramingMode::Strict),
        }

        match kind {
            BrowserKind::Firefox | BrowserKind::Zen => {
                assert_eq!(kind.manifest_family(), ManifestFamily::Firefox);
            }
            _ => assert_eq!(kind.manifest_family(), ManifestFamily::Chromium),
        }
    }

    assert_eq!(BrowserKind::Unknown.prefix(), "u");
    assert_eq!(BrowserKind::Orion.prefix(), "or");
    assert_eq!(BrowserKind::Chromium.prefix(), "cr");
    assert_eq!(BrowserKind::parse_known("unknown"), None);
    assert_eq!(
        BrowserKind::from_name("not-a-browser"),
        BrowserKind::Unknown
    );
    assert!(matches!(
        BrowserKind::from_str("not-a-browser"),
        Err(ProtocolError::UnknownBrowser(_))
    ));
    assert_eq!(BrowserKind::from_prefix("zz"), None);
}

#[test]
fn timeout_config_resolve_invariants_across_seeded_env_inputs() {
    let all = [
        BrowserKind::Brave,
        BrowserKind::Chrome,
        BrowserKind::Chromium,
        BrowserKind::Edge,
        BrowserKind::Firefox,
        BrowserKind::Orion,
        BrowserKind::Unknown,
        BrowserKind::Vivaldi,
        BrowserKind::Zen,
    ];

    let default_chrome = TimeoutConfig::resolve(BrowserKind::Chrome, None, None);
    assert_eq!(default_chrome.browser_request.as_secs(), 10);
    assert_eq!(default_chrome.client_request.as_secs(), 15);

    let default_orion = TimeoutConfig::resolve(BrowserKind::Orion, None, None);
    assert_eq!(default_orion.browser_request.as_secs(), 60);
    assert_eq!(default_orion.client_request.as_secs(), 70);

    let edge_values = [
        "",
        "0",
        "1",
        "5",
        "10",
        "60",
        "3600",
        "3601",
        "99999999",
        "18446744073709551615",
        "-5",
        "abc",
        " 10 ",
    ];

    for seed in sim_seeds(64) {
        let mut rng = SimRng::new(seed);
        for &browser in &all {
            let env_b = if rng.gen_bool(1, 5) {
                None
            } else if rng.gen_bool(1, 2) {
                Some((*rng.choose(&edge_values).unwrap()).to_string())
            } else {
                Some(rng.gen_range_u64(0, 10_000).to_string())
            };
            let env_c = if rng.gen_bool(1, 5) {
                None
            } else if rng.gen_bool(1, 2) {
                Some((*rng.choose(&edge_values).unwrap()).to_string())
            } else {
                Some(rng.gen_range_u64(0, 10_000).to_string())
            };

            let cfg = TimeoutConfig::resolve(browser, env_b.as_deref(), env_c.as_deref());
            assert!(
                (1..=MAX_TIMEOUT_SECS).contains(&cfg.browser_request.as_secs()),
                "seed={seed}: browser timeout out of range for {browser} ({env_b:?}, {env_c:?})"
            );
            assert!(
                cfg.client_request > cfg.browser_request,
                "seed={seed}: client timeout must exceed browser timeout for {browser} ({env_b:?}, {env_c:?})"
            );
            assert!(
                cfg.client_request.as_secs()
                    <= MAX_TIMEOUT_SECS + ORION_CLIENT_REQUEST_TIMEOUT_HEADROOM_SECS,
                "seed={seed}: client timeout exceeded ceiling"
            );
        }
    }
}

#[test]
fn tab_ref_window_ref_and_socket_descriptor_parsing_and_zero_pid_rejection() {
    assert_eq!(MediatorPid::new(0), None);
    assert!(MediatorPid::from_str("0").is_err());
    assert!(TabRef::parse("c.0.42").is_err());
    assert!(TabRef::parse("or.0.1").is_err());
    assert!(WindowRef::parse("c.0.w.1").is_err());
    assert!(WindowRef::parse("u.0.w.9").is_err());
    assert_eq!(SocketDescriptor::parse_filename("chrome-0.sock"), None);
    assert_eq!(SocketDescriptor::parse_filename("-123.sock"), None);
    assert_eq!(SocketDescriptor::parse_filename("chrome-123.txt"), None);
    assert_eq!(SocketDescriptor::parse_filename("chrome.sock"), None);

    let unknown_sock = SocketDescriptor::parse_filename("mystery-88.sock").unwrap();
    assert_eq!(unknown_sock.browser, BrowserKind::Unknown);
    assert_eq!(unknown_sock.pid.get(), 88);

    let all = [
        BrowserKind::Brave,
        BrowserKind::Chrome,
        BrowserKind::Chromium,
        BrowserKind::Edge,
        BrowserKind::Firefox,
        BrowserKind::Orion,
        BrowserKind::Unknown,
        BrowserKind::Vivaldi,
        BrowserKind::Zen,
    ];

    for seed in sim_seeds(32) {
        let mut rng = SimRng::new(seed);
        for &browser in &all {
            let pid = MediatorPid::new(rng.gen_range_u64(1, u32::MAX as u64) as u32).unwrap();
            let tab_id = TabId(rng.next_u64());
            let win_id = WindowId(rng.next_u64());

            let scoped_tab = TabRef {
                browser,
                scope: InstanceScope::Pinned(pid),
                tab_id,
            };
            assert_eq!(
                TabRef::parse(&scoped_tab.to_string()).unwrap(),
                scoped_tab,
                "seed={seed}"
            );

            let legacy_tab = TabRef {
                browser,
                scope: InstanceScope::LegacySingleInstance,
                tab_id,
            };
            assert_eq!(
                TabRef::parse(&legacy_tab.to_string()).unwrap(),
                legacy_tab,
                "seed={seed}"
            );

            let scoped_win = WindowRef {
                browser,
                scope: InstanceScope::Pinned(pid),
                window_id: win_id,
            };
            assert_eq!(
                WindowRef::parse(&scoped_win.to_string()).unwrap(),
                scoped_win,
                "seed={seed}"
            );

            let legacy_win = WindowRef {
                browser,
                scope: InstanceScope::LegacySingleInstance,
                window_id: win_id,
            };
            assert_eq!(
                WindowRef::parse(&legacy_win.to_string()).unwrap(),
                legacy_win,
                "seed={seed}"
            );

            let desc = SocketDescriptor { browser, pid };
            assert_eq!(
                SocketDescriptor::parse_filename(&desc.filename()),
                Some(desc),
                "seed={seed}"
            );
        }
    }

    for bad_tab in ["", "c", "c.1.2.3", "xx.1.2", "c.abc.1", "c.-1.2", "c.1.-2"] {
        assert!(
            TabRef::parse(bad_tab).is_err(),
            "expected error for {bad_tab:?}"
        );
    }
    for bad_win in [
        "",
        "c.w",
        "c.1.x.2",
        "c.1.w.2.3",
        "xx.w.1",
        "c.w.-1",
        "c.abc.w.1",
    ] {
        assert!(
            WindowRef::parse(bad_win).is_err(),
            "expected error for {bad_win:?}"
        );
    }
}

#[test]
fn rpc_response_exclusivity_and_request_wire_contract() {
    let both = r#"{"id":1,"result":{"ok":true},"error":"boom"}"#;
    assert!(serde_json::from_str::<RpcResponse<Value>>(both).is_err());

    let neither = r#"{"id":1}"#;
    assert!(serde_json::from_str::<RpcResponse<Value>>(neither).is_err());

    let no_id = r#"{"result":[]}"#;
    assert!(serde_json::from_str::<RpcResponse<Value>>(no_id).is_err());

    let dup_result = r#"{"id":1,"result":1,"result":2}"#;
    assert!(serde_json::from_str::<RpcResponse<Value>>(dup_result).is_err());

    let ok_resp: RpcResponse<Value> = serde_json::from_str(r#"{"id":7,"result":42}"#).unwrap();
    assert!(matches!(
        ok_resp.clone().into_result_for_request(8),
        Err(ProtocolError::ResponseIdMismatch {
            expected: 8,
            actual: 7
        })
    ));
    assert_eq!(ok_resp.into_result_for_request(7).unwrap(), Value::from(42));

    assert_eq!(
        RpcError::from_message("unknown method: list_windows").code,
        RpcErrorCode::UnknownMethod
    );
    assert_eq!(
        RpcError::from_message("request timed out").code,
        RpcErrorCode::Timeout
    );
    assert_eq!(
        RpcError::from_message("browser disconnected").code,
        RpcErrorCode::Disconnected
    );
    assert_eq!(
        RpcError::from_message("missing request id").code,
        RpcErrorCode::InvalidRequest
    );
    assert_eq!(
        RpcError::from_message("tab_id must be an integer").code,
        RpcErrorCode::InvalidParams
    );
    assert_eq!(
        RpcError::from_message("something unexpected").code,
        RpcErrorCode::Other
    );

    let open_minimal = RpcRequest::with_id(
        5,
        RpcCall::OpenTab {
            url: "https://example.test".to_string(),
            window_id: None,
            active: None,
            index: None,
        },
    );
    let open_json: Value = serde_json::to_value(&open_minimal).unwrap();
    let open_params = open_json["params"].as_object().unwrap();
    assert!(!open_params.contains_key("window_id"));
    assert!(!open_params.contains_key("active"));
    assert!(!open_params.contains_key("index"));

    let ping_req = RpcRequest::with_id(9, RpcCall::Ping);
    let ping_json: Value = serde_json::to_value(&ping_req).unwrap();
    assert_eq!(ping_json["type"], "ping");
    assert!(ping_json.get("method").is_none());

    let calls = [
        RpcCall::ListTabs,
        RpcCall::ListWindows,
        RpcCall::CloseTabs {
            tab_ids: vec![TabId(1), TabId(2)],
        },
        RpcCall::MoveTabs {
            tab_ids: vec![TabId(3)],
            window_id: WindowId(10),
            index: None,
        },
        RpcCall::MoveTabs {
            tab_ids: vec![TabId(3)],
            window_id: WindowId(10),
            index: Some(0),
        },
        RpcCall::ActivateTab { tab_id: TabId(9) },
        RpcCall::OpenTab {
            url: "https://example.test/a".to_string(),
            window_id: Some(WindowId(11)),
            active: Some(true),
            index: Some(2),
        },
        RpcCall::Ping,
    ];
    for (idx, call) in calls.into_iter().enumerate() {
        let req = RpcRequest::with_id(idx as u64 + 1, call);
        let wire = serde_json::to_vec(&req).unwrap();
        let decoded: RpcRequest = serde_json::from_slice(&wire).unwrap();
        assert_eq!(decoded, req);
    }
}

#[test]
fn launch_context_detection_macos_full_path_basename_immunity() {
    let chrome_origin = vec![
        "rustab-mediator".to_string(),
        format!("chrome-extension://{CHROME_EXTENSION_ID}/"),
    ];

    assert_eq!(
        detect_browser_from_launch_context(
            &chrome_origin,
            &[
                "/Users/zen/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"
                    .to_string()
            ],
        ),
        BrowserKind::Brave
    );
    assert_eq!(
        detect_browser_from_launch_context(
            &chrome_origin,
            &["/Users/firefox/Applications/Orion.app/Contents/MacOS/Orion".to_string()],
        ),
        BrowserKind::Orion
    );
    assert_eq!(
        detect_browser_from_launch_context(
            &chrome_origin,
            &[
                "/Users/zen/firefox/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
                    .to_string()
            ],
        ),
        BrowserKind::Chrome
    );
    assert_eq!(
        detect_browser_from_launch_context(
            &chrome_origin,
            &["/opt/vivaldi/vivaldi-bin".to_string()],
        ),
        BrowserKind::Vivaldi
    );
    assert_eq!(
        detect_browser_from_launch_context(&chrome_origin, &["/usr/bin/msedge".to_string()]),
        BrowserKind::Edge
    );
    assert_eq!(
        detect_browser_from_launch_context(
            &chrome_origin,
            &["/usr/bin/chromium-browser".to_string()],
        ),
        BrowserKind::Chromium
    );

    assert_eq!(
        detect_browser_from_launch_context(
            &[
                "rustab-mediator".to_string(),
                "/Users/alice/Library/Application Support/zen/NativeMessagingHosts/rustab_mediator.json"
                    .to_string(),
            ],
            &[],
        ),
        BrowserKind::Zen
    );
    assert_eq!(
        detect_browser_from_launch_context(
            &[
                "rustab-mediator".to_string(),
                "/home/alice/.mozilla/native-messaging-hosts/rustab_mediator.json".to_string(),
            ],
            &[],
        ),
        BrowserKind::Firefox
    );
    assert_eq!(
        detect_browser_from_launch_context(&[], &["/usr/lib/firefox-esr".to_string()]),
        BrowserKind::Firefox
    );
    assert_eq!(
        detect_browser_from_launch_context(
            &[],
            &["/Applications/Zen.app/Contents/MacOS/zen".to_string()]
        ),
        BrowserKind::Zen
    );
    assert_eq!(
        detect_browser_from_launch_context(&[], &[]),
        BrowserKind::Unknown
    );
}

#[test]
fn cli_parsing_contracts() {
    let top_help = Cli::try_parse_from(["rustab", "--help"]).expect_err("top --help");
    assert_eq!(top_help.kind(), CliParseErrorKind::DisplayHelp);
    assert!(top_help.is_help_or_version());
    assert_eq!(top_help.exit_code(), ExitCode::SUCCESS);
    assert!(top_help.message().contains("Usage: rustab <COMMAND>"));

    let short_help = Cli::try_parse_from(["rustab", "-h"]).expect_err("top -h");
    assert_eq!(short_help.kind(), CliParseErrorKind::DisplayHelp);
    assert_eq!(short_help.exit_code(), ExitCode::SUCCESS);

    let version = Cli::try_parse_from(["rustab", "--version"]).expect_err("top --version");
    assert_eq!(version.kind(), CliParseErrorKind::DisplayVersion);
    assert!(version.is_help_or_version());
    assert_eq!(version.exit_code(), ExitCode::SUCCESS);
    assert_eq!(
        version.message(),
        format!("rustab {}\n", env!("CARGO_PKG_VERSION"))
    );

    let short_version = Cli::try_parse_from(["rustab", "-V"]).expect_err("top -V");
    assert_eq!(short_version.kind(), CliParseErrorKind::DisplayVersion);
    assert_eq!(short_version.exit_code(), ExitCode::SUCCESS);

    for help_args in [
        &["rustab", "help"][..],
        &["rustab", "help", "list"][..],
        &["rustab", "help", "synced", "list"][..],
        &["rustab", "list", "--help"][..],
        &["rustab", "list", "-h"][..],
        &["rustab", "windows", "--help"][..],
        &["rustab", "close", "--help"][..],
        &["rustab", "move", "--help"][..],
        &["rustab", "activate", "--help"][..],
        &["rustab", "open", "--help"][..],
        &["rustab", "clients", "--help"][..],
        &["rustab", "doctor", "--help"][..],
        &["rustab", "install", "--help"][..],
        &["rustab", "synced", "--help"][..],
        &["rustab", "synced", "help", "list"][..],
        &["rustab", "synced", "list", "--help"][..],
    ] {
        let err = Cli::try_parse_from(help_args.iter().copied())
            .expect_err(&format!("expected help for {help_args:?}"));
        assert_eq!(
            err.kind(),
            CliParseErrorKind::DisplayHelp,
            "args={help_args:?}"
        );
        assert_eq!(err.exit_code(), ExitCode::SUCCESS, "args={help_args:?}");
    }

    let list_default = Cli::try_parse_from(["rustab", "list"]).expect("list default");
    assert_eq!(
        list_default.command,
        Command::List {
            format: OutputFormat::Tsv,
            browser: None,
        }
    );

    let list_short =
        Cli::try_parse_from(["rustab", "list", "-b=brave", "-f", "json"]).expect("list short");
    assert_eq!(
        list_short.command,
        Command::List {
            format: OutputFormat::Json,
            browser: Some("brave".to_string()),
        }
    );

    let list_long_eq = Cli::try_parse_from(["rustab", "list", "--browser=chrome", "--format=tsv"])
        .expect("list --flag=value");
    assert_eq!(
        list_long_eq.command,
        Command::List {
            format: OutputFormat::Tsv,
            browser: Some("chrome".to_string()),
        }
    );

    let windows_cmd =
        Cli::try_parse_from(["rustab", "windows", "-f=json", "-b", "firefox"]).expect("windows");
    assert_eq!(
        windows_cmd.command,
        Command::Windows {
            format: OutputFormat::Json,
            browser: Some("firefox".to_string()),
        }
    );

    let close_eoo =
        Cli::try_parse_from(["rustab", "close", "--", "-h", "c.1.2"]).expect("close --");
    assert_eq!(
        close_eoo.command,
        Command::Close {
            tab_ids: vec!["-h".to_string(), "c.1.2".to_string()],
        }
    );

    let parsed = Cli::try_parse_from([
        "rustab",
        "move",
        "--to-window",
        "c.42.w.1",
        "--index",
        "-1",
        "--verify",
        "c.42.100",
    ])
    .expect("valid move command");
    assert_eq!(
        parsed.command,
        Command::Move {
            to_window: Some("c.42.w.1".to_string()),
            to_tab: None,
            index: MoveIndex::Append,
            verify: true,
            tab_ids: vec!["c.42.100".to_string()],
        }
    );

    let parsed_at = Cli::try_parse_from([
        "rustab",
        "move",
        "b.10.1",
        "--to-tab=b.10.2",
        "--index=3",
        "--",
        "-x",
    ])
    .expect("valid move --to-tab with interleaved args and --");
    assert_eq!(
        parsed_at.command,
        Command::Move {
            to_window: None,
            to_tab: Some("b.10.2".to_string()),
            index: MoveIndex::At(3),
            verify: false,
            tab_ids: vec!["b.10.1".to_string(), "-x".to_string()],
        }
    );

    let activate_cmd = Cli::try_parse_from(["rustab", "activate", "c.42.7"]).expect("activate");
    assert_eq!(
        activate_cmd.command,
        Command::Activate {
            tab_id: "c.42.7".to_string(),
        }
    );

    let activate_eoo =
        Cli::try_parse_from(["rustab", "activate", "--", "--help"]).expect("activate --");
    assert_eq!(
        activate_eoo.command,
        Command::Activate {
            tab_id: "--help".to_string(),
        }
    );

    let open_cmd = Cli::try_parse_from([
        "rustab",
        "open",
        "-b",
        "brave",
        "--window=b.1.w.2",
        "--index",
        "4",
        "https://example.test",
    ])
    .expect("open");
    assert_eq!(
        open_cmd.command,
        Command::Open {
            url: "https://example.test".to_string(),
            browser: Some("brave".to_string()),
            window: Some("b.1.w.2".to_string()),
            index: Some(4),
        }
    );

    let open_interleaved = Cli::try_parse_from([
        "rustab",
        "open",
        "https://example.test/2",
        "-b=firefox",
        "--index=0",
    ])
    .expect("open interleaved");
    assert_eq!(
        open_interleaved.command,
        Command::Open {
            url: "https://example.test/2".to_string(),
            browser: Some("firefox".to_string()),
            window: None,
            index: Some(0),
        }
    );

    let clients_cmd = Cli::try_parse_from(["rustab", "clients"]).expect("clients");
    assert_eq!(clients_cmd.command, Command::Clients);

    let doctor_cmd = Cli::try_parse_from([
        "rustab",
        "doctor",
        "-b",
        "orion",
        "--chrome-extension-id=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ])
    .expect("doctor");
    assert_eq!(
        doctor_cmd.command,
        Command::Doctor {
            browser: Some("orion".to_string()),
            chrome_extension_id: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
        }
    );

    let install_cmd = Cli::try_parse_from([
        "rustab",
        "install",
        "--mediator-path",
        "/tmp/rustab-mediator",
        "--chrome-extension-id",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    ])
    .expect("install");
    assert_eq!(
        install_cmd.command,
        Command::Install {
            mediator_path: Some(std::path::PathBuf::from("/tmp/rustab-mediator")),
            chrome_extension_id: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
        }
    );

    let synced = Cli::try_parse_from([
        "rustab",
        "synced",
        "list",
        "--archived",
        "--format",
        "json",
        "--browser",
        "orion",
    ])
    .expect("valid synced list");
    assert_eq!(
        synced.command,
        Command::Synced {
            command: SyncedCommand::List {
                format: OutputFormat::Json,
                browser: Some("orion".to_string()),
                archived: true,
            },
        }
    );

    for invalid_args in [
        &["rustab"][..],
        &["rustab", "unknown"][..],
        &["rustab", "--unknown"][..],
        &["rustab", "list", "--format", "yaml"][..],
        &["rustab", "list", "-b"][..],
        &["rustab", "list", "-b", "chrome", "-b", "brave"][..],
        &["rustab", "list", "extra"][..],
        &["rustab", "move", "c.42.100"][..],
        &[
            "rustab",
            "move",
            "--to-window",
            "1",
            "--to-tab",
            "c.1.2",
            "c.1.3",
        ][..],
        &["rustab", "move", "--to-window", "1", "--index", "-2"][..],
        &["rustab", "move", "--to-window", "--verify", "c.1.2"][..],
        &["rustab", "move", "--to-window", "1", "--verify=true"][..],
        &["rustab", "activate"][..],
        &["rustab", "activate", "c.1.2", "c.1.3"][..],
        &["rustab", "open"][..],
        &["rustab", "open", "https://a.test", "--index", "-1"][..],
        &["rustab", "clients", "extra"][..],
        &["rustab", "doctor", "--unknown"][..],
        &["rustab", "install", "--mediator-path"][..],
        &["rustab", "synced"][..],
        &["rustab", "synced", "bogus"][..],
        &["rustab", "synced", "list", "--archived=true"][..],
    ] {
        let err = Cli::try_parse_from(invalid_args.iter().copied())
            .expect_err(&format!("expected usage error for {invalid_args:?}"));
        assert_eq!(
            err.kind(),
            CliParseErrorKind::UsageError,
            "args={invalid_args:?}"
        );
        assert_eq!(err.exit_code(), ExitCode::from(2), "args={invalid_args:?}");
    }
}

#[test]
fn bounded_collect_tab_ids_and_error_propagation() {
    let explicit = collect_tab_ids_from_reader(vec!["c.1.2".to_string()], FailingReader, 128)
        .expect("explicit args bypass reader");
    assert_eq!(explicit, vec!["c.1.2"]);

    let piped = b"c.42.1\tTitle One\thttps://a.test\n\n  b.99.2\tTitle Two\n";
    let parsed = collect_tab_ids_from_reader(Vec::new(), io::Cursor::new(piped), 256)
        .expect("parses piped TSV");
    assert_eq!(parsed, vec!["c.42.1", "b.99.2"]);

    let oversized = vec![b'a'; 65];
    let limit_err = collect_tab_ids_from_reader(Vec::new(), io::Cursor::new(oversized), 64)
        .expect_err("must enforce max_bytes");
    assert!(matches!(
        limit_err,
        CliError::InputLimitExceeded { max_bytes: 64 }
    ));

    let io_err = collect_tab_ids_from_reader(Vec::new(), FailingReader, 128)
        .expect_err("must propagate reader I/O errors");
    assert!(matches!(io_err, CliError::Io(_)));
}

#[test]
fn socket_dir_permissions_discovery_and_is_pid_alive() {
    assert!(is_pid_alive(current_pid()));
    assert!(!is_pid_alive(MediatorPid::new(u32::MAX).unwrap()));

    let tmp = TempDir::new("sock-dir");
    let sock_dir = tmp.path().join("rustab-sockets");

    let empty =
        discover_sockets_in(&sock_dir, None, |_| true).expect("missing socket dir returns empty");
    assert!(empty.is_empty());

    prepare_socket_dir_at(&sock_dir).expect("prepare_socket_dir_at creates 0700 dir");
    validate_socket_dir(&sock_dir).expect("validate_socket_dir passes on 0700");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&sock_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(
            validate_socket_dir(&sock_dir),
            Err(ProtocolError::UnsafeSocketDir { .. })
        ));
        assert!(matches!(
            discover_sockets_in(&sock_dir, None, |_| true),
            Err(CliError::Protocol(ProtocolError::UnsafeSocketDir { .. }))
        ));

        prepare_socket_dir_at(&sock_dir).expect("prepare_socket_dir_at re-hardens to 0700");
        let hardened = std::fs::metadata(&sock_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(hardened, 0o700);

        let symlink_path = tmp.path().join("sock-symlink");
        std::os::unix::fs::symlink(&sock_dir, &symlink_path).unwrap();
        assert!(matches!(
            validate_socket_dir(&symlink_path),
            Err(ProtocolError::UnsafeSocketDir { .. })
        ));
    }

    std::fs::write(sock_dir.join("chrome-100.sock"), b"").unwrap();
    std::fs::write(sock_dir.join("brave-200.sock"), b"").unwrap();
    std::fs::write(sock_dir.join("firefox-300.sock"), b"").unwrap();
    std::fs::write(sock_dir.join("chrome-0.sock"), b"").unwrap();
    std::fs::write(sock_dir.join("notes.txt"), b"").unwrap();

    let alive_only = discover_sockets_in(&sock_dir, None, |pid| pid.get() != 200)
        .expect("discover alive sockets");
    assert_eq!(alive_only.len(), 2);
    assert_eq!(alive_only[0].browser, BrowserKind::Chrome);
    assert_eq!(alive_only[0].pid.get(), 100);
    assert_eq!(alive_only[1].browser, BrowserKind::Firefox);
    assert_eq!(alive_only[1].pid.get(), 300);

    let filtered = discover_sockets_in(&sock_dir, Some(BrowserKind::Firefox), |_| true)
        .expect("discover filtered");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].browser, BrowserKind::Firefox);
}

#[test]
fn install_atomic_manifests_extension_id_validation_and_doctor_manifest_checks() {
    assert!(validate_chrome_extension_id(CHROME_EXTENSION_ID).is_ok());
    assert!(validate_chrome_extension_id("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").is_ok());
    assert!(validate_chrome_extension_id("pppppppppppppppppppppppppppppppp").is_ok());
    for invalid in [
        "",
        "short",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAa",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaq",
        "12345678901234567890123456789012",
    ] {
        assert!(matches!(
            validate_chrome_extension_id(invalid),
            Err(CliError::InvalidChromeExtensionId(_))
        ));
    }

    let tmp = TempDir::new("install-doctor");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mediator_path = tmp.path().join("rustab-mediator");
    std::fs::write(&mediator_path, b"#!/bin/sh\n").unwrap();

    let empty_err = cmd_install_in(
        &home,
        &mediator_path,
        None,
        &mut Vec::new(),
        &mut Vec::new(),
    )
    .expect_err("empty home must fail with NoBrowsersDetected");
    assert!(matches!(empty_err, CliError::NoBrowsersDetected));

    let chrome_spec = BrowserKind::Chrome.manifest_spec().unwrap();
    let firefox_spec = BrowserKind::Firefox.manifest_spec().unwrap();
    std::fs::create_dir_all(home.join(chrome_spec.config_dir)).unwrap();
    std::fs::write(home.join(chrome_spec.config_dir).join("Local State"), b"{}").unwrap();
    std::fs::create_dir_all(home.join(firefox_spec.config_dir)).unwrap();
    std::fs::write(
        home.join(firefox_spec.config_dir).join("profiles.ini"),
        b"[General]\n",
    )
    .unwrap();
    if let Some(orion_spec) = BrowserKind::Orion.manifest_spec() {
        std::fs::create_dir_all(home.join(orion_spec.config_dir).join("Defaults")).unwrap();
    }

    let mut install_out = Vec::new();
    let mut install_err = Vec::new();
    let code = cmd_install_in(
        &home,
        &mediator_path,
        None,
        &mut install_out,
        &mut install_err,
    )
    .expect("cmd_install_in succeeds");
    assert_eq!(code, ExitCode::SUCCESS);
    assert!(install_err.is_empty());

    let out_str = String::from_utf8(install_out).unwrap();
    assert!(out_str.contains("nix build .#chrome-extension .#orion-extension"));
    assert!(out_str.contains("extensions/firefox-signed/"));

    let chrome_manifest_dir = manifest_target_dirs(&home, chrome_spec).remove(0);
    let chrome_manifest = chrome_manifest_dir.join(format!("{NATIVE_HOST_NAME}.json"));
    let chrome_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&chrome_manifest).unwrap()).unwrap();
    assert_eq!(chrome_json["name"], NATIVE_HOST_NAME);
    assert_eq!(chrome_json["type"], "stdio");
    assert_eq!(
        chrome_json["allowed_origins"][0],
        format!("chrome-extension://{CHROME_EXTENSION_ID}/")
    );

    for entry in std::fs::read_dir(&chrome_manifest_dir).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(
            !name.to_string_lossy().contains(".tmp."),
            "leftover temp file in manifest dir: {name:?}"
        );
    }

    let firefox_manifest = manifest_target_dirs(&home, firefox_spec)
        .remove(0)
        .join(format!("{NATIVE_HOST_NAME}.json"));
    let firefox_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&firefox_manifest).unwrap()).unwrap();
    assert_eq!(firefox_json["allowed_extensions"][0], FIREFOX_EXTENSION_ID);

    let warnings = validate_manifest(
        &chrome_manifest,
        chrome_spec,
        Some(&mediator_path),
        CHROME_EXTENSION_ID,
    )
    .expect("installed chrome manifest validates cleanly");
    assert!(warnings.is_empty());

    let other_mediator = tmp.path().join("other-mediator");
    std::fs::write(&other_mediator, b"#!/bin/sh\n").unwrap();
    let mismatch_warnings = validate_manifest(
        &chrome_manifest,
        chrome_spec,
        Some(&other_mediator),
        CHROME_EXTENSION_ID,
    )
    .expect("mismatched sibling mediator is a warning");
    assert_eq!(mismatch_warnings.len(), 1);

    let custom_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let wrong_id_errs = validate_manifest(
        &chrome_manifest,
        chrome_spec,
        Some(&mediator_path),
        custom_id,
    )
    .expect_err("wrong allowlist ID must error");
    assert!(wrong_id_errs[0].contains("allowed_origins"));

    let mut reinstall_out = Vec::new();
    cmd_install_in(
        &home,
        &mediator_path,
        Some(custom_id),
        &mut reinstall_out,
        &mut Vec::new(),
    )
    .expect("reinstall with custom ID overwrites atomically");
    assert!(validate_manifest(
        &chrome_manifest,
        chrome_spec,
        Some(&mediator_path),
        custom_id,
    )
    .is_ok());

    let bad_manifest = tmp.path().join("bad.json");
    std::fs::write(&bad_manifest, b"{not json").unwrap();
    assert!(validate_manifest(&bad_manifest, chrome_spec, None, CHROME_EXTENSION_ID).is_err());

    let _ = BROWSERS;
}

fn minimal_browser_spec(window_id: u64, tab_id: u64) -> SimBrowserSpec {
    SimBrowserSpec {
        windows: vec![SimWindowSpec {
            id: window_id,
            focused: true,
            window_type: "normal".to_string(),
            state: "normal".to_string(),
            incognito: false,
            tabs: vec![SimTabSpec {
                id: tab_id,
                title: "Home".to_string(),
                url: "https://example.test".to_string(),
                active: true,
                window_id,
                index: 0,
                pinned: false,
                unmovable: false,
            }],
        }],
        next_tab_id: tab_id + 1,
        clock_ms: 1_700_000_000_000,
    }
}

#[test]
fn has_browser_profile_dir_ignores_manifest_only_and_ds_store_entries() {
    let tmp = TempDir::new("profile-dir-detection");
    let root = tmp.path();

    assert!(!has_browser_profile_dir(&root.join("missing")));

    let file_path = root.join("regular-file");
    std::fs::write(&file_path, b"data").unwrap();
    assert!(!has_browser_profile_dir(&file_path));

    let empty_dir = root.join("empty");
    std::fs::create_dir_all(&empty_dir).unwrap();
    assert!(!has_browser_profile_dir(&empty_dir));

    let chromium_manifest_only = root.join("edge-manifest-only");
    std::fs::create_dir_all(chromium_manifest_only.join("NativeMessagingHosts")).unwrap();
    std::fs::write(
        chromium_manifest_only.join("NativeMessagingHosts/com.8bit.bitwarden.json"),
        b"{}",
    )
    .unwrap();
    assert!(!has_browser_profile_dir(&chromium_manifest_only));

    std::fs::write(chromium_manifest_only.join(".DS_Store"), b"finder").unwrap();
    assert!(!has_browser_profile_dir(&chromium_manifest_only));

    let firefox_manifest_only = root.join("mozilla-manifest-only");
    std::fs::create_dir_all(firefox_manifest_only.join("native-messaging-hosts")).unwrap();
    std::fs::write(
        firefox_manifest_only.join("native-messaging-hosts/com.8bit.bitwarden.json"),
        b"{}",
    )
    .unwrap();
    std::fs::write(firefox_manifest_only.join(".DS_Store"), b"finder").unwrap();
    assert!(!has_browser_profile_dir(&firefox_manifest_only));

    let mixed_case_manifest_only = root.join("mixed-case-manifest-only");
    std::fs::create_dir_all(mixed_case_manifest_only.join("nAtIvEmEsSaGiNgHoStS")).unwrap();
    std::fs::create_dir_all(mixed_case_manifest_only.join("NATIVE-MESSAGING-HOSTS")).unwrap();
    assert!(!has_browser_profile_dir(&mixed_case_manifest_only));

    std::fs::write(chromium_manifest_only.join("Local State"), b"{}").unwrap();
    assert!(has_browser_profile_dir(&chromium_manifest_only));

    std::fs::create_dir_all(firefox_manifest_only.join("firefox")).unwrap();
    assert!(has_browser_profile_dir(&firefox_manifest_only));

    let profile_ini_dir = root.join("zen-profile");
    std::fs::create_dir_all(&profile_ini_dir).unwrap();
    std::fs::write(profile_ini_dir.join("profiles.ini"), b"[General]\n").unwrap();
    assert!(has_browser_profile_dir(&profile_ini_dir));
}

#[test]
fn manifest_only_browser_dirs_ignored_by_doctor_and_install() {
    run_paused_async(async {
        let tmp = TempDir::new("manifest-only-doctor-install");
        let home = tmp.path().join("home");
        let sock_dir = tmp.path().join("socks");
        std::fs::create_dir_all(&home).unwrap();
        prepare_socket_dir_at(&sock_dir).unwrap();

        let mediator = tmp.path().join("rustab-mediator");
        std::fs::write(&mediator, b"#!/bin/sh\n").unwrap();

        let chrome_spec = BrowserKind::Chrome.manifest_spec().unwrap();
        let edge_spec = BrowserKind::Edge.manifest_spec().unwrap();
        let vivaldi_spec = BrowserKind::Vivaldi.manifest_spec().unwrap();
        let firefox_spec = BrowserKind::Firefox.manifest_spec().unwrap();
        let zen_spec = BrowserKind::Zen.manifest_spec().unwrap();

        let edge_nmh = home
            .join(edge_spec.config_dir)
            .join(edge_spec.manifest_subdir);
        std::fs::create_dir_all(&edge_nmh).unwrap();
        std::fs::write(edge_nmh.join("com.8bit.bitwarden.json"), b"{}").unwrap();
        std::fs::write(home.join(edge_spec.config_dir).join(".DS_Store"), b"finder").unwrap();

        let vivaldi_nmh = home
            .join(vivaldi_spec.config_dir)
            .join(vivaldi_spec.manifest_subdir);
        std::fs::create_dir_all(&vivaldi_nmh).unwrap();
        std::fs::write(vivaldi_nmh.join("com.anthropic.claude_code.json"), b"{}").unwrap();

        let firefox_nmh = home
            .join(firefox_spec.config_dir)
            .join(firefox_spec.manifest_subdir);
        std::fs::create_dir_all(&firefox_nmh).unwrap();
        std::fs::write(firefox_nmh.join("com.8bit.bitwarden.json"), b"{}").unwrap();
        std::fs::write(
            home.join(firefox_spec.config_dir).join(".DS_Store"),
            b"finder",
        )
        .unwrap();

        assert!(!has_browser_profile(&home, edge_spec));
        assert!(!has_browser_profile(&home, vivaldi_spec));
        assert!(!has_browser_profile(&home, firefox_spec));

        let manifest_only_err =
            cmd_install_in(&home, &mediator, None, &mut Vec::new(), &mut Vec::new())
                .expect_err("manifest-only dirs must not be treated as installed browsers");
        assert!(matches!(manifest_only_err, CliError::NoBrowsersDetected));
        assert!(!primary_manifest_path(&home, edge_spec).exists());
        assert!(!primary_manifest_path(&home, vivaldi_spec).exists());
        assert!(!primary_manifest_path(&home, firefox_spec).exists());

        std::fs::create_dir_all(home.join(chrome_spec.config_dir)).unwrap();
        std::fs::write(home.join(chrome_spec.config_dir).join("Local State"), b"{}").unwrap();
        std::fs::create_dir_all(home.join(zen_spec.config_dir)).unwrap();
        std::fs::write(
            home.join(zen_spec.config_dir).join("profiles.ini"),
            b"[General]\n",
        )
        .unwrap();

        assert!(has_browser_profile(&home, chrome_spec));
        assert!(has_browser_profile(&home, zen_spec));

        let mut install_out = Vec::new();
        let mut install_err = Vec::new();
        let install_code =
            cmd_install_in(&home, &mediator, None, &mut install_out, &mut install_err)
                .expect("install succeeds for real profiles");
        assert_eq!(install_code, ExitCode::SUCCESS);
        assert!(install_err.is_empty());
        let install_text = String::from_utf8(install_out).unwrap();
        assert!(install_text.contains("chrome: installed"));
        assert!(install_text.contains("zen: installed"));
        assert!(!install_text.contains("edge:"));
        assert!(!install_text.contains("vivaldi:"));
        assert!(!install_text.contains("firefox:"));
        assert!(primary_manifest_path(&home, chrome_spec).exists());
        assert!(primary_manifest_path(&home, zen_spec).exists());
        assert!(!primary_manifest_path(&home, edge_spec).exists());
        assert!(!primary_manifest_path(&home, vivaldi_spec).exists());
        assert!(!primary_manifest_path(&home, firefox_spec).exists());

        let mut net = SimNetwork::new(23);
        net.add_node(SimBrowserNode::new(
            BrowserKind::Chrome,
            MediatorPid::new(1001).unwrap(),
            SimBrowserModel::from_spec(&minimal_browser_spec(1, 10)),
        ));
        net.add_node(SimBrowserNode::new(
            BrowserKind::Zen,
            MediatorPid::new(1002).unwrap(),
            SimBrowserModel::from_spec(&minimal_browser_spec(2, 20)),
        ));
        let sockets = net.sockets();
        let (transport, _handle) = net.start();

        let env = DoctorEnv {
            socket_dir: sock_dir.clone(),
            home: Some(home.clone()),
            current_mediator: Some(mediator.clone()),
            chrome_extension_id: CHROME_EXTENSION_ID.to_string(),
        };

        let clean_report = run_doctor(&transport, &env, Some(&sockets), None).await;
        assert_eq!(clean_report.warning_count(), 0, "{clean_report:?}");
        assert_eq!(clean_report.error_count(), 0, "{clean_report:?}");
        assert_eq!(clean_report.exit_code(), ExitCode::SUCCESS);
        for entry in &clean_report.entries {
            let lower = entry.message.to_ascii_lowercase();
            assert!(!lower.contains("edge"), "unexpected edge entry: {entry:?}");
            assert!(
                !lower.contains("vivaldi"),
                "unexpected vivaldi entry: {entry:?}"
            );
            assert!(
                !lower.contains("firefox"),
                "unexpected firefox entry: {entry:?}"
            );
            assert!(
                !lower.contains("brave"),
                "unexpected brave entry: {entry:?}"
            );
        }

        #[cfg(target_os = "macos")]
        {
            let firefox_profile = home.join("Library/Application Support/Firefox");
            std::fs::create_dir_all(&firefox_profile).unwrap();
            std::fs::write(firefox_profile.join("profiles.ini"), b"[General]\n").unwrap();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let firefox_profile = home.join(firefox_spec.config_dir).join("firefox");
            std::fs::create_dir_all(&firefox_profile).unwrap();
            std::fs::write(firefox_profile.join("profiles.ini"), b"[General]\n").unwrap();
        }
        assert!(has_browser_profile(&home, firefox_spec));

        let firefox_missing_report = run_doctor(&transport, &env, Some(&sockets), None).await;
        assert!(firefox_missing_report.entries.iter().any(|entry| {
            entry.level == DiagnosticLevel::Warn
                && entry
                    .message
                    .contains("firefox native host manifest is missing")
        }));
        assert!(firefox_missing_report.entries.iter().any(|entry| {
            entry.level == DiagnosticLevel::Error
                && entry.message.contains(
                    "firefox profile exists, but no rustab native host manifests were found",
                )
        }));

        let mut firefox_install_out = Vec::new();
        cmd_install_in(
            &home,
            &mediator,
            None,
            &mut firefox_install_out,
            &mut Vec::new(),
        )
        .expect("install picks up newly added firefox profile");
        assert!(primary_manifest_path(&home, firefox_spec).exists());
        assert!(!primary_manifest_path(&home, edge_spec).exists());
        assert!(!primary_manifest_path(&home, vivaldi_spec).exists());

        let edge_manifest = primary_manifest_path(&home, edge_spec);
        std::fs::write(&edge_manifest, b"{broken json").unwrap();

        let vivaldi_manifest = primary_manifest_path(&home, vivaldi_spec);
        let valid_vivaldi = build_manifest(vivaldi_spec, &mediator, CHROME_EXTENSION_ID).unwrap();
        std::fs::write(&vivaldi_manifest, valid_vivaldi).unwrap();

        let mut edge_reinstall_out = Vec::new();
        cmd_install_in(
            &home,
            &mediator,
            None,
            &mut edge_reinstall_out,
            &mut Vec::new(),
        )
        .expect("reinstall succeeds for real profiles");
        let edge_reinstall_text = String::from_utf8(edge_reinstall_out).unwrap();
        assert!(!edge_reinstall_text.contains("edge:"));
        assert!(!edge_reinstall_text.contains("vivaldi:"));
        assert_eq!(
            std::fs::read_to_string(&edge_manifest).unwrap(),
            "{broken json"
        );

        let mut diagnosed_out = Vec::new();
        let diagnosed_code =
            cmd_doctor_with(&transport, &env, Some(&sockets), None, &mut diagnosed_out)
                .await
                .unwrap();
        assert_eq!(diagnosed_code, ExitCode::FAILURE);
        let diagnosed_text = String::from_utf8(diagnosed_out).unwrap();
        assert!(diagnosed_text.contains("invalid JSON"));
        assert!(diagnosed_text.contains(&edge_manifest.display().to_string()));
        assert!(diagnosed_text.contains("vivaldi native host manifest is readable"));
        assert!(diagnosed_text.contains("firefox native host manifest is readable"));
    });
}

#[cfg(target_os = "macos")]
#[test]
fn doctor_macos_orion_mv2_vs_mv3_extension_checks() {
    run_paused_async(async {
        let tmp = TempDir::new("orion-doctor");
        let home = tmp.path().join("home");
        let sock_dir = tmp.path().join("socks");
        prepare_socket_dir_at(&sock_dir).unwrap();

        let orion_spec = BrowserKind::Orion.manifest_spec().unwrap();
        std::fs::create_dir_all(home.join(orion_spec.config_dir).join("Defaults")).unwrap();
        let mediator = tmp.path().join("rustab-mediator");
        std::fs::write(&mediator, b"#!/bin/sh\n").unwrap();
        cmd_install_in(&home, &mediator, None, &mut Vec::new(), &mut Vec::new()).unwrap();

        let ext_manifest = home
            .join("Library/Application Support/Orion/Defaults/Extensions")
            .join(CHROME_EXTENSION_ID)
            .join("manifest.json");
        std::fs::create_dir_all(ext_manifest.parent().unwrap()).unwrap();

        let net = SimNetwork::new(11);
        let (transport, _handle) = net.start();
        let env = DoctorEnv {
            socket_dir: sock_dir.clone(),
            home: Some(home.clone()),
            current_mediator: Some(mediator.clone()),
            chrome_extension_id: CHROME_EXTENSION_ID.to_string(),
        };

        std::fs::write(
            &ext_manifest,
            r#"{"manifest_version":3,"background":{"service_worker":"background.js"}}"#,
        )
        .unwrap();
        let mut mv3_out = Vec::new();
        let mv3_code = cmd_doctor_with(
            &transport,
            &env,
            Some(&[]),
            Some(BrowserKind::Orion),
            &mut mv3_out,
        )
        .await
        .unwrap();
        assert_eq!(mv3_code, ExitCode::FAILURE);
        let mv3_text = String::from_utf8(mv3_out).unwrap();
        assert!(mv3_text.contains("Manifest V3 service-worker build"));
        assert!(mv3_text.contains("nix build .#chrome-extension .#orion-extension"));

        std::fs::write(
            &ext_manifest,
            r#"{"manifest_version":2,"background":{"scripts":["background_core.js","background.js"]}}"#,
        )
        .unwrap();
        let mut mv2_out = Vec::new();
        let _ = cmd_doctor_with(
            &transport,
            &env,
            Some(&[]),
            Some(BrowserKind::Orion),
            &mut mv2_out,
        )
        .await
        .unwrap();
        let mv2_text = String::from_utf8(mv2_out).unwrap();
        assert!(mv2_text.contains("Manifest V2 background-page build"));
    });
}

#[cfg(target_os = "macos")]
fn encode_test_bplist00(value: &rustab_cli::PlistValue) -> Vec<u8> {
    use rustab_cli::PlistValue;

    enum Flat {
        Bool(bool),
        Str(String),
        Array(Vec<usize>),
        Dict(Vec<(usize, usize)>),
    }

    fn flatten(val: &PlistValue, objs: &mut Vec<Flat>) -> usize {
        match val {
            PlistValue::Boolean(b) => {
                let idx = objs.len();
                objs.push(Flat::Bool(*b));
                idx
            }
            PlistValue::String(s) => {
                let idx = objs.len();
                objs.push(Flat::Str(s.clone()));
                idx
            }
            PlistValue::Array(items) => {
                let slot = objs.len();
                objs.push(Flat::Array(Vec::new()));
                let refs = items.iter().map(|item| flatten(item, objs)).collect();
                objs[slot] = Flat::Array(refs);
                slot
            }
            PlistValue::Dictionary(map) => {
                let slot = objs.len();
                objs.push(Flat::Dict(Vec::new()));
                let mut pairs = Vec::with_capacity(map.len());
                for (k, v) in map {
                    let k_idx = objs.len();
                    objs.push(Flat::Str(k.clone()));
                    let v_idx = flatten(v, objs);
                    pairs.push((k_idx, v_idx));
                }
                objs[slot] = Flat::Dict(pairs);
                slot
            }
            other => panic!("unsupported test plist variant: {other:?}"),
        }
    }

    fn write_len(out: &mut Vec<u8>, tag: u8, count: usize) {
        if count < 15 {
            out.push((tag << 4) | (count as u8));
        } else if count <= u8::MAX as usize {
            out.push((tag << 4) | 0x0F);
            out.push(0x10);
            out.push(count as u8);
        } else {
            out.push((tag << 4) | 0x0F);
            out.push(0x11);
            out.extend_from_slice(&(count as u16).to_be_bytes());
        }
    }

    let mut objs = Vec::new();
    let top = flatten(value, &mut objs);
    assert!(objs.len() <= u8::MAX as usize);

    let mut out = Vec::new();
    out.extend_from_slice(b"bplist00");
    let mut offsets = Vec::with_capacity(objs.len());

    for obj in &objs {
        offsets.push(out.len());
        match obj {
            Flat::Bool(false) => out.push(0x08),
            Flat::Bool(true) => out.push(0x09),
            Flat::Str(s) => {
                assert!(s.is_ascii());
                write_len(&mut out, 0x5, s.len());
                out.extend_from_slice(s.as_bytes());
            }
            Flat::Array(refs) => {
                write_len(&mut out, 0xA, refs.len());
                for &r in refs {
                    out.push(r as u8);
                }
            }
            Flat::Dict(pairs) => {
                write_len(&mut out, 0xD, pairs.len());
                for &(k, _) in pairs {
                    out.push(k as u8);
                }
                for &(_, v) in pairs {
                    out.push(v as u8);
                }
            }
        }
    }

    let offset_table_offset = out.len();
    let offset_size: u8 = if offset_table_offset <= u8::MAX as usize {
        1
    } else {
        2
    };
    for off in offsets {
        if offset_size == 1 {
            out.push(off as u8);
        } else {
            out.extend_from_slice(&(off as u16).to_be_bytes());
        }
    }

    out.extend_from_slice(&[0u8; 6]);
    out.push(offset_size);
    out.push(1);
    out.extend_from_slice(&(objs.len() as u64).to_be_bytes());
    out.extend_from_slice(&(top as u64).to_be_bytes());
    out.extend_from_slice(&(offset_table_offset as u64).to_be_bytes());
    out
}

#[cfg(target_os = "macos")]
#[test]
fn macos_orion_synced_plist_and_corrupt_newest_archive_fallback() {
    use rustab_cli::{cmd_synced_list_from_home, list_synced_tabs_from_home, PlistValue};
    use std::collections::BTreeMap;
    use std::time::{Duration, SystemTime};

    let tmp = TempDir::new("orion-synced");
    let home = tmp.path();
    let defaults = home.join("Library/Application Support/Orion/Defaults");
    std::fs::create_dir_all(&defaults).unwrap();

    assert!(matches!(
        list_synced_tabs_from_home(home, Some("chrome"), SyncedSource::Current),
        Err(CliError::UnsupportedSyncedBrowser(_))
    ));

    let inner_json = serde_json::json!({
        "sessionId": "win-session-1",
        "title": "Fallback Title",
        "tabs": [
            { "id": 10, "title": "Alpha", "url": "https://alpha.test", "pinned": true },
            { "id": 11, "title": "", "url": "" },
            { "id": "str-12", "title": "Beta", "url": "https://beta.test", "pinned": false }
        ]
    })
    .to_string();
    let mut win_dict = BTreeMap::new();
    win_dict.insert("window".to_string(), PlistValue::String(inner_json));
    win_dict.insert(
        "windowName".to_string(),
        PlistValue::String("window".to_string()),
    );
    let mut session_dict = BTreeMap::new();
    session_dict.insert("window".to_string(), PlistValue::Dictionary(win_dict));
    let mut root_dict = BTreeMap::new();
    root_dict.insert("sessA".to_string(), PlistValue::Dictionary(session_dict));

    let session_path = defaults.join("browser_session_state.plist");
    std::fs::write(
        &session_path,
        encode_test_bplist00(&PlistValue::Dictionary(root_dict)),
    )
    .unwrap();

    let current_tabs = list_synced_tabs_from_home(home, Some("orion"), SyncedSource::Current)
        .expect("parses current session state plist");
    assert_eq!(current_tabs.len(), 2);
    assert_eq!(current_tabs[0].id, "sessA.10");
    assert_eq!(
        current_tabs[0].window_name.as_deref(),
        Some("Fallback Title")
    );
    assert!(current_tabs[0].pinned);
    assert_eq!(current_tabs[1].id, "sessA.str-12");

    let bk_good = defaults.join("bk_2026_01");
    let bk_empty = defaults.join("bk_2026_02");
    let bk_corrupt = defaults.join("bk_2026_03");
    std::fs::create_dir_all(&bk_good).unwrap();
    std::fs::create_dir_all(&bk_empty).unwrap();
    std::fs::create_dir_all(&bk_corrupt).unwrap();

    let mut win_info = BTreeMap::new();
    win_info.insert(
        "name".to_string(),
        PlistValue::String("Work Window".to_string()),
    );
    win_info.insert(
        "namedWindowID".to_string(),
        PlistValue::String("nw-1".to_string()),
    );

    let mut tab_a = BTreeMap::new();
    tab_a.insert(
        "iCloudTabIdentifier".to_string(),
        PlistValue::String("tab-b".to_string()),
    );
    tab_a.insert(
        "title".to_string(),
        PlistValue::String("Same Title".to_string()),
    );
    tab_a.insert(
        "url".to_string(),
        PlistValue::String("https://b.test".to_string()),
    );
    tab_a.insert(
        "lastDeviceID".to_string(),
        PlistValue::String("dev-1".to_string()),
    );
    tab_a.insert(
        "lastSynced".to_string(),
        PlistValue::String("2026-01-02T00:00:00Z".to_string()),
    );
    tab_a.insert("isPinned".to_string(), PlistValue::Boolean(true));

    let mut tab_b = BTreeMap::new();
    tab_b.insert(
        "iCloudTabIdentifier".to_string(),
        PlistValue::String("tab-a".to_string()),
    );
    tab_b.insert(
        "title".to_string(),
        PlistValue::String("Same Title".to_string()),
    );
    tab_b.insert(
        "url".to_string(),
        PlistValue::String("https://a.test".to_string()),
    );
    tab_b.insert(
        "lastSynced".to_string(),
        PlistValue::String("2026-01-02T00:00:00Z".to_string()),
    );

    let mut win_entry = BTreeMap::new();
    win_entry.insert("windowInfo".to_string(), PlistValue::Dictionary(win_info));
    win_entry.insert(
        "tabsInfo".to_string(),
        PlistValue::Array(vec![
            PlistValue::Dictionary(tab_a),
            PlistValue::Dictionary(tab_b),
        ]),
    );

    let good_path = bk_good.join(".local_named_windows.plist");
    let empty_path = bk_empty.join(".local_named_windows.plist");
    let corrupt_path = bk_corrupt.join(".local_named_windows.plist");

    std::fs::write(
        &good_path,
        encode_test_bplist00(&PlistValue::Array(vec![PlistValue::Dictionary(win_entry)])),
    )
    .unwrap();
    std::fs::write(
        &empty_path,
        encode_test_bplist00(&PlistValue::Array(Vec::new())),
    )
    .unwrap();
    std::fs::write(&corrupt_path, b"corrupt-not-a-plist-payload").unwrap();

    let base_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&good_path)
        .unwrap()
        .set_modified(base_time + Duration::from_secs(100))
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&empty_path)
        .unwrap()
        .set_modified(base_time + Duration::from_secs(200))
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&corrupt_path)
        .unwrap()
        .set_modified(base_time + Duration::from_secs(300))
        .unwrap();

    let mut json_out = Vec::new();
    let code = cmd_synced_list_from_home(
        home,
        OutputFormat::Json,
        Some("orion"),
        SyncedSource::Archived,
        &mut json_out,
    )
    .expect("archived fallback skips corrupt newest and empty archives");
    assert_eq!(code, ExitCode::SUCCESS);

    let rows: Value = serde_json::from_slice(&json_out).unwrap();
    let arr = rows.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["id"], "tab-a");
    assert_eq!(arr[1]["id"], "tab-b");
    assert_eq!(arr[0]["source"], "archived");
    assert_eq!(arr[0]["kind"], "synced");
    assert_eq!(arr[1]["pinned"], true);

    std::fs::remove_file(&good_path).unwrap();
    std::fs::remove_file(&empty_path).unwrap();
    assert!(matches!(
        list_synced_tabs_from_home(home, Some("orion"), SyncedSource::Archived),
        Err(CliError::SyncedParse { .. })
    ));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn non_macos_synced_returns_unsupported_platform() {
    use rustab_cli::list_synced_tabs_from_home;
    let tmp = TempDir::new("non-macos-synced");
    assert!(matches!(
        list_synced_tabs_from_home(tmp.path(), Some("orion"), SyncedSource::Current),
        Err(CliError::UnsupportedPlatform(_))
    ));
}
