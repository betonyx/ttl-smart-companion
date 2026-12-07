//! Pluggable async [`SignatureProvider`] trait and concrete TikTok Live providers:
//! [`DirectLocalProvider`], [`EulerStreamProvider`], [`CustomSignerProvider`],
//! and [`MockSignatureProvider`].

mod custom;
mod direct;
mod eulerstream;
mod http_utils;

use std::collections::VecDeque;
use std::fmt;
use std::sync::Mutex;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::SignerError;

pub use custom::{CustomSignerProvider, HttpSignatureProvider};
pub use direct::DirectLocalProvider;
pub use eulerstream::{
    DEFAULT_EULERSTREAM_API_BASE, EulerStreamProvider, normalize_eulerstream_base_url,
};
pub use http_utils::{normalize_room_handle, redact_url_for_log};

/// Desktop browser User-Agent shared across room resolution, signer requests,
/// and WebSocket handshakes.
pub const DEFAULT_BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
    AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Signed WebSocket connection parameters returned by a [`SignatureProvider`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedSessionParams {
    /// Signed WebSocket (`ws://` or `wss://`) URL to connect to.
    pub ws_url: String,
    /// Optional HTTP headers (e.g. `User-Agent`, `Cookie`) required by the WS handshake.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// Platform numeric room ID when reported by the signer.
    pub room_id: Option<String>,
    /// Initial webcast cursor when reported by the signer.
    pub cursor: Option<String>,
}

impl fmt::Debug for SignedSessionParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let lower = k.to_ascii_lowercase();
                if lower.contains("cookie")
                    || lower.contains("auth")
                    || lower.contains("key")
                    || lower.contains("token")
                    || lower.contains("session")
                {
                    (k.as_str(), "[REDACTED]")
                } else {
                    (k.as_str(), v.as_str())
                }
            })
            .collect();
        f.debug_struct("SignedSessionParams")
            .field("ws_url", &self.ws_url)
            .field("headers", &redacted_headers)
            .field("room_id", &self.room_id)
            .field("cursor", &self.cursor)
            .finish()
    }
}

/// Pluggable async signer abstraction (SRS Section 4.4).
#[async_trait]
pub trait SignatureProvider: Send + Sync {
    /// Human-readable provider name for diagnostic logging.
    fn provider_name(&self) -> &'static str {
        "Custom"
    }

    /// Requests signed WebSocket connection parameters for `room_handle`.
    async fn sign_room_url(
        &self,
        room_handle: &str,
        cursor: Option<&str>,
    ) -> Result<SignedSessionParams, SignerError>;
}

/// Deterministic offline [`SignatureProvider`] for automated unit and integration tests.
#[derive(Debug)]
pub struct MockSignatureProvider {
    responses: Mutex<VecDeque<Result<SignedSessionParams, SignerError>>>,
    fallback: Result<SignedSessionParams, SignerError>,
    calls: Mutex<Vec<(String, Option<String>)>>,
}

