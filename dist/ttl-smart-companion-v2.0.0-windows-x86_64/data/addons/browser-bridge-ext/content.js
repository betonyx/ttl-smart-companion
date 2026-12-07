// TTL Smart Companion — Browser Bridge Content Script (TikTok Live)
(() => {
  const PROTOCOL_VERSION = "1.0";
  const MIN_RETRY_MS = 2000;
  const MAX_RETRY_MS = 10000;

  let ws = null;
  let retryMs = MIN_RETRY_MS;
  let retryTimer = null;
  let config = { port: 17846, token: "" };
  let lastReady = false;

  function findChatInput() {
    const selectors = [
      '[data-e2e="live-chat-input"] [contenteditable="true"]',
      '[class*="DivCommentInput"] [contenteditable="true"]',
      '[class*="chat"] [contenteditable="true"]',
      'div[contenteditable="true"][role="textbox"]',
      'div[contenteditable="true"]'
    ];
    for (const sel of selectors) {
      const el = document.querySelector(sel);
      if (el && el.isContentEditable && el.offsetParent !== null) {
        return el;
      }
    }
    return null;
  }

  function findSendButton(inputEl) {
    const selectors = [
      '[data-e2e="comment-post"]',
      '[data-e2e="live-chat-send-button"]',
      'button[aria-label*="Send" i]',
      'button[aria-label*="Post" i]',
      '[class*="DivPostButton"]'
    ];
    for (const sel of selectors) {
      const btn = document.querySelector(sel);
      if (btn && btn.offsetParent !== null) {
        return btn;
      }
    }
    const container = inputEl ? inputEl.closest("form, div") : null;
    if (container) {
      const fallback = container.querySelector("button, [role='button']");
      if (fallback && fallback.offsetParent !== null) {
        return fallback;
      }
    }
    return null;
  }

  function reportStatus(connected, ready, error = "") {
    try {
      chrome.runtime.sendMessage({
        type: "ttl_bridge_status",
        connected,
        ready,
        pageUrl: window.location.href,
        error
      });
    } catch (_err) {
      // Service worker may be asleep.
    }
  }

  function sendJson(obj) {
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify(obj));
    }
  }

  function sendHello() {
    const ready = Boolean(findChatInput());
    lastReady = ready;
    sendJson({
      type: "hello",
      version: PROTOCOL_VERSION,
      page_url: window.location.href,
      ready
    });
    reportStatus(true, ready);
  }

  function executeSendChat(id, text) {
    const cleanText = String(text || "").trim();
    if (!cleanText) {
      sendJson({ type: "action_result", id, ok: false, error: "EMPTY_CHAT_TEXT" });
      return;
    }

    const input = findChatInput();
    if (!input) {
      sendJson({
        type: "action_result",
        id,
        ok: false,
        error: "CHAT_INPUT_NOT_FOUND_OR_NOT_LOGGED_IN"
      });
      return;
    }

    if (input.getAttribute("aria-disabled") === "true") {
      sendJson({ type: "action_result", id, ok: false, error: "CHAT_INPUT_DISABLED" });
      return;
    }

    try {
      input.focus();

      // Clear any previous draft and insert text using browser-native editing events
      // so React/Draft.js/Lexical state recognizes the change.
      const selection = window.getSelection();
      if (selection) {
        const range = document.createRange();
        range.selectNodeContents(input);
        selection.removeAllRanges();
        selection.addRange(range);
      }

      let inserted = false;
      try {
        inserted = document.execCommand("insertText", false, cleanText);
      } catch (_err) {
        inserted = false;
      }

      if (!inserted) {
        input.textContent = cleanText;
        input.dispatchEvent(
          new InputEvent("input", {
            bubbles: true,
            cancelable: true,
            inputType: "insertText",
            data: cleanText
          })
        );
      }

      const sendBtn = findSendButton(input);
      if (sendBtn) {
        sendBtn.click();
      } else {
        input.dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "Enter",
            code: "Enter",
            keyCode: 13,
            which: 13,
            bubbles: true,
            cancelable: true
          })
        );
      }

      sendJson({ type: "action_result", id, ok: true, error: null });
    } catch (err) {
      sendJson({
        type: "action_result",
        id,
        ok: false,
        error: `DOM_SEND_FAILED: ${String(err && err.message ? err.message : err)}`
      });
    }
  }

  function handleServerMessage(raw) {
    let msg;
    try {
      msg = JSON.parse(raw);
    } catch (_err) {
      return;
    }
    if (!msg || typeof msg !== "object") {
      return;
    }

    switch (msg.type) {
      case "ping":
        sendJson({ type: "pong", id: String(msg.id || "") });
        break;
      case "send_chat":
        executeSendChat(String(msg.id || ""), msg.text);
        break;
      case "mod_action":
        sendJson({
          type: "action_result",
          id: String(msg.id || ""),
          ok: false,
          error: "DOM_MOD_UNSUPPORTED"
        });
        break;
      default:
        break;
    }
  }

  function scheduleReconnect() {
    if (retryTimer !== null) {
      return;
    }
    const delay = retryMs;
    retryMs = Math.min(Math.round(retryMs * 1.6), MAX_RETRY_MS);
    retryTimer = window.setTimeout(() => {
      retryTimer = null;
      connect();
    }, delay);
  }

  function disconnect() {
    if (retryTimer !== null) {
      window.clearTimeout(retryTimer);
      retryTimer = null;
    }
    if (ws) {
      const old = ws;
      ws = null;
      try {
        old.close();
      } catch (_err) {
        // Ignore close errors.
      }
    }
  }

  function connect() {
    disconnect();
    const token = String(config.token || "").trim();
    const port = Number(config.port) || 17846;
    if (!token) {
      reportStatus(false, false, "Missing bridge token");
      return;
    }

    const url = `ws://127.0.0.1:${port}/bridge?token=${encodeURIComponent(token)}`;
    try {
      ws = new WebSocket(url);
    } catch (err) {
      reportStatus(false, false, String(err));
      scheduleReconnect();
      return;
    }

    ws.addEventListener("open", () => {
      retryMs = MIN_RETRY_MS;
      sendHello();
    });

    ws.addEventListener("message", (event) => {
      if (typeof event.data === "string") {
        handleServerMessage(event.data);
      }
    });

    ws.addEventListener("close", () => {
      ws = null;
      reportStatus(false, false, "Disconnected");
      scheduleReconnect();
    });

    ws.addEventListener("error", () => {
      reportStatus(false, false, "WebSocket error");
    });
  }

  // Re-check composer readiness as TikTok's SPA finishes hydrating the live chat panel.
  window.setInterval(() => {
    if (ws && ws.readyState === WebSocket.OPEN) {
      const ready = Boolean(findChatInput());
      if (ready !== lastReady) {
        sendHello();
      }
    }
  }, 2500);

  chrome.storage.local.get({ port: 17846, token: "" }, (stored) => {
    config.port = Number(stored.port) || 17846;
    config.token = String(stored.token || "");
    connect();
  });

  chrome.storage.onChanged.addListener((changes, area) => {
    if (area !== "local") {
      return;
    }
    let reconnectNeeded = false;
    if (changes.port) {
      config.port = Number(changes.port.newValue) || 17846;
      reconnectNeeded = true;
    }
    if (changes.token) {
      config.token = String(changes.token.newValue || "");
      reconnectNeeded = true;
    }
    if (reconnectNeeded) {
      retryMs = MIN_RETRY_MS;
      connect();
    }
  });
})();
