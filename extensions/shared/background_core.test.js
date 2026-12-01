"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const coreSource = fs.readFileSync(path.join(__dirname, "background_core.js"), "utf8");

function mulberry32(seed) {
  let state = seed >>> 0;
  return {
    next() {
      state = (state + 0x6d2b79f5) >>> 0;
      let t = Math.imul(state ^ (state >>> 15), 1 | state);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    },
    int(min, max) {
      return min + Math.floor(this.next() * (max - min + 1));
    },
    chance(probability) {
      return this.next() < probability;
    },
    pick(items) {
      return items[this.int(0, items.length - 1)];
    },
  };
}

function flush() {
  return new Promise((resolve) => setImmediate(resolve));
}

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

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
    count() {
      return listeners.length;
    },
  };
}

function makePort(portId) {
  const messages = [];
  return {
    portId,
    messages,
    onMessage: makeEvent(),
    onDisconnect: makeEvent(),
    failPostMessage: false,
    postMessage(message) {
      if (this.failPostMessage) {
        throw new Error("post failed");
      }
      messages.push(clone(message));
    },
  };
}

function makeClock(initialMs = 1700000000000) {
  let nowMs = initialMs;
  let nextId = 1;
  const pending = new Map();

  return {
    now() {
      return nowMs;
    },
    tick(deltaMs = 10) {
      nowMs += deltaMs;
      return nowMs;
    },
    setTimeout(callback, delay) {
      const id = nextId;
      nextId += 1;
      pending.set(id, { callback, delay });
      return id;
    },
    clearTimeout(id) {
      pending.delete(id);
    },
    pendingCount() {
      return pending.size;
    },
    pendingDelays() {
      return Array.from(pending.values(), (timer) => timer.delay);
    },
    fireNext() {
      const first = pending.keys().next().value;
      assert.notEqual(first, undefined, "expected a pending timer");
      const timer = pending.get(first);
      pending.delete(first);
      nowMs += timer.delay;
      timer.callback();
    },
  };
}

function buildInitialSpec(rng) {
  const normalWindowCount = rng.int(1, 3);
  const windows = [];
  let nextTabId = 100;
  const focusedIdx = rng.int(0, normalWindowCount - 1);

  for (let w = 0; w < normalWindowCount; w += 1) {
    const windowId = (w + 1) * 10;
    const tabCount = rng.int(0, 4);
    const activeIdx = tabCount > 0 ? rng.int(0, tabCount - 1) : -1;
    const tabs = [];
    for (let t = 0; t < tabCount; t += 1) {
      const id = nextTabId;
      nextTabId += 1;
      tabs.push({
        id,
        title: rng.chance(0.15) ? "" : `Tab ${id}`,
        url: rng.chance(0.15) ? "" : `https://example.test/${id}`,
        active: t === activeIdx,
        windowId,
        index: t,
        pinned: rng.chance(0.25),
        unmovable: rng.chance(0.12),
      });
    }
    windows.push({
      id: windowId,
      focused: w === focusedIdx,
      type: "normal",
      state: rng.pick(["normal", "maximized", "minimized"]),
      incognito: rng.chance(0.2),
      tabs,
    });
  }

  if (rng.chance(0.5)) {
    const popupId = 99;
    const popupTabId = nextTabId;
    nextTabId += 1;
    windows.push({
      id: popupId,
      focused: false,
      type: "popup",
      state: "normal",
      incognito: false,
      tabs: [
        {
          id: popupTabId,
          title: `Popup ${popupTabId}`,
          url: `https://popup.test/${popupTabId}`,
          active: true,
          windowId: popupId,
          index: 0,
          pinned: false,
          unmovable: false,
        },
      ],
    });
  }

  return { windows, nextTabId };
}

