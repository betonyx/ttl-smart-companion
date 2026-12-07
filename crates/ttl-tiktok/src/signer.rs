//! Pluggable async [`SignatureProvider`] trait and three concrete providers:
//!
//! 1. [`DirectLocalProvider`] — 100% independent local mode (TikTok web room resolution
//!    + direct `webcast/im/fetch` Protobuf -> `wss://` handshake, zero third-party SaaS).
//! 2. [`EulerStreamProvider`] — Current `TikTokLive` v7 EulerStream contract:
//!    resolves `room_id` via TikTok's `/api-live/user/room/` JSON API, then calls
//!    `GET https://api.eulerstream.com/webcast/fetch?client=ttlive-python&room_id={room_id}&platform=web&client_enter=true`
//!    (sending exclusively `room_id` when resolved, or exclusively `unique_id` when unresolved,
//!    never both simultaneously) with optional `x-api-key` header and `x-set-tt-cookie` / `Set-Cookie` forwarding.
//! 3. [`CustomSignerProvider`] — Self-hosted / custom signer URLs supporting both
//!    binary Protobuf `WebcastResponse` and JSON responses with optional `x-api-key`.
//! 4. [`MockSignatureProvider`] — Deterministic offline provider for automated tests.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use prost::Message as _;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};
use url::Url;
use zeroize::Zeroizing;

use crate::actions::AuthSessionCookies;
use crate::error::SignerError;
use crate::proto::WebcastResponse;

/// Desktop browser User-Agent shared across room resolution, signer requests,
/// and WebSocket handshakes so TikTok anti-bot checks see a consistent client.
pub const DEFAULT_BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
    AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Default EulerStream 2026 API base URL.
pub const DEFAULT_EULERSTREAM_API_BASE: &str = "https://api.eulerstream.com";

const DEFAULT_TIKTOK_WEB_BASE: &str = "https://www.tiktok.com";
const DEFAULT_TIKTOK_WEBCAST_BASE: &str = "https://webcast.tiktok.com";
const MAX_ERROR_SNIPPET_BYTES: usize = 256;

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
    /// Human-readable provider name for diagnostic logging (e.g. `DirectLocal`, `EulerStream`).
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

/// Normalizes a TikTok room handle by trimming whitespace and stripping leading `@`.
pub fn normalize_room_handle(raw: &str) -> Result<String, SignerError> {
    let trimmed = raw.trim().trim_start_matches('@').trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        return Err(SignerError::InvalidHandle(raw.to_owned()));
    }
    Ok(trimmed.to_owned())
}

/// Returns a redacted URL string safe for `tracing` logs and `SystemHealth` alerts,
/// masking any API keys, tokens, cookies, or credentials in query parameters.
#[must_use]
pub fn redact_url_for_log(url: &Url) -> String {
    let mut sanitized = url.clone();
    let _ = sanitized.set_username("");
    let _ = sanitized.set_password(None);

    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| {
            let key_lower = k.to_ascii_lowercase();
            let sensitive = key_lower.contains("key")
                || key_lower.contains("token")
                || key_lower.contains("jwt")
                || key_lower.contains("secret")
                || key_lower.contains("auth")
                || key_lower.contains("cookie")
                || key_lower.contains("session")
                || key_lower.contains("pass");
            if sensitive {
                (k.into_owned(), "[REDACTED]".to_owned())
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();

    if pairs.is_empty() {
        sanitized.set_query(None);
    } else {
        let mut qp = sanitized.query_pairs_mut();
        qp.clear();
        for (k, v) in pairs {
            qp.append_pair(&k, &v);
        }
    }
    sanitized.to_string()
}

/// Normalizes an EulerStream API base URL, defaulting to `https://api.eulerstream.com`,
/// upgrading legacy `tiktok.eulerstream.com` hosts, and stripping deprecated
/// `/webcast/fetch` or `/webcast/room_info` path suffixes.
#[must_use]
pub fn normalize_eulerstream_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_EULERSTREAM_API_BASE.to_owned();
    }

    let Ok(mut url) = Url::parse(trimmed) else {
        return trimmed.to_owned();
    };

    if url
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("tiktok.eulerstream.com"))
    {
        let _ = url.set_host(Some("api.eulerstream.com"));
    }

    let stripped_path = {
        let path = url.path().trim_end_matches('/');
        path.strip_suffix("/webcast/fetch")
            .or_else(|| path.strip_suffix("/webcast/room_info"))
            .or_else(|| path.strip_suffix("/webcast/rooms"))
            .unwrap_or(path)
            .to_owned()
    };
    url.set_path(&stripped_path);
    url.set_query(None);
    url.set_fragment(None);

    url.to_string().trim_end_matches('/').to_owned()
}

fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(DEFAULT_BROWSER_USER_AGENT)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Sanitizes and truncates a response body snippet for safe diagnostic logging.
fn truncate_body_snippet(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "<empty body>".to_owned();
    }
    if trimmed.len() <= MAX_ERROR_SNIPPET_BYTES {
        return trimmed.to_owned();
    }
    let mut end = MAX_ERROR_SNIPPET_BYTES;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &trimmed[..end])
}

/// Returns `true` only when a non-2xx signer response explicitly confirms the
/// creator/room is offline (never for generic HTTP 404/route-not-found errors).
fn is_explicit_offline_payload(body: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.starts_with('<') {
        return false;
    }

    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return false;
    };

    if val.get("isLive").and_then(serde_json::Value::as_bool) == Some(false)
        || val.get("is_live").and_then(serde_json::Value::as_bool) == Some(false)
    {
        return true;
    }

    let candidate_strings = [
        val.get("error").and_then(serde_json::Value::as_str),
        val.get("message").and_then(serde_json::Value::as_str),
        val.get("code").and_then(serde_json::Value::as_str),
        val.get("status").and_then(serde_json::Value::as_str),
        val.pointer("/data/message")
            .and_then(serde_json::Value::as_str),
        val.pointer("/response/message")
            .and_then(serde_json::Value::as_str),
    ];

    for text in candidate_strings.into_iter().flatten() {
        let lower = text.to_ascii_lowercase();
        if lower.contains("cannot get")
            || lower.contains("route not found")
            || lower.contains("endpoint not found")
            || lower.contains(" dne")
            || lower.ends_with("dne")
        {
            return false;
        }
        if lower.contains("not_live")
            || lower.contains("live_not_found")
            || lower.contains("room_offline")
            || lower.contains("user is not live")
            || lower.contains("not currently live")
            || lower.contains("room is offline")
            || lower.contains("stream is offline")
            || lower.contains("user is offline")
            || lower == "offline"
        {
            return true;
        }
    }

    false
}

enum RoomWebResolution {
    Live {
        room_id: String,
        cookies: BTreeMap<String, String>,
    },
    ConfirmedOffline,
    Blocked {
        status: u16,
        reason: String,
        cookies: BTreeMap<String, String>,
    },
    Transient {
        reason: String,
        cookies: BTreeMap<String, String>,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedWebRoom {
    Live { room_id: String },
    ConfirmedOffline,
    Unresolved,
}

async fn fetch_room_from_tiktok_api_json(
    client: &reqwest::Client,
    base_url: &str,
    unique_id: &str,
    initial_cookies: &BTreeMap<String, String>,
) -> RoomWebResolution {
    let mut cookies = initial_cookies.clone();
    let trimmed_base = base_url.trim_end_matches('/');
    let Ok(mut api_url) = Url::parse(&format!("{trimmed_base}/api-live/user/room/")) else {
        return RoomWebResolution::Blocked {
            status: 0,
            reason: format!("invalid TikTok web base URL: {trimmed_base}"),
            cookies,
        };
    };
    {
        let mut pairs = api_url.query_pairs_mut();
        pairs.append_pair("aid", "1988");
        pairs.append_pair("sourceType", "54");
        pairs.append_pair("uniqueId", unique_id);
    }
    let redacted = redact_url_for_log(&api_url);

    let mut req = client
        .get(api_url)
        .header(reqwest::header::ACCEPT, "application/json, text/plain, */*")
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header(reqwest::header::REFERER, format!("{trimmed_base}/"));

    if let Some(cookie_header) = format_cookie_header(&cookies) {
        req = req.header(reqwest::header::COOKIE, cookie_header);
    }

    let response = match req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            let safe_err = err.without_url();
            warn!(
                endpoint = %redacted,
                error = %safe_err,
                "TikTok /api-live/user/room/ JSON request failed"
            );
            return RoomWebResolution::Transient {
                reason: format!("request to {redacted} failed: {safe_err}"),
                cookies,
            };
        }
    };

    let status = response.status();
    collect_cookies_from_headers(response.headers(), &mut cookies);

    let body = match response.text().await {
        Ok(text) => text,
        Err(err) => {
            warn!(
                status = status.as_u16(),
                endpoint = %redacted,
                error = %err,
                "Failed reading TikTok /api-live/user/room/ response body"
            );
            return RoomWebResolution::Transient {
                reason: format!("failed reading body from {redacted}: {err}"),
                cookies,
            };
        }
    };

    if status.is_server_error() {
        let snippet = truncate_body_snippet(&body);
        warn!(
            status = status.as_u16(),
            endpoint = %redacted,
            body_snippet = %snippet,
            "TikTok /api-live/user/room/ returned 5xx"
        );
        return RoomWebResolution::Transient {
            reason: format!("HTTP {status} from {redacted}: {snippet}"),
            cookies,
        };
    }

