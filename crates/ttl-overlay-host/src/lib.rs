//! Loopback-only External Overlay Host (`axum` HTTP + WebSocket) for OBS Browser Sources
//! (SRS Section 5.4).
//!
//! Strictly depends on `ttl-protocol` with zero database or UI dependencies.

pub mod core_assets;
pub mod error;
pub mod security;
pub mod server;

pub use error::{OverlayHostError, OverlayHostResult};
pub use security::{is_valid_addon_id, resolve_safe_overlay_path};
pub use server::{BoundOverlayHost, OverlayHostConfig, OverlayHostHandle};

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;
    use std::time::Duration;

    use futures_util::StreamExt;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::broadcast;
    use tokio_util::sync::CancellationToken;
    use ttl_protocol::{
        AutoModDisposition, ChatEvent, CoreEvent, EventEnvelope, EventSource, GiftEvent,
        OverlayHealthResponse, OverlaySessionSource, ViewerSnapshot,
    };
    use uuid::Uuid;

    use super::*;

    fn sample_viewer() -> ViewerSnapshot {
        ViewerSnapshot {
            user_id: "1001".into(),
            sec_uid: None,
            username: "@viewer1".to_owned(),
            display_name: "Viewer One".to_owned(),
            is_tiktok_mod: false,
            is_local_mod_whitelisted: false,
            total_coins_gifted: 50,
            message_count: 3,
            tags: Vec::new(),
        }
    }

    async fn raw_http_get(port: u16, path: &str, origin: Option<&str>) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
        if let Some(orig) = origin {
            req.push_str(&format!("Origin: {orig}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn rejects_non_loopback_bind_address() {
        let (tx, _) = broadcast::channel(16);
        let cancel = CancellationToken::new();
        let cfg = OverlayHostConfig {
            bind_addr: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 0,
        };
        let err = BoundOverlayHost::bind(cfg, tx, cancel).await.err().unwrap();
        assert!(matches!(err, OverlayHostError::NonLoopbackBindDenied(_)));
    }

    #[tokio::test]
    async fn health_cors_and_core_overlay_assets() {
        let (tx, _) = broadcast::channel(16);
        let cancel = CancellationToken::new();
        let bound = BoundOverlayHost::bind(
            OverlayHostConfig {
                bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: 0,
            },
            tx,
            cancel.clone(),
        )
        .await
        .unwrap();
        let handle = bound.handle();
        let port = handle.bound_port();
        let server_task = tokio::spawn(bound.serve());

        handle.set_session_source(OverlaySessionSource::Replay);

        // 1. /health with allowed loopback Origin
        let allowed_origin = format!("http://127.0.0.1:{port}");
        let resp = raw_http_get(port, "/health", Some(&allowed_origin)).await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.to_ascii_lowercase().contains("x-content-type-options: nosniff"));
        assert!(
            resp.to_ascii_lowercase()
                .contains(&format!("access-control-allow-origin: http://127.0.0.1:{port}"))
        );

        let body = resp.split("\r\n\r\n").nth(1).unwrap();
        let health: OverlayHealthResponse = serde_json::from_str(body).unwrap();
        assert_eq!(health.status, "ok");
        assert_eq!(health.port, port);
        assert_eq!(health.session_source, OverlaySessionSource::Replay);

        // 2. OBS local Browser Source context (`Origin: null`) is allowed
        let obs_resp = raw_http_get(port, "/overlays/core/index.html", Some("null")).await;
        assert!(obs_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(obs_resp.to_ascii_lowercase().contains("access-control-allow-origin: null"));
        assert!(obs_resp.contains("TTL Smart Companion"));

        // 3. External untrusted Origin must NOT receive Access-Control-Allow-Origin
        let evil_resp = raw_http_get(port, "/health", Some("https://evil.example")).await;
        assert!(evil_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(!evil_resp.to_ascii_lowercase().contains("access-control-allow-origin:"));

        cancel.cancel();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn addon_overlay_serves_valid_files_and_rejects_path_traversal() {
        let dir = TempDir::new().unwrap();
        let addon_overlays = dir.path().join("addons").join("demo-addon").join("overlays");
        std::fs::create_dir_all(&addon_overlays).unwrap();
        std::fs::write(addon_overlays.join("index.html"), "<h1>Demo Overlay</h1>").unwrap();
        // Secret file outside overlays/
        std::fs::write(dir.path().join("secret.txt"), "TOP_SECRET").unwrap();

        let (tx, _) = broadcast::channel(16);
        let cancel = CancellationToken::new();
        let bound = BoundOverlayHost::bind(
            OverlayHostConfig {
                bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: 0,
            },
            tx,
            cancel.clone(),
        )
        .await
        .unwrap();
        let handle = bound.handle();
        let port = handle.bound_port();
        let urls = handle
            .register_addon_overlays(
                "demo-addon",
                addon_overlays.clone(),
                vec![("Main".to_owned(), "index.html".to_owned())],
            )
            .unwrap();
        assert_eq!(urls.len(), 1);
        let server_task = tokio::spawn(bound.serve());

        // Valid file returns 200 OK
        let ok_resp = raw_http_get(port, "/overlays/demo-addon/index.html", None).await;
        assert!(ok_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(ok_resp.contains("<h1>Demo Overlay</h1>"));

        // Direct traversal attempt via raw HTTP (`../` and URL-encoded `%2e%2e`) must never return 200
        let trav1 = raw_http_get(port, "/overlays/demo-addon/../../secret.txt", None).await;
        assert!(!trav1.starts_with("HTTP/1.1 200 OK"));
        assert!(!trav1.contains("TOP_SECRET"));

        let trav2 = raw_http_get(port, "/overlays/demo-addon/%2e%2e/%2e%2e/secret.txt", None).await;
        assert!(!trav2.starts_with("HTTP/1.1 200 OK"));
        assert!(!trav2.contains("TOP_SECRET"));

        // Direct unit check on resolve_safe_overlay_path
        let canonical_root = std::fs::canonicalize(&addon_overlays).unwrap();
        assert!(resolve_safe_overlay_path(&canonical_root, "../../secret.txt").is_none());
        assert!(resolve_safe_overlay_path(&canonical_root, "..\\secret.txt").is_none());
        assert!(resolve_safe_overlay_path(&canonical_root, "index.html").is_some());

        cancel.cancel();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn ws_events_filters_and_streams_replay_envelopes() {
        let (tx, _) = broadcast::channel(32);
        let cancel = CancellationToken::new();
        let bound = BoundOverlayHost::bind(
            OverlayHostConfig {
                bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: 0,
            },
            tx.clone(),
            cancel.clone(),
        )
        .await
        .unwrap();
        let port = bound.handle().bound_port();
        let server_task = tokio::spawn(bound.serve());

        let url = format!("ws://127.0.0.1:{port}/ws/events?filter=Gift");
        let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();

        let session_id = Uuid::new_v4();
        // Send a Chat event (should be filtered out)
        let _ = tx.send(Arc::new(EventEnvelope::new(
            1,
            session_id,
            10,
            EventSource::Replay,
            CoreEvent::Chat(Box::new(ChatEvent {
                message_id: "m1".to_owned(),
                viewer: sample_viewer(),
                text: "filtered out".to_owned(),
                reply_to_user_id: None,
                reply_to_message_id: None,
                mentioned_user_ids: Vec::new(),
                badges: Vec::new(),
                crm_tags: Vec::new(),
                automod_disposition: AutoModDisposition::Passed,
            })),
        )));

        // Send a Replay Gift event (should be delivered!)
        let _ = tx.send(Arc::new(EventEnvelope::new(
            2,
            session_id,
            20,
            EventSource::Replay,
            CoreEvent::Gift(Box::new(GiftEvent {
                gift_id: "g1".to_owned(),
                gift_name: "Rose".to_owned(),
                viewer: sample_viewer(),
                diamond_cost: 1,
                repeat_count: 5,
                repeat_end: true,
                combo_group_id: "c1".to_owned(),
            })),
        )));

        let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let text = msg.into_text().unwrap();
        let decoded: EventEnvelope = serde_json::from_str(&text).unwrap();
        assert_eq!(decoded.source, EventSource::Replay);
        assert_eq!(decoded.payload.variant_name(), "Gift");

        cancel.cancel();
        server_task.await.unwrap();
    }
}
