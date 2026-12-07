//! Pluggable async [`SignatureProvider`] trait for obtaining signed TikTok Live
//! WebSocket URLs (`X-Bogus` / `msToken`) plus default HTTP and offline mock
//! implementations.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use prost::Message as _;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};
use url::Url;

use crate::error::SignerError;
use crate::proto::WebcastResponse;

/// Desktop browser User-Agent shared across room resolution, signer requests,
/// and WebSocket handshakes so TikTok anti-bot checks see a consistent client.
pub const DEFAULT_BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
    AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const DEFAULT_TIKTOK_WEB_BASE: &str = "https://www.tiktok.com";
const MAX_ERROR_SNIPPET_BYTES: usize = 256;

/// Signed WebSocket connection parameters returned by a [`SignatureProvider`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Pluggable async signer abstraction (SRS Section 4.4).
#[async_trait]
pub trait SignatureProvider: Send + Sync {
    /// Requests signed WebSocket connection parameters for `room_handle`.
    async fn sign_room_url(
        &self,
        room_handle: &str,
        cursor: Option<&str>,
    ) -> Result<SignedSessionParams, SignerError>;
}

/// Normalizes a TikTok room handle by trimming whitespace and stripping a leading `@`.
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

/// Default HTTP [`SignatureProvider`] supporting EulerStream (`/webcast/fetch`,
/// `/webcast/room_info`), TikTok web room-ID pre-resolution, and custom JSON signers.
#[derive(Debug, Clone)]
pub struct HttpSignatureProvider {
    endpoint_url: String,
    api_key: Option<String>,
    room_resolver_base_url: Option<String>,
    client: reqwest::Client,
}

impl HttpSignatureProvider {
    /// Creates a new HTTP signer targeting `endpoint_url` with an optional API key.
    ///
    /// Automatically enables TikTok web room-ID pre-resolution (`https://www.tiktok.com`)
    /// for remote signer endpoints while disabling it for local loopback test endpoints.
    pub fn new(endpoint_url: impl Into<String>, api_key: Option<String>) -> Self {
        let endpoint_url = endpoint_url.into();
        let room_resolver_base_url = if is_loopback_endpoint(&endpoint_url) {
            None
        } else {
            Some(DEFAULT_TIKTOK_WEB_BASE.to_owned())
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(DEFAULT_BROWSER_USER_AGENT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            endpoint_url,
            api_key,
            room_resolver_base_url,
            client,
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

    async fn resolve_room_from_web(
        &self,
        base_url: &str,
        unique_id: &str,
    ) -> RoomWebResolution {
        let mut cookies = BTreeMap::new();
        let trimmed_base = base_url.trim_end_matches('/');
        let live_url_str = format!("{trimmed_base}/@{unique_id}/live");
        let Ok(live_url) = Url::parse(&live_url_str) else {
            return RoomWebResolution::Unresolved { cookies };
        };
        let redacted = redact_url_for_log(&live_url);

        let response = match self
            .client
            .get(live_url)
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                warn!(
                    endpoint = %redacted,
                    error = %err,
                    "TikTok web room-ID pre-resolution request failed; falling back to signer"
                );
                return RoomWebResolution::Unresolved { cookies };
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
                    "Failed reading TikTok web room page body; falling back to signer"
                );
                return RoomWebResolution::Unresolved { cookies };
            }
        };

        if !status.is_success() {
            warn!(
                status = status.as_u16(),
                endpoint = %redacted,
                body_snippet = %truncate_body_snippet(&body),
                "TikTok web room-ID pre-resolution returned non-2xx; falling back to signer"
            );
            return RoomWebResolution::Unresolved { cookies };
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
                warn!(
                    status = status.as_u16(),
                    endpoint = %redacted,
                    body_snippet = %truncate_body_snippet(&body),
                    "TikTok web page did not contain parseable LiveRoom state; falling back to signer"
                );
                RoomWebResolution::Unresolved { cookies }
            }
        }
    }
}