    if !status.is_success() {
        let snippet = truncate_body_snippet(&body);
        warn!(
            status = status.as_u16(),
            endpoint = %redacted,
            body_snippet = %snippet,
            "TikTok /api-live/user/room/ returned non-2xx"
        );
        return RoomWebResolution::Blocked {
            status: status.as_u16(),
            reason: format!("TikTok /api-live/user/room/ returned HTTP {status}: {snippet}"),
            cookies,
        };
    }

    match parse_tiktok_api_live_room_json(&body) {
        ParsedWebRoom::Live { room_id } => {
            debug!(
                room = %unique_id,
                room_id = %room_id,
                cookie_count = cookies.len(),
                "Resolved active TikTok Live room_id from /api-live/user/room/ JSON"
            );
            RoomWebResolution::Live { room_id, cookies }
        }
        ParsedWebRoom::ConfirmedOffline => {
            info!(
                room = %unique_id,
                endpoint = %redacted,
                "TikTok /api-live/user/room/ JSON confirmed room is offline (status=4)"
            );
            RoomWebResolution::ConfirmedOffline
        }
        ParsedWebRoom::Unresolved => {
            let snippet = truncate_body_snippet(&body);
            warn!(
                status = status.as_u16(),
                endpoint = %redacted,
                body_snippet = %snippet,
                "TikTok /api-live/user/room/ did not contain roomId (falling back to live HTML)"
            );
            RoomWebResolution::Blocked {
                status: status.as_u16(),
                reason: format!("TikTok /api-live/user/room/ WAF/captcha or missing roomId: {snippet}"),
                cookies,
            }
        }
    }
}

/// Parses TikTok's `/api-live/user/room/` JSON payload (`data.user.roomId` and `data.liveRoom.status`).
fn parse_tiktok_api_live_room_json(body: &str) -> ParsedWebRoom {
    let trimmed = body.trim();
    if !trimmed.starts_with('{') {
        return ParsedWebRoom::Unresolved;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return ParsedWebRoom::Unresolved;
    };

    let live_room = val.pointer("/data/liveRoom");
    let user_obj = val.pointer("/data/user");

    let status = live_room
        .and_then(|lr| lr.get("status"))
        .and_then(serde_json::Value::as_i64)
        .or_else(|| {
            user_obj
                .and_then(|u| u.get("status"))
                .and_then(serde_json::Value::as_i64)
        });

    if status == Some(4) {
        return ParsedWebRoom::ConfirmedOffline;
    }

    let room_id = user_obj
        .and_then(|u| extract_string_or_number(u, &["roomId", "room_id"]))
        .or_else(|| {
            live_room.and_then(|lr| extract_string_or_number(lr, &["roomId", "room_id", "id_str", "id"]))
        });

    if let Some(id) = room_id
        && is_valid_room_id(&id)
    {
        return ParsedWebRoom::Live { room_id: id };
    }

    ParsedWebRoom::Unresolved
}

async fn fetch_room_from_tiktok_web(
    client: &reqwest::Client,
    base_url: &str,
    unique_id: &str,
    initial_cookies: &BTreeMap<String, String>,
) -> RoomWebResolution {
    let mut cookies = initial_cookies.clone();
    let trimmed_base = base_url.trim_end_matches('/');
    let live_url_str = format!("{trimmed_base}/@{unique_id}/live");
    let Ok(live_url) = Url::parse(&live_url_str) else {
        return RoomWebResolution::Blocked {
            status: 0,
            reason: format!("invalid TikTok web base URL: {trimmed_base}"),
            cookies,
        };
    };
    let redacted = redact_url_for_log(&live_url);

    let mut req = client
        .get(live_url)
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header(reqwest::header::REFERER, format!("{trimmed_base}/"))
        .header("Sec-Fetch-Dest", "document")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Site", "same-origin");

    if let Some(cookie_header) = format_cookie_header(&cookies) {
        req = req.header(reqwest::header::COOKIE, cookie_header);
    }

    let response = match req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            let safe_err = err.without_url();
            warn!(
                endpoint = %redacted,
                error = %safe_err,
                "TikTok web room-ID resolution request failed"
            );
            return RoomWebResolution::Transient {
                reason: format!("request to {redacted} failed: {safe_err}"),
                cookies,
            };
        }
    };

    let status = response.status();
    collect_cookies_from_headers(response.headers(), &mut cookies);

    let body = match response.text().await {
        Ok(text) => text,
        Err(err) => {
            warn!(
                status = status.as_u16(),
                endpoint = %redacted,
                error = %err,
                "Failed reading TikTok web room page body"
            );
            return RoomWebResolution::Transient {
                reason: format!("failed reading body from {redacted}: {err}"),
                cookies,
            };
        }
    };

    if status.is_server_error() {
        let snippet = truncate_body_snippet(&body);
        warn!(
            status = status.as_u16(),
            endpoint = %redacted,
            body_snippet = %snippet,
            "TikTok web returned 5xx"
        );
        return RoomWebResolution::Transient {
            reason: format!("HTTP {status} from {redacted}: {snippet}"),
            cookies,
        };
    }

    if !status.is_success() {
        let snippet = truncate_body_snippet(&body);
        warn!(
            status = status.as_u16(),
            endpoint = %redacted,
            body_snippet = %snippet,
            "TikTok web room-ID resolution returned non-2xx"
        );
        return RoomWebResolution::Blocked {
            status: status.as_u16(),
            reason: format!("TikTok web returned HTTP {status}: {snippet}"),
            cookies,
        };
    }

    match parse_tiktok_live_room_html(&body) {
        ParsedWebRoom::Live { room_id } => {
            debug!(
                room = %unique_id,
                room_id = %room_id,
                cookie_count = cookies.len(),
                "Resolved active TikTok Live room_id from web page"
            );
            RoomWebResolution::Live { room_id, cookies }
        }
        ParsedWebRoom::ConfirmedOffline => {
            info!(
                room = %unique_id,
                endpoint = %redacted,
                "TikTok web page explicitly confirmed room is offline"
            );
            RoomWebResolution::ConfirmedOffline
        }
        ParsedWebRoom::Unresolved => {
            let snippet = truncate_body_snippet(&body);
            warn!(
                status = status.as_u16(),
                endpoint = %redacted,
                body_snippet = %snippet,
                "TikTok web page did not contain parseable LiveRoom state (possible WAF/captcha)"
            );
            RoomWebResolution::Blocked {
                status: status.as_u16(),
                reason: format!("WAF/captcha or non-room HTML response: {snippet}"),
                cookies,
            }
        }
    }
}

/// 100% independent local [`SignatureProvider`] with zero third-party SaaS dependency.
///
/// 1. Resolves `room_id` and `ttwid`/`msToken` cookies from `https://www.tiktok.com/@{handle}/live`
///    (attaching local `sessionid` cookies when Authenticated mode is enabled).
/// 2. Calls `https://webcast.tiktok.com/webcast/im/fetch/` directly to obtain the initial
///    `WebcastResponse` Protobuf (`push_server`, `route_params`, `cursor`, `internal_ext`).
/// 3. Builds the parameterized `wss://` URL and forwards merged cookies to `tokio-tungstenite`.
/// 4. Returns [`SignerError::DirectBlocked`] if TikTok enforces WAF/captcha/403/429 (never masked
///    as `RoomOffline`).
#[derive(Clone)]
pub struct DirectLocalProvider {
    tiktok_web_base_url: String,
    webcast_base_url: String,
    session_cookies: Option<AuthSessionCookies>,
    client: reqwest::Client,
}

impl fmt::Debug for DirectLocalProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectLocalProvider")
            .field("tiktok_web_base_url", &self.tiktok_web_base_url)
            .field("webcast_base_url", &self.webcast_base_url)
            .field("session_cookies", &self.session_cookies)
            .finish_non_exhaustive()
    }
}

impl DirectLocalProvider {
    /// Creates a new independent direct local TikTok Live provider.
    #[must_use]
    pub fn new(session_cookies: Option<AuthSessionCookies>) -> Self {
        Self {
            tiktok_web_base_url: DEFAULT_TIKTOK_WEB_BASE.to_owned(),
            webcast_base_url: DEFAULT_TIKTOK_WEBCAST_BASE.to_owned(),
            session_cookies,
            client: build_http_client(),
        }
    }

    /// Overrides the TikTok web and Webcast base URLs (for deterministic local tests).
    #[must_use]
    pub fn with_base_urls(
        mut self,
        tiktok_web_base_url: impl Into<String>,
        webcast_base_url: impl Into<String>,
    ) -> Self {
        self.tiktok_web_base_url = tiktok_web_base_url.into();
        self.webcast_base_url = webcast_base_url.into();
        self
    }

    fn seed_cookies(&self) -> BTreeMap<String, String> {
        let mut cookies = BTreeMap::new();
        if let Some(auth) = &self.session_cookies {
            let sid = auth.session_id.trim();
            if !sid.is_empty() {
                cookies.insert("sessionid".to_owned(), sid.to_owned());
            }
            let idc = auth.tt_target_idc.trim();
            if !idc.is_empty() {
                cookies.insert("tt-target-idc".to_owned(), idc.to_owned());
            }
        }
        cookies
    }
}

