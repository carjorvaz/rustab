use rustab_cli::{
    check_browser_socket, cmd_activate, cmd_clients, cmd_close, cmd_doctor_with, cmd_list,
    cmd_move, cmd_open, cmd_windows, BrowserSocket, CliError, DiagnosticLevel, DoctorEnv,
    MoveIndex, MoveTarget, NonEmpty, OutputFormat, WindowArg,
};
use rustab_protocol::{
    BrowserKind, InstanceScope, MediatorPid, RpcErrorCode, TabId, TabRef, WindowId, WindowRef,
    CHROME_EXTENSION_ID, MAX_EXTENSION_WRITE_LEN,
};
use rustab_sim::{
    run_paused_async, sim_seeds, BrowserFault, BrowserMutation, MoveHook, SimBrowserModel,
    SimBrowserNode, SimBrowserSpec, SimNetwork, SimRng, SimTabSpec, SimWindowSpec, TempDir,
    TransportEventKind,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::Duration;

fn fixed_spec(
    window_ids: &[u64],
    tabs_per_window: usize,
    unmovable_id: Option<u64>,
) -> SimBrowserSpec {
    let mut windows = Vec::new();
    let mut next_id = 100u64;
    for (w_idx, &win_id) in window_ids.iter().enumerate() {
        let mut tabs = Vec::new();
        for t_idx in 0..tabs_per_window {
            let id = next_id;
            next_id += 1;
            tabs.push(SimTabSpec {
                id,
                title: format!("Win{win_id}-Tab{id}"),
                url: format!("https://example.test/w{win_id}/t{id}"),
                active: t_idx == 0,
                window_id: win_id,
                index: t_idx,
                pinned: false,
                unmovable: unmovable_id == Some(id),
            });
        }
        windows.push(SimWindowSpec {
            id: win_id,
            focused: w_idx == 0,
            window_type: "normal".to_string(),
            state: "normal".to_string(),
            incognito: false,
            tabs,
        });
    }
    SimBrowserSpec {
        windows,
        next_tab_id: next_id,
        clock_ms: 1_700_000_000_000,
    }
}

fn parse_json_array(bytes: &[u8], context: &str) -> Vec<Value> {
    let parsed: Value = serde_json::from_slice(bytes)
        .unwrap_or_else(|err| panic!("{context}: invalid JSON: {err}"));
    parsed
        .as_array()
        .unwrap_or_else(|| panic!("{context}: expected JSON array"))
        .clone()
}

#[test]
fn full_stack_seeded_cli_simulation() {
    let all_browsers = [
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
        run_paused_async(async move {
            let mut rng = SimRng::new(seed);
            let mut network = SimNetwork::new(seed ^ 0xBEEF_1234)
                .with_default_client_timeout(Duration::from_secs(5));

            let browser_count = rng.gen_range_usize(1, 5);
            let mut used_keys = BTreeMap::<(BrowserKind, MediatorPid), ()>::new();
            for i in 0..browser_count {
                let browser = if i == 0 && seed.is_multiple_of(3) {
                    BrowserKind::Unknown
                } else if i == 1 && seed.is_multiple_of(2) {
                    BrowserKind::Orion
                } else {
                    *rng.choose(&all_browsers).unwrap()
                };
                let mut pid = MediatorPid::new(1000 + rng.gen_range_u64(1, 50_000) as u32).unwrap();
                while used_keys.contains_key(&(browser, pid)) {
                    pid = MediatorPid::new(pid.get() + 1).unwrap();
                }
                used_keys.insert((browser, pid), ());
                let model = SimBrowserModel::from_rng(&mut rng);
                network.add_node(SimBrowserNode::new(browser, pid, model));
            }

            let sockets = network.sockets();
            let (transport, handle) = network.start();

            let mut clients_out = Vec::new();
            let code = cmd_clients(&sockets, &mut clients_out)
                .unwrap_or_else(|err| panic!("seed={seed}: cmd_clients failed: {err}"));
            assert_eq!(code, ExitCode::SUCCESS, "seed={seed}");
            let clients_text = String::from_utf8(clients_out).unwrap();
            assert_eq!(clients_text.lines().count(), sockets.len(), "seed={seed}");
            for (line, sock) in clients_text.lines().zip(&sockets) {
                let cols: Vec<&str> = line.split('\t').collect();
                assert_eq!(cols.len(), 4, "seed={seed}");
                assert_eq!(cols[0], sock.browser.prefix(), "seed={seed}");
                assert_eq!(cols[1], sock.browser.as_str(), "seed={seed}");
                assert_eq!(cols[2], sock.pid.to_string(), "seed={seed}");
            }

            let steps = rng.gen_range_usize(8, 18);
            for step in 0..steps {
                let op = rng.gen_range_usize(0, 7);
                let mut stdout = Vec::new();
                let mut stderr = Vec::new();
                match op {
                    0 => {
                        let fmt = if rng.gen_bool(1, 2) {
                            OutputFormat::Json
                        } else {
                            OutputFormat::Tsv
                        };
                        let code =
                            cmd_list(&transport, &sockets, fmt, None, &mut stdout, &mut stderr)
                                .await
                                .unwrap_or_else(|err| {
                                    panic!("seed={seed} step={step}: cmd_list: {err}")
                                });
                        assert_eq!(code, ExitCode::SUCCESS, "seed={seed} step={step}");
                        assert!(stderr.is_empty(), "seed={seed} step={step}");
                        if fmt == OutputFormat::Json {
                            let rows = parse_json_array(&stdout, "cmd_list");
                            let mut expected_total = 0usize;
                            for sock in &sockets {
                                let spec = handle.snapshot(sock.browser, sock.pid).await;
                                expected_total +=
                                    spec.windows.iter().map(|w| w.tabs.len()).sum::<usize>();
                            }
                            assert_eq!(
                                rows.len(),
                                expected_total,
                                "seed={seed} step={step}: tab count mismatch"
                            );
                        }
                    }
                    1 => {
                        let fmt = if rng.gen_bool(1, 2) {
                            OutputFormat::Json
                        } else {
                            OutputFormat::Tsv
                        };
                        let code =
                            cmd_windows(&transport, &sockets, fmt, None, &mut stdout, &mut stderr)
                                .await
                                .unwrap_or_else(|err| {
                                    panic!("seed={seed} step={step}: cmd_windows: {err}")
                                });
                        assert_eq!(code, ExitCode::SUCCESS, "seed={seed} step={step}");
                        if fmt == OutputFormat::Json {
                            let rows = parse_json_array(&stdout, "cmd_windows");
                            let mut expected_normal = 0usize;
                            for sock in &sockets {
                                let spec = handle.snapshot(sock.browser, sock.pid).await;
                                expected_normal += spec
                                    .windows
                                    .iter()
                                    .filter(|w| w.window_type == "normal")
                                    .count();
                            }
                            assert_eq!(
                                rows.len(),
                                expected_normal,
                                "seed={seed} step={step}: normal window count mismatch"
                            );
                        }
                    }
                    2 => {
                        let sock = rng.choose(&sockets).unwrap();
                        let spec = handle.snapshot(sock.browser, sock.pid).await;
                        let win_arg = spec.windows.first().map(|w| {
                            WindowArg::Scoped(WindowRef {
                                browser: sock.browser,
                                scope: InstanceScope::Pinned(sock.pid),
                                window_id: WindowId(w.id),
                            })
                        });
                        let idx = rng.gen_bool(1, 2).then(|| rng.gen_range_usize(0, 3));
                        let url = format!("https://opened.test/s{seed}/k{step}");
                        let code = cmd_open(
                            &transport,
                            &sockets,
                            &url,
                            None,
                            win_arg,
                            idx,
                            &mut stdout,
                            &mut stderr,
                        )
                        .await
                        .unwrap_or_else(|err| panic!("seed={seed} step={step}: cmd_open: {err}"));
                        assert_eq!(code, ExitCode::SUCCESS, "seed={seed} step={step}");
                        let created_id = String::from_utf8(stdout).unwrap();
                        let parsed = TabRef::parse(created_id.trim()).unwrap_or_else(|err| {
                            panic!("seed={seed} step={step}: invalid opened tab ref {created_id:?}: {err}")
                        });
                        assert_eq!(parsed.browser, sock.browser);
                        assert_eq!(parsed.scope, InstanceScope::Pinned(sock.pid));
                    }
                    3 => {
                        let sock = rng.choose(&sockets).unwrap();
                        let spec = handle.snapshot(sock.browser, sock.pid).await;
                        let tab_ids: Vec<u64> = spec
                            .windows
                            .iter()
                            .flat_map(|w| w.tabs.iter().map(|t| t.id))
                            .collect();
                        if let Some(&tab_id) = rng.choose(&tab_ids) {
                            let tab_ref = TabRef {
                                browser: sock.browser,
                                scope: InstanceScope::Pinned(sock.pid),
                                tab_id: TabId(tab_id),
                            };
                            let code = cmd_activate(&transport, &sockets, tab_ref)
                                .await
                                .unwrap_or_else(|err| {
                                    panic!("seed={seed} step={step}: cmd_activate: {err}")
                                });
                            assert_eq!(code, ExitCode::SUCCESS, "seed={seed} step={step}");
                            let after = handle.snapshot(sock.browser, sock.pid).await;
                            let activated = after
                                .windows
                                .iter()
                                .flat_map(|w| w.tabs.iter())
                                .find(|t| t.id == tab_id)
                                .expect("activated tab exists");
                            assert!(activated.active, "seed={seed} step={step}");
                        }
                    }
                    4 => {
                        let sock = rng.choose(&sockets).unwrap();
                        let spec = handle.snapshot(sock.browser, sock.pid).await;
                        let movable_ids: Vec<u64> = spec
                            .windows
                            .iter()
                            .flat_map(|w| w.tabs.iter().filter(|t| !t.unmovable).map(|t| t.id))
                            .collect();
                        if let (Some(&src_tab), Some(dest_win)) =
                            (rng.choose(&movable_ids), rng.choose(&spec.windows))
                        {
                            let target = if rng.gen_bool(1, 2) {
                                MoveTarget::Window(WindowArg::Scoped(WindowRef {
                                    browser: sock.browser,
                                    scope: InstanceScope::Pinned(sock.pid),
                                    window_id: WindowId(dest_win.id),
                                }))
                            } else if let Some(anchor) = dest_win.tabs.first() {
                                MoveTarget::Tab(TabRef {
                                    browser: sock.browser,
                                    scope: InstanceScope::Pinned(sock.pid),
                                    tab_id: TabId(anchor.id),
                                })
                            } else {
                                MoveTarget::Window(WindowArg::Scoped(WindowRef {
                                    browser: sock.browser,
                                    scope: InstanceScope::Pinned(sock.pid),
                                    window_id: WindowId(dest_win.id),
                                }))
                            };
                            let move_index = if rng.gen_bool(1, 2) {
                                MoveIndex::Append
                            } else {
                                MoveIndex::At(rng.gen_range_usize(0, 3))
                            };
                            let verify = rng.gen_bool(1, 2);
                            let refs = NonEmpty::new(
                                TabRef {
                                    browser: sock.browser,
                                    scope: InstanceScope::Pinned(sock.pid),
                                    tab_id: TabId(src_tab),
                                },
                                Vec::new(),
                            );
                            let code = cmd_move(
                                &transport,
                                &sockets,
                                refs,
                                target,
                                move_index,
                                verify,
                                &mut stdout,
                                &mut stderr,
                            )
                            .await
                            .unwrap_or_else(|err| {
                                panic!("seed={seed} step={step}: cmd_move: {err}")
                            });
                            assert_eq!(code, ExitCode::SUCCESS, "seed={seed} step={step}");
                            let out_text = String::from_utf8(stdout).unwrap();
                            assert!(out_text.contains("moved 1/1"), "seed={seed} step={step}");
                            if verify {
                                assert!(
                                    out_text.contains("verify: inventory"),
                                    "seed={seed} step={step}"
                                );
                            }
                        }
                    }
                    5 => {
                        let sock = rng.choose(&sockets).unwrap();
                        let spec = handle.snapshot(sock.browser, sock.pid).await;
                        let tab_ids: Vec<u64> = spec
                            .windows
                            .iter()
                            .flat_map(|w| w.tabs.iter().map(|t| t.id))
                            .collect();
                        if tab_ids.len() > 1 {
                            let target = tab_ids[0];
                            let refs = NonEmpty::new(
                                TabRef {
                                    browser: sock.browser,
                                    scope: InstanceScope::Pinned(sock.pid),
                                    tab_id: TabId(target),
                                },
                                Vec::new(),
                            );
                            let code =
                                cmd_close(&transport, &sockets, refs, &mut stdout, &mut stderr)
                                    .await
                                    .unwrap_or_else(|err| {
                                        panic!("seed={seed} step={step}: cmd_close: {err}")
                                    });
                            assert_eq!(code, ExitCode::SUCCESS, "seed={seed} step={step}");
                            assert_eq!(String::from_utf8(stdout).unwrap().trim(), "closed 1/1");
                        }
                    }
                    _ => {
                        let tmp = TempDir::new("cli-sim-doc");
                        let env = DoctorEnv {
                            socket_dir: tmp.path().join("missing-socks"),
                            home: Some(tmp.path().to_path_buf()),
                            current_mediator: None,
                            chrome_extension_id: CHROME_EXTENSION_ID.to_string(),
                        };
                        let code =
                            cmd_doctor_with(&transport, &env, Some(&sockets), None, &mut stdout)
                                .await
                                .unwrap_or_else(|err| {
                                    panic!("seed={seed} step={step}: cmd_doctor_with: {err}")
                                });
                        assert_eq!(code, ExitCode::SUCCESS, "seed={seed} step={step}");
                        let text = String::from_utf8(stdout).unwrap();
                        assert!(
                            text.contains(&format!(
                                "{} connected browser mediator(s)",
                                sockets.len()
                            )),
                            "seed={seed} step={step}: {text}"
                        );
                    }
                }
            }
        });
    }
}

#[test]
fn cmd_close_coalesces_mixed_legacy_and_scoped_ids_and_detects_ambiguity() {
    run_paused_async(async {
        let brave_pid = MediatorPid::new(4242).unwrap();
        let firefox_pid = MediatorPid::new(9001).unwrap();
        let mut net = SimNetwork::new(77).with_default_client_timeout(Duration::from_secs(5));
        net.add_node(SimBrowserNode::new(
            BrowserKind::Brave,
            brave_pid,
            SimBrowserModel::from_spec(&fixed_spec(&[10], 3, None)),
        ));
        net.add_node(SimBrowserNode::new(
            BrowserKind::Firefox,
            firefox_pid,
            SimBrowserModel::from_spec(&fixed_spec(&[20], 2, None)),
        ));
        let sockets = net.sockets();
        let (transport, handle) = net.start();

        let refs = NonEmpty::new(
            TabRef::parse("b.100").unwrap(),
            vec![
                TabRef::parse("b.4242.101").unwrap(),
                TabRef::parse("f.9001.100").unwrap(),
            ],
        );

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = cmd_close(&transport, &sockets, refs, &mut stdout, &mut stderr)
            .await
            .expect("cmd_close succeeds");
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(String::from_utf8(stdout).unwrap().trim(), "closed 3/3");
        assert!(stderr.is_empty());

        let trace = handle.trace().await;
        let brave_close_rpcs = trace
            .iter()
            .filter(|ev| {
                ev.browser == BrowserKind::Brave
                    && ev.pid == brave_pid
                    && ev.method == "close_tabs"
                    && ev.kind == TransportEventKind::Started
            })
            .count();
        assert_eq!(
            brave_close_rpcs, 1,
            "legacy + scoped Brave tab IDs must coalesce into one close_tabs RPC"
        );

        let brave_after = handle.snapshot(BrowserKind::Brave, brave_pid).await;
        assert_eq!(brave_after.windows[0].tabs.len(), 1);
        assert_eq!(brave_after.windows[0].tabs[0].id, 102);

        let mut net2 = SimNetwork::new(78).with_default_client_timeout(Duration::from_secs(5));
        let brave_pid2 = MediatorPid::new(4243).unwrap();
        net2.add_node(SimBrowserNode::new(
            BrowserKind::Brave,
            brave_pid,
            SimBrowserModel::from_spec(&fixed_spec(&[10], 2, None)),
        ));
        net2.add_node(SimBrowserNode::new(
            BrowserKind::Brave,
            brave_pid2,
            SimBrowserModel::from_spec(&fixed_spec(&[10], 2, None)),
        ));
        let sockets2 = net2.sockets();
        let (transport2, _handle2) = net2.start();

        let ambiguous_refs = NonEmpty::new(
            TabRef::parse("b.100").unwrap(),
            vec![
                TabRef::parse("b.101").unwrap(),
                TabRef::parse("b.4242.100").unwrap(),
            ],
        );
        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        let code2 = cmd_close(&transport2, &sockets2, ambiguous_refs, &mut out2, &mut err2)
            .await
            .expect("cmd_close returns failure exit code on ambiguity");
        assert_eq!(code2, ExitCode::FAILURE);
        assert_eq!(String::from_utf8(out2).unwrap().trim(), "closed 1/3");
        let err_text = String::from_utf8(err2).unwrap();
        assert_eq!(
            err_text
                .matches("Multiple browsers connected for prefix 'b'")
                .count(),
            1,
            "duplicate unresolved legacy scope errors should be deduplicated"
        );
    });
}

#[test]
fn cmd_move_verify_clean_unrelated_churn_and_missing_requested_discrepancies() {
    run_paused_async(async {
        let pid = MediatorPid::new(3001).unwrap();
        let mut net = SimNetwork::new(901).with_default_client_timeout(Duration::from_secs(5));
        net.add_node(SimBrowserNode::new(
            BrowserKind::Chrome,
            pid,
            SimBrowserModel::from_spec(&fixed_spec(&[10, 20], 2, None)),
        ));
        let sockets = net.sockets();
        let (transport, handle) = net.start();

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = cmd_move(
            &transport,
            &sockets,
            NonEmpty::new(TabRef::parse("c.3001.100").unwrap(), Vec::new()),
            MoveTarget::Window(WindowArg::Raw(WindowId(20))),
            MoveIndex::At(0),
            true,
            &mut stdout,
            &mut stderr,
        )
        .await
        .expect("clean verified move");
        assert_eq!(code, ExitCode::SUCCESS);
        let clean_out = String::from_utf8(stdout).unwrap();
        assert!(clean_out.contains("moved 1/1"));
        assert!(clean_out.contains("verify: inventory 4 -> 4 (lost 0, gained 0)"));
        assert!(stderr.is_empty());

        handle
            .mutate_browser(
                BrowserKind::Chrome,
                pid,
                BrowserMutation::SetMoveHook(Some(MoveHook::CloseAndOpen {
                    close_tab_id: 103,
                    open_window_id: 10,
                    open_title: "ConcurrentNew".to_string(),
                    open_url: "https://concurrent.test/new".to_string(),
                })),
            )
            .await;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = cmd_move(
            &transport,
            &sockets,
            NonEmpty::new(TabRef::parse("c.3001.101").unwrap(), Vec::new()),
            MoveTarget::Window(WindowArg::Scoped(WindowRef::parse("c.3001.w.20").unwrap())),
            MoveIndex::Append,
            true,
            &mut stdout,
            &mut stderr,
        )
        .await
        .expect("unrelated churn move");
        assert_eq!(code, ExitCode::SUCCESS);
        let churn_out = String::from_utf8(stdout).unwrap();
        let churn_err = String::from_utf8(stderr).unwrap();
        assert!(churn_out.contains("verify: inventory 4 -> 4 (lost 1, gained 1)"));
        assert!(churn_err.contains("verify: lost c.3001.103"));
        assert!(churn_err.contains("verify: gained c.3001.104"));

        handle
            .mutate_browser(
                BrowserKind::Chrome,
                pid,
                BrowserMutation::SetMoveHook(Some(MoveHook::CloseTab(100))),
            )
            .await;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = cmd_move(
            &transport,
            &sockets,
            NonEmpty::new(TabRef::parse("c.3001.100").unwrap(), Vec::new()),
            MoveTarget::Tab(TabRef::parse("c.3001.104").unwrap()),
            MoveIndex::Append,
            true,
            &mut stdout,
            &mut stderr,
        )
        .await
        .expect("discrepancy move");
        assert_eq!(code, ExitCode::FAILURE);
        let disc_out = String::from_utf8(stdout).unwrap();
        let disc_err = String::from_utf8(stderr).unwrap();
        assert!(disc_out.contains("verify: inventory 4 -> 3 (lost 1, gained 0)"));
        assert!(disc_err.contains("verify: lost c.3001.100"));
        assert!(disc_err.contains("verify: 1 requested tab(s) missing after move"));
    });
}

#[test]
fn hung_browsers_do_not_starve_healthy_browsers_under_parallel_fanout() {
    run_paused_async(async {
        let timeout = Duration::from_secs(5);
        let mut net = SimNetwork::new(2026).with_default_client_timeout(timeout);

        let hung_pids = [
            (BrowserKind::Chrome, MediatorPid::new(101).unwrap()),
            (BrowserKind::Brave, MediatorPid::new(102).unwrap()),
            (BrowserKind::Firefox, MediatorPid::new(103).unwrap()),
        ];
        for (browser, pid) in hung_pids {
            let mut node = SimBrowserNode::new(
                browser,
                pid,
                SimBrowserModel::from_spec(&fixed_spec(&[10], 2, None)),
            );
            node.fault = BrowserFault::Hang;
            net.add_node(node);
        }

        let healthy_orion_pid = MediatorPid::new(201).unwrap();
        let mut orion_spec = fixed_spec(&[30], 2, None);
        orion_spec.windows[0].tabs[0].title = "Orion 🦀 日本語".to_string();
        net.add_node(SimBrowserNode::new(
            BrowserKind::Orion,
            healthy_orion_pid,
            SimBrowserModel::from_spec(&orion_spec),
        ));

        let delayed_zen_pid = MediatorPid::new(202).unwrap();
        let mut zen_node = SimBrowserNode::new(
            BrowserKind::Zen,
            delayed_zen_pid,
            SimBrowserModel::from_spec(&fixed_spec(&[40], 1, None)),
        );
        zen_node.fault = BrowserFault::Delayed(Duration::from_millis(25));
        net.add_node(zen_node);

        let sockets = net.sockets();
        let (transport, handle) = net.start();

        let t0 = tokio::time::Instant::now();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = cmd_list(
            &transport,
            &sockets,
            OutputFormat::Json,
            None,
            &mut stdout,
            &mut stderr,
        )
        .await
        .expect("cmd_list with hung browsers succeeds when healthy browsers answer");
        let elapsed = t0.elapsed();

        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(
            elapsed, timeout,
            "3 hung browsers must time out concurrently in 1x timeout ({timeout:?}), not 3x ({:?})",
            elapsed
        );

        let rows = parse_json_array(&stdout, "cmd_list partial healthy");
        assert_eq!(rows.len(), 3);
        let err_text = String::from_utf8(stderr).unwrap();
        assert_eq!(err_text.matches("timeout").count(), 3);

        let trace = handle.trace().await;
        let first_timeout_pos = trace
            .iter()
            .position(|ev| ev.kind == TransportEventKind::TimedOut)
            .expect("timeout recorded");
        let orion_done_pos = trace
            .iter()
            .position(|ev| {
                ev.browser == BrowserKind::Orion && ev.kind == TransportEventKind::Completed
            })
            .expect("orion completed");
        let zen_done_pos = trace
            .iter()
            .position(|ev| {
                ev.browser == BrowserKind::Zen && ev.kind == TransportEventKind::Completed
            })
            .expect("zen completed");

        assert!(
            orion_done_pos < first_timeout_pos,
            "healthy Orion must complete before hung browsers time out"
        );
        assert!(
            zen_done_pos < first_timeout_pos,
            "25ms delayed Zen must complete before 5s hung browsers time out"
        );

        let only_hung: Vec<BrowserSocket> = sockets
            .iter()
            .filter(|s| hung_pids.contains(&(s.browser, s.pid)))
            .cloned()
            .collect();
        let mut all_hung_out = Vec::new();
        let mut all_hung_err = Vec::new();
        let fail_code = cmd_list(
            &transport,
            &only_hung,
            OutputFormat::Tsv,
            None,
            &mut all_hung_out,
            &mut all_hung_err,
        )
        .await
        .expect("all-hung cmd_list returns failure exit code");
        assert_eq!(fail_code, ExitCode::FAILURE);
        assert!(all_hung_out.is_empty());
    });
}

#[test]
fn partial_batch_receipts_errors_and_open_fallback() {
    run_paused_async(async {
        let chrome_pid = MediatorPid::new(501).unwrap();
        let brave_pid = MediatorPid::new(502).unwrap();
        let mut net = SimNetwork::new(505).with_default_client_timeout(Duration::from_secs(5));

        let mut chrome_node = SimBrowserNode::new(
            BrowserKind::Chrome,
            chrome_pid,
            SimBrowserModel::from_spec(&fixed_spec(&[10, 20], 2, Some(101))),
        );
        chrome_node.fault = BrowserFault::Healthy;
        net.add_node(chrome_node);

        let mut brave_node = SimBrowserNode::new(
            BrowserKind::Brave,
            brave_pid,
            SimBrowserModel::from_spec(&fixed_spec(&[30], 1, None)),
        );
        brave_node.fault = BrowserFault::DropConnection("connection refused".to_string());
        net.add_node(brave_node);

        let sockets = net.sockets();
        let (transport, _handle) = net.start();

        let mut out = Vec::new();
        let mut err = Vec::new();
        let move_code = cmd_move(
            &transport,
            &sockets,
            NonEmpty::new(
                TabRef::parse("c.501.100").unwrap(),
                vec![TabRef::parse("c.501.101").unwrap()],
            ),
            MoveTarget::Window(WindowArg::Scoped(WindowRef::parse("c.501.w.20").unwrap())),
            MoveIndex::Append,
            false,
            &mut out,
            &mut err,
        )
        .await
        .expect("partial move returns failure exit code");
        assert_eq!(move_code, ExitCode::FAILURE);
        assert_eq!(String::from_utf8(out).unwrap().trim(), "moved 1/2");
        assert!(String::from_utf8(err)
            .unwrap()
            .contains("Cannot move tab: 101."));

        let cross_err = cmd_move(
            &transport,
            &sockets,
            NonEmpty::new(
                TabRef::parse("c.501.100").unwrap(),
                vec![TabRef::parse("b.502.100").unwrap()],
            ),
            MoveTarget::Window(WindowArg::Scoped(WindowRef::parse("c.501.w.20").unwrap())),
            MoveIndex::Append,
            false,
            &mut Vec::new(),
            &mut Vec::new(),
        )
        .await
        .expect_err("cross-browser move must fail");
        assert!(matches!(cross_err, CliError::CrossBrowserMove));

        let missing_target_err = cmd_move(
            &transport,
            &sockets,
            NonEmpty::new(TabRef::parse("c.501.100").unwrap(), Vec::new()),
            MoveTarget::Tab(TabRef::parse("c.501.9999").unwrap()),
            MoveIndex::Append,
            false,
            &mut Vec::new(),
            &mut Vec::new(),
        )
        .await
        .expect_err("missing target tab must fail");
        assert!(matches!(
            missing_target_err,
            CliError::TargetTabNotFound(TabId(9999))
        ));

        let mut close_out = Vec::new();
        let mut close_err = Vec::new();
        let close_code = cmd_close(
            &transport,
            &sockets,
            NonEmpty::new(
                TabRef::parse("c.501.100").unwrap(),
                vec![TabRef::parse("c.501.8888").unwrap()],
            ),
            &mut close_out,
            &mut close_err,
        )
        .await
        .expect("partial close");
        assert_eq!(close_code, ExitCode::FAILURE);
        assert_eq!(String::from_utf8(close_out).unwrap().trim(), "closed 1/2");
        assert!(String::from_utf8(close_err)
            .unwrap()
            .contains("No tab with id: 8888."));

        let mut open_out = Vec::new();
        let mut open_err = Vec::new();
        let open_code = cmd_open(
            &transport,
            &sockets,
            "https://fallback.test/page",
            None,
            None,
            None,
            &mut open_out,
            &mut open_err,
        )
        .await
        .expect("cmd_open falls back from broken Brave to healthy Chrome");
        assert_eq!(open_code, ExitCode::SUCCESS);
        let opened = TabRef::parse(String::from_utf8(open_out).unwrap().trim()).unwrap();
        assert_eq!(opened.browser, BrowserKind::Chrome);
        assert_eq!(opened.scope, InstanceScope::Pinned(chrome_pid));
    });
}

#[test]
fn doctor_join2_unknown_method_and_oversized_orion_reply() {
    run_paused_async(async {
        let old_pid = MediatorPid::new(601).unwrap();
        let orion_pid = MediatorPid::new(602).unwrap();
        let mut net = SimNetwork::new(606).with_default_client_timeout(Duration::from_secs(5));

        let mut old_model = SimBrowserModel::from_spec(&fixed_spec(&[10], 2, None));
        old_model
            .unsupported_methods
            .insert("list_windows".to_string());
        let mut old_node = SimBrowserNode::new(BrowserKind::Firefox, old_pid, old_model);
        old_node.fault = BrowserFault::Delayed(Duration::from_millis(50));
        net.add_node(old_node);

        let mut orion_node = SimBrowserNode::new(
            BrowserKind::Orion,
            orion_pid,
            SimBrowserModel::from_spec(&fixed_spec(&[20], 1, None)),
        );
        orion_node.fault = BrowserFault::OversizedListTabsReply {
            target_bytes: MAX_EXTENSION_WRITE_LEN + 200_000,
        };
        net.add_node(orion_node);

        let sockets = net.sockets();
        let (transport, handle) = net.start();

        let firefox_sock = sockets
            .iter()
            .find(|s| s.browser == BrowserKind::Firefox)
            .unwrap();
        let t0 = tokio::time::Instant::now();
        let entries = check_browser_socket(&transport, firefox_sock).await;
        assert_eq!(
            t0.elapsed(),
            Duration::from_millis(50),
            "join2 must run list_tabs and list_windows concurrently in 1x 50ms, not 100ms"
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].level, DiagnosticLevel::Ok);
        assert!(entries[0].message.contains("list_tabs returned 2 tab(s)"));
        assert_eq!(entries[1].level, DiagnosticLevel::Error);
        assert!(entries[1].message.contains(
            "list_windows is unsupported; update or reload the rustab browser extension"
        ));

        let trace = handle.trace().await;
        let started_before_any_done = trace
            .iter()
            .take(2)
            .all(|ev| ev.kind == TransportEventKind::Started);
        assert!(
            started_before_any_done,
            "both list_tabs and list_windows must start before either finishes"
        );

        let orion_sock = sockets
            .iter()
            .find(|s| s.browser == BrowserKind::Orion)
            .unwrap();
        let mut big_out = Vec::new();
        let mut big_err = Vec::new();
        let list_code = cmd_list(
            &transport,
            std::slice::from_ref(orion_sock),
            OutputFormat::Json,
            Some(BrowserKind::Orion),
            &mut big_out,
            &mut big_err,
        )
        .await
        .expect(">1 MiB list_tabs reply must succeed end-to-end");
        assert_eq!(list_code, ExitCode::SUCCESS);
        assert!(big_out.len() > MAX_EXTENSION_WRITE_LEN);
        assert!(big_err.is_empty());

        let tmp = TempDir::new("doctor-unknown-method");
        let env = DoctorEnv {
            socket_dir: tmp.path().join("no-dir"),
            home: Some(tmp.path().to_path_buf()),
            current_mediator: None,
            chrome_extension_id: CHROME_EXTENSION_ID.to_string(),
        };
        let mut doc_out = Vec::new();
        let doc_code = cmd_doctor_with(
            &transport,
            &env,
            Some(&sockets),
            Some(BrowserKind::Firefox),
            &mut doc_out,
        )
        .await
        .expect("cmd_doctor_with completes");
        assert_eq!(doc_code, ExitCode::FAILURE);
        let doc_text = String::from_utf8(doc_out).unwrap();
        assert!(doc_text.contains("list_windows is unsupported"));

        let _ = RpcErrorCode::UnknownMethod;
    });
}

