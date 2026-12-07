//! Loopback-only `axum` HTTP + WebSocket server for OBS Browser Sources
//! (SRS Section 5.4).

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_TYPE, ORIGIN,
    VARY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use ttl_protocol::{
    DEFAULT_OVERLAY_PORT, EventEnvelope, OverlayHealthResponse, OverlayRegistryEntry,
    OverlaySessionSource,
};

use crate::core_assets::{CORE_APP_JS, CORE_INDEX_HTML, CORE_STYLE_CSS};
use crate::error::{OverlayHostError, OverlayHostResult};
use crate::security::{content_type_for_path, is_valid_addon_id, resolve_safe_overlay_path};

/// Configuration for the loopback External Overlay Host.
#[derive(Debug, Clone)]
pub struct OverlayHostConfig {
    /// IP address to bind. Non-loopback addresses are rejected unconditionally.
    pub bind_addr: IpAddr,
    /// Port to bind (`17845` by default; `0` binds an ephemeral loopback port for tests).
    pub port: u16,
}

impl Default for OverlayHostConfig {
    fn default() -> Self {
        Self {
            bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: DEFAULT_OVERLAY_PORT,
        }
    }
}

#[derive(Debug, Clone)]
struct RegisteredAddonOverlay {
    addon_id: String,
    canonical_root: PathBuf,
    entries: Vec<(String, String)>, // (display_name, relative_entry_path)
}

#[derive(Clone)]
struct AppState {
    bound_port: u16,
    event_tx: broadcast::Sender<Arc<EventEnvelope>>,
    session_source: Arc<RwLock<OverlaySessionSource>>,
    registry: Arc<RwLock<BTreeMap<String, RegisteredAddonOverlay>>>,
    cancel: CancellationToken,
}

/// Cheaply cloneable control handle for the running External Overlay Host.
#[derive(Clone)]
pub struct OverlayHostHandle {
    state: AppState,
}

impl std::fmt::Debug for OverlayHostHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OverlayHostHandle")
            .field("bound_port", &self.state.bound_port)
            .finish_non_exhaustive()
    }
}

impl OverlayHostHandle {
    /// Returns the actual loopback port bound by the server.
    #[must_use]
    pub const fn bound_port(&self) -> u16 {
        self.state.bound_port
    }

    /// Returns the built-in Core overlay URL for OBS Browser Source.
    #[must_use]
    pub fn core_overlay_url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/overlays/core/index.html",
            self.state.bound_port
        )
    }

    /// Updates the session source (`live` / `replay` / `idle`) reported by `GET /health`.
    pub fn set_session_source(&self, source: OverlaySessionSource) {
        if let Ok(mut guard) = self.state.session_source.write() {
            *guard = source;
        }
    }

    /// Registers an addon's static overlay root (`./data/addons/<addon-id>/overlays/`).
    ///
    /// Callers must verify the addon holds the `overlay:register` capability before invoking.
    pub fn register_addon_overlays(
        &self,
        addon_id: &str,
        overlays_dir: PathBuf,
        entries: Vec<(String, String)>,
    ) -> OverlayHostResult<Vec<String>> {
        if !is_valid_addon_id(addon_id) {
            return Err(OverlayHostError::InvalidAddonId(addon_id.to_owned()));
        }

        let canonical_root = std::fs::canonicalize(&overlays_dir).map_err(|source| {
            OverlayHostError::InvalidOverlayRoot {
                path: overlays_dir.display().to_string(),
                source,
            }
        })?;

        let mut urls = Vec::with_capacity(entries.len());
        let mut clean_entries = Vec::with_capacity(entries.len());
        for (name, rel_path) in entries {
            let trimmed = rel_path.trim_start_matches('/');
            if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains('\\') {
                continue;
            }
            urls.push(format!(
                "http://127.0.0.1:{}/overlays/{addon_id}/{trimmed}",
                self.state.bound_port
            ));
            clean_entries.push((name, trimmed.to_owned()));
        }

        if let Ok(mut guard) = self.state.registry.write() {
            guard.insert(
                addon_id.to_owned(),
                RegisteredAddonOverlay {
                    addon_id: addon_id.to_owned(),
                    canonical_root,
                    entries: clean_entries,
                },
            );
        }

        Ok(urls)
    }

    /// Removes all registered overlays owned by `addon_id`.
    pub fn unregister_addon_overlays(&self, addon_id: &str) {
        if let Ok(mut guard) = self.state.registry.write() {
            guard.remove(addon_id);
        }
    }

    /// Returns a snapshot of all currently registered addon overlays.
    #[must_use]
    pub fn list_overlays(&self) -> Vec<OverlayRegistryEntry> {
        let mut out = Vec::new();
        if let Ok(guard) = self.state.registry.read() {
            for item in guard.values() {
                for (name, rel) in &item.entries {
                    let url_path = format!("/overlays/{}/{rel}", item.addon_id);
                    let full_url = format!("http://127.0.0.1:{}{url_path}", self.state.bound_port);
                    out.push(OverlayRegistryEntry {
                        addon_id: item.addon_id.clone(),
                        name: name.clone(),
                        url_path,
                        full_url,
                    });
                }
            }
        }
        out
    }

    /// Returns the current `/health` JSON response snapshot.
    #[must_use]
    pub fn health_snapshot(&self) -> OverlayHealthResponse {
        let session_source = self
            .state
            .session_source
            .read()
            .map(|g| *g)
            .unwrap_or(OverlaySessionSource::Idle);
        OverlayHealthResponse {
            status: "ok".to_owned(),
            port: self.state.bound_port,
            session_source,
            core_overlay_url: self.core_overlay_url(),
            overlays: self.list_overlays(),
        }
    }
}

