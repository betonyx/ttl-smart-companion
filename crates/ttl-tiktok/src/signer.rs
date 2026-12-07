//! Pluggable async [`SignatureProvider`] trait for obtaining signed TikTok Live
//! WebSocket URLs (`X-Bogus` / `msToken`) plus default HTTP and offline mock
//! implementations.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::SignerError;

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

/// Default HTTP [`SignatureProvider`] supporting EulerStream or custom self-hosted signers.
#[derive(Debug, Clone)]
pub struct HttpSignatureProvider {
    endpoint_url: String,
    api_key: Option<String>,
    client: reqwest::Client,
}

impl HttpSignatureProvider {
    /// Creates a new HTTP signer targeting `endpoint_url` with an optional API key.
    pub fn new(endpoint_url: impl Into<String>, api_key: Option<String>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("TTLSmartCompanion/2.0")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            endpoint_url: endpoint_url.into(),
            api_key,
            client,
        }
    }

    /// Returns the configured signer endpoint URL.
    #[must_use]
    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }
}

#[derive(Debug, Deserialize)]
struct SignerJsonResponse {
    #[serde(alias = "signedUrl", alias = "wsUrl", alias = "url")]
    ws_url: Option<String>,
    #[serde(alias = "roomId")]
    room_id: Option<String>,
    cursor: Option<String>,
    #[serde(default)]
    headers: std::collections::BTreeMap<String, String>,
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

        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("uniqueId", &unique_id);
            pairs.append_pair("client", "ttl-smart-companion");
            if let Some(cur) = cursor
                && !cur.is_empty()
            {
                pairs.append_pair("cursor", cur);
            }
        }

        let mut req = self.client.get(url);
        if let Some(key) = &self.api_key
            && !key.trim().is_empty()
        {
            req = req.header("x-api-key", key.trim());
        }

        let response = req
            .send()
            .await
            .map_err(|err| SignerError::Transient(err.to_string()))?;

        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(SignerError::AuthFailed(format!("HTTP {status}")));
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(SignerError::RoomOffline(unique_id));
        }
        if status == reqwest::StatusCode::BAD_REQUEST {
            return Err(SignerError::InvalidHandle(unique_id));
        }
        if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(SignerError::Transient(format!("HTTP {status}")));
        }
        if !status.is_success() {
            return Err(SignerError::MalformedResponse(format!(
                "unexpected signer status HTTP {status}"
            )));
        }

        let body = response
            .text()
            .await
            .map_err(|err| SignerError::Transient(err.to_string()))?;

        let parsed: SignerJsonResponse = serde_json::from_str(&body)
            .map_err(|err| SignerError::MalformedResponse(err.to_string()))?;

        let ws_url = parsed
            .ws_url
            .filter(|u| u.starts_with("ws://") || u.starts_with("wss://"))
            .ok_or_else(|| {
                SignerError::MalformedResponse(
                    "signer response missing valid ws:// or wss:// url".to_owned(),
                )
            })?;

        let headers = parsed.headers.into_iter().collect();

        Ok(SignedSessionParams {
            ws_url,
            headers,
            room_id: parsed.room_id,
            cursor: parsed.cursor,
        })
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
    use super::*;

    #[test]
    fn normalize_room_handle_strips_at_and_rejects_invalid() {
        assert_eq!(normalize_room_handle("@valeria_vr").unwrap(), "valeria_vr");
        assert_eq!(normalize_room_handle("  creator.01 ").unwrap(), "creator.01");
        assert!(normalize_room_handle("").is_err());
        assert!(normalize_room_handle("@@@").is_err());
        assert!(normalize_room_handle("bad handle!").is_err());
    }
}
