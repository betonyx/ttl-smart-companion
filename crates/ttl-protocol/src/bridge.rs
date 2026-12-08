//! Typed JSON protocol for the local loopback Browser Bridge WebSocket server
//! and Chromium MV3 extension (`addons/browser-bridge-ext/`).

use serde::{Deserialize, Serialize};

/// Default loopback TCP port for the Browser Bridge WebSocket server (`127.0.0.1:17846`).
pub const DEFAULT_BROWSER_BRIDGE_PORT: u16 = 17846;

/// WebSocket endpoint path on the loopback Browser Bridge server.
pub const BROWSER_BRIDGE_WS_PATH: &str = "/bridge";

/// Moderation action kinds supported by the Browser Bridge protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeModActionKind {
    /// Temporarily or session-long mute a viewer.
    Mute,
    /// Permanently ban/block a viewer from the LIVE.
    Ban,
    /// Remove an active mute for a viewer.
    Unmute,
    /// Remove a prior ban/block for a viewer.
    Unban,
    /// Post and/or pin a comment in Live Center.
    Pin,
}

/// Messages sent from the Rust core server to the Chromium MV3 Browser Bridge extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeServerMessage {
    /// Heartbeat ping expecting a matching [`BridgeClientMessage::Pong`].
    Ping {
        /// Correlation identifier.
        id: String,
    },
    /// Post a chat message through the active TikTok Live Center composer DOM.
    SendChat {
        /// Correlation identifier.
        id: String,
        /// Chat text to send.
        text: String,
    },
    /// Execute a moderation action via the TikTok Live Center DOM.
    ModAction {
        /// Correlation identifier.
        id: String,
        /// Moderation action kind (`mute`, `ban`, `unmute`, `unban`, or `pin`).
        action: BridgeModActionKind,
        /// Target viewer `@username` handle (required for `mute`, `ban`, `unmute`, `unban`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_user: Option<String>,
        /// Optional viewer display nickname from CRM (helps match DOM rows displaying emojis/nicknames).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_nickname: Option<String>,
        /// Optional mute duration in seconds (`30`, `60`, `300`, or `0` for Entire LIVE).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_seconds: Option<i32>,
        /// Optional comment text (used for `pin`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
}

/// Messages sent from the Chromium MV3 Browser Bridge extension to the Rust core server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeClientMessage {
    /// Initial handshake and periodic page readiness update from the content script.
    Hello {
        /// Extension protocol version (e.g. `"2.0.0"`).
        version: String,
        /// Active TikTok Live Center page URL.
        page_url: String,
        /// `true` when the Live Center chat composer is present and usable.
        ready: bool,
    },
    /// Heartbeat pong matching a prior [`BridgeServerMessage::Ping`].
    Pong {
        /// Correlation identifier.
        id: String,
    },
    /// Execution outcome for a prior [`BridgeServerMessage::SendChat`] or `ModAction`.
    ActionResult {
        /// Correlation identifier matching the server request.
        id: String,
        /// `true` when the DOM action succeeded.
        ok: bool,
        /// Optional error code or message when `ok == false`.
        #[serde(default)]
        error: Option<String>,
    },
    /// DOM-observed chat message emitted by Live Center's `MutationObserver` for failover ingest.
    DomChatEvent {
        /// Viewer handle (`@username` or normalized handle).
        user: String,
        /// Viewer display nickname.
        #[serde(default)]
        nickname: String,
        /// Observed chat message text.
        text: String,
        /// Unix timestamp in milliseconds when observed in DOM.
        #[serde(default)]
        timestamp: Option<i64>,
        /// Whether the DOM row shows a TikTok moderator badge.
        #[serde(default)]
        is_mod: bool,
    },
}

/// Observable Browser Bridge connection status exposed to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserBridgeStatus {
    /// `true` when an authenticated MV3 extension WebSocket client is connected.
    pub connected: bool,
    /// `true` when the connected client reported `hello.ready == true` on a Live Center page.
    pub ready: bool,
    /// Configured loopback port (`127.0.0.1:<port>`).
    pub port: u16,
    /// Last reported TikTok Live Center page URL from the extension.
    pub page_url: Option<String>,
    /// Last reported extension protocol version.
    pub extension_version: Option<String>,
}

impl Default for BrowserBridgeStatus {
    fn default() -> Self {
        Self {
            connected: false,
            ready: false,
            port: DEFAULT_BROWSER_BRIDGE_PORT,
            page_url: None,
            extension_version: None,
        }
    }
}

impl BrowserBridgeStatus {
    /// Returns `true` when the Browser Bridge can immediately accept outbound actions.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        self.connected && self.ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_and_client_messages_match_json_wire_schema() {
        let ping = BridgeServerMessage::Ping {
            id: "p1".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&ping).ok(),
            Some(serde_json::json!({"type": "ping", "id": "p1"}))
        );

        let chat = BridgeServerMessage::SendChat {
            id: "c1".to_owned(),
            text: "hello".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&chat).ok(),
            Some(serde_json::json!({"type": "send_chat", "id": "c1", "text": "hello"}))
        );

        let mod_act = BridgeServerMessage::ModAction {
            id: "m1".to_owned(),
            action: BridgeModActionKind::Mute,
            target_user: Some("troll_user".to_owned()),
            target_nickname: Some("Troll 🔥".to_owned()),
            duration_seconds: Some(300),
            text: None,
        };
        assert_eq!(
            serde_json::to_value(&mod_act).ok(),
            Some(serde_json::json!({
                "type": "mod_action",
                "id": "m1",
                "action": "mute",
                "target_user": "troll_user",
                "target_nickname": "Troll 🔥",
                "duration_seconds": 300
            }))
        );

        let pin_act = BridgeServerMessage::ModAction {
            id: "m2".to_owned(),
            action: BridgeModActionKind::Pin,
            target_user: None,
            target_nickname: None,
            duration_seconds: None,
            text: Some("Bienvenidos al LIVE!".to_owned()),
        };
        assert_eq!(
            serde_json::to_value(&pin_act).ok(),
            Some(serde_json::json!({
                "type": "mod_action",
                "id": "m2",
                "action": "pin",
                "text": "Bienvenidos al LIVE!"
            }))
        );

        let hello: Option<BridgeClientMessage> = serde_json::from_str(
            r#"{"type":"hello","version":"2.0.0","page_url":"https://livecenter.tiktok.com/live_monitor?apply_mode=11","ready":true}"#,
        )
        .ok();
        assert_eq!(
            hello,
            Some(BridgeClientMessage::Hello {
                version: "2.0.0".to_owned(),
                page_url: "https://livecenter.tiktok.com/live_monitor?apply_mode=11".to_owned(),
                ready: true,
            })
        );

        let dom_ev: Option<BridgeClientMessage> = serde_json::from_str(
            r#"{"type":"dom_chat_event","user":"alice_live","nickname":"Alice","text":"hola!","timestamp":1700000000000,"is_mod":true}"#,
        )
        .ok();
        assert_eq!(
            dom_ev,
            Some(BridgeClientMessage::DomChatEvent {
                user: "alice_live".to_owned(),
                nickname: "Alice".to_owned(),
                text: "hola!".to_owned(),
                timestamp: Some(1_700_000_000_000),
                is_mod: true,
            })
        );

        let res: Option<BridgeClientMessage> =
            serde_json::from_str(r#"{"type":"action_result","id":"c1","ok":true,"error":null}"#)
                .ok();
        assert_eq!(
            res,
            Some(BridgeClientMessage::ActionResult {
                id: "c1".to_owned(),
                ok: true,
                error: None,
            })
        );
    }
}
