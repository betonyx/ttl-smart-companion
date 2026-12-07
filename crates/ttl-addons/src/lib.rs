//! Out-of-process Addon Platform: manifest validation, ephemeral-token local
//! WebSocket IPC, least-privilege capability gate, and crash-isolated process
//! supervisor (SRS Section 5.5).
//!
//! Strictly depends on `ttl-protocol` with zero database or UI dependencies.

pub mod error;
pub mod ipc;
pub mod manifest;
pub mod supervisor;

pub use error::{AddonError, AddonResult};
pub use ipc::{
    AddonActionCall, AddonIpcGrant, BoundIpcServer, ENV_TTL_ADDON_DATA_DIR, ENV_TTL_ADDON_ID,
    ENV_TTL_IPC_TOKEN, ENV_TTL_IPC_URL, IpcLifecycleEvent, IpcTimingConfig, constant_time_token_eq,
    generate_ephemeral_token,
};
pub use manifest::{
    DiscoveredAddon, discover_addons, is_valid_addon_id, load_addon_locale_catalog,
    load_addon_settings, parse_and_validate_manifest, save_addon_settings_atomic,
    validate_manifest,
};
pub use supervisor::{
    AddonSupervisorHandle, BoundAddonSupervisor, SupervisorSideEffect, SupervisorTimingConfig,
};

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use tempfile::TempDir;
    use tokio::sync::{broadcast, mpsc};
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_util::sync::CancellationToken;
    use ttl_protocol::{
        AddonCapability, AddonState, AddonToCoreMessage, CoreToAddonMessage, EventEnvelope,
        IPC_PROTOCOL_VERSION,
    };
    use uuid::Uuid;

    use super::*;

    fn write_manifest(dir: &Path, addon_id: &str, manifest_json: serde_json::Value) {
        let addon_dir = dir.join(addon_id);
        std::fs::create_dir_all(&addon_dir).unwrap();
        std::fs::write(
            addon_dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest_json).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn manifest_validation_accepts_valid_and_rejects_malformed() {
        let valid = json!({
            "schema_version": 1,
            "id": "echo-test",
            "name": "Echo Test Addon",
            "version": "1.0.0",
            "license": "MIT",
            "description": "Minimal M5 test addon",
            "entry_command": { "windows": [], "linux": [] },
            "capabilities": ["events:read", "crm:meta_write"],
            "default_subscriptions": ["Chat", "Gift"],
            "overlays": [],
            "locales": [],
            "settings_schema": [
                { "key": "host", "type": "string", "label": "Host", "default": "127.0.0.1" },
                { "key": "api_key", "type": "secret", "label": "API Key" },
                { "key": "mode", "type": "select", "label": "Mode", "options": ["a", "b"], "default": "a" }
            ]
        });
        let parsed = parse_and_validate_manifest(
            &valid.to_string(),
            Some("echo-test"),
            Path::new("manifest.json"),
        )
        .unwrap();
        assert_eq!(parsed.id, "echo-test");

        // Rejects overlay declaration without `overlay:register` capability.
        let missing_cap = json!({
            "schema_version": 1,
            "id": "bad-overlay",
            "name": "Bad",
            "version": "1.0.0",
            "capabilities": ["events:read"],
            "overlays": [{ "id": "main", "path": "index.html" }]
        });
        assert!(
            parse_and_validate_manifest(
                &missing_cap.to_string(),
                Some("bad-overlay"),
                Path::new("manifest.json"),
            )
            .is_err()
        );

        // Rejects path traversal in addon id.
        let bad_id = json!({
            "schema_version": 1,
            "id": "../escape",
            "name": "Escape",
            "version": "1.0.0"
        });
        assert!(
            parse_and_validate_manifest(&bad_id.to_string(), None, Path::new("manifest.json"))
                .is_err()
        );
    }

    #[tokio::test]
    async fn ipc_rejects_invalid_token_enforces_capabilities_and_pushes_settings() {
        let dir = TempDir::new().unwrap();
        write_manifest(
            dir.path(),
            "echo-addon",
            json!({
                "schema_version": 1,
                "id": "echo-addon",
                "name": "Echo Addon",
                "version": "1.0.0",
                "entry_command": { "windows": [], "linux": [] },
                "capabilities": ["events:read", "crm:meta_write"],
                "default_subscriptions": ["Chat"],
                "settings_schema": [
                    { "key": "greeting", "type": "string", "label": "Greeting", "default": "hi" },
                    { "key": "secret_token", "type": "secret", "label": "Secret" }
                ]
            }),
        );

        let (bus_tx, _) = broadcast::channel::<std::sync::Arc<EventEnvelope>>(32);
        let (action_tx, mut action_rx) = mpsc::channel::<AddonActionCall>(32);
        let (side_tx, _side_rx) = mpsc::channel::<SupervisorSideEffect>(32);
        let cancel = CancellationToken::new();

        let sup = BoundAddonSupervisor::bind(
            dir.path().to_path_buf(),
            Uuid::new_v4(),
            vec!["echo-addon".to_owned()],
            bus_tx,
            action_tx,
            side_tx,
            SupervisorTimingConfig::default(),
            cancel.clone(),
        )
        .await
        .unwrap();
        let handle = sup.handle();
        let ipc_url = handle.ipc_url().to_owned();
        let valid_token = handle.ipc_token_for_test();
        let sup_task = tokio::spawn(sup.run());

        // Give supervisor a moment to register initial enabled addon grant.
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 1. Invalid ephemeral token must be rejected immediately (socket closed without hello_ack).
        {
            let (mut bad_ws, _) = tokio_tungstenite::connect_async(&ipc_url).await.unwrap();
            let bad_hello = AddonToCoreMessage::Hello {
                v: IPC_PROTOCOL_VERSION,
                addon_id: "echo-addon".to_owned(),
                token: "0000000000000000000000000000000000000000000000000000000000000000"
                    .to_owned(),
                protocol: "json".to_owned(),
            };
            bad_ws
                .send(WsMessage::Text(
                    serde_json::to_string(&bad_hello).unwrap().into(),
                ))
                .await
                .unwrap();

            let next = tokio::time::timeout(Duration::from_secs(2), bad_ws.next())
                .await
                .unwrap();
            assert!(
                matches!(next, None | Some(Ok(WsMessage::Close(_))) | Some(Err(_))),
                "invalid token must close socket, got: {next:?}"
            );
        }

        // 2. Valid token completes handshake -> hello_ack.
        let (mut ws, _) = tokio_tungstenite::connect_async(&ipc_url).await.unwrap();
        let hello = AddonToCoreMessage::Hello {
            v: IPC_PROTOCOL_VERSION,
            addon_id: "echo-addon".to_owned(),
            token: valid_token,
            protocol: "json".to_owned(),
        };
        ws.send(WsMessage::Text(
            serde_json::to_string(&hello).unwrap().into(),
        ))
        .await
        .unwrap();

        let ack_raw = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let ack: CoreToAddonMessage = serde_json::from_str(&ack_raw).unwrap();
        assert!(matches!(ack, CoreToAddonMessage::HelloAck { .. }));

        // 3. Unauthorized action_request (`audio:play`) returns CAPABILITY_DENIED.
        let denied_req = AddonToCoreMessage::ActionRequest {
            v: IPC_PROTOCOL_VERSION,
            req_id: "req-denied".to_owned(),
            capability: AddonCapability::AudioPlay,
            action: "play_sfx".to_owned(),
            params: json!({ "alias": "obs_alerts", "file": "boom.ogg" }),
        };
        ws.send(WsMessage::Text(
            serde_json::to_string(&denied_req).unwrap().into(),
        ))
        .await
        .unwrap();

        let resp_raw = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let resp: CoreToAddonMessage = serde_json::from_str(&resp_raw).unwrap();
        match resp {
            CoreToAddonMessage::ActionResponse {
                req_id, ok, error, ..
            } => {
                assert_eq!(req_id, "req-denied");
                assert!(!ok);
                assert_eq!(error.unwrap().code, "CAPABILITY_DENIED");
            }
            other => panic!("expected ActionResponse, got {other:?}"),
        }

        // 4. Authorized action_request (`crm:meta_write`) reaches Core action channel.
        let ok_req = AddonToCoreMessage::ActionRequest {
            v: IPC_PROTOCOL_VERSION,
            req_id: "req-ok".to_owned(),
            capability: AddonCapability::CrmMetaWrite,
            action: "meta_set".to_owned(),
            params: json!({ "user_id": "42", "key": "points", "value": 100 }),
        };
        ws.send(WsMessage::Text(
            serde_json::to_string(&ok_req).unwrap().into(),
        ))
        .await
        .unwrap();

        let call = tokio::time::timeout(Duration::from_secs(2), action_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.addon_id, "echo-addon");
        assert_eq!(call.capability, AddonCapability::CrmMetaWrite);
        let _ = call.reply.send(Ok(json!({ "saved": true })));

        let ok_resp_raw = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let ok_resp: CoreToAddonMessage = serde_json::from_str(&ok_resp_raw).unwrap();
        assert!(matches!(
            ok_resp,
            CoreToAddonMessage::ActionResponse { ok: true, .. }
        ));

        // 5. Declarative settings update pushes `settings_updated` over IPC and strips `secret`.
        handle.update_settings(
            "echo-addon",
            json!({ "greeting": "hola", "secret_token": "DO_NOT_SAVE" }),
        );
        let set_raw = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let set_msg: CoreToAddonMessage = serde_json::from_str(&set_raw).unwrap();
        match set_msg {
            CoreToAddonMessage::SettingsUpdated { settings, .. } => {
                assert_eq!(settings["greeting"], "hola");
            }
            other => panic!("expected SettingsUpdated, got {other:?}"),
        }

        // Verify secret_token was NEVER written to settings.json on disk.
        let persisted =
            std::fs::read_to_string(dir.path().join("echo-addon").join("settings.json")).unwrap();
        assert!(persisted.contains("hola"));
        assert!(!persisted.contains("DO_NOT_SAVE"));

        cancel.cancel();
        sup_task.await.unwrap();
    }

    #[tokio::test]
    async fn supervisor_crash_isolation_transitions_to_faulted_after_5_crashes() {
        let dir = TempDir::new().unwrap();
        // Cross-platform immediately-exiting command (simulates crashing addon process).
        let (win_cmd, lin_cmd) = (
            json!(["cmd", "/C", "exit", "1"]),
            json!(["sh", "-c", "exit 1"]),
        );
        write_manifest(
            dir.path(),
            "crashy-addon",
            json!({
                "schema_version": 1,
                "id": "crashy-addon",
                "name": "Crashy Test Addon",
                "version": "1.0.0",
                "entry_command": { "windows": win_cmd, "linux": lin_cmd },
                "capabilities": ["events:read"]
            }),
        );

        let (bus_tx, _) = broadcast::channel::<std::sync::Arc<EventEnvelope>>(16);
        let (action_tx, _action_rx) = mpsc::channel::<AddonActionCall>(16);
        let (side_tx, _side_rx) = mpsc::channel::<SupervisorSideEffect>(32);
        let cancel = CancellationToken::new();

        // Fast test backoff while preserving exact 5-crash Faulted threshold.
        let fast_timing = SupervisorTimingConfig {
            ipc: IpcTimingConfig {
                handshake_timeout: Duration::from_secs(5),
                heartbeat_interval: Duration::from_secs(5),
                heartbeat_timeout: Duration::from_secs(15),
            },
            backoff_schedule: vec![
                Duration::from_millis(20),
                Duration::from_millis(20),
                Duration::from_millis(20),
                Duration::from_millis(20),
                Duration::from_millis(20),
            ],
            fault_window: Duration::from_secs(300),
            max_crashes_in_window: 5,
        };

        let sup = BoundAddonSupervisor::bind(
            dir.path().to_path_buf(),
            Uuid::new_v4(),
            vec!["crashy-addon".to_owned()],
            bus_tx,
            action_tx,
            side_tx,
            fast_timing,
            cancel.clone(),
        )
        .await
        .unwrap();
        let handle = sup.handle();
        let sup_task = tokio::spawn(sup.run());

        // Poll until the addon hits Faulted after 5 crashes.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut reached_faulted = false;
        while tokio::time::Instant::now() < deadline {
            let snaps = handle.snapshots();
            if let Some(snap) = snaps.iter().find(|s| s.id == "crashy-addon")
                && snap.state == AddonState::Faulted
            {
                assert!(snap.crash_count_in_window >= 5);
                reached_faulted = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(
            reached_faulted,
            "addon should transition to Faulted after 5 crashes within 5 min"
        );

        cancel.cancel();
        sup_task.await.unwrap();
    }
}
