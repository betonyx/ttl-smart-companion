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
    /// Temporarily mute a viewer.
    Mute,
    /// Permanently ban a viewer.
    Ban,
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
    /// Post a chat message through the active TikTok Live composer DOM.
    SendChat {
        /// Correlation identifier.
        id: String,
        /// Chat text to send.
        text: String,
    },
    /// Execute a moderation action via the TikTok Live page DOM (if supported).
    ModAction {
        /// Correlation identifier.
        id: String,
        /// Moderation action kind (`mute` or `ban`).
        action: BridgeModActionKind,
        /// Target viewer username or identifier.
        username: String,
        /// Optional mute duration in seconds.
        #[serde(skip_serializing_if = "Option::is_none")]
        duration_secs: Option<u32>,
    },
}

/// Messages sent from the Chromium MV3 Browser Bridge extension to the Rust core server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeClientMessage {
    /// Initial handshake and periodic page readiness update from the content script.
    Hello {
        /// Extension protocol version (e.g. `"1.0"`).
        version: String,
        /// Active TikTok Live page URL.
        page_url: String,
        /// `true` when the live chat composer is present and usable.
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
}

/// Observable Browser Bridge connection status exposed to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserBridgeStatus {
    /// `true` when an authenticated MV3 extension WebSocket client is connected.
    pub connected: bool,
    /// `true` when the connected client reported `hello.ready == true` on a TikTok Live page.
    pub ready: bool,
    /// Configured loopback port (`127.0.0.1:<port>`).
    pub port: u16,
    /// Last reported TikTok Live page URL from the extension.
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
            serde_json::to_value(&ping).unwrap(),
            serde_json::json!({"type": "ping", "id": "p1"})
        );

        let chat = BridgeServerMessage::SendChat {
            id: "c1".to_owned(),
            text: "hello".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&chat).unwrap(),
            serde_json::json!({"type": "send_chat", "id": "c1", "text": "hello"})
        );

        let mod_act = BridgeServerMessage::ModAction {
            id: "m1".to_owned(),
            action: BridgeModActionKind::Mute,
            username: "troll_user".to_owned(),
            duration_secs: Some(300),
        };
        assert_eq!(
            serde_json::to_value(&mod_act).unwrap(),
            serde_json::json!({
                "type": "mod_action",
                "id": "m1",
                "action": "mute",
                "username": "troll_user",
                "duration_secs": 300
            })
        );

        let hello: BridgeClientMessage = serde_json::from_str(
            r#"{"type":"hello","version":"1.0","page_url":"https://www.tiktok.com/@creator/live","ready":true}"#,
        )
        .unwrap();
        assert_eq!(
            hello,
            BridgeClientMessage::Hello {
                version: "1.0".to_owned(),
                page_url: "https://www.tiktok.com/@creator/live".to_owned(),
                ready: true,
            }
        );

        let res: BridgeClientMessage =
            serde_json::from_str(r#"{"type":"action_result","id":"c1","ok":true,"error":null}"#)
                .unwrap();
        assert_eq!(
            res,
            BridgeClientMessage::ActionResult {
                id: "c1".to_owned(),
                ok: true,
                error: None,
            }
        );
    }
}
