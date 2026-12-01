(function (global) {
  "use strict";

  const MUTATING_METHODS = new Set([
    "move_tabs",
    "close_tabs",
    "activate_tab",
    "open_tab",
  ]);

  function createMutationQueue() {
    let tail = null;

    function runTask(task) {
      try {
        return Promise.resolve(task());
      } catch (e) {
        return Promise.reject(e);
      }
    }

    return function enqueue(task) {
      const execution =
        tail === null ? runTask(task) : tail.then(() => runTask(task));
      const settled = execution.then(
        () => {
          if (tail === settled) {
            tail = null;
          }
        },
        () => {
          if (tail === settled) {
            tail = null;
          }
        },
      );
      tail = settled;
      return settled;
    };
  }

  function createRustabBackground(options) {
    const api = options?.api;
    if (!api) {
      throw new Error("rustab: browser extension API is unavailable");
    }

    const nativeHost = options.nativeHost || "rustab_mediator";
    const reconnectDelayMs = options.reconnectDelayMs || 2000;
    const keepalive = Boolean(options.keepalive);
    const keepaliveAlarm = {
      name: "rustab-keepalive",
      periodInMinutes: 0.4,
    };

    let connectionState = { kind: "disconnected" };

    function isPortConnected(targetPort) {
      return (
        connectionState.kind === "connected" &&
        connectionState.port === targetPort
      );
    }

    function clearReconnect() {
      if (connectionState.kind !== "reconnect_scheduled") return;

      clearTimeout(connectionState.timerId);
      connectionState = { kind: "disconnected" };
    }

    function scheduleReconnect() {
      if (connectionState.kind !== "disconnected") return;

      const timerId = setTimeout(() => {
        if (
          connectionState.kind !== "reconnect_scheduled" ||
          connectionState.timerId !== timerId
        ) {
          return;
        }
        connectionState = { kind: "disconnected" };
        connect();
      }, reconnectDelayMs);

      connectionState = { kind: "reconnect_scheduled", timerId };
    }

    function disconnectPort(targetPort) {
      if (!isPortConnected(targetPort)) return;

      connectionState = { kind: "disconnected" };
      scheduleReconnect();
    }

    function connect() {
      if (connectionState.kind === "connected") return;

      clearReconnect();

      let connectedPort;
      try {
        connectedPort = api.runtime.connectNative(nativeHost);
      } catch (e) {
        console.error("rustab: failed to connect:", e);
        scheduleReconnect();
        return;
      }

      connectionState = { kind: "connected", port: connectedPort };
      const enqueueMutation = createMutationQueue();

      console.log("rustab: connected to native host");

      connectedPort.onMessage.addListener((msg) => {
        handleMessage(connectedPort, msg, enqueueMutation);
      });

      connectedPort.onDisconnect.addListener(() => {
        const err = api.runtime.lastError?.message || "unknown reason";
        console.warn("rustab: native host disconnected:", err);
        disconnectPort(connectedPort);
      });
    }

    function handleMessage(targetPort, msg, enqueueMutation) {
      if (!isPortConnected(targetPort)) {
        return;
      }

      if (msg === null || typeof msg !== "object" || Array.isArray(msg)) {
        console.warn("rustab: ignoring invalid message");
        return;
      }

      const { id, method, params } = msg;

      if (!method) {
        if (msg.type === "ping") {
          safeSend(targetPort, {
            id,
            result: { pong: true, timestamp: Date.now() },
          });
        }
        return;
      }

      const normalizedParams =
        params !== null && typeof params === "object" && !Array.isArray(params)
          ? params
          : {};

      if (MUTATING_METHODS.has(method)) {
        enqueueMutation(() => {
          if (!isPortConnected(targetPort)) {
            return;
          }
          return executeMethod(targetPort, id, method, normalizedParams);
        });
        return;
      }

      executeMethod(targetPort, id, method, normalizedParams);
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

    function summarizeWindow(window) {
      const tabs = window.tabs || [];
      const activeTab = tabs.find((tab) => tab.active);

      return {
        id: window.id,
        focused: window.focused || false,
        type: window.type || "",
        state: window.state || "",
        incognito: window.incognito || false,
        tab_count: tabs.length,
        active_tab_id: activeTab?.id ?? null,
        active_tab_title: activeTab?.title || "",
        active_tab_url: activeTab?.url || "",
      };
    }

    function requireInteger(value, name) {
      if (!Number.isInteger(value)) {
        throw new Error(`${name} must be an integer`);
      }
    }

    async function executeMethod(targetPort, id, method, params) {
      try {
        let result;

        switch (method) {
          case "list_tabs": {
            const tabs = await api.tabs.query({});
            result = tabs.map(summarizeTab);
            break;
          }

          case "list_windows": {
            const windows = await api.windows.getAll({
              populate: true,
              windowTypes: ["normal"],
            });
            result = windows.map(summarizeWindow);
            break;
          }

          case "close_tabs": {
            const ids = params.tab_ids;
            if (!Array.isArray(ids) || ids.length === 0) {
              safeSend(targetPort, {
                id,
                error: "tab_ids must be a non-empty array",
              });
              return;
            }
            ids.forEach((tabId) => requireInteger(tabId, "tab_ids entries"));
            let closed = 0;
            const failed = [];
            for (const tabId of ids) {
              try {
                await api.tabs.remove(tabId);
                closed += 1;
              } catch (e) {
                failed.push({ id: tabId, error: e?.message || String(e) });
              }
            }
            result = { ok: true, closed, failed };
            break;
          }

          case "activate_tab": {
            const tabId = params.tab_id;
            if (typeof tabId !== "number") {
              safeSend(targetPort, { id, error: "tab_id must be a number" });
              return;
            }
            requireInteger(tabId, "tab_id");
            await api.tabs.update(tabId, { active: true });
            const tab = await api.tabs.get(tabId);
            await api.windows.update(tab.windowId, { focused: true });
            result = { ok: true };
            break;
          }

          case "open_tab": {
            const url = params.url;
            if (typeof url !== "string" || url.length === 0) {
              safeSend(targetPort, {
                id,
                error: "url must be a non-empty string",
              });
              return;
            }

            const createProperties = { url };
            if (params.window_id !== undefined) {
              requireInteger(params.window_id, "window_id");
              createProperties.windowId = params.window_id;
            }
            if (params.index !== undefined) {
              requireInteger(params.index, "index");
              createProperties.index = params.index;
            }

            const newTab = await api.tabs.create(createProperties);
            result = summarizeTab(newTab);
            break;
          }

          case "move_tabs": {
            const ids = params.tab_ids;
            if (!Array.isArray(ids) || ids.length === 0) {
              safeSend(targetPort, {
                id,
                error: "tab_ids must be a non-empty array",
              });
              return;
            }
            ids.forEach((tabId) => requireInteger(tabId, "tab_ids entries"));
            requireInteger(params.window_id, "window_id");

            const index = params.index ?? -1;
            requireInteger(index, "index");

            const movedTabs = [];
            const failed = [];
            let nextIndex = index;
            for (const tabId of ids) {
              try {
                movedTabs.push(
                  await api.tabs.move(tabId, {
                    windowId: params.window_id,
                    index: nextIndex,
                  }),
                );
                if (nextIndex !== -1) {
                  nextIndex += 1;
                }
              } catch (e) {
                failed.push({ id: tabId, error: e?.message || String(e) });
              }
            }
            result = {
              ok: true,
              moved: movedTabs.length,
              failed,
              tabs: movedTabs.map(summarizeTab),
            };
            break;
          }

          default:
            safeSend(targetPort, { id, error: `unknown method: ${method}` });
            return;
        }

        safeSend(targetPort, { id, result });
      } catch (e) {
        safeSend(targetPort, { id, error: e?.message || String(e) });
      }
    }

    function safeSend(targetPort, msg) {
      if (!isPortConnected(targetPort)) {
        console.warn("rustab: cannot send, port disconnected");
        return;
      }

      try {
        targetPort.postMessage(msg);
      } catch (e) {
        console.error("rustab: send failed:", e);
        disconnectPort(targetPort);
      }
    }

    if (keepalive && api.alarms) {
      api.alarms.create(keepaliveAlarm.name, {
        periodInMinutes: keepaliveAlarm.periodInMinutes,
      });

      api.alarms.onAlarm.addListener((alarm) => {
        if (
          alarm?.name === keepaliveAlarm.name &&
          connectionState.kind !== "connected"
        ) {
          connect();
        }
      });
    }

    api.runtime.onInstalled?.addListener(() => connect());
    api.runtime.onStartup?.addListener(() => connect());

    connect();
    return {
      connect,
      state: () => ({
        connected: connectionState.kind === "connected",
        reconnectPending: connectionState.kind === "reconnect_scheduled",
      }),
      connectionKind: () => connectionState.kind,
    };
  }

  global.createRustabBackground = createRustabBackground;
})(globalThis);