enum RoomWebResolution {
    Live {
        room_id: String,
        cookies: BTreeMap<String, String>,
    },
    ConfirmedOffline,
    Unresolved {
        cookies: BTreeMap<String, String>,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedWebRoom {
    Live { room_id: String },
    ConfirmedOffline,
    Unresolved,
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

    let live_room = val
        .pointer("/LiveRoom/liveRoomUserInfo/liveRoom")
        .or_else(|| val.pointer("/__DEFAULT_SCOPE__/webapp.live-detail/liveRoom"))
        .or_else(|| val.pointer("/data/liveRoom"))
        .or_else(|| val.get("liveRoom"));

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
        .or_else(|| {
            user_obj.and_then(|u| extract_string_or_number(u, &["roomId", "room_id"]))
        })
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
    !room_id.is_empty()
        && room_id != "0"
        && room_id.chars().all(|c| c.is_ascii_digit())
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

    let existing_keys: std::collections::BTreeSet<String> = url
        .query_pairs()
        .map(|(k, _)| k.into_owned())
        .collect();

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

    // Collect top-level cookies/tokens before unwrapping nested `response` or `data`.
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

    let (ws_url_opt, push_server_opt, route_params, inner_headers, inner_room_id, inner_cursor, inner_ext) =
        if let Some(nested) = inner {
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
    // Merge any existing Cookie header from signer with extracted ttwid/msToken cookies.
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

#[async_trait]
impl SignatureProvider for HttpSignatureProvider {
    async fn sign_room_url(
        &self,
        room_handle: &str,
        cursor: Option<&str>,
    ) -> Result<SignedSessionParams, SignerError> {
        let unique_id = normalize_room_handle(room_handle)?;
        let mut url = Url::parse(self.endpoint_url.trim())
            .map_err(|err| SignerError::InvalidEndpoint(err.to_string()))?;

        // Step 1: Resolve room_id and initial cookies (ttwid/msToken) from TikTok web when enabled.
        let mut resolved_room_id: Option<String> = None;
        let mut cookies = BTreeMap::new();
        if let Some(base) = &self.room_resolver_base_url {
            match self.resolve_room_from_web(base, &unique_id).await {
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
                RoomWebResolution::Unresolved {
                    cookies: web_cookies,
                } => {
                    cookies = web_cookies;
                }
            }
        }

        // Step 2: Build signer query parameters compatible with EulerStream & custom signers.
        let existing_keys: std::collections::BTreeSet<String> = url
            .query_pairs()
            .map(|(k, _)| k.into_owned())
            .collect();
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
        if let Some(key) = &self.api_key
            && !key.trim().is_empty()
        {
            req = req.header("x-api-key", key.trim());
        }
        if let Some(cookie_header) = format_cookie_header(&cookies) {
            req = req.header(reqwest::header::COOKIE, cookie_header);
        }

        let response = req.send().await.map_err(|err| {
            warn!(
                endpoint = %redacted_url,
                error = %err,
                "TikTok signer network request failed"
            );
            SignerError::Transient(format!("request to {redacted_url} failed: {err}"))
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
                "TikTok signer returned non-2xx HTTP status"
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
                "Failed reading TikTok signer response body"
            );
            SignerError::Transient(format!("failed reading body from {redacted_url}: {err}"))
        })?;

        let trimmed_start = bytes.iter().copied().find(|b| !b.is_ascii_whitespace());
        let treat_as_json = content_type.contains("json") || trimmed_start == Some(b'{');

        let parsed = if treat_as_json {
            let body_str = String::from_utf8_lossy(&bytes);
            parse_signer_json(&body_str, resolved_room_id, &mut cookies).inspect_err(|err| {
                warn!(
                    status = status.as_u16(),
                    endpoint = %redacted_url,
                    body_snippet = %truncate_body_snippet(&body_str),
                    error = %err,
                    "Failed parsing JSON signer response"
                );
            })?
        } else {
            parse_signer_protobuf(&bytes, resolved_room_id, &cookies).inspect_err(|err| {
                let preview = String::from_utf8_lossy(&bytes);
                warn!(
                    status = status.as_u16(),
                    endpoint = %redacted_url,
                    content_type = %content_type,
                    body_len = bytes.len(),
                    body_snippet = %truncate_body_snippet(&preview),
                    error = %err,
                    "Failed parsing binary Protobuf signer response"
                );
            })?
        };

        Ok(parsed)
    }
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
        status_line: &'static str,
        extra_headers: &'static str,
        body: Vec<u8>,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/webcast/fetch");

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
    fn redact_url_masks_api_keys_and_tokens() {
        let url = Url::parse(
            "https://tiktok.eulerstream.com/webcast/fetch?unique_id=g4p_&apiKey=secret_123&msToken=tok_abc",
        )
        .unwrap();
        let redacted = redact_url_for_log(&url);
        assert!(redacted.contains("unique_id=g4p_"));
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

    #[tokio::test]
    async fn generic_http_404_is_not_masked_as_room_offline() {
        let (url, server) = spawn_one_shot_http_server(
            "404 Not Found",
            "Content-Type: text/plain\r\n",
            b"Cannot GET /webcast/fetch".to_vec(),
        )
        .await;

        let signer = HttpSignatureProvider::new(url, None);
        let err = signer.sign_room_url("@g4p_", None).await.unwrap_err();
        let req = server.await.unwrap();

        assert!(
            req.contains("unique_id=g4p_"),
            "expected stripped handle in request query, got: {req}"
        );
        assert!(
            !req.contains("%40g4p_") && !req.contains("@g4p_"),
            "handle must not retain leading @ in HTTP request: {req}"
        );
        assert!(
            !matches!(err, SignerError::RoomOffline(_)),
            "generic 404 must NOT be masked as RoomOffline, got: {err:?}"
        );
        assert!(matches!(
            err,
            SignerError::HttpError { status: 404, ref snippet, .. }
            if snippet.contains("Cannot GET")
        ));
    }

    #[tokio::test]
    async fn explicit_offline_json_404_reports_room_offline() {
        let (url, _server) = spawn_one_shot_http_server(
            "404 Not Found",
            "Content-Type: application/json\r\n",
            br#"{"code":"NOT_LIVE","message":"User is not currently live"}"#.to_vec(),
        )
        .await;

        let signer = HttpSignatureProvider::new(url, None);
        let err = signer.sign_room_url("@g4p_", None).await.unwrap_err();
        assert_eq!(err, SignerError::RoomOffline("g4p_".to_owned()));
    }

    #[tokio::test]
    async fn parses_eulerstream_binary_protobuf_response_and_cookies() {
        let mut route_params = BTreeMap::new();
        route_params.insert("room_id".to_owned(), "7449876543210987654".to_owned());
        route_params.insert("wrss".to_owned(), "abc123".to_owned());

        let proto = WebcastResponse {
            messages: Vec::new(),
            cursor: "cur_999".to_owned(),
            fetch_interval: 1000,
            now: 1_733_600_000,
            internal_ext: "ext_xyz".to_owned(),
            fetch_type: 2,
            route_params,
            heartbeat_duration: 10_000,
            need_ack: false,
            push_server: "wss://webcast16-ws-c-useast2a.tiktok.com/webcast/im/push/v2/".to_owned(),
        };

        let (url, _server) = spawn_one_shot_http_server(
            "200 OK",
            "Content-Type: application/octet-stream\r\nx-room-id: 7449876543210987654\r\nx-set-tt-cookie: ttwid=1%7Ctest_ttwid; Path=/; HttpOnly\r\nSet-Cookie: msToken=tok_live_42; Path=/\r\n",
            proto.encode_to_vec(),
        )
        .await;

        let signer = HttpSignatureProvider::new(url, None);
        let params = signer.sign_room_url("@tlacuache_", None).await.unwrap();

        assert_eq!(params.room_id.as_deref(), Some("7449876543210987654"));
        assert_eq!(params.cursor.as_deref(), Some("cur_999"));
        assert!(params.ws_url.starts_with("wss://webcast16-ws-c-useast2a.tiktok.com/"));
        assert!(params.ws_url.contains("room_id=7449876543210987654"));
        assert!(params.ws_url.contains("wrss=abc123"));
        assert!(params.ws_url.contains("cursor=cur_999"));
        assert!(params.ws_url.contains("internal_ext=ext_xyz"));

        let cookie_hdr = params
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        assert!(cookie_hdr.contains("ttwid=1%7Ctest_ttwid"));
        assert!(cookie_hdr.contains("msToken=tok_live_42"));

        let ua_hdr = params
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        assert_eq!(ua_hdr, DEFAULT_BROWSER_USER_AGENT);
    }

    #[tokio::test]
    async fn parses_nested_json_signer_payload_with_tokens() {
        let body = br#"{
            "response": {
                "signedUrl": "wss://ws.eulerstream.com/?room_id=744000111222",
                "roomId": "744000111222",
                "cursor": "c_json_1",
                "ttwid": "ttwid_json_val",
                "msToken": "ms_json_val"
            }
        }"#
        .to_vec();

        let (url, _server) = spawn_one_shot_http_server(
            "200 OK",
            "Content-Type: application/json\r\n",
            body,
        )
        .await;

        let signer = HttpSignatureProvider::new(url, None);
        let params = signer.sign_room_url("g4p_", None).await.unwrap();
        assert_eq!(params.ws_url, "wss://ws.eulerstream.com/?room_id=744000111222");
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

    #[tokio::test]
    async fn web_room_resolver_passes_resolved_room_id_and_cookies_to_signer() {
        let web_html = r#"<html><script id="SIGI_STATE" type="application/json">{"LiveRoom":{"liveRoomUserInfo":{"liveRoom":{"roomId":"7445556667778889990","status":2}}}}</script></html>"#;
        let web_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web_addr = web_listener.local_addr().unwrap();
        let web_base = format!("http://{web_addr}");

        let web_server = tokio::spawn(async move {
            let (mut socket, _) = web_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: ttwid=web_ttwid_1; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                web_html.len(),
                web_html
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
            req
        });

        let signer_body = br#"{"ws_url":"wss://push.example/ws","cursor":"c2"}"#.to_vec();
        let (signer_url, signer_server) = spawn_one_shot_http_server(
            "200 OK",
            "Content-Type: application/json\r\n",
            signer_body,
        )
        .await;

        let signer = HttpSignatureProvider::new(signer_url, None)
            .with_room_resolver_base_url(Some(web_base));
        let params = signer.sign_room_url("@g4p_", None).await.unwrap();

        let web_req = web_server.await.unwrap();
        let signer_req = signer_server.await.unwrap();

        assert!(web_req.starts_with("GET /@g4p_/live HTTP/1.1"));
        assert!(signer_req.contains("room_id=7445556667778889990"));
        assert!(signer_req.contains("unique_id=g4p_"));
        assert!(signer_req.to_ascii_lowercase().contains("cookie: ttwid=web_ttwid_1"));
        assert_eq!(params.room_id.as_deref(), Some("7445556667778889990"));
    }
}