/// Prepared loopback External Overlay Host ready to be served on a Tokio task.
pub struct BoundOverlayHost {
    listener: TcpListener,
    router: Router,
    handle: OverlayHostHandle,
    cancel: CancellationToken,
}

impl BoundOverlayHost {
    /// Binds strictly to a loopback address (`127.0.0.1` / `::1`) and prepares the `axum` router.
    pub async fn bind(
        config: OverlayHostConfig,
        event_tx: broadcast::Sender<Arc<EventEnvelope>>,
        cancel: CancellationToken,
    ) -> OverlayHostResult<Self> {
        if !config.bind_addr.is_loopback() {
            return Err(OverlayHostError::NonLoopbackBindDenied(config.bind_addr));
        }

        let target_addr = SocketAddr::new(config.bind_addr, config.port);
        let listener =
            TcpListener::bind(target_addr)
                .await
                .map_err(|source| OverlayHostError::BindFailed {
                    addr: target_addr.to_string(),
                    source,
                })?;

        let local_addr = listener
            .local_addr()
            .map_err(|source| OverlayHostError::BindFailed {
                addr: target_addr.to_string(),
                source,
            })?;
        let bound_port = local_addr.port();

        let state = AppState {
            bound_port,
            event_tx,
            session_source: Arc::new(RwLock::new(OverlaySessionSource::Idle)),
            registry: Arc::new(RwLock::new(BTreeMap::new())),
            cancel: cancel.clone(),
        };

        let router = Router::new()
            .route("/health", get(health_handler))
            .route("/ws/events", get(ws_events_handler))
            .route("/overlays/core", get(core_index_handler))
            .route("/overlays/core/", get(core_index_handler))
            .route("/overlays/core/{*path}", get(core_asset_handler))
            .route("/overlays/{addon_id}/{*path}", get(addon_asset_handler))
            .layer(middleware::from_fn_with_state(
                state.clone(),
                security_and_cors_middleware,
            ))
            .with_state(state.clone());

        info!(port = bound_port, "External Overlay Host bound on loopback");

        Ok(Self {
            listener,
            router,
            handle: OverlayHostHandle { state },
            cancel,
        })
    }

    /// Returns a cloneable [`OverlayHostHandle`] for registering overlays and updating state.
    #[must_use]
    pub fn handle(&self) -> OverlayHostHandle {
        self.handle.clone()
    }

    /// Runs the `axum` HTTP/WebSocket server until `cancel` is triggered.
    pub async fn serve(self) {
        let cancel = self.cancel;
        let result = axum::serve(self.listener, self.router)
            .with_graceful_shutdown(async move {
                cancel.cancelled().await;
            })
            .await;

        if let Err(err) = result {
            warn!(error = %err, "External Overlay Host exited with error");
        }
    }
}

