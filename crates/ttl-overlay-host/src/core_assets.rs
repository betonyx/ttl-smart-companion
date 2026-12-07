//! Built-in minimal Core overlay bundle served under `/overlays/core/*path`.
//!
//! Connects to `/ws/events?filter=Gift,Chat,Follow,GoalUpdate,PollUpdate` and
//! renders clean, transparent-background OBS Browser Source alerts and chat.

/// Built-in Core overlay HTML entry document.
pub const CORE_INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>TTL Smart Companion — Core Overlay</title>
  <link rel="stylesheet" href="/overlays/core/style.css" />
</head>
<body>
  <main id="hud">
    <section id="alert-banner" aria-live="polite" hidden></section>
    <section id="chat-feed" aria-live="polite"></section>
  </main>
  <script src="/overlays/core/app.js"></script>
</body>
</html>
"#;

/// Built-in Core overlay stylesheet (transparent background for OBS Browser Source).
pub const CORE_STYLE_CSS: &str = r#"* { box-sizing: border-box; margin: 0; padding: 0; }
html, body {
  width: 100%;
  height: 100%;
  background: transparent;
  overflow: hidden;
  font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  color: #f8fafc;
}
#hud {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  height: 100%;
  padding: 20px;
  gap: 16px;
}
#alert-banner {
  align-self: center;
  min-width: 320px;
  max-width: 680px;
  padding: 14px 22px;
  border-radius: 10px;
  background: rgba(12, 14, 18, 0.90);
  border: 2px solid #ffd60a;
  font-size: 22px;
  font-weight: 700;
  text-align: center;
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.45);
}
#chat-feed {
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-width: 520px;
}
.chat-row {
  padding: 8px 12px;
  border-radius: 8px;
  background: rgba(12, 14, 18, 0.80);
  border: 1px solid rgba(255, 255, 255, 0.14);
  font-size: 16px;
  line-height: 1.35;
}
.chat-user {
  font-weight: 700;
  color: #38bdf8;
  margin-right: 8px;
}
.source-tag {
  font-size: 11px;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: #94a3b8;
  margin-right: 6px;
}
"#;

/// Built-in Core overlay JavaScript client consuming `/ws/events`.
pub const CORE_APP_JS: &str = r##"(function () {
  const alertEl = document.getElementById("alert-banner");
  const chatEl = document.getElementById("chat-feed");
  const MAX_CHAT = 8;
  let alertTimer = null;

  function showAlert(text, borderColor) {
    alertEl.textContent = text;
    alertEl.style.borderColor = borderColor || "#ffd60a";
    alertEl.hidden = false;
    if (alertTimer) clearTimeout(alertTimer);
    alertTimer = setTimeout(() => { alertEl.hidden = true; }, 4500);
  }

  function pushChat(user, text, source) {
    const row = document.createElement("div");
    row.className = "chat-row";
    const src = document.createElement("span");
    src.className = "source-tag";
    src.textContent = "[" + source + "]";
    const name = document.createElement("span");
    name.className = "chat-user";
    name.textContent = user;
    const body = document.createElement("span");
    body.textContent = text;
    row.appendChild(src);
    row.appendChild(name);
    row.appendChild(body);
    chatEl.appendChild(row);
    while (chatEl.children.length > MAX_CHAT) {
      chatEl.removeChild(chatEl.firstChild);
    }
  }

  function connect() {
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    const ws = new WebSocket(proto + "//" + location.host + "/ws/events?filter=Chat,Gift,Follow");
    ws.onmessage = (ev) => {
      try {
        const env = JSON.parse(ev.data);
        const p = env.payload;
        if (!p || !p.type) return;
        if (p.type === "Chat" && p.data) {
          pushChat(p.data.viewer.display_name || p.data.viewer.username, p.data.text, env.source);
        } else if (p.type === "Gift" && p.data) {
          showAlert(
            (p.data.viewer.display_name || p.data.viewer.username) +
            " sent " + p.data.gift_name + " x" + p.data.repeat_count,
            "#ffd60a"
          );
        } else if (p.type === "Follow" && p.data) {
          showAlert(
            "New Follower: " + (p.data.viewer.display_name || p.data.viewer.username),
            "#30d158"
          );
        }
      } catch (_) {}
    };
    ws.onclose = () => setTimeout(connect, 1500);
  }

  connect();
})();
"##;