#[async_trait]
impl SignatureProvider for DirectLocalProvider {
    fn provider_name(&self) -> &'static str {
        "DirectLocal"
    }

    async fn sign_room_url(
        &self,
        room_handle: &str,
        cursor: Option<&str>,
    ) -> Result<SignedSessionParams, SignerError> {
        let unique_id = normalize_room_handle(room_handle)?;
        let initial_cookies = self.seed_cookies();

        // Step 1a: Query TikTok's JSON room resolution API first to avoid SlardarWAF HTML blocks.
        let (room_id, mut cookies) = match fetch_room_from_tiktok_api_json(
            &self.client,
            &self.tiktok_web_base_url,
            &unique_id,
            &initial_cookies,
        )
        .await
        {
            RoomWebResolution::Live { room_id, cookies } => (room_id, cookies),
            RoomWebResolution::ConfirmedOffline => {
                return Err(SignerError::RoomOffline(unique_id));
            }
            json_fallback => {
                let (json_blocked, json_cookies) = match json_fallback {
                    RoomWebResolution::Blocked {
                        status,
                        reason,
                        cookies,
                    } => (Some((status, reason)), cookies),
                    RoomWebResolution::Transient { cookies, .. } => (None, cookies),
                    RoomWebResolution::Live { .. } | RoomWebResolution::ConfirmedOffline => {
                        unreachable!()
                    }
                };

                // Step 1b: Fall back to scraping /@{handle}/live HTML only if JSON API failed or omitted roomId.
                match fetch_room_from_tiktok_web(
                    &self.client,
                    &self.tiktok_web_base_url,
                    &unique_id,
                    &json_cookies,
                )
                .await
                {
                    RoomWebResolution::Live { room_id, cookies } => (room_id, cookies),
                    RoomWebResolution::ConfirmedOffline => {
                        return Err(SignerError::RoomOffline(unique_id));
                    }
                    RoomWebResolution::Blocked { status, reason, .. } => {
                        return Err(SignerError::DirectBlocked { status, reason });
                    }
                    RoomWebResolution::Transient { reason, .. } => {
                        if let Some((status, block_reason)) = json_blocked {
                            return Err(SignerError::DirectBlocked {
                                status,
                                reason: block_reason,
                            });
                        }
                        return Err(SignerError::Transient(reason));
                    }
                }
            }
        };

        // Step 2: Direct local Webcast im/fetch request for initial WebcastResponse Protobuf.
        let webcast_base = self.webcast_base_url.trim_end_matches('/');
        let mut fetch_url = Url::parse(&format!("{webcast_base}/webcast/im/fetch/"))
            .map_err(|err| SignerError::InvalidEndpoint(err.to_string()))?;
        {
            let mut pairs = fetch_url.query_pairs_mut();
            pairs.append_pair("aid", "1988");
            pairs.append_pair("app_name", "tiktok_web");
            pairs.append_pair("app_language", "en");
            pairs.append_pair("browser_language", "en-US");
            pairs.append_pair("browser_name", "Mozilla");
            pairs.append_pair("browser_online", "true");
            pairs.append_pair("browser_platform", "Win32");
            pairs.append_pair("browser_version", "5.0 (Windows)");
            pairs.append_pair("cookie_enabled", "true");
            pairs.append_pair("device_platform", "web_pc");
            pairs.append_pair("room_id", &room_id);
            pairs.append_pair("cursor", cursor.unwrap_or(""));
            pairs.append_pair("resp_content_type", "protobuf");
            pairs.append_pair("version_code", "180800");
            pairs.append_pair("webcast_sdk_version", "1.3.0");
            pairs.append_pair("update_version_code", "1.3.0");
        }
        let redacted_fetch = redact_url_for_log(&fetch_url);

        let web_origin = self.tiktok_web_base_url.trim_end_matches('/');
        let mut req = self
            .client
            .get(fetch_url)
            .header(reqwest::header::ACCEPT, "application/x-protobuf, */*")
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .header(reqwest::header::ORIGIN, web_origin)
            .header(
                reqwest::header::REFERER,
                format!("{web_origin}/@{unique_id}/live"),
            );
        if let Some(cookie_header) = format_cookie_header(&cookies) {
            req = req.header(reqwest::header::COOKIE, cookie_header);
        }

        let response = req.send().await.map_err(|err| {
            let safe_err = err.without_url();
            warn!(
                endpoint = %redacted_fetch,
                error = %safe_err,
                "Direct local TikTok webcast/im/fetch request failed"
            );
            SignerError::Transient(format!("request to {redacted_fetch} failed: {safe_err}"))
        })?;

        let status = response.status();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        collect_cookies_from_headers(response.headers(), &mut cookies);

        if status.is_server_error() {
            let body = response.text().await.unwrap_or_default();
            let snippet = truncate_body_snippet(&body);
            warn!(
                status = status.as_u16(),
                endpoint = %redacted_fetch,
                body_snippet = %snippet,
                "Direct local webcast/im/fetch returned 5xx"
            );
            return Err(SignerError::Transient(format!(
                "HTTP {status} from {redacted_fetch}: {snippet}"
            )));
        }

        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let snippet = truncate_body_snippet(&body);
            warn!(
                status = status.as_u16(),
                endpoint = %redacted_fetch,
                body_snippet = %snippet,
                "Direct local webcast/im/fetch blocked or rejected"
            );
            return Err(SignerError::DirectBlocked {
                status: status.as_u16(),
                reason: format!("webcast/im/fetch returned HTTP {status}: {snippet}"),
            });
        }

        let bytes = response.bytes().await.map_err(|err| {
            SignerError::Transient(format!("failed reading body from {redacted_fetch}: {err}"))
        })?;

        if bytes.is_empty() {
            warn!(
                status = status.as_u16(),
                endpoint = %redacted_fetch,
                "Direct local webcast/im/fetch returned empty Protobuf body"
            );
            return Err(SignerError::DirectBlocked {
                status: status.as_u16(),
                reason: "TikTok webcast/im/fetch returned an empty Protobuf response".to_owned(),
            });
        }

        let trimmed_start = bytes.iter().copied().find(|b| !b.is_ascii_whitespace());
        if content_type.contains("text/html") || trimmed_start == Some(b'<') {
            let preview = String::from_utf8_lossy(&bytes);
            let snippet = truncate_body_snippet(&preview);
            warn!(
                status = status.as_u16(),
                endpoint = %redacted_fetch,
                body_snippet = %snippet,
                "Direct local webcast/im/fetch returned WAF/captcha HTML"
            );
            return Err(SignerError::DirectBlocked {
                status: status.as_u16(),
                reason: format!("TikTok webcast/im/fetch returned WAF/captcha HTML: {snippet}"),
            });
        }

        let resp = WebcastResponse::decode(bytes.as_ref()).map_err(|err| {
            let preview = String::from_utf8_lossy(&bytes);
            let snippet = truncate_body_snippet(&preview);
            warn!(
                status = status.as_u16(),
                endpoint = %redacted_fetch,
                body_snippet = %snippet,
                error = %err,
                "Direct local webcast/im/fetch returned non-Protobuf payload"
            );
            SignerError::DirectBlocked {
                status: status.as_u16(),
                reason: format!(
                    "TikTok webcast/im/fetch returned unparseable Protobuf ({err}): {snippet}"
                ),
            }
        })?;

        if resp.push_server.trim().is_empty() {
            warn!(
                status = status.as_u16(),
                endpoint = %redacted_fetch,
                room_id = %room_id,
                "Direct local webcast/im/fetch returned empty push_server"
            );
            return Err(SignerError::DirectBlocked {
                status: status.as_u16(),
                reason: "TikTok webcast/im/fetch returned empty push_server (unsigned request blocked)"
                    .to_owned(),
            });
        }

        let resolved_room_id = resp
            .route_params
            .get("room_id")
            .cloned()
            .filter(|id| !id.is_empty())
            .or(Some(room_id));
        let next_cursor = (!resp.cursor.is_empty()).then_some(resp.cursor);
        let internal_ext = (!resp.internal_ext.is_empty()).then_some(resp.internal_ext);

        let ws_url = build_ws_url_from_push_server(
            &resp.push_server,
            &resp.route_params,
            resolved_room_id.as_deref(),
            next_cursor.as_deref(),
            internal_ext.as_deref(),
        )?;

        let headers = finalize_ws_headers(BTreeMap::new(), &cookies);
        Ok(SignedSessionParams {
            ws_url,
            headers,
            room_id: resolved_room_id,
            cursor: next_cursor,
        })
    }
}

/// First-class provider for EulerStream's `TikTokLive` v7 API (`https://api.eulerstream.com`).
///
/// 1. Resolves numeric `room_id` via TikTok's `/api-live/user/room/` JSON endpoint
///    (bypassing `SlardarWAF` HTML blocks, with `/@{handle}/live` fallback).
///    Returns [`SignerError::RoomOffline`] when `data.liveRoom.status == 4`.
/// 2. Calls `GET {base}/webcast/fetch?client=ttlive-python&room_id={room_id}&unique_id={handle}&user_agent=...&platform=web&client_enter=true`
///    with optional `x-api-key` header (stored in `Zeroizing<String>`).
/// 3. Parses the returned `WebcastResponse` Protobuf (or JSON payload) and forwards
///    `x-set-tt-cookie` / `Set-Cookie` headers to the WebSocket handshake.
#[derive(Clone)]
pub struct EulerStreamProvider {
    base_url: String,
    tiktok_web_base_url: String,
    api_key: Option<Zeroizing<String>>,
    session_cookies: Option<AuthSessionCookies>,
    client: reqwest::Client,
}

