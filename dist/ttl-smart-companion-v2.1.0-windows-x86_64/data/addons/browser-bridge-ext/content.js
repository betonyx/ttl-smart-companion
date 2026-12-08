// TTL Smart Companion — MV3 Browser Bridge v2.1.1 Content Script
// 1. Auto-Pairing via #ttl_port=...&ttl_token=... URL hash
// 2. TikTok Live (www.tiktok.com/@<handle>/live) & Live Center DOM Controller
// 3. Failover DOM MutationObserver emitting dom_chat_event to background.js

(() => {
  const EXTENSION_VERSION = "2.1.1";
  const HELLO_POLL_MS = 3000;
  const DOM_DEDUP_LIMIT = 200;

  let lastReadyState = null;
  let chatObserver = null;
  const seenChatKeys = new Set();
  const seenChatOrder = [];

  function sleep(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
  }

  // --- 1. Zero-Config Auto-Pairing ---
  async function extractAutoPairingFromHash() {
    const rawHash = window.location.hash || "";
    if (!rawHash.includes("ttl_token=") && !rawHash.includes("ttl_port=")) {
      return;
    }

    const params = new URLSearchParams(rawHash.replace(/^#/, ""));
    const token = (params.get("ttl_token") || "").trim();
    const portStr = (params.get("ttl_port") || "").trim();
    const port = Number.parseInt(portStr, 10);

    const updates = {};
    if (token.length > 0) {
      updates.bridgeToken = token;
    }
    if (Number.isFinite(port) && port > 0 && port <= 65535) {
      updates.bridgePort = port;
    }

    // Strip sensitive pairing token from the URL bar immediately.
    try {
      const cleanUrl = `${window.location.pathname}${window.location.search}`;
      window.history.replaceState(null, "", cleanUrl);
    } catch (_err) {
      // ignore if restricted
    }

    if (Object.keys(updates).length > 0) {
      try {
        await chrome.storage.local.set(updates);
        chrome.runtime.sendMessage({ type: "ttl_config_updated" }, () => {
          void chrome.runtime.lastError;
        });
      } catch (_err) {
        // ignore storage errors
      }
    }
  }

  // --- 2. Live Center DOM Selectors & Helpers ---
  function isVisible(el) {
    if (!el || !(el instanceof HTMLElement)) {
      return false;
    }
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
      return false;
    }
    const style = window.getComputedStyle(el);
    return style.visibility !== "hidden" && style.display !== "none" && style.opacity !== "0";
  }

  function findChatInput() {
    const selectors = [
      '[data-e2e="comment-input"] [contenteditable="true"]',
      '[data-e2e="comment-input"] [contenteditable="plaintext-only"]',
      '[data-e2e="comment-input"] [role="textbox"]',
      '[data-e2e="comment-input"]',
      '[contenteditable="true"][data-placeholder*="Escribe algo" i]',
      '[contenteditable="true"][data-placeholder*="Add comment" i]',
      '[contenteditable="plaintext-only"][data-placeholder*="Escribe algo" i]',
      '[contenteditable="plaintext-only"][data-placeholder*="Add comment" i]',
      '[contenteditable="true"][aria-placeholder*="Escribe algo" i]',
      '[contenteditable="true"][aria-placeholder*="Add comment" i]',
      '[contenteditable="plaintext-only"][aria-placeholder*="Escribe algo" i]',
      '[contenteditable="plaintext-only"][aria-placeholder*="Add comment" i]',
      '[role="textbox"][aria-label*="Escribe algo" i]',
      '[role="textbox"][aria-label*="Add comment" i]',
      '[contenteditable="true"][role="textbox"]',
      '[contenteditable="plaintext-only"][role="textbox"]',
      '[contenteditable="true"][data-placeholder]',
      '[contenteditable="plaintext-only"][data-placeholder]',
      '[contenteditable="true"]',
      '[contenteditable="plaintext-only"]',
      '[role="textbox"]',
      'textarea[placeholder*="Escribe algo" i]',
      'textarea[placeholder*="Add comment" i]',
      'input[placeholder*="Escribe algo" i]',
      'input[placeholder*="Add comment" i]',
      'textarea[placeholder]',
      'textarea',
    ];
    for (const sel of selectors) {
      const nodes = document.querySelectorAll(sel);
      for (const node of nodes) {
        if (isVisible(node)) {
          return node;
        }
      }
    }

    // Fallback: locate a visible placeholder label containing "Escribe algo" or "Add comment"
    // and return the nearest editable element next to or wrapping it.
    const editableSelector =
      '[contenteditable="true"], [contenteditable="plaintext-only"], [role="textbox"], [data-e2e="comment-input"], textarea, input';
    const placeholders = document.querySelectorAll("div, span, p, label");
    for (const el of placeholders) {
      if (!isVisible(el)) {
        continue;
      }
      const txt = (el.textContent || "").trim().toLowerCase();
      if (txt.length > 0 && txt.length <= 40 && (txt.includes("escribe algo") || txt.includes("add comment"))) {
        const directEditable = el.closest(editableSelector);
        if (isVisible(directEditable)) {
          return directEditable;
        }
        let container = el.parentElement;
        for (let depth = 0; depth < 4 && container; depth += 1) {
          const nearby = container.querySelector(editableSelector);
          if (isVisible(nearby)) {
            return nearby;
          }
          container = container.parentElement;
        }
      }
    }
    return null;
  }

  function findChatComposer() {
    return findChatInput();
  }

  function findSendButton(composer) {
    const explicitSelectors = [
      '[data-e2e="comment-post"]',
      'button[data-e2e*="send"]',
      'button[aria-label*="Send" i]',
      'button[aria-label*="Enviar" i]',
    ];
    for (const sel of explicitSelectors) {
      const btn = document.querySelector(sel);
      if (isVisible(btn) && !btn.disabled) {
        return btn;
      }
    }

    if (composer && composer.parentElement) {
      let container = composer.parentElement;
      for (let depth = 0; depth < 4 && container; depth += 1) {
        const buttons = container.querySelectorAll("button, [role='button']");
        for (const btn of buttons) {
          if (!isVisible(btn) || btn.disabled) {
            continue;
          }
          const label = (btn.textContent || btn.getAttribute("aria-label") || "").trim().toLowerCase();
          if (label === "send" || label === "enviar" || label === "post" || label === "publicar") {
            return btn;
          }
        }
        container = container.parentElement;
      }
    }
    return null;
  }

  function setReactCompatibleText(el, text) {
    el.focus();

    if (el.tagName === "TEXTAREA" || el.tagName === "INPUT") {
      const proto = el.tagName === "TEXTAREA"
        ? window.HTMLTextAreaElement.prototype
        : window.HTMLInputElement.prototype;
      const descriptor = Object.getOwnPropertyDescriptor(proto, "value");
      if (descriptor && typeof descriptor.set === "function") {
        descriptor.set.call(el, text);
      } else {
        el.value = text;
      }
      el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return;
    }

    // ContentEditable composer (Lexical / DraftJS / React)
    const selection = window.getSelection();
    if (selection) {
      const range = document.createRange();
      range.selectNodeContents(el);
      selection.removeAllRanges();
      selection.addRange(range);
    }

    let inserted = false;
    try {
      inserted = document.execCommand("insertText", false, text);
    } catch (_err) {
      inserted = false;
    }

    if (!inserted) {
      el.textContent = text;
      el.dispatchEvent(
        new InputEvent("beforeinput", {
          bubbles: true,
          cancelable: true,
          inputType: "insertText",
          data: text,
        })
      );
      el.dispatchEvent(
        new InputEvent("input", {
          bubbles: true,
          inputType: "insertText",
          data: text,
        })
      );
    }
  }

  async function executeSendChat(text) {
    const cleanText = String(text || "").trim();
    if (!cleanText) {
      return { ok: false, error: "Empty chat text" };
    }

    const composer = findChatComposer();
    if (!composer) {
      return { ok: false, error: "Live Center chat composer not found (no active LIVE?)" };
    }

    setReactCompatibleText(composer, cleanText);
    await sleep(120);

    const sendBtn = findSendButton(composer);
    if (sendBtn) {
      sendBtn.click();
    } else {
      composer.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          code: "Enter",
          keyCode: 13,
          which: 13,
          bubbles: true,
          cancelable: true,
        })
      );
      composer.dispatchEvent(
        new KeyboardEvent("keyup", {
          key: "Enter",
          code: "Enter",
          keyCode: 13,
          which: 13,
          bubbles: true,
        })
      );
    }

    return { ok: true };
  }

  // --- 3. Moderation DOM Actions (Mute / Ban / Unmute / Unban / Pin) ---
  function normalizeHandle(raw) {
    return String(raw || "")
      .trim()
      .replace(/^@+/, "")
      .toLowerCase();
  }

  function clickElementByText(patterns, root = document) {
    const candidates = root.querySelectorAll(
      'button, [role="menuitem"], [role="option"], [role="button"], li, label, span, div'
    );
    let bestMatch = null;
    let bestLen = Number.POSITIVE_INFINITY;

    for (const el of candidates) {
      if (!isVisible(el)) {
        continue;
      }
      const txt = (el.textContent || "").trim().toLowerCase();
      if (!txt || txt.length > 80) {
        continue;
      }
      for (const pat of patterns) {
        if (pat.test(txt) && txt.length < bestLen) {
          bestMatch = el;
          bestLen = txt.length;
        }
      }
    }

    if (bestMatch) {
      bestMatch.click();
      return true;
    }
    return false;
  }

  function findChatMessageNodes() {
    const selectors = [
      '[data-e2e="chat-message"]',
      '[data-e2e="comment-item"]',
      '[class*="ChatMessage"]',
      '[class*="CommentItem"]',
      '[class*="chat-message"]',
    ];
    for (const sel of selectors) {
      const list = Array.from(document.querySelectorAll(sel));
      if (list.length > 0) {
        return list;
      }
    }
    return [];
  }

  function normalizeNickname(raw) {
    return String(raw || "").trim().toLowerCase();
  }

  function rowMatchesTarget(row, wantedHandle, wantedNickname) {
    const ownerEl =
      row.querySelector('[data-e2e="message-owner-name"]') ||
      row.querySelector('[class*="UserName"], [class*="nickname"], [class*="author"]');

    if (ownerEl) {
      const ownerText = (ownerEl.textContent || "").trim().toLowerCase();
      const ownerHandle = normalizeHandle(ownerText);
      if (wantedHandle && (ownerHandle === wantedHandle || ownerText.includes(wantedHandle))) {
        return true;
      }
      if (wantedNickname && (ownerText === wantedNickname || ownerText.includes(wantedNickname))) {
        return true;
      }
    }

    if (wantedHandle) {
      const link = row.querySelector('a[href*="/@"]');
      if (link) {
        const href = (link.getAttribute("href") || "").toLowerCase();
        if (href.includes(`/@${wantedHandle}`)) {
          return true;
        }
      }
    }

    // Fallback when [data-e2e="message-owner-name"] is absent in a layout variant.
    if (!ownerEl) {
      const rowText = (row.textContent || "").toLowerCase();
      if (wantedHandle && rowText.includes(wantedHandle)) {
        return true;
      }
      if (wantedNickname && rowText.includes(wantedNickname)) {
        return true;
      }
    }

    return false;
  }

  function findLatestRowForUser(targetHandle, targetNickname) {
    const wantedHandle = normalizeHandle(targetHandle);
    const wantedNickname = normalizeNickname(targetNickname);
    if (!wantedHandle && !wantedNickname) {
      return null;
    }

    const rows = findChatMessageNodes();
    for (let i = rows.length - 1; i >= 0; i -= 1) {
      const row = rows[i];
      if (!isVisible(row)) {
        continue;
      }
      if (rowMatchesTarget(row, wantedHandle, wantedNickname)) {
        return row;
      }
    }
    return null;
  }

  function durationPatternsForTikTok(durationSeconds) {
    const secs = Number(durationSeconds);
    if (!Number.isFinite(secs) || secs <= 0 || secs > 300) {
      return [
        /todo el live/i,
        /entire live/i,
        /full live/i,
        /durante todo/i,
        /session/i,
      ];
    }
    if (secs <= 30) {
      return [/30\s*(s|sec|seg|second|segundo)/i];
    }
    if (secs <= 60) {
      return [/\b1\s*(m|min|minute|minuto)/i, /60\s*(s|sec|seg)/i];
    }
    return [/\b5\s*(m|min|minute|minuto)/i, /300\s*(s|sec|seg)/i];
  }

  async function openUserModerationMenu(targetUser, targetNickname) {
    const row = findLatestRowForUser(targetUser, targetNickname);
    if (!row) {
      const label = normalizeHandle(targetUser) || normalizeNickname(targetNickname) || "unknown";
      return { ok: false, error: `User @${label} not found in TikTok Live chat feed` };
    }

    const ownerEl =
      row.querySelector('[data-e2e="message-owner-name"]') ||
      row.querySelector('a, button, [role="button"], span') ||
      row;

    // Trigger hover events on both row and owner element to reveal moderation controls.
    row.dispatchEvent(new MouseEvent("mouseenter", { bubbles: true }));
    row.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
    ownerEl.dispatchEvent(new MouseEvent("mouseenter", { bubbles: true }));
    ownerEl.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
    await sleep(180);

    // If TikTok reveals an inline '...' / More button on hover, click it; otherwise click the owner name.
    const inlineMoreBtn = row.querySelector(
      'button[aria-label*="More" i], button[aria-label*="Más" i], [data-e2e*="more"], [role="button"][aria-label*="More" i]'
    );
    if (isVisible(inlineMoreBtn)) {
      inlineMoreBtn.click();
      await sleep(280);
    } else {
      ownerEl.click();
      await sleep(300);
      const afterClickMoreBtn = row.querySelector(
        'button[aria-label*="More" i], button[aria-label*="Más" i], [data-e2e*="more"]'
      );
      if (isVisible(afterClickMoreBtn)) {
        afterClickMoreBtn.click();
        await sleep(250);
      }
    }

    return { ok: true, row };
  }

  async function executeMute(targetUser, targetNickname, durationSeconds) {
    const opened = await openUserModerationMenu(targetUser, targetNickname);
    if (!opened.ok) {
      return opened;
    }

    const clickedMute = clickElementByText([/^mute$/i, /^silenciar$/i, /\bmute\b/i, /\bsilenciar\b/i]);
    if (!clickedMute) {
      return {
        ok: false,
        error: `Mute/Silenciar option not found in menu for @${normalizeHandle(targetUser)}`,
      };
    }
    await sleep(300);

    const durPatterns = durationPatternsForTikTok(durationSeconds);
    clickElementByText(durPatterns);
    await sleep(200);

    // Confirm button if TikTok presents a confirmation dialog
    clickElementByText([/^confirm$/i, /^confirmar$/i, /^mute$/i, /^silenciar$/i, /^ok$/i]);
    await sleep(200);

    return { ok: true };
  }

  async function executeBan(targetUser, targetNickname) {
    const opened = await openUserModerationMenu(targetUser, targetNickname);
    if (!opened.ok) {
      return opened;
    }

    const clickedBlock = clickElementByText([
      /^block$/i,
      /^bloquear$/i,
      /^ban$/i,
      /\bblock\b/i,
      /\bbloquear\b/i,
    ]);
    if (!clickedBlock) {
      return {
        ok: false,
        error: `Block/Bloquear option not found in menu for @${normalizeHandle(targetUser)}`,
      };
    }
    await sleep(300);

    clickElementByText([/^confirm$/i, /^confirmar$/i, /^block$/i, /^bloquear$/i, /^ok$/i]);
    await sleep(200);

    return { ok: true };
  }

  async function executeLiftSanction(action, targetUser, targetNickname) {
    const wanted = normalizeHandle(targetUser);
    const wantedNick = normalizeNickname(targetNickname);
    if (!wanted && !wantedNick) {
      return { ok: false, error: "Missing target_user" };
    }

    // Attempt 1: Directly via user row popover if still visible in feed
    const opened = await openUserModerationMenu(wanted, targetNickname);
    if (opened.ok) {
      const patterns = action === "unmute"
        ? [/unmute/i, /desilenciar/i, /quitar silencio/i]
        : [/unblock/i, /unban/i, /desbloquear/i];
      if (clickElementByText(patterns)) {
        await sleep(200);
        clickElementByText([/^confirm$/i, /^confirmar$/i, /^ok$/i]);
        return { ok: true };
      }
    }

    // Attempt 2: Open muted/blocked settings list
    const listPatterns = action === "unmute"
      ? [/muted/i, /silenciad/i]
      : [/blocked/i, /bloquead/i];
    if (clickElementByText(listPatterns)) {
      await sleep(400);
      const allItems = document.querySelectorAll("li, tr, [role='listitem'], div");
      for (const item of allItems) {
        if (!isVisible(item)) {
          continue;
        }
        const txt = (item.textContent || "").toLowerCase();
        const matchesUser =
          (wanted && txt.includes(wanted)) || (wantedNick && txt.includes(wantedNick));
        if (matchesUser && txt.length < 200) {
          const liftPatterns = action === "unmute"
            ? [/unmute/i, /desilenciar/i, /remove/i, /quitar/i]
            : [/unblock/i, /unban/i, /desbloquear/i, /remove/i, /quitar/i];
          if (clickElementByText(liftPatterns, item)) {
            await sleep(200);
            return { ok: true };
          }
        }
      }
    }

    return {
      ok: false,
      error: `Could not locate ${action} control for @${wanted || wantedNick}`,
    };
  }

  async function executePin(text) {
    const cleanText = String(text || "").trim();
    if (!cleanText) {
      return { ok: false, error: "Pin text is empty" };
    }

    const sendRes = await executeSendChat(cleanText);
    if (!sendRes.ok) {
      return sendRes;
    }
    await sleep(600);

    const rows = findChatMessageNodes();
    const lowerTarget = cleanText.toLowerCase();
    for (let i = rows.length - 1; i >= 0; i -= 1) {
      const row = rows[i];
      if (!isVisible(row)) {
        continue;
      }
      if ((row.textContent || "").toLowerCase().includes(lowerTarget)) {
        row.dispatchEvent(new MouseEvent("mouseenter", { bubbles: true }));
        row.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        row.click();
        await sleep(250);
        if (clickElementByText([/^pin$/i, /^fijar$/i, /pin comment/i, /fijar comentario/i])) {
          await sleep(200);
          return { ok: true };
        }
      }
    }

    return { ok: false, error: "Posted comment, but Pin/Fijar button was not found" };
  }

  async function handleModAction(cmd) {
    const action = String(cmd.action || "").toLowerCase();
    switch (action) {
      case "mute":
        return executeMute(cmd.target_user, cmd.target_nickname, cmd.duration_seconds);
      case "ban":
        return executeBan(cmd.target_user, cmd.target_nickname);
      case "unmute":
      case "unban":
        return executeLiftSanction(action, cmd.target_user, cmd.target_nickname);
      case "pin":
        return executePin(cmd.text);
      default:
        return { ok: false, error: `Unsupported mod_action: ${action}` };
    }
  }

  // --- 4. Failover DOM Chat Observer ---
  function extractChatEventFromNode(node) {
    if (!(node instanceof HTMLElement)) {
      return null;
    }
    const nameEl =
      node.querySelector('[data-e2e="message-owner-name"]') ||
      node.querySelector('[class*="UserName"], [class*="nickname"], [class*="author"]');
    const textEl =
      node.querySelector('[data-e2e="chat-message-content"]') ||
      node.querySelector('[class*="CommentText"], [class*="message-content"], [class*="content"]');

    let user = nameEl ? (nameEl.textContent || "").trim() : "";
    let text = textEl ? (textEl.textContent || "").trim() : "";

    if (!user || !text) {
      const raw = (node.textContent || "").trim();
      const colonIdx = raw.indexOf(":");
      if (colonIdx > 0 && colonIdx < 48) {
        user = user || raw.slice(0, colonIdx).trim();
        text = text || raw.slice(colonIdx + 1).trim();
      }
    }

    const cleanUser = normalizeHandle(user);
    const cleanText = text.trim();
    if (!cleanUser || !cleanText) {
      return null;
    }

    const modBadge = node.querySelector(
      '[data-e2e*="moderator"], [aria-label*="Moderator" i], [aria-label*="Moderador" i], [class*="ModBadge"]'
    );

    return {
      user: cleanUser,
      nickname: user.replace(/^@+/, "").trim() || cleanUser,
      text: cleanText,
      timestamp: Date.now(),
      is_mod: Boolean(modBadge),
    };
  }

  function rememberChatKey(key) {
    if (seenChatKeys.has(key)) {
      return false;
    }
    seenChatKeys.add(key);
    seenChatOrder.push(key);
    if (seenChatOrder.length > DOM_DEDUP_LIMIT) {
      const oldest = seenChatOrder.shift();
      if (oldest) {
        seenChatKeys.delete(oldest);
      }
    }
    return true;
  }

  function processObservedNode(node) {
    if (!(node instanceof HTMLElement)) {
      return;
    }
    const candidates = node.matches(
      '[data-e2e="chat-message"], [data-e2e="comment-item"], [class*="ChatMessage"], [class*="CommentItem"]'
    )
      ? [node]
      : Array.from(
          node.querySelectorAll(
            '[data-e2e="chat-message"], [data-e2e="comment-item"], [class*="ChatMessage"], [class*="CommentItem"]'
          )
        );

    for (const row of candidates) {
      const ev = extractChatEventFromNode(row);
      if (!ev) {
        continue;
      }
      const bucket = Math.floor(ev.timestamp / 3000);
      const dedupKey = `${ev.user}|${ev.text}|${bucket}`;
      if (!rememberChatKey(dedupKey)) {
        continue;
      }
      chrome.runtime.sendMessage(
        {
          type: "dom_chat_event",
          user: ev.user,
          nickname: ev.nickname,
          text: ev.text,
          timestamp: ev.timestamp,
          is_mod: ev.is_mod,
        },
        () => {
          void chrome.runtime.lastError;
        }
      );
    }
  }

  function ensureChatObserver() {
    if (chatObserver || !document.body) {
      return;
    }
    chatObserver = new MutationObserver((mutations) => {
      for (const m of mutations) {
        for (const added of m.addedNodes) {
          processObservedNode(added);
        }
      }
    });
    chatObserver.observe(document.body, {
      childList: true,
      subtree: true,
    });
  }

  // --- 5. Readiness Heartbeat & Message Listener ---
  function reportReadiness(force = false) {
    const ready = Boolean(findChatComposer());
    if (!force && ready === lastReadyState) {
      return;
    }
    lastReadyState = ready;
    chrome.runtime.sendMessage(
      {
        type: "ttl_hello",
        version: EXTENSION_VERSION,
        page_url: window.location.href,
        ready,
      },
      () => {
        void chrome.runtime.lastError;
      }
    );
  }

  chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (!message || message.source !== "ttl_background" || !message.command) {
      return false;
    }

    const cmd = message.command;
    if (cmd.type === "send_chat") {
      executeSendChat(cmd.text)
        .then((res) => sendResponse(res))
        .catch((err) => sendResponse({ ok: false, error: String(err) }));
      return true;
    }

    if (cmd.type === "probe_ready") {
      const ready = Boolean(findChatComposer());
      reportReadiness(true);
      sendResponse({ ok: ready, ready, page_url: window.location.href });
      return false;
    }

    if (cmd.type === "mod_action") {
      handleModAction(cmd)
        .then((res) => sendResponse(res))
        .catch((err) => sendResponse({ ok: false, error: String(err) }));
      return true;
    }

    return false;
  });

  // Boot sequence
  extractAutoPairingFromHash().then(() => {
    ensureChatObserver();
    reportReadiness(true);
    setInterval(() => reportReadiness(false), HELLO_POLL_MS);
  });
})();
