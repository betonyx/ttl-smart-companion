//! Custom / self-hosted HTTP [`SignatureProvider`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use async_trait::async_trait;
use tracing::warn;
use url::Url;
use zeroize::Zeroizing;

use crate::error::SignerError;

use super::http_utils::{
    DEFAULT_TIKTOK_WEB_BASE, RoomWebResolution, build_http_client, collect_cookies_from_headers,
    fetch_room_from_tiktok_web, format_cookie_header, is_explicit_offline_payload,
    is_loopback_endpoint, normalize_room_handle, parse_signer_body, redact_url_for_log,
    truncate_body_snippet,
};
use super::{SignatureProvider, SignedSessionParams};

/// Custom / self-hosted HTTP [`SignatureProvider`] supporting both binary Protobuf
/// `WebcastResponse` and JSON (`signedUrl` / `ws_url` / `url`) responses.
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
    #[must_use]
    pub fn new(endpoint_url: impl Into<String>, api_key: Option<Zeroizing<String>>) -> Self {
        let endpoint_url = endpoint_url.into();
        let room_resolver_base_url = (!is_loopback_endpoint(&endpoint_url))
            .then(|| DEFAULT_TIKTOK_WEB_BASE.to_owned());
        Self {
            endpoint_url,
            api_key,
            room_resolver_base_url,
            client: build_http_client(),
        }
    }

    /// Overrides the TikTok web room-ID resolution base URL.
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
            warn!(endpoint = %redacted_url, error = %safe_err, "Custom signer request failed");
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