impl fmt::Debug for EulerStreamProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EulerStreamProvider")
            .field("base_url", &self.base_url)
            .field("tiktok_web_base_url", &self.tiktok_web_base_url)
            .field(
                "api_key",
                if self.api_key.as_deref().is_some_and(|k| !k.trim().is_empty()) {
                    &"[REDACTED]"
                } else {
                    &"<none>"
                },
            )
            .field("session_cookies", &self.session_cookies)
            .finish_non_exhaustive()
    }
}

impl EulerStreamProvider {
    /// Creates a new EulerStream `TikTokLive` v7 API provider targeting `base_url`
    /// (automatically normalizing empty or legacy `/webcast/fetch` URLs).
    #[must_use]
    pub fn new(base_url: impl Into<String>, api_key: Option<Zeroizing<String>>) -> Self {
        let normalized_base = normalize_eulerstream_base_url(&base_url.into());
        Self {
            base_url: normalized_base,
            tiktok_web_base_url: DEFAULT_TIKTOK_WEB_BASE.to_owned(),
            api_key,
            session_cookies: None,
            client: build_http_client(),
        }
    }

    /// Overrides the TikTok web base URL used for `/api-live/user/room/` resolution
    /// (for deterministic offline tests).
    #[must_use]
    pub fn with_tiktok_web_base_url(mut self, tiktok_web_base_url: impl Into<String>) -> Self {
        self.tiktok_web_base_url = tiktok_web_base_url.into();
        self
    }

    /// Attaches optional local TikTok session cookies for `/api-live/user/room/` resolution.
    #[must_use]
    pub fn with_session_cookies(mut self, session_cookies: Option<AuthSessionCookies>) -> Self {
        self.session_cookies = session_cookies;
        self
    }

    /// Returns the normalized EulerStream API base URL.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn non_empty_api_key(&self) -> Option<&str> {
        self.api_key
            .as_deref()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty())
    }

    fn seed_cookies(&self) -> BTreeMap<String, String> {
        let mut cookies = BTreeMap::new();
        if let Some(auth) = &self.session_cookies {
            let sid = auth.session_id.trim();
            if !sid.is_empty() {
                cookies.insert("sessionid".to_owned(), sid.to_owned());
            }
            let idc = auth.tt_target_idc.trim();
            if !idc.is_empty() {
                cookies.insert("tt-target-idc".to_owned(), idc.to_owned());
            }
        }
        cookies
    }

    async fn resolve_room_id(
        &self,
        unique_id: &str,
    ) -> Result<(String, BTreeMap<String, String>), SignerError> {
        let initial_cookies = self.seed_cookies();
        match fetch_room_from_tiktok_api_json(
            &self.client,
            &self.tiktok_web_base_url,
            unique_id,
            &initial_cookies,
        )
        .await
        {
            RoomWebResolution::Live { room_id, cookies } => Ok((room_id, cookies)),
            RoomWebResolution::ConfirmedOffline => Err(SignerError::RoomOffline(unique_id.to_owned())),
            json_fallback => {
                let (json_blocked, json_cookies) = match json_fallback {
                    RoomWebResolution::Blocked {
                        status,
                        reason,
                        cookies,
                    } => (Some((status, reason)), cookies),
                    RoomWebResolution::Transient { cookies, .. } => (None, cookies),
                    RoomWebResolution::Live { .. } | RoomWebResolution::ConfirmedOffline => {
                        unreachable!()
                    }
                };

                match fetch_room_from_tiktok_web(
                    &self.client,
                    &self.tiktok_web_base_url,
                    unique_id,
                    &json_cookies,
                )
                .await
                {
                    RoomWebResolution::Live { room_id, cookies } => Ok((room_id, cookies)),
                    RoomWebResolution::ConfirmedOffline => {
                        Err(SignerError::RoomOffline(unique_id.to_owned()))
                    }
                    RoomWebResolution::Blocked { status, reason, .. } => {
                        Err(SignerError::DirectBlocked { status, reason })
                    }
                    RoomWebResolution::Transient { reason, .. } => {
                        if let Some((status, block_reason)) = json_blocked {
                            return Err(SignerError::DirectBlocked {
                                status,
                                reason: block_reason,
                            });
                        }
                        Err(SignerError::Transient(reason))
                    }
                }
            }
        }
    }
}

fn classify_eulerstream_http_error(
    status: reqwest::StatusCode,
    redacted_url: String,
    body: &str,
    unique_id: &str,
) -> SignerError {
    let snippet = truncate_body_snippet(body);
    warn!(
        status = status.as_u16(),
        endpoint = %redacted_url,
        body_snippet = %snippet,
        "EulerStream API returned non-2xx HTTP status"
    );

    if status == reqwest::StatusCode::UNAUTHORIZED
        || status == reqwest::StatusCode::FORBIDDEN
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return SignerError::HttpError {
            status: status.as_u16(),
            endpoint: redacted_url,
            snippet,
        };
    }
    if status.is_server_error() {
        return SignerError::Transient(format!(
            "HTTP {status} from {redacted_url}: {snippet}"
        ));
    }
    if is_explicit_offline_payload(body) {
        return SignerError::RoomOffline(unique_id.to_owned());
    }
    SignerError::HttpError {
        status: status.as_u16(),
        endpoint: redacted_url,
        snippet,
    }
}

#[async_trait]
impl SignatureProvider for EulerStreamProvider {
    fn provider_name(&self) -> &'static str {
        "EulerStream"
    }

    async fn sign_room_url(
        &self,
        room_handle: &str,
        cursor: Option<&str>,
    ) -> Result<SignedSessionParams, SignerError> {
        let unique_id = normalize_room_handle(room_handle)?;
        let _ = Url::parse(&self.base_url)
            .map_err(|err| SignerError::InvalidEndpoint(err.to_string()))?;

        // Step 1: Resolve numeric room_id via TikTok's /api-live/user/room/ JSON API
        // (never calling the nonexistent /webcast/room_info EulerStream route).
        // If room_id cannot be resolved locally (e.g. WAF or transient error), fall back to
        // sending `unique_id` exclusively to EulerStream. Never send both `room_id` and
        // `unique_id` simultaneously (EulerStream rejects both with HTTP 422).
        let (resolved_room_id, mut cookies) = match self.resolve_room_id(&unique_id).await {
            Ok((room_id, resolved_cookies)) => (Some(room_id), resolved_cookies),
            Err(SignerError::RoomOffline(handle)) => return Err(SignerError::RoomOffline(handle)),
            Err(err) => {
                debug!(
                    room = %unique_id,
                    error = %err,
                    "Local room_id resolution did not succeed; falling back to EulerStream unique_id lookup"
                );
                (None, self.seed_cookies())
            }
        };

        // Step 2: Call EulerStream TikTokLive v7 GET {base}/webcast/fetch
        let mut fetch_url = Url::parse(&format!("{}/webcast/fetch", self.base_url))
            .map_err(|err| SignerError::InvalidEndpoint(err.to_string()))?;
        {
            let mut pairs = fetch_url.query_pairs_mut();
            pairs.append_pair("client", "ttlive-python");
            if let Some(ref room_id) = resolved_room_id {
                pairs.append_pair("room_id", room_id);
            } else {
                pairs.append_pair("unique_id", &unique_id);
            }
            pairs.append_pair("user_agent", DEFAULT_BROWSER_USER_AGENT);
            pairs.append_pair("platform", "web");
            pairs.append_pair("client_enter", "true");
            if let Some(cur) = cursor
                && !cur.is_empty()
            {
                pairs.append_pair("cursor", cur);
            }
        }
        let redacted_url = redact_url_for_log(&fetch_url);

        let mut req = self.client.get(fetch_url);
        if let Some(key) = self.non_empty_api_key() {
            req = req.header("x-api-key", key);
        }

        let response = req.send().await.map_err(|err| {
            let safe_err = err.without_url();
            warn!(
                endpoint = %redacted_url,
                error = %safe_err,
                "EulerStream webcast/fetch request failed"
            );
            SignerError::Transient(format!("request to {redacted_url} failed: {safe_err}"))
        })?;

        let status = response.status();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        let mut final_room_id = resolved_room_id;
        if let Some(header_room_id) = response
            .headers()
            .get("x-room-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            final_room_id = Some(header_room_id.to_owned());
        }
        collect_cookies_from_headers(response.headers(), &mut cookies);

        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(classify_eulerstream_http_error(
                status,
                redacted_url,
                &body,
                &unique_id,
            ));
        }

        let bytes = response.bytes().await.map_err(|err| {
            warn!(
                status = status.as_u16(),
                endpoint = %redacted_url,
                error = %err,
                "Failed reading EulerStream response body"
            );
            SignerError::Transient(format!("failed reading body from {redacted_url}: {err}"))
        })?;

        parse_signer_body(
            &bytes,
            &content_type,
            status.as_u16(),
            &redacted_url,
            final_room_id,
            &mut cookies,
        )
    }
}

