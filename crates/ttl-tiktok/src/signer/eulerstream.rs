//! EulerStream `TikTokLive` v7 API [`SignatureProvider`].

use std::fmt;

use async_trait::async_trait;
use tracing::{debug, warn};
use url::Url;
use zeroize::Zeroizing;

use crate::actions::AuthSessionCookies;
use crate::error::SignerError;

use super::http_utils::{
    DEFAULT_TIKTOK_WEB_BASE, build_http_client, collect_cookies_from_headers,
    is_explicit_offline_payload, normalize_room_handle, parse_signer_body, redact_url_for_log,
    resolve_room_id_with_fallback, seed_session_cookies, truncate_body_snippet,
};
use super::{DEFAULT_BROWSER_USER_AGENT, SignatureProvider, SignedSessionParams};

/// Default EulerStream API base URL.
pub const DEFAULT_EULERSTREAM_API_BASE: &str = "https://api.eulerstream.com";

/// Normalizes an EulerStream API base URL, upgrading legacy `tiktok.eulerstream.com`
/// hosts and stripping deprecated `/webcast/fetch` or `/webcast/room_info` suffixes.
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

/// Provider for EulerStream's `TikTokLive` v7 API (`https://api.eulerstream.com`).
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
    /// Creates a new EulerStream API provider targeting `base_url`.
    #[must_use]
    pub fn new(base_url: impl Into<String>, api_key: Option<Zeroizing<String>>) -> Self {
        Self {
            base_url: normalize_eulerstream_base_url(&base_url.into()),
            tiktok_web_base_url: DEFAULT_TIKTOK_WEB_BASE.to_owned(),
            api_key,
            session_cookies: None,
            client: build_http_client(),
        }
    }

    /// Overrides the TikTok web base URL used for `/api-live/user/room/` resolution.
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

    if matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED
            | reqwest::StatusCode::FORBIDDEN
            | reqwest::StatusCode::TOO_MANY_REQUESTS
    ) {
        return SignerError::HttpError {
            status: status.as_u16(),
            endpoint: redacted_url,
            snippet,
        };
    }
    if status.is_server_error() {
        return SignerError::Transient(format!("HTTP {status} from {redacted_url}: {snippet}"));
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

        // EulerStream rejects requests containing both `room_id` and `unique_id` (HTTP 422),
        // so send exclusively `room_id` when resolved locally, or `unique_id` as fallback.
        let initial_cookies = seed_session_cookies(self.session_cookies.as_ref());
        let (resolved_room_id, mut cookies) = match resolve_room_id_with_fallback(
            &self.client,
            &self.tiktok_web_base_url,
            &unique_id,
            &initial_cookies,
        )
        .await
        {
            Ok((room_id, resolved_cookies)) => (Some(room_id), resolved_cookies),
            Err(SignerError::RoomOffline(handle)) => return Err(SignerError::RoomOffline(handle)),
            Err(err) => {
                debug!(
                    room = %unique_id,
                    error = %err,
                    "Local room_id lookup failed; falling back to EulerStream unique_id"
                );
                (None, initial_cookies)
            }
        };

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
            warn!(endpoint = %redacted_url, error = %safe_err, "EulerStream webcast/fetch failed");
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