#[test]
fn tsv_strips_ansi_and_control_bytes_while_json_preserves_data() {
    run_paused_async(async {
        let pid = MediatorPid::new(707).unwrap();
        let mut spec = fixed_spec(&[10], 1, None);
        spec.windows[0].tabs[0].title =
            "\x1b[31mDanger\x1b[0m\tcol\r\nline\x00bell\x07del\x7f🦀".to_string();
        spec.windows[0].tabs[0].url =
            "https://example.test/\x1b]0;title\x07\tpath\nend".to_string();

        let mut net = SimNetwork::new(707).with_default_client_timeout(Duration::from_secs(5));
        net.add_node(SimBrowserNode::new(
            BrowserKind::Unknown,
            pid,
            SimBrowserModel::from_spec(&spec),
        ));
        let sockets = net.sockets();
        let (transport, _handle) = net.start();

        let mut tsv_out = Vec::new();
        let mut tsv_err = Vec::new();
        let code = cmd_list(
            &transport,
            &sockets,
            OutputFormat::Tsv,
            None,
            &mut tsv_out,
            &mut tsv_err,
        )
        .await
        .expect("tsv cmd_list");
        assert_eq!(code, ExitCode::SUCCESS);
        let tsv_str = String::from_utf8(tsv_out).unwrap();
        let lines: Vec<&str> = tsv_str.lines().collect();
        assert_eq!(lines.len(), 1);
        for byte in lines[0].bytes() {
            if byte != b'\t' {
                assert!(
                    byte > 0x1F && byte != 0x7F,
                    "control/ANSI byte 0x{byte:02x} leaked into TSV output: {:?}",
                    lines[0]
                );
            }
        }
        let cols: Vec<&str> = lines[0].split('\t').collect();
        assert_eq!(cols.len(), 3);
        assert_eq!(cols[0], "u.707.100");
        assert_eq!(cols[1], "[31mDanger[0m col  linebelldel🦀");
        assert_eq!(cols[2], "https://example.test/]0;title path end");

        let mut json_out = Vec::new();
        let mut json_err = Vec::new();
        let json_code = cmd_list(
            &transport,
            &sockets,
            OutputFormat::Json,
            None,
            &mut json_out,
            &mut json_err,
        )
        .await
        .expect("json cmd_list");
        assert_eq!(json_code, ExitCode::SUCCESS);
        let rows = parse_json_array(&json_out, "cmd_list json");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], "u.707.100");
        assert_eq!(rows[0]["browser"], "unknown");
        assert_eq!(rows[0]["title"], spec.windows[0].tabs[0].title);
        assert_eq!(rows[0]["url"], spec.windows[0].tabs[0].url);
    });
}