/// Custom / self-hosted HTTP [`SignatureProvider`] preserving compatibility with
/// local or third-party signers (e.g. `http://127.0.0.1:8080/...`), supporting both
/// binary Protobuf `WebcastResponse` and JSON (`signedUrl` / `ws_url` / `url`) responses,
/// plus optional `x-api-key` authentication.
#[derive(Clone)]
pub struct CustomSignerProvider {
    endpoint_url: String,
    api_key: Option<Zeroizing<String>>,
    room_resolver_base_url: Option<String>,
    client: reqwest::Client,
}

impl fmt::Debug for CustomSignerProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomSignerProvider")
            .field("endpoint_url", &self.endpoint_url)
            .field(
                "api_key",
                if self.api_key.as_deref().is_some_and(|k| !k.trim().is_empty()) {
                    &"[REDACTED]"
                } else {
                    &"<none>"
                },
            )
            .field("room_resolver_base_url", &self.room_resolver_base_url)
            .finish_non_exhaustive()
    }
}

/// Backwards-compatible alias for [`CustomSignerProvider`].
pub type HttpSignatureProvider = CustomSignerProvider;

impl CustomSignerProvider {
    /// Creates a new custom HTTP signer targeting `endpoint_url` with an optional API key.
    ///
    /// Automatically enables TikTok web room-ID pre-resolution (`https://www.tiktok.com`)
    /// for remote signer endpoints while disabling it for local loopback endpoints.
    #[must_use]
    pub fn new(endpoint_url: impl Into<String>, api_key: Option<Zeroizing<String>>) -> Self {
        let endpoint_url = endpoint_url.into();
        let room_resolver_base_url = if is_loopback_endpoint(&endpoint_url) {
            None
        } else {
            Some(DEFAULT_TIKTOK_WEB_BASE.to_owned())
        };
        Self {
            endpoint_url,
            api_key,
            room_resolver_base_url,
            client: build_http_client(),
        }
    }

    /// Overrides the TikTok web room-ID resolution base URL (useful for deterministic tests
    /// or disabling pre-resolution with `None`).
    #[must_use]
    pub fn with_room_resolver_base_url(mut self, base_url: Option<String>) -> Self {
        self.room_resolver_base_url = base_url;
        self
    }

    /// Returns the configured signer endpoint URL.
    #[must_use]
    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }
}

#[async_trait]
impl SignatureProvider for CustomSignerProvider {
    fn provider_name(&self) -> &'static str {
        "CustomSigner"
    }

    async fn sign_room_url(
        &self,
        room_handle: &str,
        cursor: Option<&str>,
    ) -> Result<SignedSessionParams, SignerError> {
        let unique_id = normalize_room_handle(room_handle)?;
        let mut url = Url::parse(self.endpoint_url.trim())
            .map_err(|err| SignerError::InvalidEndpoint(err.to_string()))?;

        // Step 1: Optional TikTok web room_id pre-resolution.
        let mut resolved_room_id: Option<String> = None;
        let mut cookies = BTreeMap::new();
        if let Some(base) = &self.room_resolver_base_url {
            match fetch_room_from_tiktok_web(&self.client, base, &unique_id, &cookies).await {
                RoomWebResolution::Live {
                    room_id,
                    cookies: web_cookies,
                } => {
                    resolved_room_id = Some(room_id);
                    cookies = web_cookies;
                }
                RoomWebResolution::ConfirmedOffline => {
                    return Err(SignerError::RoomOffline(unique_id));
                }
                RoomWebResolution::Blocked {
                    cookies: web_cookies,
                    ..
                }
                | RoomWebResolution::Transient {
                    cookies: web_cookies,
                    ..
                } => {
                    cookies = web_cookies;
                }
            }
        }

        // Step 2: Build query parameters compatible with self-hosted signers.
        let existing_keys: BTreeSet<String> =
            url.query_pairs().map(|(k, _)| k.into_owned()).collect();
        {
            let mut pairs = url.query_pairs_mut();
            if !existing_keys.contains("unique_id") {
                pairs.append_pair("unique_id", &unique_id);
            }
            if !existing_keys.contains("uniqueId") {
                pairs.append_pair("uniqueId", &unique_id);
            }
            if let Some(ref rid) = resolved_room_id
                && !existing_keys.contains("room_id")
            {
                pairs.append_pair("room_id", rid);
            }
            if !existing_keys.contains("client") {
                pairs.append_pair("client", "ttl-smart-companion");
            }
            if let Some(cur) = cursor
                && !cur.is_empty()
                && !existing_keys.contains("cursor")
            {
                pairs.append_pair("cursor", cur);
            }
        }

        let redacted_url = redact_url_for_log(&url);

        let mut req = self.client.get(url);
        if let Some(key) = self.api_key.as_deref()
            && !key.trim().is_empty()
        {
            req = req.header("x-api-key", key.trim());
        }
        if let Some(cookie_header) = format_cookie_header(&cookies) {
            req = req.header(reqwest::header::COOKIE, cookie_header);
        }

        let response = req.send().await.map_err(|err| {
            let safe_err = err.without_url();
            warn!(
                endpoint = %redacted_url,
                error = %safe_err,
                "Custom TikTok signer network request failed"
            );
            SignerError::Transient(format!("request to {redacted_url} failed: {safe_err}"))
        })?;

        let status = response.status();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if let Some(header_room_id) = response
            .headers()
            .get("x-room-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            resolved_room_id = Some(header_room_id.to_owned());
        }
        collect_cookies_from_headers(response.headers(), &mut cookies);

        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let snippet = truncate_body_snippet(&body);
            warn!(
                status = status.as_u16(),
                endpoint = %redacted_url,
                body_snippet = %snippet,
                "Custom TikTok signer returned non-2xx HTTP status"
            );

            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                return Err(SignerError::AuthFailed(format!(
                    "HTTP {status} from {redacted_url}: {snippet}"
                )));
            }
            if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                return Err(SignerError::Transient(format!(
                    "HTTP {status} from {redacted_url}: {snippet}"
                )));
            }
            if is_explicit_offline_payload(&body) {
                return Err(SignerError::RoomOffline(unique_id));
            }
            return Err(SignerError::HttpError {
                status: status.as_u16(),
                endpoint: redacted_url,
                snippet,
            });
        }

        let bytes = response.bytes().await.map_err(|err| {
            warn!(
                status = status.as_u16(),
                endpoint = %redacted_url,
                error = %err,
                "Failed reading custom TikTok signer response body"
            );
            SignerError::Transient(format!("failed reading body from {redacted_url}: {err}"))
        })?;

        parse_signer_body(
            &bytes,
            &content_type,
            status.as_u16(),
            &redacted_url,
            resolved_room_id,
            &mut cookies,
        )
    }
}

fn parse_signer_body(
    bytes: &[u8],
    content_type: &str,
    status_code: u16,
    redacted_url: &str,
    resolved_room_id: Option<String>,
    cookies: &mut BTreeMap<String, String>,
) -> Result<SignedSessionParams, SignerError> {
    let trimmed_start = bytes.iter().copied().find(|b| !b.is_ascii_whitespace());
    let treat_as_json = content_type.contains("json") || trimmed_start == Some(b'{');

    if treat_as_json {
        let body_str = String::from_utf8_lossy(bytes);
        parse_signer_json(&body_str, resolved_room_id, cookies).inspect_err(|err| {
            warn!(
                status = status_code,
                endpoint = %redacted_url,
                body_snippet = %truncate_body_snippet(&body_str),
                error = %err,
                "Failed parsing JSON signer response"
            );
        })
    } else {
        parse_signer_protobuf(bytes, resolved_room_id, cookies).inspect_err(|err| {
            let preview = String::from_utf8_lossy(bytes);
            warn!(
                status = status_code,
                endpoint = %redacted_url,
                content_type = %content_type,
                body_len = bytes.len(),
                body_snippet = %truncate_body_snippet(&preview),
                error = %err,
                "Failed parsing binary Protobuf signer response"
            );
        })
    }
}

fn is_loopback_endpoint(endpoint_url: &str) -> bool {
    let Ok(url) = Url::parse(endpoint_url.trim()) else {
        return false;
    };
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "::1"))
}

