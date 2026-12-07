// TTL Smart Companion — Browser Bridge Content Script (TikTok Live & Live Center)
(() => {
  const PROTOCOL_VERSION = "1.0";
  const MIN_RETRY_MS = 2000;
  const MAX_RETRY_MS = 10000;

  let ws = null;
  let retryMs = MIN_RETRY_MS;
  let retryTimer = null;
  let config = { port: 17846, token: "" };
  let lastReady = false;
  let lastPageUrl = "";
  let observerTimer = null;

  function isLiveCenter() {
    return window.location.hostname === "livecenter.tiktok.com";
  }

  function isLiveCenterMonitor() {
    return (
      isLiveCenter() &&
      window.location.pathname.startsWith("/live_monitor")
    );
  }

  function isElementVisible(el) {
    if (!el || !el.isConnected) {
      return false;
    }
    const style = window.getComputedStyle(el);
    if (
      !style ||
      style.display === "none" ||
      style.visibility === "hidden" ||
      style.opacity === "0"
    ) {
      return false;
    }
    return el.getClientRects().length > 0;
  }

  function isElementEnabled(el) {
    if (!el) {
      return false;
    }
    if (el.disabled || el.readOnly) {
      return false;
    }
    if (el.getAttribute("aria-disabled") === "true") {
      return false;
    }
    return true;
  }

  function isSearchOrFilterInput(el) {
    const type = String(el.getAttribute("type") || "").toLowerCase();
    if (type === "search") {
      return true;
    }
    const hint = [
      el.getAttribute("placeholder") || "",
      el.getAttribute("aria-label") || "",
      el.getAttribute("name") || "",
      el.getAttribute("data-e2e") || ""
    ].join(" ");
    return /\b(search|filter|buscar|filtrar)\b/i.test(hint);
  }

  function isUsableComposer(el) {
    if (!isElementVisible(el) || !isElementEnabled(el)) {
      return false;
    }
    if (isSearchOrFilterInput(el)) {
      return false;
    }
    const tag = el.tagName;
    if (tag === "TEXTAREA") {
      return true;
    }
    if (tag === "INPUT") {
      const type = String(el.getAttribute("type") || "text").toLowerCase();
      return type === "text" || type === "";
    }
    return Boolean(el.isContentEditable);
  }

  function findChatInput() {
    const selectors = isLiveCenterMonitor()
      ? [
          '[data-e2e="live-chat-input"] [contenteditable="true"]',
          '[data-e2e*="chat-input" i] [contenteditable="true"]',
          '[data-e2e*="comment-input" i] [contenteditable="true"]',
          '[data-e2e*="chat" i] textarea',
          '[data-e2e*="comment" i] textarea',
          '[class*="comment" i] textarea',
          '[class*="chat" i] textarea',
          '[class*="message" i] textarea',
          '[class*="composer" i] textarea',
          'textarea[placeholder*="comment" i]',
          'textarea[placeholder*="chat" i]',
          'textarea[placeholder*="message" i]',
          'textarea[placeholder*="say" i]',
          'textarea[placeholder*="comentar" i]',
          'textarea[placeholder*="enviar" i]',
          '[class*="comment" i] [contenteditable="true"]',
          '[class*="chat" i] [contenteditable="true"]',
          '[class*="composer" i] [contenteditable="true"]',
          '[class*="input" i] [contenteditable="true"]',
          '[class*="comment" i] input[type="text"]',
          '[class*="chat" i] input[type="text"]',
          '[class*="composer" i] input[type="text"]',
          'div[contenteditable="true"][role="textbox"]',
          "textarea",
          'div[contenteditable="true"]'
        ]
      : [
          '[data-e2e="live-chat-input"] [contenteditable="true"]',
          '[class*="DivCommentInput"] [contenteditable="true"]',
          '[class*="chat" i] [contenteditable="true"]',
          'div[contenteditable="true"][role="textbox"]',
          'div[contenteditable="true"]',
          "textarea"
        ];

    for (const sel of selectors) {
      const matches = document.querySelectorAll(sel);
      for (const el of matches) {
        if (isUsableComposer(el)) {
          return el;
        }
      }
    }
    return null;
  }

  function findSendButton(inputEl) {
    const selectors = [
      '[data-e2e="comment-post"]',
      '[data-e2e="live-chat-send-button"]',
      '[data-e2e*="send" i]',
      'button[aria-label*="Send" i]',
      'button[aria-label*="Post" i]',
      'button[aria-label*="Enviar" i]',
      '[class*="DivPostButton"]',
      '[class*="send-btn" i]',
      '[class*="sendBtn" i]',
      '[class*="SendButton" i]',
      '[class*="post-btn" i]'
    ];
    for (const sel of selectors) {
      const matches = document.querySelectorAll(sel);
      for (const btn of matches) {
        if (isElementVisible(btn) && isElementEnabled(btn)) {
          return btn;
        }
      }
    }

    let container = inputEl
      ? inputEl.closest(
          'form, [class*="composer" i], [class*="input" i], [class*="chat" i], [class*="comment" i], div'
        )
      : null;

    for (let depth = 0; depth < 3 && container; depth += 1) {
      const buttons = Array.from(
        container.querySelectorAll('button, [role="button"]')
      ).filter((btn) => btn !== inputEl && isElementVisible(btn) && isElementEnabled(btn));

      const preferred = buttons.find((btn) => {
        const hint = [
          btn.getAttribute("type") || "",
          btn.getAttribute("aria-label") || "",
          btn.getAttribute("title") || "",
          btn.className || "",
          btn.textContent || ""
        ].join(" ");
        return /\b(submit|send|post|enviar|publicar)\b/i.test(hint);
      });
      if (preferred) {
        return preferred;
      }
      if (buttons.length > 0) {
        return buttons[buttons.length - 1];
      }
      container = container.parentElement;
    }
    return null;
  }

  function setComposerText(input, cleanText) {
    input.focus();

    if (input.tagName === "TEXTAREA" || input.tagName === "INPUT") {
      const proto =
        input.tagName === "TEXTAREA"
          ? window.HTMLTextAreaElement.prototype
          : window.HTMLInputElement.prototype;
      const descriptor = Object.getOwnPropertyDescriptor(proto, "value");
      if (descriptor && typeof descriptor.set === "function") {
        descriptor.set.call(input, cleanText);
      } else {
        input.value = cleanText;
      }
      try {
        input.dispatchEvent(
          new InputEvent("input", {
            bubbles: true,
            cancelable: true,
            inputType: "insertText",
            data: cleanText
          })
        );
      } catch (_err) {
        input.dispatchEvent(new Event("input", { bubbles: true }));
      }
      input.dispatchEvent(new Event("change", { bubbles: true }));
      return;
    }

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
  }

  function delay(ms) {
    return new Promise((resolve) => window.setTimeout(resolve, ms));
  }

  function normalizeUsername(raw) {
    return String(raw || "")
      .trim()
      .replace(/^@+/, "")
      .toLowerCase();
  }

  function findChatMessageRowForUser(targetUsername) {
    const rowSelectors = [
      '[data-e2e="chat-message"]',
      '[data-e2e*="comment-item" i]',
      '[data-e2e*="chat-item" i]',
      '[class*="ChatMessage" i]',
      '[class*="CommentItem" i]',
      '[class*="chat-item" i]',
      '[class*="comment-item" i]',
      '[class*="message-item" i]',
      '[role="listitem"]'
    ];

    const authorSelectors = [
      '[data-e2e="message-owner-name"]',
      '[data-e2e*="user-name" i]',
      '[data-e2e*="username" i]',
      '[data-e2e*="nickname" i]',
      '[class*="user-name" i]',
      '[class*="username" i]',
      '[class*="nickname" i]',
      '[class*="author" i]',
      "a",
      "span"
    ];

    const rows = [];
    const seen = new Set();
    for (const sel of rowSelectors) {
      for (const row of document.querySelectorAll(sel)) {
        if (!seen.has(row) && isElementVisible(row)) {
          seen.add(row);
          rows.push(row);
        }
      }
    }

    // Walk newest-first so we act on the most recent message from the viewer.
    for (let i = rows.length - 1; i >= 0; i -= 1) {
      const row = rows[i];
      for (const aSel of authorSelectors) {
        const candidates = row.querySelectorAll(aSel);
        for (const el of candidates) {
          if (!isElementVisible(el)) {
            continue;
          }
          const text = normalizeUsername(el.textContent);
          if (text === targetUsername) {
            return { row, trigger: el };
          }
        }
      }
    }
    return null;
  }

  function findModActionControl(root, action) {
    const isMute = action === "mute";
    const pattern = isMute
      ? /\b(mute|silenciar|timeout)\b/i
      : /\b(ban|block|bloquear|kick|remove)\b/i;

    const selectors = isMute
      ? [
          '[data-e2e*="mute" i]',
          'button[aria-label*="mute" i]',
          'button[title*="mute" i]',
          '[role="menuitem"]',
          '[role="button"]',
          "button"
        ]
      : [
          '[data-e2e*="ban" i]',
          '[data-e2e*="block" i]',
          'button[aria-label*="ban" i]',
          'button[aria-label*="block" i]',
          'button[title*="ban" i]',
          'button[title*="block" i]',
          '[role="menuitem"]',
          '[role="button"]',
          "button"
        ];

    const scope = root || document;
    for (const sel of selectors) {
      for (const el of scope.querySelectorAll(sel)) {
        if (!isElementVisible(el) || !isElementEnabled(el)) {
          continue;
        }
        const hint = [
          el.getAttribute("data-e2e") || "",
          el.getAttribute("aria-label") || "",
          el.getAttribute("title") || "",
          el.textContent || ""
        ].join(" ");
        if (pattern.test(hint)) {
          return el;
        }
      }
    }
    return null;
  }

  function findVisiblePopoverOrDialog() {
    const containers = document.querySelectorAll(
      '[role="dialog"], [role="menu"], [class*="modal" i], [class*="popover" i], [class*="dropdown" i], [class*="drawer" i]'
    );
    const visible = Array.from(containers).filter(isElementVisible);
    return visible.length > 0 ? visible[visible.length - 1] : null;
  }

  async function executeModAction(id, msg) {
    const action = String(msg.action || "").toLowerCase();
    const targetUsername = normalizeUsername(msg.username);

    if (action !== "mute" && action !== "ban") {
      sendJson({
        type: "action_result",
        id,
        ok: false,
        error: `UNSUPPORTED_MOD_ACTION: ${action}`
      });
      return;
    }
    if (!targetUsername) {
      sendJson({
        type: "action_result",
        id,
        ok: false,
        error: "EMPTY_MOD_USERNAME"
      });
      return;
    }
    if (!isLiveCenterMonitor() && !findChatInput()) {
      sendJson({
        type: "action_result",
        id,
        ok: false,
        error: "DOM_MOD_UNSUPPORTED"
      });
      return;
    }

    try {
      const match = findChatMessageRowForUser(targetUsername);
      if (!match) {
        sendJson({
          type: "action_result",
          id,
          ok: false,
          error: `MOD_TARGET_USER_NOT_FOUND: ${targetUsername}`
        });
        return;
      }

      // Live Center Monitor may render inline quick-mod actions inside the row.
      let actionBtn = findModActionControl(match.row, action);

      if (!actionBtn) {
        const moreBtn = match.row.querySelector(
          'button[aria-label*="more" i], button[aria-label*="action" i], [data-e2e*="more" i], [class*="more" i]'
        );
        const trigger =
          moreBtn && isElementVisible(moreBtn) ? moreBtn : match.trigger;
        trigger.click();
        await delay(250);

        const overlay = findVisiblePopoverOrDialog();
        actionBtn =
          findModActionControl(overlay, action) ||
          findModActionControl(document, action);
      }

      if (!actionBtn) {
        sendJson({
          type: "action_result",
          id,
          ok: false,
          error: `MOD_ACTION_BUTTON_NOT_FOUND: ${action}`
        });
        return;
      }

      actionBtn.click();
      await delay(200);

      // If a confirmation modal/popover opened, confirm the moderation action.
      const dialog = findVisiblePopoverOrDialog();
      if (dialog) {
        if (action === "mute" && msg.duration_secs) {
          const mins = Math.max(1, Math.round(Number(msg.duration_secs) / 60));
          const durationOption = Array.from(
            dialog.querySelectorAll('button, [role="radio"], [role="option"], label, li')
          ).find((el) => {
            if (!isElementVisible(el)) {
              return false;
            }
            const t = String(el.textContent || "");
            return new RegExp(`\\b${mins}\\s*(m|min|mins|minute|minutes|minuto|minutos)\\b`, "i").test(t);
          });
          if (durationOption) {
            durationOption.click();
            await delay(100);
          }
        }

        const confirmBtn = Array.from(
          dialog.querySelectorAll('button, [role="button"]')
        ).find((btn) => {
          if (!isElementVisible(btn) || !isElementEnabled(btn)) {
            return false;
          }
          const text = String(btn.textContent || "").trim();
          return /^(confirm|ok|yes|mute|ban|block|confirmar|silenciar|bloquear)$/i.test(
            text
          );
        });
        if (confirmBtn) {
          confirmBtn.click();
        }
      }

      sendJson({ type: "action_result", id, ok: true, error: null });
    } catch (err) {
      sendJson({
        type: "action_result",
        id,
        ok: false,
        error: `DOM_MOD_FAILED: ${String(err && err.message ? err.message : err)}`
      });
    }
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
    lastPageUrl = window.location.href;
    sendJson({
      type: "hello",
      version: PROTOCOL_VERSION,
      page_url: lastPageUrl,
      ready
    });
    reportStatus(true, ready);
  }

  function refreshReadiness() {
    if (ws && ws.readyState === WebSocket.OPEN) {
      const ready = Boolean(findChatInput());
      const currentUrl = window.location.href;
      if (ready !== lastReady || currentUrl !== lastPageUrl) {
        sendHello();
      }
    }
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

    if (!isElementEnabled(input)) {
      sendJson({ type: "action_result", id, ok: false, error: "CHAT_INPUT_DISABLED" });
      return;
    }

    try {
      setComposerText(input, cleanText);

      const sendBtn = findSendButton(input);
      if (sendBtn) {
        sendBtn.click();
      } else {
        for (const eventType of ["keydown", "keypress", "keyup"]) {
          input.dispatchEvent(
            new KeyboardEvent(eventType, {
              key: "Enter",
              code: "Enter",
              keyCode: 13,
              which: 13,
              bubbles: true,
              cancelable: true
            })
          );
        }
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
        void executeModAction(String(msg.id || ""), msg);
        break;
      default:
        break;
    }
  }

  function scheduleReconnect() {
    if (retryTimer !== null) {
      return;
    }
    const delayMs = retryMs;
    retryMs = Math.min(Math.round(retryMs * 1.6), MAX_RETRY_MS);
    retryTimer = window.setTimeout(() => {
      retryTimer = null;
      connect();
    }, delayMs);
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

  // Observe SPA hydration (including Live Center /live_monitor mounts) for immediate readiness.
  if (document.body) {
    const observer = new MutationObserver(() => {
      if (observerTimer !== null) {
        return;
      }
      observerTimer = window.setTimeout(() => {
        observerTimer = null;
        refreshReadiness();
      }, 400);
    });
    observer.observe(document.body, { childList: true, subtree: true });
  }

  // Periodic fallback check for SPA navigation or late hydration.
  window.setInterval(refreshReadiness, 2500);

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