function createBrowserWorld(spec) {
  const windows = clone(spec.windows);
  let nextTabId = spec.nextTabId;
  const moveLog = [];

  function reindex(win) {
    win.tabs.forEach((tab, idx) => {
      tab.index = idx;
      tab.windowId = win.id;
    });
  }

  function findTabLocation(tabId) {
    for (const win of windows) {
      const idx = win.tabs.findIndex((tab) => tab.id === tabId);
      if (idx !== -1) {
        return { win, idx, tab: win.tabs[idx] };
      }
    }
    return null;
  }

  function findWindow(windowId) {
    return windows.find((win) => win.id === windowId) || null;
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
      tabs: win.tabs.map((tab) => ({
        id: tab.id,
        title: tab.title,
        url: tab.url,
        active: tab.active,
        windowId: tab.windowId,
        index: tab.index,
        pinned: tab.pinned,
      })),
    }));
  }

  function totalTabs() {
    return windows.reduce((sum, win) => sum + win.tabs.length, 0);
  }

  const tabsApi = {
    async query() {
      const all = [];
      for (const win of windows) {
        for (const tab of win.tabs) {
          all.push(publicTab(tab));
        }
      }
      return all;
    },
    async get(tabId) {
      const loc = findTabLocation(tabId);
      if (!loc) {
        throw new Error(`No tab with id: ${tabId}.`);
      }
      return publicTab(loc.tab);
    },
    async update(tabId, props) {
      const loc = findTabLocation(tabId);
      if (!loc) {
        throw new Error(`No tab with id: ${tabId}.`);
      }
      if (props && props.active === true) {
        for (const tab of loc.win.tabs) {
          tab.active = tab.id === tabId;
        }
      }
      return publicTab(loc.tab);
    },
    async remove(tabId) {
      const loc = findTabLocation(tabId);
      if (!loc) {
        throw new Error(`No tab with id: ${tabId}.`);
      }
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
        if (!target) {
          throw new Error(`No window with id: ${props.windowId}.`);
        }
      } else {
        target =
          windows.find((win) => win.type === "normal" && win.focused) ||
          windows.find((win) => win.type === "normal");
        if (!target) {
          throw new Error("No normal window available.");
        }
      }

      if (props.index !== undefined && props.index < 0) {
        throw new Error("Invalid index.");
      }

      const id = nextTabId;
      nextTabId += 1;
      for (const existing of target.tabs) {
        existing.active = false;
      }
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
      moveLog.push({ id: tabId, windowId: moveInfo.windowId, index: moveInfo.index });
      const loc = findTabLocation(tabId);
      if (!loc) {
        throw new Error(`No tab with id: ${tabId}.`);
      }
      const dest = findWindow(moveInfo.windowId);
      if (!dest) {
        throw new Error(`No window with id: ${moveInfo.windowId}.`);
      }
      if (moveInfo.index < -1) {
        throw new Error("Invalid index.");
      }
      if (loc.tab.unmovable) {
        throw new Error(`Cannot move tab: ${tabId}.`);
      }

      const [moved] = loc.win.tabs.splice(loc.idx, 1);
      if (loc.win.id !== dest.id) {
        if (moved.active) {
          if (loc.win.tabs.length > 0) {
            const replacement = Math.min(loc.idx, loc.win.tabs.length - 1);
            loc.win.tabs[replacement].active = true;
          }
          moved.active = dest.tabs.length === 0;
        }
      }
      const destIndex =
        moveInfo.index === -1 || moveInfo.index >= dest.tabs.length
          ? dest.tabs.length
          : moveInfo.index;
      dest.tabs.splice(destIndex, 0, moved);
      reindex(loc.win);
      if (dest.id !== loc.win.id) {
        reindex(dest);
      }
      return publicTab(moved);
    },
  };

  const windowsApi = {
    async getAll(queryInfo) {
      const types = queryInfo && queryInfo.windowTypes;
      const populate = Boolean(queryInfo && queryInfo.populate);
      return windows
        .filter((win) => !types || types.includes(win.type))
        .map((win) => ({
          id: win.id,
          focused: win.focused,
          type: win.type,
          state: win.state,
          incognito: win.incognito,
          tabs: populate ? win.tabs.map(publicTab) : undefined,
        }));
    },
    async update(windowId, props) {
      const target = findWindow(windowId);
      if (!target) {
        throw new Error(`No window with id: ${windowId}.`);
      }
      if (props && props.focused === true) {
        for (const win of windows) {
          win.focused = win.id === windowId;
        }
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

  return {
    tabsApi,
    windowsApi,
    moveLog,
    snapshot,
    totalTabs,
    allTabIds() {
      return windows.flatMap((win) => win.tabs.map((tab) => tab.id));
    },
    allWindowIds() {
      return windows.map((win) => win.id);
    },
  };
}

function createOracle(spec) {
  const windowOrder = [];
  const windowMap = new Map();
  const tabMap = new Map();
  let nextTabId = spec.nextTabId;

  for (const rawWin of clone(spec.windows)) {
    windowOrder.push(rawWin.id);
    const tabIds = [];
    for (const rawTab of rawWin.tabs) {
      tabIds.push(rawTab.id);
      tabMap.set(rawTab.id, {
        id: rawTab.id,
        title: rawTab.title,
        url: rawTab.url,
        active: rawTab.active,
        windowId: rawWin.id,
        index: rawTab.index,
        pinned: rawTab.pinned,
        unmovable: rawTab.unmovable,
      });
    }
    windowMap.set(rawWin.id, {
      id: rawWin.id,
      focused: rawWin.focused,
      type: rawWin.type,
      state: rawWin.state,
      incognito: rawWin.incognito,
      tabIds,
    });
  }

  function syncWindowIndices(win) {
    win.tabIds.forEach((tabId, idx) => {
      const tab = tabMap.get(tabId);
      tab.windowId = win.id;
      tab.index = idx;
    });
  }

  function summarizeTab(tab) {
    return {
      id: tab.id,
      title: tab.title || "",
      url: tab.url || "",
      active: tab.active,
      window_id: tab.windowId,
      index: tab.index,
      pinned: tab.pinned || false,
    };
  }

  function snapshot() {
    return windowOrder.map((winId) => {
      const win = windowMap.get(winId);
      return {
        id: win.id,
        focused: win.focused,
        type: win.type,
        state: win.state,
        incognito: win.incognito,
        tabs: win.tabIds.map((tabId) => {
          const tab = tabMap.get(tabId);
          return {
            id: tab.id,
            title: tab.title,
            url: tab.url,
            active: tab.active,
            windowId: tab.windowId,
            index: tab.index,
            pinned: tab.pinned,
          };
        }),
      };
    });
  }

  function handleMessage(msg, nowMs) {
    const id = msg.id;
    const method = msg.method;
    const params = msg.params || {};

    if (!method) {
      if (msg.type === "ping") {
        return { id, result: { pong: true, timestamp: nowMs } };
      }
      return null;
    }

    switch (method) {
      case "list_tabs": {
        const result = [];
        for (const winId of windowOrder) {
          const win = windowMap.get(winId);
          for (const tabId of win.tabIds) {
            result.push(summarizeTab(tabMap.get(tabId)));
          }
        }
        return { id, result };
      }

      case "list_windows": {
        const result = [];
        for (const winId of windowOrder) {
          const win = windowMap.get(winId);
          if (win.type !== "normal") continue;
          const tabs = win.tabIds.map((tabId) => tabMap.get(tabId));
          const activeTab = tabs.find((tab) => tab.active);
          result.push({
            id: win.id,
            focused: win.focused || false,
            type: win.type || "",
            state: win.state || "",
            incognito: win.incognito || false,
            tab_count: tabs.length,
            active_tab_id: activeTab ? activeTab.id : null,
            active_tab_title: activeTab?.title || "",
            active_tab_url: activeTab?.url || "",
          });
        }
        return { id, result };
      }

      case "close_tabs": {
        const ids = params.tab_ids;
        if (!Array.isArray(ids) || ids.length === 0) {
          return { id, error: "tab_ids must be a non-empty array" };
        }
        for (const tabId of ids) {
          if (!Number.isInteger(tabId)) {
            return { id, error: "tab_ids entries must be an integer" };
          }
        }
        let closed = 0;
        const failed = [];
        for (const tabId of ids) {
          const tab = tabMap.get(tabId);
          if (!tab) {
            failed.push({ id: tabId, error: `No tab with id: ${tabId}.` });
            continue;
          }
          const win = windowMap.get(tab.windowId);
          const pos = win.tabIds.indexOf(tabId);
          win.tabIds.splice(pos, 1);
          tabMap.delete(tabId);
          if (tab.active && win.tabIds.length > 0) {
            const nextPos = Math.min(pos, win.tabIds.length - 1);
            tabMap.get(win.tabIds[nextPos]).active = true;
          }
          syncWindowIndices(win);
          closed += 1;
        }
        return { id, result: { ok: true, closed, failed } };
      }

      case "activate_tab": {
        const tabId = params.tab_id;
        if (typeof tabId !== "number") {
          return { id, error: "tab_id must be a number" };
        }
        if (!Number.isInteger(tabId)) {
          return { id, error: "tab_id must be an integer" };
        }
        const tab = tabMap.get(tabId);
        if (!tab) {
          return { id, error: `No tab with id: ${tabId}.` };
        }
        const win = windowMap.get(tab.windowId);
        for (const siblingId of win.tabIds) {
          tabMap.get(siblingId).active = siblingId === tabId;
        }
        for (const otherId of windowOrder) {
          windowMap.get(otherId).focused = otherId === win.id;
        }
        return { id, result: { ok: true } };
      }

      case "open_tab": {
        const url = params.url;
        if (typeof url !== "string" || url.length === 0) {
          return { id, error: "url must be a non-empty string" };
        }
        if (params.window_id !== undefined && !Number.isInteger(params.window_id)) {
          return { id, error: "window_id must be an integer" };
        }
        if (params.index !== undefined && !Number.isInteger(params.index)) {
          return { id, error: "index must be an integer" };
        }

        let targetWin;
        if (params.window_id !== undefined) {
          targetWin = windowMap.get(params.window_id);
          if (!targetWin) {
            return { id, error: `No window with id: ${params.window_id}.` };
          }
        } else {
          for (const winId of windowOrder) {
            const candidate = windowMap.get(winId);
            if (candidate.type === "normal" && candidate.focused) {
              targetWin = candidate;
              break;
            }
          }
          if (!targetWin) {
            for (const winId of windowOrder) {
              const candidate = windowMap.get(winId);
              if (candidate.type === "normal") {
                targetWin = candidate;
                break;
              }
            }
          }
          if (!targetWin) {
            return { id, error: "No normal window available." };
          }
        }

        if (params.index !== undefined && params.index < 0) {
          return { id, error: "Invalid index." };
        }

        const newId = nextTabId;
        nextTabId += 1;
        for (const existingId of targetWin.tabIds) {
          tabMap.get(existingId).active = false;
        }
        const insertAt =
          params.index === undefined
            ? targetWin.tabIds.length
            : Math.min(params.index, targetWin.tabIds.length);
        const created = {
          id: newId,
          title: `Created ${newId}`,
          url,
          active: true,
          windowId: targetWin.id,
          index: insertAt,
          pinned: false,
          unmovable: false,
        };
        tabMap.set(newId, created);
        targetWin.tabIds.splice(insertAt, 0, newId);
        syncWindowIndices(targetWin);
        return { id, result: summarizeTab(created) };
      }

      case "move_tabs": {
        const ids = params.tab_ids;
        if (!Array.isArray(ids) || ids.length === 0) {
          return { id, error: "tab_ids must be a non-empty array" };
        }
        for (const tabId of ids) {
          if (!Number.isInteger(tabId)) {
            return { id, error: "tab_ids entries must be an integer" };
          }
        }
        if (!Number.isInteger(params.window_id)) {
          return { id, error: "window_id must be an integer" };
        }
        const index = params.index ?? -1;
        if (!Number.isInteger(index)) {
          return { id, error: "index must be an integer" };
        }

        const movedTabs = [];
        const failed = [];
        let nextIndex = index;
        for (const tabId of ids) {
          const tab = tabMap.get(tabId);
          if (!tab) {
            failed.push({ id: tabId, error: `No tab with id: ${tabId}.` });
            continue;
          }
          const dest = windowMap.get(params.window_id);
          if (!dest) {
            failed.push({ id: tabId, error: `No window with id: ${params.window_id}.` });
            continue;
          }
          if (nextIndex < -1) {
            failed.push({ id: tabId, error: "Invalid index." });
            continue;
          }
          if (tab.unmovable) {
            failed.push({ id: tabId, error: `Cannot move tab: ${tabId}.` });
            continue;
          }

          const src = windowMap.get(tab.windowId);
          const srcPos = src.tabIds.indexOf(tabId);
          src.tabIds.splice(srcPos, 1);
          if (src.id !== dest.id) {
            if (tab.active) {
              if (src.tabIds.length > 0) {
                const nextPos = Math.min(srcPos, src.tabIds.length - 1);
                tabMap.get(src.tabIds[nextPos]).active = true;
              }
              tab.active = dest.tabIds.length === 0;
            }
          }
          const destPos =
            nextIndex === -1 || nextIndex >= dest.tabIds.length
              ? dest.tabIds.length
              : nextIndex;
          dest.tabIds.splice(destPos, 0, tabId);
          syncWindowIndices(src);
          if (dest.id !== src.id) {
            syncWindowIndices(dest);
          }
          movedTabs.push(summarizeTab(tab));
          if (nextIndex !== -1) {
            nextIndex += 1;
          }
        }
        return {
          id,
          result: {
            ok: true,
            moved: movedTabs.length,
            failed,
            tabs: movedTabs,
          },
        };
      }

      default:
        return { id, error: `unknown method: ${method}` };
    }
  }

  return {
    handleMessage,
    snapshot,
    totalTabs() {
      return tabMap.size;
    },
  };
}

function loadCore(overrides = {}) {
  const ports = [];
  const alarmListeners = [];
  const alarmsCreated = [];
  const clock = makeClock();
  const runtimeState = {
    failConnectRemaining: overrides.failConnectRemaining || 0,
  };
  let nextPortId = 1;

  const baseApi = {
    runtime: {
      lastError: null,
      connectNative() {
        if (runtimeState.failConnectRemaining > 0) {
          runtimeState.failConnectRemaining -= 1;
          throw new Error("native host unavailable");
        }
        const port = makePort(nextPortId);
        nextPortId += 1;
        ports.push(port);
        return port;
      },
      onInstalled: makeEvent(),
      onStartup: makeEvent(),
    },
    alarms: {
      create(name, options) {
        alarmsCreated.push({ name, options: clone(options) });
      },
      onAlarm: {
        addListener(listener) {
          alarmListeners.push(listener);
        },
      },
    },
    tabs: {
      async query() {
        return [];
      },
    },
    windows: {
      async getAll() {
        return [];
      },
    },
  };

  const api = { ...baseApi, ...overrides.api };
  if (overrides.omitTabs) {
    delete api.tabs;
  }

  const context = {
    console: { log() {}, warn() {}, error() {} },
    Date: { now: () => clock.now() },
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    globalThis: {},
  };
  context.globalThis = context;
  vm.createContext(context);
  vm.runInContext(coreSource, context, { filename: "background_core.js" });

  return {
    api,
    clock,
    ports,
    alarmsCreated,
    alarmListeners,
    runtimeState,
    createRustabBackground: context.createRustabBackground,
  };
}

function state(background) {
  return clone(background.state());
}

function generateRpcMessage(rng, reqId, world) {
  const existingTabs = world.allTabIds();
  const existingWindows = world.allWindowIds();
  const staleId = 9000 + rng.int(0, 99);
  const missingWindowId = 800 + rng.int(0, 99);

  function pickTabCandidate() {
    if (existingTabs.length > 0 && rng.chance(0.7)) {
      return rng.pick(existingTabs);
    }
    return staleId;
  }

  function pickWindowCandidate() {
    if (existingWindows.length > 0 && rng.chance(0.8)) {
      return rng.pick(existingWindows);
    }
    return missingWindowId;
  }

  const kind = rng.pick([
    "list_tabs",
    "list_windows",
    "open_tab",
    "activate_tab",
    "close_tabs",
    "move_tabs",
    "ping",
    "malformed",
  ]);

  switch (kind) {
    case "list_tabs":
      return { id: reqId, method: "list_tabs", params: {} };

    case "list_windows":
      return { id: reqId, method: "list_windows", params: {} };

    case "ping":
      return { id: reqId, type: "ping" };

    case "open_tab": {
      const params = { url: `https://opened.test/${reqId}` };
      if (rng.chance(0.6)) {
        params.window_id = pickWindowCandidate();
      }
      if (rng.chance(0.5)) {
        params.index = rng.pick([0, 1, 2, 10, -1]);
      }
      return { id: reqId, method: "open_tab", params };
    }

    case "activate_tab":
      return {
        id: reqId,
        method: "activate_tab",
        params: { tab_id: pickTabCandidate() },
      };

    case "close_tabs": {
      const count = rng.int(1, 4);
      const tabIds = [];
      for (let i = 0; i < count; i += 1) {
        tabIds.push(pickTabCandidate());
      }
      return { id: reqId, method: "close_tabs", params: { tab_ids: tabIds } };
    }

    case "move_tabs": {
      const count = rng.int(1, 4);
      const tabIds = [];
      for (let i = 0; i < count; i += 1) {
        tabIds.push(pickTabCandidate());
      }
      const params = {
        tab_ids: tabIds,
        window_id: pickWindowCandidate(),
      };
      if (rng.chance(0.75)) {
        params.index = rng.pick([-2, -1, 0, 1, 2, 8]);
      }
      return { id: reqId, method: "move_tabs", params };
    }

    case "malformed":
      return rng.pick([
        { id: reqId, type: "noop" },
        { id: reqId, method: "list_tabs" },
        { id: reqId, method: "close_tabs" },
        { id: reqId, method: "unknown_rpc", params: {} },
        { id: reqId, method: "close_tabs", params: { tab_ids: [] } },
        { id: reqId, method: "close_tabs", params: { tab_ids: "not-array" } },
        { id: reqId, method: "close_tabs", params: { tab_ids: [1.5] } },
        { id: reqId, method: "move_tabs", params: { tab_ids: [], window_id: 10 } },
        { id: reqId, method: "move_tabs", params: { tab_ids: ["x"], window_id: 10 } },
        { id: reqId, method: "move_tabs", params: { tab_ids: [100], window_id: "bad" } },
        { id: reqId, method: "move_tabs", params: { tab_ids: [100], window_id: 10, index: 1.25 } },
        { id: reqId, method: "activate_tab", params: { tab_id: "100" } },
        { id: reqId, method: "activate_tab", params: { tab_id: 2.5 } },
        { id: reqId, method: "open_tab", params: { url: "" } },
        { id: reqId, method: "open_tab", params: { url: 42 } },
        { id: reqId, method: "open_tab", params: { url: "https://ok.test", window_id: "10" } },
        { id: reqId, method: "open_tab", params: { url: "https://ok.test", index: "0" } },
      ]);
  }
}

async function runSeededTrace(seed) {
  const rng = mulberry32(seed);
  const spec = buildInitialSpec(rng);
  const world = createBrowserWorld(spec);
  const oracle = createOracle(spec);
  const keepalive = seed % 2 === 0;
  const reconnectDelayMs = 500 + (seed % 7) * 250;

  const core = loadCore({
    api: { tabs: world.tabsApi, windows: world.windowsApi },
  });
  const background = core.createRustabBackground({
    api: core.api,
    keepalive,
    reconnectDelayMs,
  });

  let activePort = core.ports[0];
  let expectedConnected = true;
  let expectedReconnectPending = false;
  let reqId = 1;

  function assertConnectionInvariants(stepLabel) {
    assert.deepEqual(
      state(background),
      { connected: expectedConnected, reconnectPending: expectedReconnectPending },
      `seed ${seed} ${stepLabel}: connection state mismatch`,
    );
    assert.equal(
      core.clock.pendingCount(),
      expectedReconnectPending ? 1 : 0,
      `seed ${seed} ${stepLabel}: reconnect timer count mismatch`,
    );
    if (expectedReconnectPending) {
      assert.deepEqual(core.clock.pendingDelays(), [reconnectDelayMs]);
    }
    if (expectedConnected) {
      assert.equal(
        expectedReconnectPending,
        false,
        `seed ${seed} ${stepLabel}: connected port must not leave reconnect pending`,
      );
    }
  }

  assertConnectionInvariants("init");

  for (let step = 0; step < 36; step += 1) {
    core.clock.tick(rng.int(1, 50));

    if (!expectedConnected) {
      const action = rng.pick(["timer", "alarm", "other_alarm", "stale_disconnect"]);
      if (action === "timer") {
        const failConnect = rng.chance(0.25);
        if (failConnect) {
          core.runtimeState.failConnectRemaining = 1;
        }
        core.clock.fireNext();
        if (failConnect) {
          expectedConnected = false;
          expectedReconnectPending = true;
        } else {
          activePort = core.ports[core.ports.length - 1];
          expectedConnected = true;
          expectedReconnectPending = false;
        }
      } else if (action === "alarm" && keepalive) {
        const failConnect = rng.chance(0.2);
        if (failConnect) {
          core.runtimeState.failConnectRemaining = 1;
        }
        core.alarmListeners[0]({ name: "rustab-keepalive" });
        if (failConnect) {
          expectedConnected = false;
          expectedReconnectPending = true;
        } else {
          activePort = core.ports[core.ports.length - 1];
          expectedConnected = true;
          expectedReconnectPending = false;
        }
      } else if (action === "other_alarm" && keepalive) {
        core.alarmListeners[0]({ name: "unrelated-alarm" });
      } else if (core.ports.length > 0) {
        rng.pick(core.ports).onDisconnect.emit();
      }
      assertConnectionInvariants(`step ${step} offline(${action})`);
      continue;
    }

    const roll = rng.next();
    if (roll < 0.08) {
      activePort.onDisconnect.emit();
      activePort.onDisconnect.emit();
      expectedConnected = false;
      expectedReconnectPending = true;
      assertConnectionInvariants(`step ${step} disconnect`);
      continue;
    }

    if (roll < 0.14 && core.ports.length > 1) {
      const stalePort = core.ports[rng.int(0, core.ports.length - 2)];
      stalePort.onDisconnect.emit();
      assertConnectionInvariants(`step ${step} stale_disconnect`);
      continue;
    }

    if (roll < 0.18 && keepalive) {
      const portCountBefore = core.ports.length;
      core.alarmListeners[0]({ name: "rustab-keepalive" });
      assert.equal(core.ports.length, portCountBefore);
      assertConnectionInvariants(`step ${step} keepalive_noop`);
      continue;
    }

    const msg = generateRpcMessage(rng, reqId, world);
    reqId += 1;

    const injectSendFailure = rng.chance(0.06);
    if (injectSendFailure) {
      activePort.failPostMessage = true;
    }

    const sentBefore = activePort.messages.length;
    const totalTabsBefore = world.totalTabs();
    const expectedReply = oracle.handleMessage(msg, core.clock.now());

    activePort.onMessage.emit(clone(msg));
    await flush();

    if (expectedReply === null) {
      assert.equal(
        activePort.messages.length,
        sentBefore,
        `seed ${seed} step ${step}: expected no reply`,
      );
      activePort.failPostMessage = false;
    } else if (injectSendFailure) {
      assert.equal(
        activePort.messages.length,
        sentBefore,
        `seed ${seed} step ${step}: failed postMessage must not enqueue reply`,
      );
      expectedConnected = false;
      expectedReconnectPending = true;
    } else {
      assert.equal(
        activePort.messages.length,
        sentBefore + 1,
        `seed ${seed} step ${step}: expected exactly one reply`,
      );
      const actualReply = activePort.messages[activePort.messages.length - 1];
      assert.deepEqual(
        actualReply,
        expectedReply,
        `seed ${seed} step ${step} (${msg.method || msg.type}): reply mismatch`,
      );

      if (msg.method === "move_tabs" && actualReply.result) {
        assert.equal(
          actualReply.result.moved + actualReply.result.failed.length,
          msg.params.tab_ids.length,
          `seed ${seed} step ${step}: move_tabs conservation violated`,
        );
        assert.equal(
          actualReply.result.tabs.length,
          actualReply.result.moved,
          `seed ${seed} step ${step}: move_tabs tabs length mismatch`,
        );
        assert.equal(
          world.totalTabs(),
          totalTabsBefore,
          `seed ${seed} step ${step}: move_tabs changed total tab count`,
        );
      }

      if (msg.method === "close_tabs" && actualReply.result) {
        assert.equal(
          actualReply.result.closed + actualReply.result.failed.length,
          msg.params.tab_ids.length,
          `seed ${seed} step ${step}: close_tabs conservation violated`,
        );
        assert.equal(
          world.totalTabs(),
          totalTabsBefore - actualReply.result.closed,
          `seed ${seed} step ${step}: close_tabs tab count conservation violated`,
        );
      }
    }

    assert.deepEqual(
      world.snapshot(),
      oracle.snapshot(),
      `seed ${seed} step ${step} (${msg.method || msg.type}): browser state diverged from oracle`,
    );
    assertConnectionInvariants(`step ${step} rpc(${msg.method || msg.type})`);
  }
}

test("missing API throws a clear error", () => {
  const { createRustabBackground } = loadCore();
  assert.throws(
    () => createRustabBackground({}),
    /rustab: browser extension API is unavailable/,
  );
});

test("missing tabs API returns RPC errors without dropping the native port", async () => {
  const core = loadCore({ omitTabs: true });
  const background = core.createRustabBackground({ api: core.api });
  const port = core.ports[0];

  port.onMessage.emit({ id: 1, method: "list_tabs", params: {} });
  port.onMessage.emit({ id: 2, method: "close_tabs", params: { tab_ids: [1] } });
  port.onMessage.emit({ id: 3, method: "move_tabs", params: { tab_ids: [1], window_id: 10 } });
  port.onMessage.emit({ id: 4, method: "activate_tab", params: { tab_id: 1 } });
  port.onMessage.emit({ id: 5, method: "open_tab", params: { url: "https://example.test" } });
  port.onMessage.emit({ id: 6, method: "list_windows", params: {} });
  port.onMessage.emit({ id: 7, type: "ping" });

  await flush();

  assert.deepEqual(state(background), { connected: true, reconnectPending: false });
  assert.equal(port.messages.length, 7);

  const byId = new Map(port.messages.map((entry) => [entry.id, entry]));
  for (const id of [1, 4, 5]) {
    assert.equal(typeof byId.get(id).error, "string");
    assert.ok(byId.get(id).error.length > 0);
  }
  assert.equal(byId.get(2).result.closed, 0);
  assert.equal(byId.get(2).result.failed.length, 1);
  assert.equal(typeof byId.get(2).result.failed[0].error, "string");
  assert.equal(byId.get(3).result.moved, 0);
  assert.equal(byId.get(3).result.failed.length, 1);
  assert.equal(typeof byId.get(3).result.failed[0].error, "string");
  assert.deepEqual(byId.get(6), { id: 6, result: [] });
  assert.deepEqual(byId.get(7), {
    id: 7,
    result: { pong: true, timestamp: core.clock.now() },
  });
});

test("batch move index advancement and stale-id conservation match oracle", async () => {
  const spec = {
    nextTabId: 20,
    windows: [
      {
        id: 10,
        focused: true,
        type: "normal",
        state: "normal",
        incognito: false,
        tabs: [
          { id: 11, title: "a", url: "https://a.test", active: true, windowId: 10, index: 0, pinned: false, unmovable: false },
          { id: 12, title: "b", url: "https://b.test", active: false, windowId: 10, index: 1, pinned: false, unmovable: false },
          { id: 13, title: "c", url: "https://c.test", active: false, windowId: 10, index: 2, pinned: false, unmovable: false },
        ],
      },
      {
        id: 20,
        focused: false,
        type: "normal",
        state: "normal",
        incognito: false,
        tabs: [],
      },
    ],
  };

  const world = createBrowserWorld(spec);
  const oracle = createOracle(spec);
  const core = loadCore({ api: { tabs: world.tabsApi, windows: world.windowsApi } });
  core.createRustabBackground({ api: core.api });
  const port = core.ports[0];

  const moveExplicit = { id: 1, method: "move_tabs", params: { tab_ids: [11, 4242, 13], window_id: 20, index: 0 } };
  const expectedMoveExplicit = oracle.handleMessage(moveExplicit, core.clock.now());
  port.onMessage.emit(clone(moveExplicit));
  await flush();

  assert.deepEqual(world.moveLog, [
    { id: 11, windowId: 20, index: 0 },
    { id: 4242, windowId: 20, index: 1 },
    { id: 13, windowId: 20, index: 1 },
  ]);
  assert.deepEqual(port.messages[0], expectedMoveExplicit);
  assert.equal(port.messages[0].result.moved + port.messages[0].result.failed.length, 3);
  assert.deepEqual(world.snapshot(), oracle.snapshot());

  world.moveLog.length = 0;
  const moveAppend = { id: 2, method: "move_tabs", params: { tab_ids: [11, 13], window_id: 10 } };
  const expectedMoveAppend = oracle.handleMessage(moveAppend, core.clock.now());
  port.onMessage.emit(clone(moveAppend));
  await flush();

  assert.deepEqual(world.moveLog, [
    { id: 11, windowId: 10, index: -1 },
    { id: 13, windowId: 10, index: -1 },
  ]);
  assert.deepEqual(port.messages[1], expectedMoveAppend);
  assert.deepEqual(world.snapshot(), oracle.snapshot());

  const closeDup = { id: 3, method: "close_tabs", params: { tab_ids: [12, 12, 4242] } };
  const expectedCloseDup = oracle.handleMessage(closeDup, core.clock.now());
  port.onMessage.emit(clone(closeDup));
  await flush();

  assert.deepEqual(port.messages[2], expectedCloseDup);
  assert.equal(port.messages[2].result.closed, 1);
  assert.equal(port.messages[2].result.failed.length, 2);
  assert.equal(port.messages[2].result.closed + port.messages[2].result.failed.length, 3);
  assert.deepEqual(world.snapshot(), oracle.snapshot());
});

test("reconnect coalescing, keepalive alarm preemption, and stale-port isolation", () => {
  const core = loadCore();
  const background = core.createRustabBackground({
    api: core.api,
    keepalive: true,
    reconnectDelayMs: 1235,
  });

  assert.deepEqual(core.alarmsCreated, [
    { name: "rustab-keepalive", options: { periodInMinutes: 0.4 } },
  ]);
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });

  const firstPort = core.ports[0];
  firstPort.failPostMessage = true;
  firstPort.onMessage.emit({ id: 1, type: "ping" });
  firstPort.onMessage.emit({ id: 2, type: "ping" });
  firstPort.onDisconnect.emit();

  assert.deepEqual(state(background), { connected: false, reconnectPending: true });
  assert.equal(core.clock.pendingCount(), 1);
  assert.deepEqual(core.clock.pendingDelays(), [1235]);

  core.alarmListeners[0]({ name: "unrelated-alarm" });
  assert.deepEqual(state(background), { connected: false, reconnectPending: true });
  assert.equal(core.clock.pendingCount(), 1);

  core.alarmListeners[0]({ name: "rustab-keepalive" });
  const secondPort = core.ports[1];
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });
  assert.equal(core.clock.pendingCount(), 0);

  firstPort.onDisconnect.emit();
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });
  assert.equal(core.clock.pendingCount(), 0);

  secondPort.onMessage.emit({ id: 3, type: "ping" });
  assert.deepEqual(secondPort.messages, [
    { id: 3, result: { pong: true, timestamp: core.clock.now() } },
  ]);

  secondPort.onDisconnect.emit();
  secondPort.onDisconnect.emit();
  assert.equal(core.clock.pendingCount(), 1);
  core.clock.fireNext();
  assert.equal(core.ports.length, 3);
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });
});