/// Extracts `roomId` and live status from TikTok's `/@{handle}/live` HTML
/// (`SIGI_STATE` or `__UNIVERSAL_DATA_FOR_REHYDRATION__`) or raw room-info JSON.
fn parse_tiktok_live_room_html(body: &str) -> ParsedWebRoom {
    let json_text = extract_script_json_by_id(body, "SIGI_STATE")
        .or_else(|| extract_script_json_by_id(body, "__UNIVERSAL_DATA_FOR_REHYDRATION__"))
        .or_else(|| {
            let trimmed = body.trim();
            trimmed.starts_with('{').then_some(trimmed)
        });

    let Some(json_str) = json_text else {
        return ParsedWebRoom::Unresolved;
    };

    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_str) else {
        return ParsedWebRoom::Unresolved;
    };

    if val.get("isLive").and_then(serde_json::Value::as_bool) == Some(false)
        || val.get("is_live").and_then(serde_json::Value::as_bool) == Some(false)
        || val
            .pointer("/data/is_live")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
        || val
            .pointer("/data/room_info/is_live")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
    {
        return ParsedWebRoom::ConfirmedOffline;
    }

    let live_room = val
        .pointer("/LiveRoom/liveRoomUserInfo/liveRoom")
        .or_else(|| val.pointer("/__DEFAULT_SCOPE__/webapp.live-detail/liveRoom"))
        .or_else(|| val.pointer("/data/liveRoom"))
        .or_else(|| val.pointer("/data/room_info"))
        .or_else(|| val.get("liveRoom"))
        .or_else(|| val.get("data"));

    let user_obj = val
        .pointer("/LiveRoom/liveRoomUserInfo/user")
        .or_else(|| val.pointer("/__DEFAULT_SCOPE__/webapp.live-detail/user"))
        .or_else(|| val.pointer("/data/user"))
        .or_else(|| val.get("user"));

    let status = live_room
        .and_then(|lr| lr.get("status"))
        .and_then(serde_json::Value::as_i64)
        .or_else(|| {
            user_obj
                .and_then(|u| u.get("status"))
                .and_then(serde_json::Value::as_i64)
        })
        .or_else(|| val.get("status").and_then(serde_json::Value::as_i64));

    let room_id = live_room
        .and_then(|lr| extract_string_or_number(lr, &["roomId", "room_id", "id_str", "id"]))
        .or_else(|| user_obj.and_then(|u| extract_string_or_number(u, &["roomId", "room_id"])))
        .or_else(|| extract_string_or_number(&val, &["roomId", "room_id"]));

    // TikTok LiveRoom status: 2 = actively live, 4 = ended/offline.
    if let Some(st) = status {
        if st == 4 {
            return ParsedWebRoom::ConfirmedOffline;
        }
        if st == 2
            && let Some(ref id) = room_id
            && is_valid_room_id(id)
        {
            return ParsedWebRoom::Live {
                room_id: id.clone(),
            };
        }
    }

    if let Some(id) = room_id
        && is_valid_room_id(&id)
    {
        return ParsedWebRoom::Live { room_id: id };
    }

    if live_room.is_some() || user_obj.is_some() {
        return ParsedWebRoom::ConfirmedOffline;
    }

    ParsedWebRoom::Unresolved
}

fn extract_script_json_by_id<'a>(html: &'a str, script_id: &str) -> Option<&'a str> {
    let double_quote_marker = format!("id=\"{script_id}\"");
    let single_quote_marker = format!("id='{script_id}'");
    let marker_pos = html
        .find(&double_quote_marker)
        .or_else(|| html.find(&single_quote_marker))?;
    let after_marker = &html[marker_pos..];
    let tag_end = after_marker.find('>')?;
    let content = &after_marker[tag_end + 1..];
    let close_pos = content.find("</script>")?;
    let trimmed = content[..close_pos].trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn extract_string_or_number(obj: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(v) = obj.get(*key) {
            if let Some(s) = v.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t.to_owned());
                }
            } else if let Some(n) = v.as_u64() {
                if n > 0 {
                    return Some(n.to_string());
                }
            } else if let Some(n) = v.as_i64()
                && n > 0
            {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn is_valid_room_id(room_id: &str) -> bool {
    !room_id.is_empty() && room_id != "0" && room_id.chars().all(|c| c.is_ascii_digit())
}

fn collect_cookies_from_headers(
    headers: &reqwest::header::HeaderMap,
    cookies: &mut BTreeMap<String, String>,
) {
    for header_name in ["set-cookie", "x-set-tt-cookie"] {
        for value in headers.get_all(header_name) {
            if let Ok(raw) = value.to_str() {
                parse_cookie_header_into(raw, cookies);
            }
        }
    }
}

fn parse_cookie_header_into(raw: &str, cookies: &mut BTreeMap<String, String>) {
    for segment in raw.split(';') {
        let part = segment.trim();
        let Some((name, val)) = part.split_once('=') else {
            continue;
        };
        let key = name.trim();
        let val = val.trim();
        if key.is_empty() || val.is_empty() {
            continue;
        }
        let lower = key.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "path"
                | "domain"
                | "expires"
                | "max-age"
                | "samesite"
                | "secure"
                | "httponly"
                | "priority"
        ) {
            continue;
        }
        cookies.insert(key.to_owned(), val.to_owned());
    }
}

fn format_cookie_header(cookies: &BTreeMap<String, String>) -> Option<String> {
    if cookies.is_empty() {
        return None;
    }
    let joined = cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    Some(joined)
}

fn build_ws_url_from_push_server(
    push_server: &str,
    route_params: &BTreeMap<String, String>,
    room_id: Option<&str>,
    cursor: Option<&str>,
    internal_ext: Option<&str>,
) -> Result<String, SignerError> {
    let trimmed = push_server.trim();
    if !(trimmed.starts_with("ws://") || trimmed.starts_with("wss://")) {
        return Err(SignerError::MalformedResponse(format!(
            "signer push_server is not a ws:// or wss:// URL: {}",
            truncate_body_snippet(trimmed)
        )));
    }
    let mut url = Url::parse(trimmed)
        .map_err(|err| SignerError::MalformedResponse(format!("invalid push_server URL: {err}")))?;

    let existing_keys: BTreeSet<String> =
        url.query_pairs().map(|(k, _)| k.into_owned()).collect();

    {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in route_params {
            if !existing_keys.contains(k) {
                pairs.append_pair(k, v);
            }
        }
        if let Some(rid) = room_id
            && !rid.is_empty()
            && !existing_keys.contains("room_id")
            && !route_params.contains_key("room_id")
        {
            pairs.append_pair("room_id", rid);
        }
        if let Some(cur) = cursor
            && !cur.is_empty()
            && !existing_keys.contains("cursor")
            && !route_params.contains_key("cursor")
        {
            pairs.append_pair("cursor", cur);
        }
        if let Some(ext) = internal_ext
            && !ext.is_empty()
            && !existing_keys.contains("internal_ext")
            && !route_params.contains_key("internal_ext")
        {
            pairs.append_pair("internal_ext", ext);
        }
        let defaults = [
            ("aid", "1988"),
            ("app_name", "tiktok_web"),
            ("version_code", "180800"),
            ("webcast_sdk_version", "1.3.0"),
            ("update_version_code", "1.3.0"),
            ("compress", "gzip"),
            ("host", "https://webcast.tiktok.com"),
        ];
        for (k, v) in defaults {
            if !existing_keys.contains(k) && !route_params.contains_key(k) {
                pairs.append_pair(k, v);
            }
        }
    }

    Ok(url.to_string())
}

#[derive(Debug, Deserialize)]
struct SignerJsonPayload {
    #[serde(alias = "signedUrl", alias = "wsUrl", alias = "url")]
    ws_url: Option<String>,
    #[serde(alias = "pushServer")]
    push_server: Option<String>,
    #[serde(default, alias = "routeParams")]
    route_params: BTreeMap<String, String>,
    #[serde(alias = "roomId")]
    room_id: Option<String>,
    cursor: Option<String>,
    #[serde(alias = "internalExt")]
    internal_ext: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(alias = "cookie")]
    cookies: Option<serde_json::Value>,
    ttwid: Option<String>,
    #[serde(alias = "ms_token", alias = "msToken")]
    ms_token: Option<String>,
    response: Option<Box<SignerJsonPayload>>,
    data: Option<Box<SignerJsonPayload>>,
}

fn parse_signer_json(
    body: &str,
    fallback_room_id: Option<String>,
    cookies: &mut BTreeMap<String, String>,
) -> Result<SignedSessionParams, SignerError> {
    let root: SignerJsonPayload = serde_json::from_str(body)
        .map_err(|err| SignerError::MalformedResponse(format!("invalid signer JSON: {err}")))?;

    absorb_json_cookies(&root, cookies);
    let top_headers = root.headers;
    let top_room_id = root.room_id;
    let top_cursor = root.cursor;
    let top_internal_ext = root.internal_ext;

    let inner = if root.ws_url.is_some() || root.push_server.is_some() {
        None
    } else {
        root.response.or(root.data)
    };

    let (
        ws_url_opt,
        push_server_opt,
        route_params,
        inner_headers,
        inner_room_id,
        inner_cursor,
        inner_ext,
    ) = if let Some(nested) = inner {
        absorb_json_cookies(&nested, cookies);
        (
            nested.ws_url,
            nested.push_server,
            nested.route_params,
            nested.headers,
            nested.room_id,
            nested.cursor,
            nested.internal_ext,
        )
    } else {
        (
            root.ws_url,
            root.push_server,
            root.route_params,
            BTreeMap::new(),
            None,
            None,
            None,
        )
    };

    let room_id = inner_room_id.or(top_room_id).or(fallback_room_id);
    let cursor = inner_cursor.or(top_cursor);
    let internal_ext = inner_ext.or(top_internal_ext);

    let ws_url = if let Some(u) = ws_url_opt
        .filter(|u| u.starts_with("ws://") || u.starts_with("wss://"))
    {
        u
    } else if let Some(ps) = push_server_opt {
        build_ws_url_from_push_server(
            &ps,
            &route_params,
            room_id.as_deref(),
            cursor.as_deref(),
            internal_ext.as_deref(),
        )?
    } else {
        return Err(SignerError::MalformedResponse(
            "signer JSON missing valid ws:// or wss:// url (or push_server)".to_owned(),
        ));
    };

    let mut merged_headers = top_headers;
    merged_headers.extend(inner_headers);

    let headers = finalize_ws_headers(merged_headers, cookies);
    Ok(SignedSessionParams {
        ws_url,
        headers,
        room_id,
        cursor,
    })
}

