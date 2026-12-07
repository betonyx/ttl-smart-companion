//! Zero-dependency direct local TikTok Live [`SignatureProvider`].

use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;
use prost::Message as _;
use tracing::warn;
use url::Url;

use crate::actions::AuthSessionCookies;
use crate::error::SignerError;
use crate::proto::WebcastResponse;

use super::http_utils::{
    DEFAULT_TIKTOK_WEB_BASE, DEFAULT_TIKTOK_WEBCAST_BASE, build_http_client,
    build_ws_url_from_push_server, collect_cookies_from_headers, finalize_ws_headers,
    format_cookie_header, normalize_room_handle, redact_url_for_log,
    resolve_room_id_with_fallback, seed_session_cookies, truncate_body_snippet,
};
use super::{SignatureProvider, SignedSessionParams};

/// Direct local [`SignatureProvider`] with zero third-party SaaS dependency.
///
/// Resolves `room_id` via `/api-live/user/room/` (with `/@{handle}/live` fallback),
/// then calls `webcast/im/fetch` directly for the initial `WebcastResponse` Protobuf.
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
    /// Creates a new direct local TikTok Live provider.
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
        let initial_cookies = seed_session_cookies(self.session_cookies.as_ref());

        let (room_id, mut cookies) = resolve_room_id_with_fallback(
            &self.client,
            &self.tiktok_web_base_url,
            &unique_id,
            &initial_cookies,
        )
        .await?;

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
            warn!(endpoint = %redacted_fetch, error = %safe_err, "Direct webcast/im/fetch failed");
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
            return Err(SignerError::Transient(format!(
                "HTTP {status} from {redacted_fetch}: {}",
                truncate_body_snippet(&body)
            )));
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(SignerError::DirectBlocked {
                status: status.as_u16(),
                reason: format!(
                    "webcast/im/fetch returned HTTP {status}: {}",
                    truncate_body_snippet(&body)
                ),
            });
        }

        let bytes = response.bytes().await.map_err(|err| {
            SignerError::Transient(format!("failed reading body from {redacted_fetch}: {err}"))
        })?;
        if bytes.is_empty() {
            return Err(SignerError::DirectBlocked {
                status: status.as_u16(),
                reason: "TikTok webcast/im/fetch returned an empty Protobuf response".to_owned(),
            });
        }

        let trimmed_start = bytes.iter().copied().find(|b| !b.is_ascii_whitespace());
        if content_type.contains("text/html") || trimmed_start == Some(b'<') {
            let preview = String::from_utf8_lossy(&bytes);
            return Err(SignerError::DirectBlocked {
                status: status.as_u16(),
                reason: format!(
                    "TikTok webcast/im/fetch returned WAF/captcha HTML: {}",
                    truncate_body_snippet(&preview)
                ),
            });
        }

        let resp = WebcastResponse::decode(bytes.as_ref()).map_err(|err| {
            let preview = String::from_utf8_lossy(&bytes);
            SignerError::DirectBlocked {
                status: status.as_u16(),
                reason: format!(
                    "TikTok webcast/im/fetch returned unparseable Protobuf ({err}): {}",
                    truncate_body_snippet(&preview)
                ),
            }
        })?;
        if resp.push_server.trim().is_empty() {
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

        Ok(SignedSessionParams {
            ws_url,
            headers: finalize_ws_headers(BTreeMap::new(), &cookies),
            room_id: resolved_room_id,
            cursor: next_cursor,
        })
    }
}