test("explicit connection FSM forbids simultaneous port and reconnect timer across lifecycle interleavings", () => {
  const core = loadCore({ failConnectRemaining: 1 });
  const background = core.createRustabBackground({
    api: core.api,
    keepalive: true,
    reconnectDelayMs: 750,
  });

  assert.deepEqual(state(background), { connected: false, reconnectPending: true });
  assert.equal(background.connectionKind(), "reconnect_scheduled");
  assert.equal(core.clock.pendingCount(), 1);
  assert.equal(core.ports.length, 0);

  core.api.runtime.onInstalled.emit();
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });
  assert.equal(background.connectionKind(), "connected");
  assert.equal(core.clock.pendingCount(), 0);
  assert.equal(core.ports.length, 1);

  core.api.runtime.onInstalled.emit();
  core.api.runtime.onStartup.emit();
  core.alarmListeners[0]({ name: "rustab-keepalive" });
  background.connect();
  assert.equal(core.ports.length, 1);
  assert.equal(core.clock.pendingCount(), 0);
  assert.equal(background.connectionKind(), "connected");

  core.ports[0].onDisconnect.emit();
  assert.deepEqual(state(background), { connected: false, reconnectPending: true });
  assert.equal(background.connectionKind(), "reconnect_scheduled");
  assert.equal(core.clock.pendingCount(), 1);

  core.runtimeState.failConnectRemaining = 1;
  core.api.runtime.onStartup.emit();
  assert.deepEqual(state(background), { connected: false, reconnectPending: true });
  assert.equal(background.connectionKind(), "reconnect_scheduled");
  assert.equal(core.clock.pendingCount(), 1);
  assert.equal(core.ports.length, 1);

  core.api.runtime.onStartup.emit();
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });
  assert.equal(background.connectionKind(), "connected");
  assert.equal(core.clock.pendingCount(), 0);
  assert.equal(core.ports.length, 2);

  core.ports[0].onDisconnect.emit();
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });
  assert.equal(core.clock.pendingCount(), 0);

  core.ports[1].onDisconnect.emit();
  assert.equal(core.clock.pendingCount(), 1);
  core.alarmListeners[0]({ name: "rustab-keepalive" });
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });
  assert.equal(background.connectionKind(), "connected");
  assert.equal(core.clock.pendingCount(), 0);
  assert.equal(core.ports.length, 3);

  for (let seed = 1; seed <= 100; seed += 1) {
    const rng = mulberry32(seed + 10000);
    const keepalive = seed % 2 === 0;
    const fuzzCore = loadCore({ failConnectRemaining: rng.chance(0.3) ? 1 : 0 });
    const fuzzBg = fuzzCore.createRustabBackground({
      api: fuzzCore.api,
      keepalive,
      reconnectDelayMs: 500,
    });
    let activePort = fuzzCore.ports.length > 0 ? fuzzCore.ports[0] : null;
    let pingId = 1;

    function checkInvariants(stepLabel) {
      const current = state(fuzzBg);
      assert.equal(
        current.connected && current.reconnectPending,
        false,
        `seed ${seed} ${stepLabel}: port and reconnect timer must never coexist`,
      );
      assert.equal(
        current.connected !== current.reconnectPending,
        true,
        `seed ${seed} ${stepLabel}: FSM must be connected or reconnect_scheduled`,
      );
      assert.equal(
        fuzzBg.connectionKind(),
        current.connected ? "connected" : "reconnect_scheduled",
        `seed ${seed} ${stepLabel}: tagged connectionKind mismatch`,
      );
      assert.equal(
        fuzzCore.clock.pendingCount(),
        current.reconnectPending ? 1 : 0,
        `seed ${seed} ${stepLabel}: pending timer count mismatch`,
      );
    }

    checkInvariants("init");

    for (let step = 0; step < 60; step += 1) {
      fuzzCore.clock.tick(10);
      const event = rng.pick([
        "onInstalled",
        "onStartup",
        "keepalive_alarm",
        "other_alarm",
        "timer",
        "disconnect_active",
        "disconnect_stale",
        "send_fail",
        "direct_connect",
      ]);

      const shouldFail = rng.chance(0.25);
      if (
        event === "onInstalled" ||
        event === "onStartup" ||
        event === "keepalive_alarm" ||
        event === "timer" ||
        event === "direct_connect"
      ) {
        if (!state(fuzzBg).connected && shouldFail) {
          fuzzCore.runtimeState.failConnectRemaining = 1;
        }
      }

      const portsBefore = fuzzCore.ports.length;

      if (event === "onInstalled") {
        fuzzCore.api.runtime.onInstalled.emit();
      } else if (event === "onStartup") {
        fuzzCore.api.runtime.onStartup.emit();
      } else if (event === "keepalive_alarm" && keepalive) {
        fuzzCore.alarmListeners[0]({ name: "rustab-keepalive" });
      } else if (event === "other_alarm" && keepalive) {
        fuzzCore.alarmListeners[0]({ name: "unrelated-alarm" });
      } else if (event === "timer" && fuzzCore.clock.pendingCount() > 0) {
        fuzzCore.clock.fireNext();
      } else if (event === "disconnect_active" && activePort !== null) {
        activePort.onDisconnect.emit();
      } else if (event === "disconnect_stale" && fuzzCore.ports.length > 1) {
        const stale = fuzzCore.ports[rng.int(0, fuzzCore.ports.length - 2)];
        if (stale !== activePort) {
          stale.onDisconnect.emit();
        }
      } else if (event === "send_fail" && state(fuzzBg).connected && activePort !== null) {
        activePort.failPostMessage = true;
        activePort.onMessage.emit({ id: pingId, type: "ping" });
        pingId += 1;
      } else if (event === "direct_connect") {
        fuzzBg.connect();
      }

      if (fuzzCore.ports.length > portsBefore) {
        activePort = fuzzCore.ports[fuzzCore.ports.length - 1];
      } else if (!state(fuzzBg).connected) {
        activePort = null;
      }

      checkInvariants(`step ${step} (${event})`);

      if (state(fuzzBg).connected && activePort !== null) {
        const beforeCount = activePort.messages.length;
        const id = pingId;
        pingId += 1;
        activePort.onMessage.emit({ id, type: "ping" });
        assert.equal(activePort.messages.length, beforeCount + 1);
        assert.deepEqual(activePort.messages[activePort.messages.length - 1], {
          id,
          result: { pong: true, timestamp: fuzzCore.clock.now() },
        });
      }
    }
  }
});

