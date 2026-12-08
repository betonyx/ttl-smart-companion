// TTL Smart Companion — MV3 Browser Bridge v2.1.1 Background Service Worker
// Owns the persistent loopback WebSocket to ws://127.0.0.1:<port>/bridge?token=<token>
// so Chromium sends Origin: chrome-extension://<id>, bypassing TikTok page CSP.
//
// Routing priority:
// - mod_action: EXCLUSIVELY https://www.tiktok.com/@*/live* (never livecenter.tiktok.com)
// - send_chat / probe_ready: prefer https://www.tiktok.com/@*/live*, fallback to livecenter.tiktok.com
// - dom_chat_event: accept ONLY from the highest-priority active tab (zero duplicates)

const EXTENSION_VERSION = "2.1.1";
const DEFAULT_PORT = 17846;
const RECONNECT_DELAY_MS = 3000;
const KEEPALIVE_INTERVAL_MS = 20000;
const MAX_WS_RETRIES = 6;
const MAX_WS_RETRIES_STATUS_TEXT =
  "Detenido tras 6 intentos. Pulsa Reconnect o abre desde ttl-app.";
const RAM_SAVER_RULESET_ID = "ruleset_ram_saver";
const BRIDGE_TAB_URL_PATTERNS = [
  "https://www.tiktok.com/@*/live*",
  "https://livecenter.tiktok.com/*",
];

let ws = null;
let reconnectTimer = null;
let keepaliveTimer = null;
let isConnected = false;
let wsRetryCount = 0;
let wsStoppedAfterMaxRetries = false;
let wsStatusText = "";

/** @type {Map<number, { ready: boolean, page_url: string }>} */
const tabReadiness = new Map();

let lastHello = {
  ready: false,
  page_url: "",
  tabId: null,
};

function isTikTokLiveUrl(url) {
  if (typeof url !== "string") {
    return false;
  }
  return /^https:\/\/www\.tiktok\.com\/@[^/]+\/live(\/|\?|#|$)/i.test(url);
}

function isLiveCenterUrl(url) {
  if (typeof url !== "string") {
    return false;
  }
  return /^https:\/\/livecenter\.tiktok\.com\//i.test(url);
}

function tabPriority(url) {
  if (isTikTokLiveUrl(url)) {
    return 2;
  }
  if (isLiveCenterUrl(url)) {
    return 1;
  }
  return 0;
}

async function loadConfig() {
  const data = await chrome.storage.local.get([
    "bridgePort",
    "bridgeToken",
    "ramSaverEnabled",
  ]);
  const parsedPort = Number.parseInt(String(data.bridgePort ?? DEFAULT_PORT), 10);
  const port =
    Number.isFinite(parsedPort) && parsedPort > 0 && parsedPort <= 65535
      ? parsedPort
      : DEFAULT_PORT;
  const token = typeof data.bridgeToken === "string" ? data.bridgeToken.trim() : "";
  const ramSaverEnabled = data.ramSaverEnabled !== false;
  return { port, token, ramSaverEnabled };
}

function clearReconnectTimer() {
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
}

function stopKeepalive() {
  if (keepaliveTimer !== null) {
    clearInterval(keepaliveTimer);
    keepaliveTimer = null;
  }
}

function startKeepalive() {
  stopKeepalive();
  keepaliveTimer = setInterval(() => {
    if (!isConnected || !ws || ws.readyState !== WebSocket.OPEN) {
      stopKeepalive();
      return;
    }
    sendWsJson({ type: "pong", id: "keepalive" });
  }, KEEPALIVE_INTERVAL_MS);
}

function resetRetryState() {
  clearReconnectTimer();
  wsRetryCount = 0;
  wsStoppedAfterMaxRetries = false;
  wsStatusText = "";
}

function handleWsConnectionFailure() {
  stopKeepalive();
  isConnected = false;
  wsRetryCount += 1;
  if (wsRetryCount >= MAX_WS_RETRIES) {
    clearReconnectTimer();
    wsStoppedAfterMaxRetries = true;
    wsStatusText = MAX_WS_RETRIES_STATUS_TEXT;
    return;
  }
  wsStatusText = `Reintentando conexión (${wsRetryCount}/${MAX_WS_RETRIES})...`;
  clearReconnectTimer();
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    connectWebSocket(false);
  }, RECONNECT_DELAY_MS);
}

function sendWsJson(payload) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    try {
      ws.send(JSON.stringify(payload));
      return true;
    } catch (_err) {
      return false;
    }
  }
  return false;
}

function sendHelloIfConnected() {
  if (!isConnected) {
    return;
  }
  sendWsJson({
    type: "hello",
    version: EXTENSION_VERSION,
    page_url: lastHello.page_url || "https://www.tiktok.com/",
    ready: Boolean(lastHello.ready),
  });
}