fn absorb_json_cookies(payload: &SignerJsonPayload, cookies: &mut BTreeMap<String, String>) {
    if let Some(ttwid) = &payload.ttwid
        && !ttwid.trim().is_empty()
    {
        cookies.insert("ttwid".to_owned(), ttwid.trim().to_owned());
    }
    if let Some(ms_token) = &payload.ms_token
        && !ms_token.trim().is_empty()
    {
        cookies.insert("msToken".to_owned(), ms_token.trim().to_owned());
    }
    if let Some(val) = &payload.cookies {
        match val {
            serde_json::Value::String(s) => parse_cookie_header_into(s, cookies),
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    if let Some(s) = v.as_str()
                        && !s.trim().is_empty()
                    {
                        cookies.insert(k.clone(), s.trim().to_owned());
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_signer_protobuf(
    bytes: &[u8],
    fallback_room_id: Option<String>,
    cookies: &BTreeMap<String, String>,
) -> Result<SignedSessionParams, SignerError> {
    let resp = WebcastResponse::decode(bytes).map_err(|err| {
        SignerError::MalformedResponse(format!("failed decoding protobuf WebcastResponse: {err}"))
    })?;

    let room_id = resp
        .route_params
        .get("room_id")
        .cloned()
        .filter(|id| !id.is_empty())
        .or(fallback_room_id);
    let cursor = (!resp.cursor.is_empty()).then_some(resp.cursor);
    let internal_ext = (!resp.internal_ext.is_empty()).then_some(resp.internal_ext);

    let ws_url = build_ws_url_from_push_server(
        &resp.push_server,
        &resp.route_params,
        room_id.as_deref(),
        cursor.as_deref(),
        internal_ext.as_deref(),
    )?;

    let headers = finalize_ws_headers(BTreeMap::new(), cookies);
    Ok(SignedSessionParams {
        ws_url,
        headers,
        room_id,
        cursor,
    })
}

fn finalize_ws_headers(
    mut headers: BTreeMap<String, String>,
    cookies: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut combined_cookies = cookies.clone();
    let existing_cookie_key = headers
        .keys()
        .find(|k| k.eq_ignore_ascii_case("cookie"))
        .cloned();
    if let Some(key) = existing_cookie_key
        && let Some(existing_val) = headers.remove(&key)
    {
        parse_cookie_header_into(&existing_val, &mut combined_cookies);
    }
    if let Some(cookie_header) = format_cookie_header(&combined_cookies) {
        headers.insert("Cookie".to_owned(), cookie_header);
    }

    let has_ua = headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("user-agent"));
    if !has_ua {
        headers.insert("User-Agent".to_owned(), DEFAULT_BROWSER_USER_AGENT.to_owned());
    }

    headers.into_iter().collect()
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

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
        assert_eq!(
            normalize_eulerstream_base_url("https://api.eulerstream.com/"),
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
        assert!(redacted.contains("msToken=%5BREDACTED%5D"));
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

    #[tokio::test]
    async fn direct_local_provider_resolves_api_live_json_without_hitting_html() {
        let api_json = br#"{"data":{"user":{"roomId":"7445556667778889990"},"liveRoom":{"status":2}},"statusCode":0}"#.to_vec();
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
            messages: Vec::new(),
            cursor: "cur_direct_json".to_owned(),
            fetch_interval: 1000,
            now: 1_733_600_000,
            internal_ext: "ext_direct_json".to_owned(),
            fetch_type: 2,
            route_params,
            heartbeat_duration: 10_000,
            need_ack: false,
            push_server: "wss://webcast16-ws-c-useast2a.tiktok.com/webcast/im/push/v2/".to_owned(),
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

        assert!(
            web_req.starts_with("GET /api-live/user/room/?aid=1988&sourceType=54&uniqueId=g4p_ HTTP/1.1"),
            "expected JSON API room lookup without HTML fallback, got: {web_req}"
        );
        assert!(web_req.to_ascii_lowercase().contains("accept: application/json"));
        assert!(web_req.to_ascii_lowercase().contains("sessionid=local_sess_123"));
        assert!(webcast_req.starts_with("GET /webcast/im/fetch/?"));
        assert!(webcast_req.contains("room_id=7445556667778889990"));
        assert!(webcast_req.to_ascii_lowercase().contains("ttwid=web_ttwid_json"));

        assert_eq!(params.room_id.as_deref(), Some("7445556667778889990"));
        assert_eq!(params.cursor.as_deref(), Some("cur_direct_json"));
        assert!(params.ws_url.starts_with("wss://webcast16-ws-c-useast2a.tiktok.com/"));
        assert!(params.ws_url.contains("wrss=direct_sig_json"));
        assert!(params.ws_url.contains("cursor=cur_direct_json"));
        assert!(params.ws_url.contains("internal_ext=ext_direct_json"));

        let cookie_hdr = params
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        assert!(cookie_hdr.contains("ttwid=web_ttwid_json"));
        assert!(cookie_hdr.contains("msToken=ms_direct_99"));
    }

    #[tokio::test]
    async fn direct_local_provider_returns_room_offline_when_api_live_json_status_is_4() {
        let offline_json =
            br#"{"data":{"user":{"roomId":""},"liveRoom":{"status":4}},"statusCode":0}"#.to_vec();
        let (web_base, web_server) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/json\r\n",
            offline_json,
        )
        .await;

        let provider = DirectLocalProvider::new(None).with_base_urls(web_base, "http://127.0.0.1:9");
        let err = provider.sign_room_url("@g4p_", None).await.unwrap_err();
        let web_req = web_server.await.unwrap();

        assert!(web_req.starts_with("GET /api-live/user/room/?"));
        assert_eq!(err, SignerError::RoomOffline("g4p_".to_owned()));
    }

    #[tokio::test]
    async fn direct_local_provider_falls_back_to_sigi_state_html_when_json_api_omits_room_id() {
        let waf_json_fallback = br#"<html><script>{"slardarClient":"SlardarWAF"}</script></html>"#.to_vec();
        let web_html = r#"<html><script id="SIGI_STATE" type="application/json">{"LiveRoom":{"liveRoomUserInfo":{"liveRoom":{"roomId":"7445556667778889990","status":2}}}}</script></html>"#.as_bytes().to_vec();
        let (web_base, web_server) = spawn_scripted_http_server(vec![
            ("200 OK", "Content-Type: text/html\r\n", waf_json_fallback),
            (
                "200 OK",
                "Content-Type: text/html\r\nSet-Cookie: ttwid=web_ttwid_local; Path=/\r\n",
                web_html,
            ),
        ])
        .await;

        let mut route_params = BTreeMap::new();
        route_params.insert("room_id".to_owned(), "7445556667778889990".to_owned());
        route_params.insert("wrss".to_owned(), "direct_sig_1".to_owned());

        let proto = WebcastResponse {
            messages: Vec::new(),
            cursor: "cur_direct_1".to_owned(),
            fetch_interval: 1000,
            now: 1_733_600_000,
            internal_ext: "ext_direct_1".to_owned(),
            fetch_type: 2,
            route_params,
            heartbeat_duration: 10_000,
            need_ack: false,
            push_server: "wss://webcast16-ws-c-useast2a.tiktok.com/webcast/im/push/v2/".to_owned(),
        };

        let (webcast_base, webcast_server) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/x-protobuf\r\nSet-Cookie: msToken=ms_direct_99; Path=/\r\n",
            proto.encode_to_vec(),
        )
        .await;

        let provider = DirectLocalProvider::new(None).with_base_urls(web_base, webcast_base);
        let params = provider.sign_room_url("@g4p_", None).await.unwrap();
        let web_reqs = web_server.await.unwrap();
        let webcast_req = webcast_server.await.unwrap();

        assert_eq!(web_reqs.len(), 2);
        assert!(web_reqs[0].starts_with("GET /api-live/user/room/?"));
        assert!(web_reqs[1].starts_with("GET /@g4p_/live HTTP/1.1"));
        assert!(webcast_req.starts_with("GET /webcast/im/fetch/?"));
        assert_eq!(params.room_id.as_deref(), Some("7445556667778889990"));
    }

    #[tokio::test]
    async fn direct_local_provider_classifies_waf_captcha_as_direct_blocked_never_offline() {
        let waf_html =
            br#"<html><body>{"slardarClient":"SlardarWAF"} Please verify you are human (captcha)</body></html>"#
                .to_vec();
        let (web_base, web_server) = spawn_scripted_http_server(vec![
            ("200 OK", "Content-Type: text/html\r\n", waf_html.clone()),
            ("200 OK", "Content-Type: text/html\r\n", waf_html),
        ])
        .await;

        let provider = DirectLocalProvider::new(None)
            .with_base_urls(web_base, "http://127.0.0.1:9");

        let err = provider.sign_room_url("@g4p_", None).await.unwrap_err();
        let web_reqs = web_server.await.unwrap();
        assert_eq!(web_reqs.len(), 2);
        assert_eq!(err.code(), "TIKTOK_DIRECT_BLOCKED");
        assert!(
            matches!(err, SignerError::DirectBlocked { status: 200, .. }),
            "expected DirectBlocked, got {err:?}"
        );
        assert!(!matches!(err, SignerError::RoomOffline(_)));
    }

    #[tokio::test]
    async fn eulerstream_provider_resolves_api_live_room_and_calls_webcast_fetch_without_room_info() {
        let api_json =
            br#"{"data":{"user":{"roomId":"7449876543210987654"},"liveRoom":{"status":2}},"statusCode":0}"#
                .to_vec();
        let (web_base, web_server) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/json\r\nSet-Cookie: ttwid=web_ttwid_1; Path=/\r\n",
            api_json,
        )
        .await;

        let mut route_params = BTreeMap::new();
        route_params.insert("room_id".to_owned(), "7449876543210987654".to_owned());
        route_params.insert("wrss".to_owned(), "euler_sig_v7".to_owned());

        let proto = WebcastResponse {
            messages: Vec::new(),
            cursor: "cur_euler_v7".to_owned(),
            fetch_interval: 1000,
            now: 1_733_600_000,
            internal_ext: "ext_euler_v7".to_owned(),
            fetch_type: 2,
            route_params,
            heartbeat_duration: 10_000,
            need_ack: false,
            push_server: "wss://webcast16-ws-c-useast2a.tiktok.com/webcast/im/push/v2/".to_owned(),
        };

        let (euler_base, euler_server) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/octet-stream\r\nx-room-id: 7449876543210987654\r\nx-set-tt-cookie: ttwid=1%7Ceuler_ttwid; Path=/; HttpOnly\r\nSet-Cookie: msToken=tok_euler_42; Path=/\r\n",
            proto.encode_to_vec(),
        )
        .await;

        let provider = EulerStreamProvider::new(
            format!("{euler_base}/webcast/fetch"),
            Some(Zeroizing::new("euler_api_key_secret_42".to_owned())),
        )
        .with_tiktok_web_base_url(web_base);

        let params = provider.sign_room_url("@tlacuache_", None).await.unwrap();
        let web_req = web_server.await.unwrap();
        let euler_req = euler_server.await.unwrap();

        assert!(
            web_req.starts_with("GET /api-live/user/room/?aid=1988&sourceType=54&uniqueId=tlacuache_ HTTP/1.1"),
            "expected TikTok /api-live/user/room/ lookup, got: {web_req}"
        );
        assert!(
            !euler_req.contains("/webcast/room_info"),
            "EulerStreamProvider must never call nonexistent /webcast/room_info: {euler_req}"
        );
        assert!(
            euler_req.starts_with("GET /webcast/fetch?"),
            "expected EulerStream /webcast/fetch request, got: {euler_req}"
        );
        assert!(euler_req.contains("client=ttlive-python"));
        assert!(euler_req.contains("room_id=7449876543210987654"));
        assert!(
            !euler_req.contains("unique_id="),
            "EulerStreamProvider must omit unique_id when room_id is resolved (HTTP 422): {euler_req}"
        );
        assert!(euler_req.contains("platform=web"));
        assert!(euler_req.contains("client_enter=true"));
        assert!(
            euler_req
                .to_ascii_lowercase()
                .contains("x-api-key: euler_api_key_secret_42"),
            "expected x-api-key header on /webcast/fetch: {euler_req}"
        );

        assert_eq!(params.room_id.as_deref(), Some("7449876543210987654"));
        assert_eq!(params.cursor.as_deref(), Some("cur_euler_v7"));
        assert!(params.ws_url.contains("wrss=euler_sig_v7"));

        let cookie_hdr = params
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        assert!(cookie_hdr.contains("ttwid=1%7Ceuler_ttwid"));
        assert!(cookie_hdr.contains("msToken=tok_euler_42"));
    }

    #[tokio::test]
    async fn eulerstream_provider_returns_room_offline_when_api_live_status_is_4() {
        let offline_json =
            br#"{"data":{"user":{"roomId":""},"liveRoom":{"status":4}},"statusCode":0}"#.to_vec();
        let (web_base, web_server) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/json\r\n",
            offline_json,
        )
        .await;

        let provider = EulerStreamProvider::new("http://127.0.0.1:9", None)
            .with_tiktok_web_base_url(web_base);
        let err = provider.sign_room_url("@g4p_", None).await.unwrap_err();
        let web_req = web_server.await.unwrap();

        assert!(web_req.starts_with("GET /api-live/user/room/?"));
        assert_eq!(err, SignerError::RoomOffline("g4p_".to_owned()));
    }

    #[tokio::test]
    async fn eulerstream_provider_sends_only_unique_id_when_room_id_cannot_be_resolved() {
        let waf_html =
            br#"<html><body>{"slardarClient":"SlardarWAF"} Please verify captcha</body></html>"#
                .to_vec();
        let (web_base, web_server) = spawn_scripted_http_server(vec![
            ("200 OK", "Content-Type: text/html\r\n", waf_html.clone()),
            ("200 OK", "Content-Type: text/html\r\n", waf_html),
        ])
        .await;

        let mut route_params = BTreeMap::new();
        route_params.insert("room_id".to_owned(), "7445550001112223334".to_owned());
        route_params.insert("wrss".to_owned(), "euler_sig_fallback".to_owned());

        let proto = WebcastResponse {
            messages: Vec::new(),
            cursor: "cur_euler_fallback".to_owned(),
            fetch_interval: 1000,
            now: 1_733_600_000,
            internal_ext: "ext_euler_fallback".to_owned(),
            fetch_type: 2,
            route_params,
            heartbeat_duration: 10_000,
            need_ack: false,
            push_server: "wss://webcast16-ws-c-useast2a.tiktok.com/webcast/im/push/v2/".to_owned(),
        };

        let (euler_base, euler_server) = spawn_one_shot_http_server(
            "",
            "200 OK",
            "Content-Type: application/octet-stream\r\nx-room-id: 7445550001112223334\r\n",
            proto.encode_to_vec(),
        )
        .await;

        let provider = EulerStreamProvider::new(euler_base, None).with_tiktok_web_base_url(web_base);
        let params = provider.sign_room_url("@tlacuache_", None).await.unwrap();
        let web_reqs = web_server.await.unwrap();
        let euler_req = euler_server.await.unwrap();

        assert_eq!(web_reqs.len(), 2);
        assert!(euler_req.starts_with("GET /webcast/fetch?"));
        assert!(
            euler_req.contains("unique_id=tlacuache_"),
            "expected unique_id fallback when room_id unresolved: {euler_req}"
        );
        assert!(
            !euler_req.contains("room_id="),
            "EulerStreamProvider must never send both room_id and unique_id simultaneously: {euler_req}"
        );
        assert_eq!(params.room_id.as_deref(), Some("7445550001112223334"));
    }

    #[tokio::test]
    async fn eulerstream_provider_surfaces_401_403_404_and_429_as_http_error() {
        for (status_line, expected_status, body) in [
            (
                "401 Unauthorized",
                401_u16,
                br#"{"code":401,"message":"Invalid API key"}"#.as_slice(),
            ),
            (
                "403 Forbidden",
                403_u16,
                br#"{"code":403,"message":"Forbidden key"}"#.as_slice(),
            ),
            (
                "404 Not Found",
                404_u16,
                br#"{"code":404,"message":"Route not found"}"#.as_slice(),
            ),
            (
                "429 Too Many Requests",
                429_u16,
                br#"{"code":429,"message":"Rate limit exceeded"}"#.as_slice(),
            ),
        ] {
            let api_json =
                br#"{"data":{"user":{"roomId":"7441112223334445556"},"liveRoom":{"status":2}}}"#
                    .to_vec();
            let (web_base, _) = spawn_one_shot_http_server(
                "",
                "200 OK",
                "Content-Type: application/json\r\n",
                api_json,
            )
            .await;
            let (euler_base, _) = spawn_one_shot_http_server(
                "",
                status_line,
                "Content-Type: application/json\r\n",
                body.to_vec(),
            )
            .await;
            let provider = EulerStreamProvider::new(
                euler_base,
                Some(Zeroizing::new("test_key".to_owned())),
            )
            .with_tiktok_web_base_url(web_base);
            let err = provider.sign_room_url("@g4p_", None).await.unwrap_err();
            assert_eq!(err.code(), "TIKTOK_SIGNER_HTTP_ERROR");
            assert!(
                matches!(
                    err,
                    SignerError::HttpError { status, ref endpoint, ref snippet }
                    if status == expected_status
                        && endpoint.contains("/webcast/fetch?")
                        && endpoint.contains("room_id=7441112223334445556")
                        && !snippet.is_empty()
                ),
                "expected HttpError({expected_status}), got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn custom_signer_generic_http_404_is_not_masked_as_room_offline() {
        let (url, server) = spawn_one_shot_http_server(
            "/webcast/fetch",
            "404 Not Found",
            "Content-Type: application/json\r\n",
            br#"{"code":404,"message":"Route /webcast/fetch DNE"}"#.to_vec(),
        )
        .await;

        let signer = CustomSignerProvider::new(url, None);
        let err = signer.sign_room_url("@g4p_", None).await.unwrap_err();
        let req = server.await.unwrap();

        assert!(req.contains("unique_id=g4p_"));
        assert!(!req.contains("%40g4p_") && !req.contains("@g4p_"));
        assert!(!matches!(err, SignerError::RoomOffline(_)));
        assert!(matches!(
            err,
            SignerError::HttpError { status: 404, ref snippet, .. }
            if snippet.contains("DNE")
        ));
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
        assert_eq!(params.cursor.as_deref(), Some("c_json_1"));
        let cookie_hdr = params
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        assert!(cookie_hdr.contains("ttwid=ttwid_json_val"));
        assert!(cookie_hdr.contains("msToken=ms_json_val"));
    }
}