test("port-bound safeSend drops in-flight slow responses and stale-port work after reconnect", async () => {
  const queryDeferred = createDeferred();
  const windowsDeferred = createDeferred();
  const port1CreateDeferred = createDeferred();
  const port2CreateDeferred = createDeferred();
  const createUrls = [];

  const core = loadCore({
    api: {
      tabs: {
        query() {
          return queryDeferred.promise;
        },
        create(props) {
          createUrls.push(props.url);
          if (props.url === "https://slow-port1.test") {
            return port1CreateDeferred.promise;
          }
          return port2CreateDeferred.promise;
        },
      },
      windows: {
        getAll() {
          return windowsDeferred.promise;
        },
      },
    },
  });

  const background = core.createRustabBackground({
    api: core.api,
    reconnectDelayMs: 500,
  });
  const port1 = core.ports[0];

  port1.onMessage.emit({ id: 10, method: "list_tabs", params: {} });
  port1.onMessage.emit({ id: 11, method: "list_windows", params: {} });
  port1.onMessage.emit({
    id: 12,
    method: "open_tab",
    params: { url: "https://slow-port1.test" },
  });
  port1.onMessage.emit({
    id: 13,
    method: "open_tab",
    params: { url: "https://queued-port1.test" },
  });

  assert.deepEqual(createUrls, ["https://slow-port1.test"]);

  port1.onDisconnect.emit();
  assert.deepEqual(state(background), { connected: false, reconnectPending: true });
  core.clock.fireNext();

  const port2 = core.ports[1];
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });

  port2.onMessage.emit({ id: 20, type: "ping" });
  assert.deepEqual(port2.messages, [
    { id: 20, result: { pong: true, timestamp: core.clock.now() } },
  ]);

  queryDeferred.resolve([
    {
      id: 1,
      title: "Stale Tab",
      url: "https://stale.test",
      active: true,
      windowId: 10,
      index: 0,
      pinned: false,
    },
  ]);
  windowsDeferred.reject(new Error("stale windows error"));
  port1CreateDeferred.resolve({
    id: 2,
    title: "Slow Port 1 Tab",
    url: "https://slow-port1.test",
    active: true,
    windowId: 10,
    index: 1,
    pinned: false,
  });

  await flush();
  await flush();

  assert.deepEqual(port1.messages, []);
  assert.deepEqual(port2.messages, [
    { id: 20, result: { pong: true, timestamp: core.clock.now() } },
  ]);
  assert.deepEqual(createUrls, ["https://slow-port1.test"]);
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });

  port1.onMessage.emit({
    id: 99,
    method: "open_tab",
    params: { url: "https://dead-port1.test" },
  });
  await flush();
  assert.deepEqual(createUrls, ["https://slow-port1.test"]);
  assert.equal(port2.messages.length, 1);

  port2.onMessage.emit({
    id: 21,
    method: "open_tab",
    params: { url: "https://fresh-port2.test" },
  });
  port2CreateDeferred.resolve({
    id: 3,
    title: "Fresh Port 2 Tab",
    url: "https://fresh-port2.test",
    active: true,
    windowId: 10,
    index: 2,
    pinned: false,
  });
  await flush();

  assert.deepEqual(createUrls, [
    "https://slow-port1.test",
    "https://fresh-port2.test",
  ]);
  assert.equal(port2.messages.length, 2);
  assert.deepEqual(port2.messages[1], {
    id: 21,
    result: {
      id: 3,
      title: "Fresh Port 2 Tab",
      url: "https://fresh-port2.test",
      active: true,
      window_id: 10,
      index: 2,
      pinned: false,
    },
  });
});