async fn security_and_cors_middleware(
    State(state): State<AppState>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let allowed_origin = format!("http://127.0.0.1:{}", state.bound_port);
    let origin_header = req
        .headers()
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    let cors_allowed_value = match origin_header.as_deref() {
        Some("null") => Some(HeaderValue::from_static("null")),
        Some(origin) if origin == allowed_origin => HeaderValue::from_str(origin).ok(),
        _ => None,
    };

    // Reject write methods explicitly (read-only static + WS host).
    if req.method() == Method::OPTIONS {
        let mut resp = if origin_header.is_some() && cors_allowed_value.is_none() {
            StatusCode::FORBIDDEN.into_response()
        } else {
            StatusCode::NO_CONTENT.into_response()
        };
        apply_security_headers(&mut resp, cors_allowed_value);
        return resp;
    }

    if req.method() != Method::GET && req.method() != Method::HEAD {
        let mut resp = StatusCode::METHOD_NOT_ALLOWED.into_response();
        apply_security_headers(&mut resp, cors_allowed_value);
        return resp;
    }

    let mut resp = next.run(req).await;
    apply_security_headers(&mut resp, cors_allowed_value);
    resp
}

fn apply_security_headers(resp: &mut Response, cors_origin: Option<HeaderValue>) {
    let headers = resp.headers_mut();
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, HEAD, OPTIONS"),
    );
    if let Some(origin) = cors_origin {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
}

async fn health_handler(State(state): State<AppState>) -> impl IntoResponse {
    let handle = OverlayHostHandle { state };
    (StatusCode::OK, axum::Json(handle.health_snapshot()))
}

async fn core_index_handler() -> Response {
    (
        StatusCode::OK,
        [
            (CONTENT_TYPE, "text/html; charset=utf-8"),
            (CACHE_CONTROL, "no-cache"),
        ],
        CORE_INDEX_HTML,
    )
        .into_response()
}

async fn core_asset_handler(AxumPath(path): AxumPath<String>) -> Response {
    let trimmed = path.trim_start_matches('/');
    match trimmed {
        "" | "index.html" => core_index_handler().await,
        "style.css" => (
            StatusCode::OK,
            [
                (CONTENT_TYPE, "text/css; charset=utf-8"),
                (CACHE_CONTROL, "no-cache"),
            ],
            CORE_STYLE_CSS,
        )
            .into_response(),
        "app.js" => (
            StatusCode::OK,
            [
                (CONTENT_TYPE, "application/javascript; charset=utf-8"),
                (CACHE_CONTROL, "no-cache"),
            ],
            CORE_APP_JS,
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn addon_asset_handler(
    State(state): State<AppState>,
    AxumPath((addon_id, rel_path)): AxumPath<(String, String)>,
) -> Response {
    if !is_valid_addon_id(&addon_id) {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let canonical_root = {
        let Ok(guard) = state.registry.read() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        match guard.get(&addon_id) {
            Some(entry) => entry.canonical_root.clone(),
            None => return StatusCode::NOT_FOUND.into_response(),
        }
    };

    // Perform canonical path verification on a blocking thread to avoid stalling Tokio workers.
    let rel_clone = rel_path.clone();
    let resolved = tokio::task::spawn_blocking(move || {
        resolve_safe_overlay_path(&canonical_root, &rel_clone)
    })
    .await
    .ok()
    .flatten();

    let Some(safe_path) = resolved else {
        // Distinguish traversal attempts with 403 Forbidden vs normal 404.
        if rel_path.contains("..") || rel_path.contains('\\') || rel_path.contains('\0') {
            return StatusCode::FORBIDDEN.into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    };

    let content_type = content_type_for_path(&safe_path);
    match tokio::fs::read(&safe_path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [(CONTENT_TYPE, content_type), (CACHE_CONTROL, "no-cache")],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct WsEventsQuery {
    filter: Option<String>,
}

async fn ws_events_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(query): Query<WsEventsQuery>,
) -> Response {
    let filter_set: HashSet<String> = query
        .filter
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();

    ws.on_upgrade(move |socket| handle_ws_events_client(socket, state, filter_set))
}

async fn handle_ws_events_client(
    mut socket: WebSocket,
    state: AppState,
    filter_set: HashSet<String>,
) {
    let mut rx = state.event_tx.subscribe();
    let cancel = state.cancel.clone();

    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {} // Read-only stream: ignore client text frames.
                    Some(Err(_)) => break,
                }
            }
            bus_msg = rx.recv() => {
                match bus_msg {
                    Ok(envelope) => {
                        if !filter_set.is_empty()
                            && !filter_set.contains(&envelope.payload.variant_name().to_ascii_lowercase())
                        {
                            continue;
                        }
                        if let Ok(json) = serde_json::to_string(&*envelope)
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "Overlay WebSocket client lagged behind EventBus");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}
