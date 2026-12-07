//! Shared HTTP, URL redaction, cookie merging, room-ID resolution, and
//! Protobuf/JSON signer response parsing utilities.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use prost::Message as _;
use serde::Deserialize;
use tracing::{debug, info, warn};
use url::Url;

use crate::actions::AuthSessionCookies;
use crate::error::SignerError;
use crate::proto::WebcastResponse;

use super::{DEFAULT_BROWSER_USER_AGENT, SignedSessionParams};

pub(crate) const DEFAULT_TIKTOK_WEB_BASE: &str = "https://www.tiktok.com";
pub(crate) const DEFAULT_TIKTOK_WEBCAST_BASE: &str = "https://webcast.tiktok.com";
const MAX_ERROR_SNIPPET_BYTES: usize = 256;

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

/// Returns a redacted URL string safe for logs and health alerts, masking
/// credentials, API keys, tokens, and cookies in query parameters.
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

pub(crate) fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(DEFAULT_BROWSER_USER_AGENT)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

pub(crate) fn seed_session_cookies(
    session_cookies: Option<&AuthSessionCookies>,
) -> BTreeMap<String, String> {
    let mut cookies = BTreeMap::new();
    if let Some(auth) = session_cookies {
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

pub(crate) fn truncate_body_snippet(raw: &str) -> String {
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

pub(crate) fn is_explicit_offline_payload(body: &str) -> bool {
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

    let candidates = [
        val.get("error").and_then(serde_json::Value::as_str),
        val.get("message").and_then(serde_json::Value::as_str),
        val.get("code").and_then(serde_json::Value::as_str),
        val.get("status").and_then(serde_json::Value::as_str),
        val.pointer("/data/message")
            .and_then(serde_json::Value::as_str),
        val.pointer("/response/message")
            .and_then(serde_json::Value::as_str),
    ];

    for text in candidates.into_iter().flatten() {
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

pub(crate) enum RoomWebResolution {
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
pub(crate) enum ParsedWebRoom {
    Live { room_id: String },
    ConfirmedOffline,
    Unresolved,
}

/// Resolves `room_id` via TikTok's `/api-live/user/room/` JSON API first,
/// falling back to `/@{handle}/live` HTML scraping only if JSON lookup omits `roomId`.
pub(crate) async fn resolve_room_id_with_fallback(
    client: &reqwest::Client,
    tiktok_web_base_url: &str,
    unique_id: &str,
    initial_cookies: &BTreeMap<String, String>,
) -> Result<(String, BTreeMap<String, String>), SignerError> {
    match fetch_room_from_tiktok_api_json(client, tiktok_web_base_url, unique_id, initial_cookies)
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
                client,
                tiktok_web_base_url,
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

pub(crate) async fn fetch_room_from_tiktok_api_json(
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
            warn!(endpoint = %redacted, error = %safe_err, "TikTok /api-live/user/room/ request failed");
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
            return RoomWebResolution::Transient {
                reason: format!("failed reading body from {redacted}: {err}"),
                cookies,
            };
        }
    };

    if status.is_server_error() {
        let snippet = truncate_body_snippet(&body);
        return RoomWebResolution::Transient {
            reason: format!("HTTP {status} from {redacted}: {snippet}"),
            cookies,
        };
    }
    if !status.is_success() {
        let snippet = truncate_body_snippet(&body);
        return RoomWebResolution::Blocked {
            status: status.as_u16(),
            reason: format!("TikTok /api-live/user/room/ returned HTTP {status}: {snippet}"),
            cookies,
        };
    }

    match parse_tiktok_api_live_room_json(&body) {
        ParsedWebRoom::Live { room_id } => {
            debug!(room = %unique_id, %room_id, "Resolved room_id from /api-live/user/room/");
            RoomWebResolution::Live { room_id, cookies }
        }
        ParsedWebRoom::ConfirmedOffline => {
            info!(room = %unique_id, "TikTok /api-live/user/room/ confirmed room offline (status=4)");
            RoomWebResolution::ConfirmedOffline
        }
        ParsedWebRoom::Unresolved => {
            let snippet = truncate_body_snippet(&body);
            RoomWebResolution::Blocked {
                status: status.as_u16(),
                reason: format!("TikTok /api-live/user/room/ missing roomId: {snippet}"),
                cookies,
            }
        }
    }
}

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

pub(crate) async fn fetch_room_from_tiktok_web(
    client: &reqwest::Client,
    base_url: &str,
    unique_id: &str,
    initial_cookies: &BTreeMap<String, String>,
) -> RoomWebResolution {
    let mut cookies = initial_cookies.clone();
    let trimmed_base = base_url.trim_end_matches('/');
    let Ok(live_url) = Url::parse(&format!("{trimmed_base}/@{unique_id}/live")) else {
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
            return RoomWebResolution::Transient {
                reason: format!("failed reading body from {redacted}: {err}"),
                cookies,
            };
        }
    };

    if status.is_server_error() {
        let snippet = truncate_body_snippet(&body);
        return RoomWebResolution::Transient {
            reason: format!("HTTP {status} from {redacted}: {snippet}"),
            cookies,
        };
    }
    if !status.is_success() {
        let snippet = truncate_body_snippet(&body);
        return RoomWebResolution::Blocked {
            status: status.as_u16(),
            reason: format!("TikTok web returned HTTP {status}: {snippet}"),
            cookies,
        };
    }

    match parse_tiktok_live_room_html(&body) {
        ParsedWebRoom::Live { room_id } => RoomWebResolution::Live { room_id, cookies },
        ParsedWebRoom::ConfirmedOffline => RoomWebResolution::ConfirmedOffline,
        ParsedWebRoom::Unresolved => {
            let snippet = truncate_body_snippet(&body);
            RoomWebResolution::Blocked {
                status: status.as_u16(),
                reason: format!("WAF/captcha or non-room HTML response: {snippet}"),
                cookies,
            }
        }
    }
}

pub(crate) fn parse_tiktok_live_room_html(body: &str) -> ParsedWebRoom {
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
        || val.pointer("/data/is_live").and_then(serde_json::Value::as_bool) == Some(false)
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
        .or_else(|| user_obj.and_then(|u| u.get("status")).and_then(serde_json::Value::as_i64))
        .or_else(|| val.get("status").and_then(serde_json::Value::as_i64));

    let room_id = live_room
        .and_then(|lr| extract_string_or_number(lr, &["roomId", "room_id", "id_str", "id"]))
        .or_else(|| user_obj.and_then(|u| extract_string_or_number(u, &["roomId", "room_id"])))
        .or_else(|| extract_string_or_number(&val, &["roomId", "room_id"]));

    // TikTok LiveRoom status: 2 = live, 4 = ended/offline.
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
    let dq = format!("id=\"{script_id}\"");
    let sq = format!("id='{script_id}'");
    let marker_pos = html.find(&dq).or_else(|| html.find(&sq))?;
    let after_marker = &html[marker_pos..];
    let tag_end = after_marker.find('>')?;
    let content = &after_marker[tag_end + 1..];
    let close_pos = content.find("</script>")?;
    let trimmed = content[..close_pos].trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn extract_string_or_number(obj: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        let Some(v) = obj.get(*key) else {
            continue;
        };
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
    None
}

fn is_valid_room_id(room_id: &str) -> bool {
    !room_id.is_empty() && room_id != "0" && room_id.chars().all(|c| c.is_ascii_digit())
}

pub(crate) fn is_loopback_endpoint(endpoint_url: &str) -> bool {
    let Ok(url) = Url::parse(endpoint_url.trim()) else {
        return false;
    };
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "::1"))
}

pub(crate) fn collect_cookies_from_headers(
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

pub(crate) fn parse_cookie_header_into(raw: &str, cookies: &mut BTreeMap<String, String>) {
    for segment in raw.split(';') {
        let Some((name, val)) = segment.trim().split_once('=') else {
            continue;
        };
        let key = name.trim();
        let val = val.trim();
        if key.is_empty() || val.is_empty() {
            continue;
        }
        if matches!(
            key.to_ascii_lowercase().as_str(),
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

pub(crate) fn format_cookie_header(cookies: &BTreeMap<String, String>) -> Option<String> {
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

pub(crate) fn build_ws_url_from_push_server(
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
        for (key, opt) in [
            ("room_id", room_id),
            ("cursor", cursor),
            ("internal_ext", internal_ext),
        ] {
            if let Some(val) = opt
                && !val.is_empty()
                && !existing_keys.contains(key)
                && !route_params.contains_key(key)
            {
                pairs.append_pair(key, val);
            }
        }
        for (k, v) in [
            ("aid", "1988"),
            ("app_name", "tiktok_web"),
            ("version_code", "180800"),
            ("webcast_sdk_version", "1.3.0"),
            ("update_version_code", "1.3.0"),
            ("compress", "gzip"),
            ("host", "https://webcast.tiktok.com"),
        ] {
            if !existing_keys.contains(k) && !route_params.contains_key(k) {
                pairs.append_pair(k, v);
            }
        }
    }

    Ok(url.to_string())
}

pub(crate) fn parse_signer_body(
    bytes: &[u8],
    content_type: &str,
    status_code: u16,
    redacted_url: &str,
    resolved_room_id: Option<String>,
    cookies: &mut BTreeMap<String, String>,
) -> Result<SignedSessionParams, SignerError> {
    let trimmed_start = bytes.iter().copied().find(|b| !b.is_ascii_whitespace());
    if content_type.contains("json") || trimmed_start == Some(b'{') {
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
                body_snippet = %truncate_body_snippet(&preview),
                error = %err,
                "Failed parsing binary Protobuf signer response"
            );
        })
    }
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

    let ws_url = if let Some(u) =
        ws_url_opt.filter(|u| u.starts_with("ws://") || u.starts_with("wss://"))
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

    Ok(SignedSessionParams {
        ws_url,
        headers: finalize_ws_headers(merged_headers, cookies),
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

    Ok(SignedSessionParams {
        ws_url,
        headers: finalize_ws_headers(BTreeMap::new(), cookies),
        room_id,
        cursor,
    })
}

pub(crate) fn finalize_ws_headers(
    mut headers: BTreeMap<String, String>,
    cookies: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut combined_cookies = cookies.clone();
    if let Some(key) = headers
        .keys()
        .find(|k| k.eq_ignore_ascii_case("cookie"))
        .cloned()
        && let Some(existing_val) = headers.remove(&key)
    {
        parse_cookie_header_into(&existing_val, &mut combined_cookies);
    }
    if let Some(cookie_header) = format_cookie_header(&combined_cookies) {
        headers.insert("Cookie".to_owned(), cookie_header);
    }
    if !headers.keys().any(|k| k.eq_ignore_ascii_case("user-agent")) {
        headers.insert("User-Agent".to_owned(), DEFAULT_BROWSER_USER_AGENT.to_owned());
    }
    headers.into_iter().collect()
}