test("concurrent mutating commands serialize per port without interleaving while reads stay non-blocking", async () => {
  const spec = {
    nextTabId: 30,
    windows: [
      {
        id: 10,
        focused: true,
        type: "normal",
        state: "normal",
        incognito: false,
        tabs: [
          { id: 11, title: "a", url: "https://a.test", active: true, windowId: 10, index: 0, pinned: false, unmovable: false },
          { id: 12, title: "b", url: "https://b.test", active: false, windowId: 10, index: 1, pinned: false, unmovable: false },
          { id: 13, title: "c", url: "https://c.test", active: false, windowId: 10, index: 2, pinned: false, unmovable: false },
          { id: 14, title: "d", url: "https://d.test", active: false, windowId: 10, index: 3, pinned: false, unmovable: false },
        ],
      },
      {
        id: 20,
        focused: false,
        type: "normal",
        state: "normal",
        incognito: false,
        tabs: [
          { id: 21, title: "e", url: "https://e.test", active: true, windowId: 20, index: 0, pinned: false, unmovable: false },
        ],
      },
    ],
  };

  const world = createBrowserWorld(spec);
  const oracle = createOracle(spec);
  const opLog = [];
  const gates = [];

  async function gated(label, fn) {
    opLog.push(label);
    const gate = createDeferred();
    gates.push(gate);
    assert.equal(
      gates.length,
      1,
      `mutating browser API overlapped at ${label}: ${JSON.stringify(opLog)}`,
    );
    await gate.promise;
    return fn();
  }

  const gatedTabsApi = {
    query: () => world.tabsApi.query(),
    get: (tabId) => gated(`tabs.get:${tabId}`, () => world.tabsApi.get(tabId)),
    update: (tabId, props) =>
      gated(`tabs.update:${tabId}`, () => world.tabsApi.update(tabId, props)),
    remove: (tabId) =>
      gated(`remove:${tabId}`, () => world.tabsApi.remove(tabId)),
    create: (props) =>
      gated(
        `create:${props.url}@${props.windowId}:${props.index}`,
        () => world.tabsApi.create(props),
      ),
    move: (tabId, moveInfo) =>
      gated(
        `move:${tabId}@${moveInfo.windowId}:${moveInfo.index}`,
        () => world.tabsApi.move(tabId, moveInfo),
      ),
  };

  const gatedWindowsApi = {
    getAll: (queryInfo) => world.windowsApi.getAll(queryInfo),
    update: (windowId, props) =>
      gated(`windows.update:${windowId}`, () => world.windowsApi.update(windowId, props)),
  };

  const core = loadCore({
    api: { tabs: gatedTabsApi, windows: gatedWindowsApi },
  });
  core.createRustabBackground({ api: core.api });
  const port = core.ports[0];

  const req1 = {
    id: 1,
    method: "move_tabs",
    params: { tab_ids: [11, 12], window_id: 20, index: 0 },
  };
  const req2 = {
    id: 2,
    method: "close_tabs",
    params: { tab_ids: [13, 14] },
  };
  const req3 = {
    id: 3,
    method: "activate_tab",
    params: { tab_id: 12 },
  };
  const req4 = {
    id: 4,
    method: "open_tab",
    params: { url: "https://after.test", window_id: 20, index: 1 },
  };

  port.onMessage.emit(clone(req1));
  port.onMessage.emit(clone(req2));
  port.onMessage.emit(clone(req3));
  port.onMessage.emit(clone(req4));

  assert.deepEqual(opLog, ["move:11@20:0"]);

  port.onMessage.emit({ id: 100, type: "ping" });
  port.onMessage.emit({ id: 101, method: "list_tabs", params: {} });
  port.onMessage.emit({ id: 102, method: "list_windows", params: {} });
  await flush();

  assert.deepEqual(
    port.messages.map((m) => m.id),
    [100, 101, 102],
  );
  assert.deepEqual(opLog, ["move:11@20:0"]);

  while (gates.length > 0) {
    const nextGate = gates.shift();
    nextGate.resolve();
    await flush();
  }

  assert.deepEqual(opLog, [
    "move:11@20:0",
    "move:12@20:1",
    "remove:13",
    "remove:14",
    "tabs.update:12",
    "tabs.get:12",
    "windows.update:20",
    "create:https://after.test@20:1",
  ]);

  const expected1 = oracle.handleMessage(req1, core.clock.now());
  const expected2 = oracle.handleMessage(req2, core.clock.now());
  const expected3 = oracle.handleMessage(req3, core.clock.now());
  const expected4 = oracle.handleMessage(req4, core.clock.now());

  const mutationReplies = port.messages.slice(3);
  assert.deepEqual(
    mutationReplies.map((m) => m.id),
    [1, 2, 3, 4],
  );
  assert.deepEqual(mutationReplies, [expected1, expected2, expected3, expected4]);
  assert.deepEqual(world.snapshot(), oracle.snapshot());

  const req5 = {
    id: 5,
    method: "move_tabs",
    params: { tab_ids: [21, 11], window_id: 10, index: 0 },
  };
  const req6 = {
    id: 6,
    method: "activate_tab",
    params: { tab_id: 9999 },
  };
  const req7 = {
    id: 7,
    method: "move_tabs",
    params: { tab_ids: [12, 30], window_id: 10, index: 0 },
  };

  port.onMessage.emit(clone(req5));
  port.onMessage.emit(clone(req6));
  port.onMessage.emit(clone(req7));

  while (gates.length > 0) {
    const nextGate = gates.shift();
    nextGate.resolve();
    await flush();
  }

  const expected5 = oracle.handleMessage(req5, core.clock.now());
  const expected6 = oracle.handleMessage(req6, core.clock.now());
  const expected7 = oracle.handleMessage(req7, core.clock.now());

  const secondBatchReplies = port.messages.slice(7);
  assert.deepEqual(
    secondBatchReplies.map((m) => m.id),
    [5, 6, 7],
  );
  assert.deepEqual(secondBatchReplies, [expected5, expected6, expected7]);
  assert.deepEqual(world.snapshot(), oracle.snapshot());
  assert.deepEqual(
    world.snapshot()[0].tabs.map((tab) => tab.id),
    [12, 30, 21, 11],
  );
});