impl MockSignatureProvider {
    /// Creates a mock provider that always returns `ws_url`.
    #[must_use]
    pub fn always_ok(ws_url: impl Into<String>, room_id: Option<String>) -> Self {
        let params = SignedSessionParams {
            ws_url: ws_url.into(),
            headers: Vec::new(),
            room_id,
            cursor: None,
        };
        Self {
            responses: Mutex::new(VecDeque::new()),
            fallback: Ok(params),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Creates a mock provider that yields each item in `script` in order, then repeats `fallback`.
    #[must_use]
    pub fn scripted(
        script: Vec<Result<SignedSessionParams, SignerError>>,
        fallback: Result<SignedSessionParams, SignerError>,
    ) -> Self {
        Self {
            responses: Mutex::new(script.into_iter().collect()),
            fallback,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Returns recorded `(room_handle, cursor)` calls made to this mock.
    #[must_use]
    pub fn recorded_calls(&self) -> Vec<(String, Option<String>)> {
        self.calls
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl SignatureProvider for MockSignatureProvider {
    fn provider_name(&self) -> &'static str {
        "Mock"
    }

    async fn sign_room_url(
        &self,
        room_handle: &str,
        cursor: Option<&str>,
    ) -> Result<SignedSessionParams, SignerError> {
        let normalized = normalize_room_handle(room_handle)?;
        if let Ok(mut calls) = self.calls.lock() {
            calls.push((normalized, cursor.map(ToOwned::to_owned)));
        }
        if let Ok(mut queue) = self.responses.lock()
            && let Some(next) = queue.pop_front()
        {
            return next;
        }
        self.fallback.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use prost::Message as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use url::Url;
    use zeroize::Zeroizing;

    use super::http_utils::{ParsedWebRoom, parse_tiktok_live_room_html};
    use super::*;
    use crate::actions::AuthSessionCookies;
    use crate::proto::WebcastResponse;

    async fn spawn_one_shot_http_server(
        path_suffix: &str,
        status_line: &'static str,
        extra_headers: &'static str,
        body: Vec<u8>,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}{path_suffix}");

        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request_text = String::from_utf8_lossy(&buf[..n]).into_owned();

            let response_head = format!(
                "HTTP/1.1 {status_line}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(response_head.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
            let _ = socket.shutdown().await;
            request_text
        });

        (url, handle)
    }

    async fn spawn_scripted_http_server(
        responses: Vec<(&'static str, &'static str, Vec<u8>)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");

        let handle = tokio::spawn(async move {
            let mut captured = Vec::with_capacity(responses.len());
            for (status_line, extra_headers, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                captured.push(String::from_utf8_lossy(&buf[..n]).into_owned());

                let response_head = format!(
                    "HTTP/1.1 {status_line}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(response_head.as_bytes()).await.unwrap();
                socket.write_all(&body).await.unwrap();
                let _ = socket.shutdown().await;
            }
            captured
        });

        (url, handle)
    }

    #[test]
    fn normalize_room_handle_strips_at_and_rejects_invalid() {
        assert_eq!(normalize_room_handle("@valeria_vr").unwrap(), "valeria_vr");
        assert_eq!(normalize_room_handle("  @g4p_  ").unwrap(), "g4p_");
        assert_eq!(normalize_room_handle("@@@tlacuache_").unwrap(), "tlacuache_");
        assert_eq!(normalize_room_handle("  creator.01 ").unwrap(), "creator.01");
        assert!(normalize_room_handle("").is_err());
        assert!(normalize_room_handle("@@@").is_err());
        assert!(normalize_room_handle("bad handle!").is_err());
    }

    #[test]
    fn normalize_eulerstream_base_url_upgrades_legacy_host_and_strips_deprecated_path() {
        assert_eq!(
            normalize_eulerstream_base_url("https://tiktok.eulerstream.com/webcast/fetch"),
            "https://api.eulerstream.com"
        );
        assert_eq!(
            normalize_eulerstream_base_url("https://api.eulerstream.com/webcast/fetch/"),
            "https://api.eulerstream.com"
        );
        assert_eq!(
            normalize_eulerstream_base_url(""),
            "https://api.eulerstream.com"
        );
    }

    #[test]
    fn provider_debug_redacts_api_keys_and_session_cookies() {
        let euler = EulerStreamProvider::new(
            "https://api.eulerstream.com",
            Some(Zeroizing::new("euler_secret_xyz_123".to_owned())),
        );
        let euler_dbg = format!("{euler:?}");
        assert!(!euler_dbg.contains("euler_secret_xyz_123"));
        assert!(euler_dbg.contains("[REDACTED]"));

        let custom = CustomSignerProvider::new(
            "http://127.0.0.1:8080/sign",
            Some(Zeroizing::new("custom_secret_456".to_owned())),
        );
        let custom_dbg = format!("{custom:?}");
        assert!(!custom_dbg.contains("custom_secret_456"));
        assert!(custom_dbg.contains("[REDACTED]"));

        let direct = DirectLocalProvider::new(Some(AuthSessionCookies::new(
            "sess_secret_789",
            "useast2a",
        )));
        let direct_dbg = format!("{direct:?}");
        assert!(!direct_dbg.contains("sess_secret_789"));
        assert!(direct_dbg.contains("[REDACTED]"));
    }

    #[test]
    fn redact_url_masks_api_keys_and_tokens() {
        let url = Url::parse(
            "https://api.eulerstream.com/webcast/rooms/123/connect?client_enter=true&apiKey=secret_123&msToken=tok_abc",
        )
        .unwrap();
        let redacted = redact_url_for_log(&url);
        assert!(redacted.contains("client_enter=true"));
        assert!(!redacted.contains("secret_123"));
        assert!(!redacted.contains("tok_abc"));
        assert!(redacted.contains("apiKey=%5BREDACTED%5D"));
    }

    #[test]
    fn parse_tiktok_live_html_extracts_active_room_id_and_detects_offline() {
        let live_html = r#"<html><head><script id="SIGI_STATE" type="application/json">{"LiveRoom":{"liveRoomUserInfo":{"user":{"uniqueId":"g4p_","roomId":"7441234567890123456"},"liveRoom":{"roomId":"7441234567890123456","status":2}}}}</script></head></html>"#;
        assert_eq!(
            parse_tiktok_live_room_html(live_html),
            ParsedWebRoom::Live {
                room_id: "7441234567890123456".to_owned()
            }
        );

        let offline_html = r#"<html><head><script id="SIGI_STATE" type="application/json">{"LiveRoom":{"liveRoomUserInfo":{"liveRoom":{"roomId":"7441234567890123456","status":4}}}}</script></head></html>"#;
        assert_eq!(
            parse_tiktok_live_room_html(offline_html),
            ParsedWebRoom::ConfirmedOffline
        );

        let waf_html = "<html><body>Please complete captcha</body></html>";
        assert_eq!(
            parse_tiktok_live_room_html(waf_html),
            ParsedWebRoom::Unresolved
        );
    }

    #[tokio::test]
    async fn direct_local_provider_resolves_api_live_json_without_hitting_html() {
        let api_json =
            br#"{"data":{"user":{"roomId":"7445556667778889990"},"liveRoom":{"status":2}},"statusCode":0}"#
                .to_vec();
        let (web_base, web_server) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/json\r\nSet-Cookie: ttwid=web_ttwid_json; Path=/\r\n",
            api_json,
        )
        .await;

        let mut route_params = BTreeMap::new();
        route_params.insert("room_id".to_owned(), "7445556667778889990".to_owned());
        route_params.insert("wrss".to_owned(), "direct_sig_json".to_owned());
        let proto = WebcastResponse {
            cursor: "cur_direct_json".to_owned(),
            internal_ext: "ext_direct_json".to_owned(),
            route_params,
            push_server: "wss://webcast16-ws-c-useast2a.tiktok.com/webcast/im/push/v2/".to_owned(),
            ..Default::default()
        };
        let (webcast_base, webcast_server) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/x-protobuf\r\nSet-Cookie: msToken=ms_direct_99; Path=/\r\n",
            proto.encode_to_vec(),
        )
        .await;

        let provider = DirectLocalProvider::new(Some(AuthSessionCookies::new(
            "local_sess_123",
            "useast2a",
        )))
        .with_base_urls(web_base, webcast_base);

        let params = provider.sign_room_url("  @g4p_ ", None).await.unwrap();
        let web_req = web_server.await.unwrap();
        let webcast_req = webcast_server.await.unwrap();

        assert!(web_req.starts_with("GET /api-live/user/room/?aid=1988&sourceType=54&uniqueId=g4p_ HTTP/1.1"));
        assert!(webcast_req.starts_with("GET /webcast/im/fetch/?"));
        assert_eq!(params.room_id.as_deref(), Some("7445556667778889990"));
        assert_eq!(params.cursor.as_deref(), Some("cur_direct_json"));
    }

    #[tokio::test]
    async fn direct_local_provider_returns_room_offline_when_api_live_json_status_is_4() {
        let offline_json =
            br#"{"data":{"user":{"roomId":""},"liveRoom":{"status":4}},"statusCode":0}"#.to_vec();
        let (web_base, _) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/json\r\n",
            offline_json,
        )
        .await;

        let provider = DirectLocalProvider::new(None).with_base_urls(web_base, "http://127.0.0.1:9");
        let err = provider.sign_room_url("@g4p_", None).await.unwrap_err();
        assert_eq!(err, SignerError::RoomOffline("g4p_".to_owned()));
    }

    #[tokio::test]
    async fn direct_local_provider_classifies_waf_captcha_as_direct_blocked_never_offline() {
        let waf_html = br#"<html><body>{"slardarClient":"SlardarWAF"} captcha</body></html>"#.to_vec();
        let (web_base, _) = spawn_scripted_http_server(vec![
            ("200 OK", "Content-Type: text/html\r\n", waf_html.clone()),
            ("200 OK", "Content-Type: text/html\r\n", waf_html),
        ])
        .await;

        let provider = DirectLocalProvider::new(None).with_base_urls(web_base, "http://127.0.0.1:9");
        let err = provider.sign_room_url("@g4p_", None).await.unwrap_err();
        assert_eq!(err.code(), "TIKTOK_DIRECT_BLOCKED");
    }

    #[tokio::test]
    async fn eulerstream_provider_resolves_api_live_room_and_calls_webcast_fetch_without_room_info() {
        let api_json =
            br#"{"data":{"user":{"roomId":"7449876543210987654"},"liveRoom":{"status":2}},"statusCode":0}"#
                .to_vec();
        let (web_base, _) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/json\r\n",
            api_json,
        )
        .await;

        let mut route_params = BTreeMap::new();
        route_params.insert("room_id".to_owned(), "7449876543210987654".to_owned());
        let proto = WebcastResponse {
            cursor: "cur_euler_v7".to_owned(),
            route_params,
            push_server: "wss://webcast16-ws-c-useast2a.tiktok.com/webcast/im/push/v2/".to_owned(),
            ..Default::default()
        };
        let (euler_base, euler_server) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/octet-stream\r\nx-room-id: 7449876543210987654\r\n",
            proto.encode_to_vec(),
        )
        .await;

        let provider = EulerStreamProvider::new(
            format!("{euler_base}/webcast/fetch"),
            Some(Zeroizing::new("euler_api_key_secret_42".to_owned())),
        )
        .with_tiktok_web_base_url(web_base);

        let params = provider.sign_room_url("@tlacuache_", None).await.unwrap();
        let euler_req = euler_server.await.unwrap();
        assert!(euler_req.starts_with("GET /webcast/fetch?"));
        assert!(euler_req.contains("room_id=7449876543210987654"));
        assert!(!euler_req.contains("unique_id="));
        assert_eq!(params.room_id.as_deref(), Some("7449876543210987654"));
    }

    #[tokio::test]
    async fn custom_signer_parses_nested_json_payload_with_tokens() {
        let body = br#"{
            "response": {
                "signedUrl": "wss://ws.custom.local/?room_id=744000111222",
                "roomId": "744000111222",
                "cursor": "c_json_1",
                "ttwid": "ttwid_json_val",
                "msToken": "ms_json_val"
            }
        }"#
        .to_vec();
        let (url, server) = spawn_one_shot_http_server(
            "/sign",
            "200 OK",
            "Content-Type: application/json\r\n",
            body,
        )
        .await;

        let signer = CustomSignerProvider::new(url, Some(Zeroizing::new("local_key_1".to_owned())));
        let params = signer.sign_room_url("g4p_", None).await.unwrap();
        let req = server.await.unwrap();
        assert!(req.to_ascii_lowercase().contains("x-api-key: local_key_1"));
        assert_eq!(params.ws_url, "wss://ws.custom.local/?room_id=744000111222");
        assert_eq!(params.room_id.as_deref(), Some("744000111222"));
    }
}
