// TTL Smart Companion — Browser Bridge MV3 Service Worker
const RULESET_ID = "ram_killer_ruleset";
const DEFAULTS = {
  port: 17846,
  token: "",
  blockMedia: true
};

let lastStatus = {
  connected: false,
  ready: false,
  pageUrl: "",
  error: ""
};

async function applyMediaBlocker(enabled) {
  try {
    await chrome.declarativeNetRequest.updateEnabledRulesets({
      enableRulesetIds: enabled ? [RULESET_ID] : [],
      disableRulesetIds: enabled ? [] : [RULESET_ID]
    });
  } catch (_err) {
    // Ignore transient ruleset state errors during startup.
  }
}

chrome.runtime.onInstalled.addListener(async () => {
  const stored = await chrome.storage.local.get(DEFAULTS);
  await chrome.storage.local.set({
    port: stored.port || DEFAULTS.port,
    token: stored.token || "",
    blockMedia: stored.blockMedia !== false
  });
  await applyMediaBlocker(stored.blockMedia !== false);
});

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && changes.blockMedia) {
    applyMediaBlocker(changes.blockMedia.newValue !== false);
  }
});

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (!msg || typeof msg !== "object") {
    return false;
  }
  if (msg.type === "ttl_bridge_status") {
    lastStatus = {
      connected: Boolean(msg.connected),
      ready: Boolean(msg.ready),
      pageUrl: String(msg.pageUrl || ""),
      error: String(msg.error || "")
    };
    sendResponse({ ok: true });
    return false;
  }
  if (msg.type === "ttl_get_status") {
    sendResponse(lastStatus);
    return false;
  }
  return false;
});