test("non-object and malformed messages do not crash handleMessage", async () => {
  const core = loadCore();
  const background = core.createRustabBackground({ api: core.api });
  const port = core.ports[0];

  for (const invalid of [null, undefined, 42, "ping", true, false, [], ["list_tabs"]]) {
    assert.doesNotThrow(() => port.onMessage.emit(invalid));
  }

  await flush();
  assert.deepEqual(port.messages, []);
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });

  port.onMessage.emit({ id: 1, method: "open_tab", params: null });
  port.onMessage.emit({ id: 2, method: "move_tabs", params: "bad" });
  port.onMessage.emit({ id: 3, method: "close_tabs", params: 123 });
  port.onMessage.emit({ id: 4, method: "activate_tab", params: [] });
  port.onMessage.emit({ id: 5, method: 123, params: {} });
  port.onMessage.emit({ id: 6, type: "ping" });
  port.onMessage.emit({ id: 7, method: "list_tabs", params: {} });

  await flush();

  const byId = new Map(port.messages.map((entry) => [entry.id, entry]));
  assert.deepEqual(byId.get(1), { id: 1, error: "url must be a non-empty string" });
  assert.deepEqual(byId.get(2), { id: 2, error: "tab_ids must be a non-empty array" });
  assert.deepEqual(byId.get(3), { id: 3, error: "tab_ids must be a non-empty array" });
  assert.deepEqual(byId.get(4), { id: 4, error: "tab_id must be a number" });
  assert.deepEqual(byId.get(5), { id: 5, error: "unknown method: 123" });
  assert.deepEqual(byId.get(6), {
    id: 6,
    result: { pong: true, timestamp: core.clock.now() },
  });
  assert.deepEqual(byId.get(7), { id: 7, result: [] });
  assert.deepEqual(state(background), { connected: true, reconnectPending: false });
});

test("deterministic simulation and oracle differential equivalence across 250 seeded traces", async () => {
  for (let seed = 1; seed <= 250; seed += 1) {
    await runSeededTrace(seed);
  }
});
