use rustab_sim::{sim_seeds, SimBrowserModel, SimBrowserSpec, SimRng, SimTabSpec, SimWindowSpec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const NODE_HARNESS: &str = r#"
"use strict";
const fs = require("node:fs");
const vm = require("node:vm");

const corePath = process.argv[1];
const coreSource = fs.readFileSync(corePath, "utf8");

function clone(value) {
  return JSON.parse(JSON.stringify(value));
}

function makeEvent() {
  const listeners = [];
  return {
    addListener(listener) {
      listeners.push(listener);
    },
    emit(...args) {
      for (const listener of listeners) listener(...args);
    },
  };
}

function createWorld(spec) {
  const windows = clone(spec.windows);
  let nextTabId = spec.nextTabId;

  function reindex(win) {
    win.tabs.forEach((tab, idx) => {
      tab.index = idx;
      tab.windowId = win.id;
    });
  }

  function findTab(tabId) {
    for (const win of windows) {
      const idx = win.tabs.findIndex((t) => t.id === tabId);
      if (idx !== -1) return { win, idx, tab: win.tabs[idx] };
    }
    return null;
  }

  function findWindow(windowId) {
    return windows.find((w) => w.id === windowId) || null;
  }

  function publicTab(tab) {
    return {
      id: tab.id,
      title: tab.title,
      url: tab.url,
      active: tab.active,
      windowId: tab.windowId,
      index: tab.index,
      pinned: tab.pinned,
    };
  }

  function snapshot() {
    return windows.map((win) => ({
      id: win.id,
      focused: win.focused,
      type: win.type,
      state: win.state,
      incognito: win.incognito,
      tabs: win.tabs.map(publicTab),
    }));
  }

  const tabsApi = {
    async query() {
      const all = [];
      for (const win of windows) {
        for (const tab of win.tabs) all.push(publicTab(tab));
      }
      return all;
    },
    async get(tabId) {
      const loc = findTab(tabId);
      if (!loc) throw new Error(`No tab with id: ${tabId}.`);
      return publicTab(loc.tab);
    },
    async update(tabId, props) {
      const loc = findTab(tabId);
      if (!loc) throw new Error(`No tab with id: ${tabId}.`);
      if (props && props.active === true) {
        for (const tab of loc.win.tabs) tab.active = tab.id === tabId;
      }
      return publicTab(loc.tab);
    },
    async remove(tabId) {
      const loc = findTab(tabId);
      if (!loc) throw new Error(`No tab with id: ${tabId}.`);
      const wasActive = loc.tab.active;
      loc.win.tabs.splice(loc.idx, 1);
      if (wasActive && loc.win.tabs.length > 0) {
        const nextActive = Math.min(loc.idx, loc.win.tabs.length - 1);
        loc.win.tabs[nextActive].active = true;
      }
      reindex(loc.win);
    },
    async create(props) {
      let target;
      if (props.windowId !== undefined) {
        target = findWindow(props.windowId);
        if (!target) throw new Error(`No window with id: ${props.windowId}.`);
      } else {
        target =
          windows.find((w) => w.type === "normal" && w.focused) ||
          windows.find((w) => w.type === "normal");
        if (!target) throw new Error("No normal window available.");
      }
      if (props.index !== undefined && props.index < 0) {
        throw new Error("Invalid index.");
      }
      const id = nextTabId;
      nextTabId += 1;
      for (const existing of target.tabs) existing.active = false;
      const insertAt =
        props.index === undefined
          ? target.tabs.length
          : Math.min(props.index, target.tabs.length);
      const created = {
        id,
        title: `Created ${id}`,
        url: props.url,
        active: true,
        windowId: target.id,
        index: insertAt,
        pinned: false,
        unmovable: false,
      };
      target.tabs.splice(insertAt, 0, created);
      reindex(target);
      return publicTab(created);
    },
    async move(tabId, moveInfo) {
      const loc = findTab(tabId);
      if (!loc) throw new Error(`No tab with id: ${tabId}.`);
      const dest = findWindow(moveInfo.windowId);
      if (!dest) throw new Error(`No window with id: ${moveInfo.windowId}.`);
      if (moveInfo.index < -1) throw new Error("Invalid index.");
      if (loc.tab.unmovable) throw new Error(`Cannot move tab: ${tabId}.`);

      const [moved] = loc.win.tabs.splice(loc.idx, 1);
      if (loc.win.id !== dest.id && moved.active) {
        if (loc.win.tabs.length > 0) {
          const replacement = Math.min(loc.idx, loc.win.tabs.length - 1);
          loc.win.tabs[replacement].active = true;
        }
        moved.active = dest.tabs.length === 0;
      }
      const destIndex =
        moveInfo.index === -1 || moveInfo.index >= dest.tabs.length
          ? dest.tabs.length
          : moveInfo.index;
      dest.tabs.splice(destIndex, 0, moved);
      reindex(loc.win);
      if (dest.id !== loc.win.id) reindex(dest);
      return publicTab(moved);
    },
  };

  const windowsApi = {
    async getAll(queryInfo) {
      const types = queryInfo && queryInfo.windowTypes;
      const populate = Boolean(queryInfo && queryInfo.populate);
      return windows
        .filter((w) => !types || types.includes(w.type))
        .map((w) => ({
          id: w.id,
          focused: w.focused,
          type: w.type,
          state: w.state,
          incognito: w.incognito,
          tabs: populate ? w.tabs.map(publicTab) : undefined,
        }));
    },
    async update(windowId, props) {
      const target = findWindow(windowId);
      if (!target) throw new Error(`No window with id: ${windowId}.`);
      if (props && props.focused === true) {
        for (const w of windows) w.focused = w.id === windowId;
      }
      return {
        id: target.id,
        focused: target.focused,
        type: target.type,
        state: target.state,
        incognito: target.incognito,
      };
    },
  };

  return { tabsApi, windowsApi, snapshot };
}

function flush() {
  return new Promise((resolve) => setImmediate(resolve));
}

async function runScenario(scenario) {
  const world = createWorld(scenario.spec);
  const messages = [];
  const port = {
    onMessage: makeEvent(),
    onDisconnect: makeEvent(),
    postMessage(msg) {
      messages.push(clone(msg));
    },
  };
  const api = {
    runtime: {
      lastError: null,
      connectNative() {
        return port;
      },
      onInstalled: makeEvent(),
      onStartup: makeEvent(),
    },
    tabs: world.tabsApi,
    windows: world.windowsApi,
  };

  const clockMs = scenario.spec.clockMs;
  const ctx = {
    console: { log() {}, warn() {}, error() {} },
    Date: { now: () => clockMs },
    setTimeout: () => 1,
    clearTimeout: () => {},
  };
  ctx.globalThis = ctx;
  vm.createContext(ctx);
  vm.runInContext(coreSource, ctx, { filename: corePath });
  ctx.createRustabBackground({ api });

  const outputs = [];
  for (const req of scenario.requests) {
    const before = messages.length;
    port.onMessage.emit(req);
    await flush();
    await flush();
    const emitted = messages.slice(before);
    if (emitted.length > 1) {
      throw new Error(`expected at most 1 reply, got ${emitted.length}`);
    }
    outputs.push({
      reply: emitted.length === 1 ? emitted[0] : null,
      snapshot: world.snapshot(),
    });
  }
  return outputs;
}

async function main() {
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  const scenarios = JSON.parse(Buffer.concat(chunks).toString("utf8"));
  const results = [];
  for (const scenario of scenarios) {
    results.push(await runScenario(scenario));
  }
  process.stdout.write(JSON.stringify(results));
}

main().catch((err) => {
  process.stderr.write(String(err && err.stack ? err.stack : err));
  process.exit(1);
});
"#;

#[derive(Serialize)]
struct ScenarioInput {
    spec: SimBrowserSpec,
    requests: Vec<Value>,
}

#[derive(Deserialize)]
struct StepOutput {
    reply: Option<Value>,
    snapshot: Value,
}

type RustStepTrace = (Value, Option<Value>, Value);
type SeededRustTrace = (u64, Vec<RustStepTrace>);

fn run_node_scenarios(scenarios: &[ScenarioInput]) -> Vec<Vec<StepOutput>> {
    let core_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions/shared/background_core.js");
    assert!(
        core_path.is_file(),
        "missing background_core.js at {}",
        core_path.display()
    );

    let mut child = Command::new("node")
        .arg("-e")
        .arg(NODE_HARNESS)
        .arg(&core_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn node for differential extension test");

    let payload = serde_json::to_vec(scenarios).expect("serialize scenarios");
    child
        .stdin
        .take()
        .expect("stdin piped")
        .write_all(&payload)
        .expect("write scenarios to node stdin");

    let output = child.wait_with_output().expect("wait for node process");
    assert!(
        output.status.success(),
        "node differential harness failed (status={}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    serde_json::from_slice(&output.stdout).expect("parse node differential output JSON")
}

fn generate_random_request(rng: &mut SimRng, model: &SimBrowserModel, req_id: u64) -> Value {
    let tab_ids = model.all_tab_ids();
    let window_ids = model.all_window_ids();
    let pick_tab = |rng: &mut SimRng| -> Value {
        if !tab_ids.is_empty() && rng.gen_bool(75, 100) {
            Value::from(*rng.choose(&tab_ids).unwrap())
        } else {
            Value::from(rng.gen_range_u64(9000, 9999))
        }
    };
    let pick_window = |rng: &mut SimRng| -> Value {
        if !window_ids.is_empty() && rng.gen_bool(80, 100) {
            Value::from(*rng.choose(&window_ids).unwrap())
        } else {
            Value::from(rng.gen_range_u64(500, 599))
        }
    };

    match rng.gen_range_usize(0, 100) {
        0..=11 => json!({ "id": req_id, "method": "list_tabs", "params": {} }),
        12..=23 => json!({ "id": req_id, "method": "list_windows", "params": {} }),
        24..=29 => json!({ "id": req_id, "type": "ping" }),
        30..=32 => json!({ "id": req_id, "type": "noop" }),
        33..=36 => json!({ "id": req_id, "method": "unknown_rpc", "params": {} }),
        37..=51 => match rng.gen_range_usize(0, 6) {
            0 => json!({
                "id": req_id,
                "method": "open_tab",
                "params": { "url": format!("https://diff.test/{req_id}/🦀") }
            }),
            1 => json!({
                "id": req_id,
                "method": "open_tab",
                "params": {
                    "url": format!("https://diff.test/w/{req_id}"),
                    "window_id": pick_window(rng),
                    "index": rng.gen_range_i64(-1, 6)
                }
            }),
            2 => json!({
                "id": req_id,
                "method": "open_tab",
                "params": { "url": "" }
            }),
            3 => json!({
                "id": req_id,
                "method": "open_tab",
                "params": { "url": "https://badwin.test", "window_id": "10" }
            }),
            4 => json!({
                "id": req_id,
                "method": "open_tab",
                "params": { "url": "https://nullidx.test", "index": Value::Null }
            }),
            _ => json!({
                "id": req_id,
                "method": "open_tab",
                "params": {
                    "url": format!("https://diff.test/idx/{req_id}"),
                    "index": rng.gen_range_usize(0, 5)
                }
            }),
        },
        52..=64 => match rng.gen_range_usize(0, 5) {
            0 => json!({
                "id": req_id,
                "method": "activate_tab",
                "params": { "tab_id": "not-a-number" }
            }),
            1 => json!({
                "id": req_id,
                "method": "activate_tab",
                "params": { "tab_id": 12.5 }
            }),
            _ => json!({
                "id": req_id,
                "method": "activate_tab",
                "params": { "tab_id": pick_tab(rng) }
            }),
        },
        65..=79 => match rng.gen_range_usize(0, 6) {
            0 => json!({
                "id": req_id,
                "method": "close_tabs",
                "params": { "tab_ids": [] }
            }),
            1 => json!({
                "id": req_id,
                "method": "close_tabs",
                "params": { "tab_ids": [pick_tab(rng), "bad-entry"] }
            }),
            2 => {
                let id = pick_tab(rng);
                json!({
                    "id": req_id,
                    "method": "close_tabs",
                    "params": { "tab_ids": [id.clone(), id] }
                })
            }
            _ => {
                let count = rng.gen_range_usize(1, 3);
                let mut ids = Vec::with_capacity(count);
                for _ in 0..count {
                    ids.push(pick_tab(rng));
                }
                json!({
                    "id": req_id,
                    "method": "close_tabs",
                    "params": { "tab_ids": ids }
                })
            }
        },
        _ => match rng.gen_range_usize(0, 7) {
            0 => json!({
                "id": req_id,
                "method": "move_tabs",
                "params": { "tab_ids": [], "window_id": pick_window(rng) }
            }),
            1 => json!({
                "id": req_id,
                "method": "move_tabs",
                "params": { "tab_ids": [pick_tab(rng)], "window_id": "bad" }
            }),
            2 => json!({
                "id": req_id,
                "method": "move_tabs",
                "params": {
                    "tab_ids": [pick_tab(rng)],
                    "window_id": pick_window(rng),
                    "index": 1.25
                }
            }),
            3 => json!({
                "id": req_id,
                "method": "move_tabs",
                "params": {
                    "tab_ids": [pick_tab(rng), pick_tab(rng)],
                    "window_id": pick_window(rng),
                    "index": Value::Null
                }
            }),
            4 => json!({
                "id": req_id,
                "method": "move_tabs",
                "params": {
                    "tab_ids": [pick_tab(rng)],
                    "window_id": pick_window(rng),
                    "index": -2
                }
            }),
            _ => {
                let count = rng.gen_range_usize(1, 4);
                let mut ids = Vec::with_capacity(count);
                for _ in 0..count {
                    ids.push(pick_tab(rng));
                }
                let index = if rng.gen_bool(40, 100) {
                    -1
                } else {
                    rng.gen_range_i64(0, 5)
                };
                json!({
                    "id": req_id,
                    "method": "move_tabs",
                    "params": {
                        "tab_ids": ids,
                        "window_id": pick_window(rng),
                        "index": index
                    }
                })
            }
        },
    }
}

#[test]
fn differential_rust_model_vs_real_background_core_js_seeded() {
    let seeds = sim_seeds(64);
    let mut scenarios = Vec::with_capacity(seeds.len());
    let mut rust_traces: Vec<SeededRustTrace> = Vec::with_capacity(seeds.len());

    for &seed in &seeds {
        let mut rng = SimRng::new(seed);
        let mut model = SimBrowserModel::from_rng(&mut rng);
        let initial_spec = model.to_spec();
        let step_count = rng.gen_range_usize(30, 42);
        let mut requests = Vec::with_capacity(step_count);
        let mut trace = Vec::with_capacity(step_count);

        for step in 0..step_count {
            let req = generate_random_request(&mut rng, &model, (step + 1) as u64);
            let reply = model.handle_raw_json(&req);
            let snap = model.snapshot_json();
            requests.push(req.clone());
            trace.push((req, reply, snap));
        }

        scenarios.push(ScenarioInput {
            spec: initial_spec,
            requests,
        });
        rust_traces.push((seed, trace));
    }

    let node_results = run_node_scenarios(&scenarios);
    assert_eq!(node_results.len(), rust_traces.len());

    for ((seed, rust_steps), node_steps) in rust_traces.into_iter().zip(node_results.into_iter()) {
        assert_eq!(
            rust_steps.len(),
            node_steps.len(),
            "seed={seed}: step count mismatch"
        );
        for (step_idx, ((req, rust_reply, rust_snap), node_out)) in rust_steps
            .into_iter()
            .zip(node_steps.into_iter())
            .enumerate()
        {
            assert_eq!(
                rust_reply, node_out.reply,
                "seed={seed} step={step_idx}: reply mismatch for request {req}"
            );
            assert_eq!(
                rust_snap, node_out.snapshot,
                "seed={seed} step={step_idx}: state snapshot mismatch after request {req}"
            );
        }
    }
}

#[test]
fn differential_popup_only_and_atomic_validation_edge_cases() {
    let spec = SimBrowserSpec {
        windows: vec![SimWindowSpec {
            id: 99,
            focused: true,
            window_type: "popup".to_string(),
            state: "normal".to_string(),
            incognito: false,
            tabs: vec![
                SimTabSpec {
                    id: 100,
                    title: "PopupOne".to_string(),
                    url: "https://popup.test/1".to_string(),
                    active: true,
                    window_id: 99,
                    index: 0,
                    pinned: false,
                    unmovable: false,
                },
                SimTabSpec {
                    id: 101,
                    title: "PopupTwo".to_string(),
                    url: "https://popup.test/2".to_string(),
                    active: false,
                    window_id: 99,
                    index: 1,
                    pinned: false,
                    unmovable: true,
                },
            ],
        }],
        next_tab_id: 200,
        clock_ms: 1_700_000_123_456,
    };

    let requests = vec![
        json!({ "id": 1, "method": "list_windows" }),
        json!({ "id": 2, "method": "open_tab", "params": { "url": "https://no-normal.test" } }),
        json!({ "id": 3, "method": "close_tabs", "params": { "tab_ids": [100, 1.5] } }),
        json!({ "id": 4, "method": "list_tabs" }),
        json!({
            "id": 5,
            "method": "move_tabs",
            "params": { "tab_ids": [101, 100], "window_id": 99, "index": 0 }
        }),
        json!({ "id": 6, "type": "ping" }),
        json!({ "id": 7, "method": "", "type": "ping" }),
        json!({ "id": 8, "method": "activate_tab", "params": {} }),
    ];

    let mut model = SimBrowserModel::from_spec(&spec);
    let mut rust_steps = Vec::with_capacity(requests.len());
    for req in &requests {
        let reply = model.handle_raw_json(req);
        let snap = model.snapshot_json();
        rust_steps.push((reply, snap));
    }

    let node_results = run_node_scenarios(&[ScenarioInput {
        spec,
        requests: requests.clone(),
    }]);
    let node_steps = &node_results[0];

    assert_eq!(rust_steps.len(), node_steps.len());
    for (idx, ((rust_reply, rust_snap), node_out)) in
        rust_steps.into_iter().zip(node_steps.iter()).enumerate()
    {
        assert_eq!(
            rust_reply, node_out.reply,
            "edge step={idx}: reply mismatch for {}",
            requests[idx]
        );
        assert_eq!(
            rust_snap, node_out.snapshot,
            "edge step={idx}: snapshot mismatch for {}",
            requests[idx]
        );
    }
}
