use crate::rng::SimRng;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::collections::BTreeSet;

const MAX_JS_SAFE_INTEGER_F64: f64 = 9_007_199_254_740_991.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimTabSpec {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub active: bool,
    #[serde(rename = "windowId")]
    pub window_id: u64,
    pub index: usize,
    pub pinned: bool,
    #[serde(default)]
    pub unmovable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimWindowSpec {
    pub id: u64,
    pub focused: bool,
    #[serde(rename = "type")]
    pub window_type: String,
    pub state: String,
    pub incognito: bool,
    pub tabs: Vec<SimTabSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimBrowserSpec {
    pub windows: Vec<SimWindowSpec>,
    #[serde(rename = "nextTabId")]
    pub next_tab_id: u64,
    #[serde(rename = "clockMs")]
    pub clock_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimTab {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub active: bool,
    pub window_id: u64,
    pub index: usize,
    pub pinned: bool,
    pub unmovable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimWindow {
    pub id: u64,
    pub focused: bool,
    pub window_type: String,
    pub state: String,
    pub incognito: bool,
    pub tabs: Vec<SimTab>,
}

#[derive(Debug, Clone)]
pub struct SimBrowserModel {
    pub windows: Vec<SimWindow>,
    pub next_tab_id: u64,
    pub clock_ms: u64,
    pub unsupported_methods: BTreeSet<String>,
}

impl SimBrowserModel {
    pub fn from_spec(spec: &SimBrowserSpec) -> Self {
        let windows = spec
            .windows
            .iter()
            .map(|win| SimWindow {
                id: win.id,
                focused: win.focused,
                window_type: win.window_type.clone(),
                state: win.state.clone(),
                incognito: win.incognito,
                tabs: win
                    .tabs
                    .iter()
                    .map(|tab| SimTab {
                        id: tab.id,
                        title: tab.title.clone(),
                        url: tab.url.clone(),
                        active: tab.active,
                        window_id: tab.window_id,
                        index: tab.index,
                        pinned: tab.pinned,
                        unmovable: tab.unmovable,
                    })
                    .collect(),
            })
            .collect();

        Self {
            windows,
            next_tab_id: spec.next_tab_id,
            clock_ms: spec.clock_ms,
            unsupported_methods: BTreeSet::new(),
        }
    }

    pub fn to_spec(&self) -> SimBrowserSpec {
        let windows = self
            .windows
            .iter()
            .map(|win| SimWindowSpec {
                id: win.id,
                focused: win.focused,
                window_type: win.window_type.clone(),
                state: win.state.clone(),
                incognito: win.incognito,
                tabs: win
                    .tabs
                    .iter()
                    .map(|tab| SimTabSpec {
                        id: tab.id,
                        title: tab.title.clone(),
                        url: tab.url.clone(),
                        active: tab.active,
                        window_id: tab.window_id,
                        index: tab.index,
                        pinned: tab.pinned,
                        unmovable: tab.unmovable,
                    })
                    .collect(),
            })
            .collect();

        SimBrowserSpec {
            windows,
            next_tab_id: self.next_tab_id,
            clock_ms: self.clock_ms,
        }
    }

    pub fn from_rng(rng: &mut SimRng) -> Self {
        let normal_count = rng.gen_range_usize(1, 3);
        let focused_idx = rng.gen_range_usize(0, normal_count - 1);
        let mut windows = Vec::with_capacity(normal_count + 1);
        let mut next_tab_id: u64 = 100;
        let states = ["normal", "maximized", "minimized"];

        for w in 0..normal_count {
            let window_id = ((w + 1) * 10) as u64;
            let tab_count = rng.gen_range_usize(0, 4);
            let active_idx = if tab_count > 0 {
                Some(rng.gen_range_usize(0, tab_count - 1))
            } else {
                None
            };
            let mut tabs = Vec::with_capacity(tab_count);
            for t in 0..tab_count {
                let id = next_tab_id;
                next_tab_id += 1;
                let title = if rng.gen_bool(15, 100) {
                    String::new()
                } else if rng.gen_bool(30, 100) {
                    format!("Tab {id} {}", rng.gen_display_text(10))
                } else {
                    format!("Tab {id}")
                };
                let url = if rng.gen_bool(15, 100) {
                    String::new()
                } else {
                    format!("https://example.test/{id}")
                };
                tabs.push(SimTab {
                    id,
                    title,
                    url,
                    active: active_idx == Some(t),
                    window_id,
                    index: t,
                    pinned: rng.gen_bool(25, 100),
                    unmovable: rng.gen_bool(12, 100),
                });
            }

            let state = (*rng.choose(&states).expect("states non-empty")).to_string();
            windows.push(SimWindow {
                id: window_id,
                focused: w == focused_idx,
                window_type: "normal".to_string(),
                state,
                incognito: rng.gen_bool(20, 100),
                tabs,
            });
        }

        if rng.gen_bool(50, 100) {
            let popup_id = 99;
            let popup_tab_id = next_tab_id;
            next_tab_id += 1;
            windows.push(SimWindow {
                id: popup_id,
                focused: false,
                window_type: "popup".to_string(),
                state: "normal".to_string(),
                incognito: false,
                tabs: vec![SimTab {
                    id: popup_tab_id,
                    title: format!("Popup {popup_tab_id}"),
                    url: format!("https://popup.test/{popup_tab_id}"),
                    active: true,
                    window_id: popup_id,
                    index: 0,
                    pinned: false,
                    unmovable: false,
                }],
            });
        }

        Self {
            windows,
            next_tab_id,
            clock_ms: 1_700_000_000_000 + rng.gen_range_u64(0, 100_000),
            unsupported_methods: BTreeSet::new(),
        }
    }

    pub fn snapshot_json(&self) -> Value {
        let windows: Vec<Value> = self
            .windows
            .iter()
            .map(|win| {
                let tabs: Vec<Value> = win
                    .tabs
                    .iter()
                    .map(|tab| {
                        let mut obj = Map::new();
                        obj.insert("id".to_string(), Value::from(tab.id));
                        obj.insert("title".to_string(), Value::from(tab.title.as_str()));
                        obj.insert("url".to_string(), Value::from(tab.url.as_str()));
                        obj.insert("active".to_string(), Value::from(tab.active));
                        obj.insert("windowId".to_string(), Value::from(tab.window_id));
                        obj.insert("index".to_string(), Value::from(tab.index as u64));
                        obj.insert("pinned".to_string(), Value::from(tab.pinned));
                        Value::Object(obj)
                    })
                    .collect();

                let mut obj = Map::new();
                obj.insert("id".to_string(), Value::from(win.id));
                obj.insert("focused".to_string(), Value::from(win.focused));
                obj.insert("type".to_string(), Value::from(win.window_type.as_str()));
                obj.insert("state".to_string(), Value::from(win.state.as_str()));
                obj.insert("incognito".to_string(), Value::from(win.incognito));
                obj.insert("tabs".to_string(), Value::Array(tabs));
                Value::Object(obj)
            })
            .collect();
        Value::Array(windows)
    }

    pub fn all_tab_ids(&self) -> Vec<u64> {
        self.windows
            .iter()
            .flat_map(|win| win.tabs.iter().map(|tab| tab.id))
            .collect()
    }

    pub fn all_window_ids(&self) -> Vec<u64> {
        self.windows.iter().map(|win| win.id).collect()
    }

    pub fn normal_window_ids(&self) -> Vec<u64> {
        self.windows
            .iter()
            .filter(|win| win.window_type == "normal")
            .map(|win| win.id)
            .collect()
    }

    pub fn total_tabs(&self) -> usize {
        self.windows.iter().map(|win| win.tabs.len()).sum()
    }

    pub fn force_close_tab(&mut self, tab_id: u64) -> bool {
        let Some((win_idx, tab_idx)) = self.find_tab(tab_id) else {
            return false;
        };
        let win = &mut self.windows[win_idx];
        let removed = win.tabs.remove(tab_idx);
        if removed.active && !win.tabs.is_empty() {
            let next_active = tab_idx.min(win.tabs.len() - 1);
            win.tabs[next_active].active = true;
        }
        reindex_window(win);
        true
    }

    pub fn force_open_tab(&mut self, window_id: u64, title: String, url: String) -> Option<u64> {
        let win_idx = self.find_window(window_id)?;
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let win = &mut self.windows[win_idx];
        for existing in &mut win.tabs {
            existing.active = false;
        }
        let index = win.tabs.len();
        win.tabs.push(SimTab {
            id,
            title,
            url,
            active: true,
            window_id: win.id,
            index,
            pinned: false,
            unmovable: false,
        });
        reindex_window(win);
        Some(id)
    }

    pub fn handle_raw_bytes(&mut self, payload: &[u8]) -> Option<Vec<u8>> {
        let value: Value = serde_json::from_slice(payload).ok()?;
        let reply = self.handle_raw_json(&value)?;
        serde_json::to_vec(&reply).ok()
    }

    pub fn handle_raw_json(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method_val = msg.get("method");
        let method_is_truthy = match method_val {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
            Some(Value::Array(_)) | Some(Value::Object(_)) => true,
        };

        if !method_is_truthy {
            if msg.get("type").and_then(Value::as_str) == Some("ping") {
                let mut res = Map::new();
                res.insert("pong".to_string(), Value::Bool(true));
                res.insert("timestamp".to_string(), Value::from(self.clock_ms));
                return Some(ok_reply(id, Value::Object(res)));
            }
            return None;
        }

        let Some(method) = method_val.and_then(Value::as_str) else {
            let rendered = method_val.map_or_else(String::new, Value::to_string);
            return Some(err_reply(id, format!("unknown method: {rendered}")));
        };

        if self.unsupported_methods.contains(method) {
            return Some(err_reply(id, format!("unknown method: {method}")));
        }

        let empty_map = Map::new();
        let params = msg
            .get("params")
            .and_then(Value::as_object)
            .unwrap_or(&empty_map);

        match method {
            "list_tabs" => {
                let mut out = Vec::new();
                for win in &self.windows {
                    for tab in &win.tabs {
                        out.push(summarize_tab(tab));
                    }
                }
                Some(ok_reply(id, Value::Array(out)))
            }
            "list_windows" => {
                let mut out = Vec::new();
                for win in &self.windows {
                    if win.window_type != "normal" {
                        continue;
                    }
                    out.push(summarize_window(win));
                }
                Some(ok_reply(id, Value::Array(out)))
            }
            "close_tabs" => Some(self.handle_close_tabs(id, params)),
            "activate_tab" => Some(self.handle_activate_tab(id, params)),
            "open_tab" => Some(self.handle_open_tab(id, params)),
            "move_tabs" => Some(self.handle_move_tabs(id, params)),
            other => Some(err_reply(id, format!("unknown method: {other}"))),
        }
    }

    fn handle_close_tabs(&mut self, id: Option<Value>, params: &Map<String, Value>) -> Value {
        let Some(ids) = params.get("tab_ids").and_then(Value::as_array) else {
            return err_reply(id, "tab_ids must be a non-empty array");
        };
        if ids.is_empty() {
            return err_reply(id, "tab_ids must be a non-empty array");
        }

        let mut parsed_ids = Vec::with_capacity(ids.len());
        for entry in ids {
            let Some(int_id) = json_as_js_integer(entry) else {
                return err_reply(id, "tab_ids entries must be an integer");
            };
            parsed_ids.push(int_id);
        }

        let mut closed: u64 = 0;
        let mut failed = Vec::new();
        for tab_id in parsed_ids {
            let loc = u64::try_from(tab_id)
                .ok()
                .and_then(|raw| self.find_tab(raw));
            let Some((win_idx, tab_idx)) = loc else {
                failed.push(batch_failure(tab_id, format!("No tab with id: {tab_id}.")));
                continue;
            };
            let win = &mut self.windows[win_idx];
            let removed = win.tabs.remove(tab_idx);
            if removed.active && !win.tabs.is_empty() {
                let next_active = tab_idx.min(win.tabs.len() - 1);
                win.tabs[next_active].active = true;
            }
            reindex_window(win);
            closed += 1;
        }

        let mut result = Map::new();
        result.insert("ok".to_string(), Value::Bool(true));
        result.insert("closed".to_string(), Value::from(closed));
        result.insert("failed".to_string(), Value::Array(failed));
        ok_reply(id, Value::Object(result))
    }

    fn handle_activate_tab(&mut self, id: Option<Value>, params: &Map<String, Value>) -> Value {
        let Some(tab_id_val) = params.get("tab_id") else {
            return err_reply(id, "tab_id must be a number");
        };
        if !tab_id_val.is_number() {
            return err_reply(id, "tab_id must be a number");
        }
        let Some(tab_id) = json_as_js_integer(tab_id_val) else {
            return err_reply(id, "tab_id must be an integer");
        };
        let loc = u64::try_from(tab_id)
            .ok()
            .and_then(|raw| self.find_tab(raw));
        let Some((win_idx, _)) = loc else {
            return err_reply(id, format!("No tab with id: {tab_id}."));
        };

        let raw_tab_id = tab_id as u64;
        let target_window_id = self.windows[win_idx].id;
        for tab in &mut self.windows[win_idx].tabs {
            tab.active = tab.id == raw_tab_id;
        }
        for win in &mut self.windows {
            win.focused = win.id == target_window_id;
        }

        let mut result = Map::new();
        result.insert("ok".to_string(), Value::Bool(true));
        ok_reply(id, Value::Object(result))
    }

    fn handle_open_tab(&mut self, id: Option<Value>, params: &Map<String, Value>) -> Value {
        let Some(url) = params.get("url").and_then(Value::as_str) else {
            return err_reply(id, "url must be a non-empty string");
        };
        if url.is_empty() {
            return err_reply(id, "url must be a non-empty string");
        }

        let target_window_id = match params.get("window_id") {
            Some(val) => match json_as_js_integer(val) {
                Some(parsed) => Some(parsed),
                None => return err_reply(id, "window_id must be an integer"),
            },
            None => None,
        };

        let requested_index = match params.get("index") {
            Some(val) => match json_as_js_integer(val) {
                Some(parsed) => Some(parsed),
                None => return err_reply(id, "index must be an integer"),
            },
            None => None,
        };

        let target_idx = if let Some(win_id) = target_window_id {
            match u64::try_from(win_id)
                .ok()
                .and_then(|raw| self.find_window(raw))
            {
                Some(idx) => idx,
                None => return err_reply(id, format!("No window with id: {win_id}.")),
            }
        } else {
            let focused = self
                .windows
                .iter()
                .position(|win| win.window_type == "normal" && win.focused);
            let first_normal = focused.or_else(|| {
                self.windows
                    .iter()
                    .position(|win| win.window_type == "normal")
            });
            match first_normal {
                Some(idx) => idx,
                None => return err_reply(id, "No normal window available."),
            }
        };

        if let Some(idx) = requested_index {
            if idx < 0 {
                return err_reply(id, "Invalid index.");
            }
        }

        let new_id = self.next_tab_id;
        self.next_tab_id += 1;
        let win = &mut self.windows[target_idx];
        for existing in &mut win.tabs {
            existing.active = false;
        }
        let insert_at = match requested_index {
            None => win.tabs.len(),
            Some(idx) => (idx as usize).min(win.tabs.len()),
        };
        let created = SimTab {
            id: new_id,
            title: format!("Created {new_id}"),
            url: url.to_string(),
            active: true,
            window_id: win.id,
            index: insert_at,
            pinned: false,
            unmovable: false,
        };
        win.tabs.insert(insert_at, created);
        reindex_window(win);
        let summary = summarize_tab(&win.tabs[insert_at]);
        ok_reply(id, summary)
    }

    fn handle_move_tabs(&mut self, id: Option<Value>, params: &Map<String, Value>) -> Value {
        let Some(ids) = params.get("tab_ids").and_then(Value::as_array) else {
            return err_reply(id, "tab_ids must be a non-empty array");
        };
        if ids.is_empty() {
            return err_reply(id, "tab_ids must be a non-empty array");
        }

        let mut parsed_ids = Vec::with_capacity(ids.len());
        for entry in ids {
            let Some(int_id) = json_as_js_integer(entry) else {
                return err_reply(id, "tab_ids entries must be an integer");
            };
            parsed_ids.push(int_id);
        }

        let Some(dest_window_id) = params.get("window_id").and_then(json_as_js_integer) else {
            return err_reply(id, "window_id must be an integer");
        };

        let initial_index = match params.get("index") {
            None | Some(Value::Null) => -1,
            Some(val) => match json_as_js_integer(val) {
                Some(parsed) => parsed,
                None => return err_reply(id, "index must be an integer"),
            },
        };

        let mut moved_tabs = Vec::new();
        let mut failed = Vec::new();
        let mut next_index = initial_index;

        for tab_id in parsed_ids {
            let loc = u64::try_from(tab_id)
                .ok()
                .and_then(|raw| self.find_tab(raw));
            let Some((src_win_idx, src_tab_idx)) = loc else {
                failed.push(batch_failure(tab_id, format!("No tab with id: {tab_id}.")));
                continue;
            };

            let dest_win_idx = match u64::try_from(dest_window_id)
                .ok()
                .and_then(|raw| self.find_window(raw))
            {
                Some(idx) => idx,
                None => {
                    failed.push(batch_failure(
                        tab_id,
                        format!("No window with id: {dest_window_id}."),
                    ));
                    continue;
                }
            };

            if next_index < -1 {
                failed.push(batch_failure(tab_id, "Invalid index.".to_string()));
                continue;
            }

            if self.windows[src_win_idx].tabs[src_tab_idx].unmovable {
                failed.push(batch_failure(tab_id, format!("Cannot move tab: {tab_id}.")));
                continue;
            }

            let mut moved = self.windows[src_win_idx].tabs.remove(src_tab_idx);
            if src_win_idx != dest_win_idx && moved.active {
                let src_win = &mut self.windows[src_win_idx];
                if !src_win.tabs.is_empty() {
                    let replacement = src_tab_idx.min(src_win.tabs.len() - 1);
                    src_win.tabs[replacement].active = true;
                }
                moved.active = self.windows[dest_win_idx].tabs.is_empty();
            }

            let dest_len = self.windows[dest_win_idx].tabs.len();
            let dest_pos = if next_index == -1 || (next_index as usize) >= dest_len {
                dest_len
            } else {
                next_index as usize
            };

            self.windows[dest_win_idx].tabs.insert(dest_pos, moved);
            reindex_window(&mut self.windows[src_win_idx]);
            if dest_win_idx != src_win_idx {
                reindex_window(&mut self.windows[dest_win_idx]);
            }

            moved_tabs.push(summarize_tab(&self.windows[dest_win_idx].tabs[dest_pos]));
            if next_index != -1 {
                next_index += 1;
            }
        }

        let mut result = Map::new();
        result.insert("ok".to_string(), Value::Bool(true));
        result.insert("moved".to_string(), Value::from(moved_tabs.len() as u64));
        result.insert("failed".to_string(), Value::Array(failed));
        result.insert("tabs".to_string(), Value::Array(moved_tabs));
        ok_reply(id, Value::Object(result))
    }

    fn find_tab(&self, tab_id: u64) -> Option<(usize, usize)> {
        for (w_idx, win) in self.windows.iter().enumerate() {
            if let Some(t_idx) = win.tabs.iter().position(|tab| tab.id == tab_id) {
                return Some((w_idx, t_idx));
            }
        }
        None
    }

    fn find_window(&self, window_id: u64) -> Option<usize> {
        self.windows.iter().position(|win| win.id == window_id)
    }
}

fn reindex_window(win: &mut SimWindow) {
    let win_id = win.id;
    for (idx, tab) in win.tabs.iter_mut().enumerate() {
        tab.index = idx;
        tab.window_id = win_id;
    }
}

fn summarize_tab(tab: &SimTab) -> Value {
    let mut obj = Map::new();
    obj.insert("id".to_string(), Value::from(tab.id));
    obj.insert("title".to_string(), Value::from(tab.title.as_str()));
    obj.insert("url".to_string(), Value::from(tab.url.as_str()));
    obj.insert("active".to_string(), Value::from(tab.active));
    obj.insert("window_id".to_string(), Value::from(tab.window_id));
    obj.insert("index".to_string(), Value::from(tab.index as u64));
    obj.insert("pinned".to_string(), Value::from(tab.pinned));
    Value::Object(obj)
}

fn summarize_window(win: &SimWindow) -> Value {
    let active_tab = win.tabs.iter().find(|tab| tab.active);
    let mut obj = Map::new();
    obj.insert("id".to_string(), Value::from(win.id));
    obj.insert("focused".to_string(), Value::from(win.focused));
    obj.insert("type".to_string(), Value::from(win.window_type.as_str()));
    obj.insert("state".to_string(), Value::from(win.state.as_str()));
    obj.insert("incognito".to_string(), Value::from(win.incognito));
    obj.insert("tab_count".to_string(), Value::from(win.tabs.len() as u64));
    obj.insert(
        "active_tab_id".to_string(),
        match active_tab {
            Some(tab) => Value::from(tab.id),
            None => Value::Null,
        },
    );
    obj.insert(
        "active_tab_title".to_string(),
        Value::from(active_tab.map_or("", |tab| tab.title.as_str())),
    );
    obj.insert(
        "active_tab_url".to_string(),
        Value::from(active_tab.map_or("", |tab| tab.url.as_str())),
    );
    Value::Object(obj)
}

fn ok_reply(id: Option<Value>, result: Value) -> Value {
    let mut obj = Map::new();
    if let Some(id_val) = id {
        obj.insert("id".to_string(), id_val);
    }
    obj.insert("result".to_string(), result);
    Value::Object(obj)
}

fn err_reply(id: Option<Value>, message: impl Into<String>) -> Value {
    let mut obj = Map::new();
    if let Some(id_val) = id {
        obj.insert("id".to_string(), id_val);
    }
    obj.insert("error".to_string(), Value::String(message.into()));
    Value::Object(obj)
}

fn batch_failure(tab_id: i64, error: String) -> Value {
    let mut obj = Map::new();
    obj.insert("id".to_string(), Value::Number(Number::from(tab_id)));
    obj.insert("error".to_string(), Value::String(error));
    Value::Object(obj)
}

fn json_as_js_integer(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    if let Some(n) = value.as_u64() {
        return i64::try_from(n).ok();
    }
    if let Some(f) = value.as_f64() {
        if f.is_finite()
            && f.fract() == 0.0
            && (-MAX_JS_SAFE_INTEGER_F64..=MAX_JS_SAFE_INTEGER_F64).contains(&f)
        {
            return Some(f as i64);
        }
    }
    None
}