async function queryBridgeTabs() {
  const tabs = await chrome.tabs.query({ url: BRIDGE_TAB_URL_PATTERNS });
  return tabs.filter((t) => typeof t.id === "number" && tabPriority(t.url) > 0);
}

function pickBestTab(tabs, requireLiveModTab) {
  const eligible = tabs.filter((t) =>
    requireLiveModTab ? isTikTokLiveUrl(t.url) : tabPriority(t.url) > 0
  );
  if (eligible.length === 0) {
    return null;
  }
  eligible.sort((a, b) => {
    // 1. Strict URL priority: www.tiktok.com/@*/live* (2) > livecenter.tiktok.com/* (1)
    const prioDiff = tabPriority(b.url) - tabPriority(a.url);
    if (prioDiff !== 0) {
      return prioDiff;
    }
    // 2. Ready tab over not-ready tab
    const aReady = tabReadiness.get(a.id)?.ready ? 1 : 0;
    const bReady = tabReadiness.get(b.id)?.ready ? 1 : 0;
    if (bReady !== aReady) {
      return bReady - aReady;
    }
    // 3. Active tab in its window
    const activeDiff = (b.active ? 1 : 0) - (a.active ? 1 : 0);
    if (activeDiff !== 0) {
      return activeDiff;
    }
    // 4. Deterministic fallback by tab id
    return (a.id ?? 0) - (b.id ?? 0);
  });
  return eligible[0];
}

async function findTargetTabForCommand(cmdType) {
  const tabs = await queryBridgeTabs();
  if (cmdType === "mod_action") {
    return pickBestTab(tabs, true);
  }
  return pickBestTab(tabs, false);
}

async function refreshPrimaryHelloState() {
  const tabs = await queryBridgeTabs();
  const primary = pickBestTab(tabs, false);
  if (!primary || typeof primary.id !== "number") {
    lastHello = { ready: false, page_url: "", tabId: null };
  } else {
    const state = tabReadiness.get(primary.id);
    lastHello = {
      ready: Boolean(state && state.ready),
      page_url: (state && state.page_url) || primary.url || "",
      tabId: primary.id,
    };
  }
  sendHelloIfConnected();
}

async function isPrimaryDomEventTab(senderTab) {
  if (!senderTab || typeof senderTab.id !== "number") {
    return false;
  }
  const tabs = await queryBridgeTabs();
  const primary = pickBestTab(tabs, false);
  return Boolean(primary && primary.id === senderTab.id);
}

async function dispatchToContentTab(serverMsg) {
  const isModAction = serverMsg.type === "mod_action";
  const tab = await findTargetTabForCommand(serverMsg.type);
  if (!tab || typeof tab.id !== "number") {
    sendWsJson({
      type: "action_result",
      id: serverMsg.id,
      ok: false,
      error: isModAction
        ? "NO_MOD_CAPABLE_TAB"
        : "No active TikTok Live or Live Center tab found",
    });
    return;
  }

  try {
    const response = await chrome.tabs.sendMessage(tab.id, {
      source: "ttl_background",
      command: serverMsg,
    });
    const ok = Boolean(response && response.ok);
    const error = ok ? null : String((response && response.error) || "DOM action failed");
    sendWsJson({
      type: "action_result",
      id: serverMsg.id,
      ok,
      error,
    });
  } catch (err) {
    sendWsJson({
      type: "action_result",
      id: serverMsg.id,
      ok: false,
      error: `Content script unreachable: ${err && err.message ? err.message : String(err)}`,
    });
  }
}

async function handleServerMessage(rawText) {
  let msg;
  try {
    msg = JSON.parse(rawText);
  } catch (_err) {
    return;
  }
  if (!msg || typeof msg.type !== "string") {
    return;
  }

  if (msg.type === "ping") {
    sendWsJson({ type: "pong", id: String(msg.id || "") });
    return;
  }

  if (msg.type === "send_chat" || msg.type === "mod_action" || msg.type === "probe_ready") {
    await dispatchToContentTab(msg);
  }
}

async function connectWebSocket(forceReset = false) {
  if (forceReset) {
    resetRetryState();
  } else if (wsStoppedAfterMaxRetries) {
    return;
  }

  clearReconnectTimer();
  const { port, token } = await loadConfig();

  if (!token) {
    stopKeepalive();
    if (ws) {
      try {
        ws.onopen = null;
        ws.onmessage = null;
        ws.onerror = null;
        ws.onclose = null;
        ws.close();
      } catch (_err) {
        // ignore
      }
      ws = null;
    }
    isConnected = false;
    return;
  }

  if (ws) {
    if (
      !forceReset &&
      (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)
    ) {
      return;
    }
    try {
      ws.onopen = null;
      ws.onmessage = null;
      ws.onerror = null;
      ws.onclose = null;
      ws.close();
    } catch (_err) {
      // ignore
    }
    ws = null;
  }

  const url = `ws://127.0.0.1:${port}/bridge?token=${encodeURIComponent(token)}`;
  let socket;
  try {
    socket = new WebSocket(url);
  } catch (_err) {
    handleWsConnectionFailure();
    return;
  }

  ws = socket;

  socket.onopen = () => {
    if (ws !== socket) {
      return;
    }
    isConnected = true;
    resetRetryState();
    startKeepalive();
    refreshPrimaryHelloState();
  };

  socket.onmessage = (event) => {
    if (ws !== socket || typeof event.data !== "string") {
      return;
    }
    handleServerMessage(event.data);
  };

  socket.onerror = () => {
    if (ws !== socket) {
      return;
    }
    isConnected = false;
  };

  socket.onclose = () => {
    if (ws !== socket) {
      return;
    }
    ws = null;
    handleWsConnectionFailure();
  };
}

async function applyRamSaverSetting(enabled) {
  await chrome.storage.local.set({ ramSaverEnabled: Boolean(enabled) });
  if (!chrome.declarativeNetRequest || !chrome.declarativeNetRequest.updateEnabledRulesets) {
    return;
  }
  try {
    if (enabled) {
      await chrome.declarativeNetRequest.updateEnabledRulesets({
        enableRulesetIds: [RAM_SAVER_RULESET_ID],
      });
    } else {
      await chrome.declarativeNetRequest.updateEnabledRulesets({
        disableRulesetIds: [RAM_SAVER_RULESET_ID],
      });
    }
  } catch (_err) {
    // ignore if ruleset state already matches
  }
}

chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  if (!message || typeof message.type !== "string") {
    return false;
  }

  if (message.type === "ttl_config_updated") {
    connectWebSocket(true).then(() => sendResponse({ ok: true }));
    return true;
  }

  if (message.type === "ttl_hello") {
    const senderTabId = sender && sender.tab && typeof sender.tab.id === "number"
      ? sender.tab.id
      : null;
    const pageUrl = typeof message.page_url === "string"
      ? message.page_url
      : (sender && sender.tab && sender.tab.url) || "";

    if (senderTabId !== null) {
      tabReadiness.set(senderTabId, {
        ready: Boolean(message.ready),
        page_url: pageUrl,
      });
    }

    refreshPrimaryHelloState().then(() => {
      if (!isConnected && !wsStoppedAfterMaxRetries) {
        connectWebSocket(false);
      }
      sendResponse({ ok: true, connected: isConnected });
    });
    return true;
  }

  if (message.type === "dom_chat_event") {
    isPrimaryDomEventTab(sender && sender.tab).then((allowed) => {
      if (allowed) {
        sendWsJson({
          type: "dom_chat_event",
          user: String(message.user || ""),
          nickname: String(message.nickname || ""),
          text: String(message.text || ""),
          timestamp: typeof message.timestamp === "number" ? message.timestamp : Date.now(),
          is_mod: Boolean(message.is_mod),
        });
      }
      sendResponse({ ok: true, accepted: allowed });
    });
    return true;
  }

  if (message.type === "ttl_get_status") {
    loadConfig().then((cfg) => {
      sendResponse({
        connected: isConnected,
        ready: Boolean(lastHello.ready),
        page_url: lastHello.page_url,
        port: cfg.port,
        hasToken: Boolean(cfg.token),
        token: cfg.token,
        ramSaverEnabled: cfg.ramSaverEnabled,
        version: EXTENSION_VERSION,
        wsRetryCount,
        maxWsRetries: MAX_WS_RETRIES,
        stoppedAfterMaxRetries: wsStoppedAfterMaxRetries,
        statusText: wsStatusText,
      });
    });
    return true;
  }

  if (message.type === "ttl_set_ram_saver") {
    applyRamSaverSetting(Boolean(message.enabled)).then(() => sendResponse({ ok: true }));
    return true;
  }

  if (message.type === "ttl_reconnect") {
    connectWebSocket(true).then(() => sendResponse({ ok: true }));
    return true;
  }

  return false;
});

chrome.tabs.onRemoved.addListener((tabId) => {
  tabReadiness.delete(tabId);
  if (lastHello.tabId === tabId) {
    refreshPrimaryHelloState();
  }
});

chrome.runtime.onInstalled.addListener(() => {
  loadConfig().then(({ ramSaverEnabled }) => {
    applyRamSaverSetting(ramSaverEnabled);
    connectWebSocket(false);
  });
});

chrome.runtime.onStartup.addListener(() => {
  connectWebSocket(false);
});

connectWebSocket(false);
