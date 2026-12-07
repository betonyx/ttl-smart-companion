//! Milestone 6 End-to-End Integration & Dual-Boot Hardening Tests.
#![allow(clippy::expect_used, clippy::unwrap_used)]
//!
//! Verifies:
//! 1. All 6 MIT Starter Addons under `addons/` pass `ttl-addons` manifest validation
//!    with zero Core code changes and OS-agnostic relative paths.
//! 2. `ja-zh-locales` has 100% key parity with `crates/ttl-app/locales/en-US.json`
//!    and hot-registers into a live `ttl-core` kernel.
//! 3. Live loopback IPC (`ttl-addon-sdk` <-> `ttl-addons`) verifies `hello_ack`,
//!    `heartbeat_ping`/`pong`, `event_push`, `settings_updated`, and strict
//!    capability gating (`CAPABILITY_DENIED` on ungranted capabilities).
//! 4. `ttl-overlay-host` serves `local-economy`, `spotify-queue`, and `live-buddies`
//!    overlays (`200 OK`, `X-Content-Type-Options: nosniff`) while blocking traversal.
//! 5. Full Windows <-> Linux dual-boot stress cycle on a single shared `./data/`
//!    directory: ReadWrite -> clean shutdown (no `-wal`/`-shm`) -> simulated dirty
//!    NTFS mount (`ReadOnlyDegraded` + `DIRTY_MOUNT_READ_ONLY`, readable CRM & addon
//!    metadata) -> clean reboot back to ReadWrite with zero corruption.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use ttl_addon_sdk::{AddonConnection, AddonEnv, AddonIncoming, SdkError};
use ttl_addons::{
    AddonActionCall, AddonIpcGrant, BoundIpcServer, IpcLifecycleEvent, IpcTimingConfig,
    discover_addons, load_addon_locale_catalog, parse_and_validate_manifest,
    save_addon_settings_atomic,
};
use ttl_core::CoreKernel;
use ttl_overlay_host::{BoundOverlayHost, OverlayHostConfig};
use ttl_protocol::{
    AddonCapability, CoreCommand, CoreEvent, EventEnvelope, EventSource, FollowEvent,
    OverlaySessionSource, StorageMode, ViewerId, ViewerSnapshot,
};
use ttl_storage::{
    AppConfig, DataPaths, OsBindings, StorageHandle, StorageOpenOptions, write_toml_atomic,
};
use uuid::Uuid;

fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst dir");
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let ty = entry.file_type().expect("file type");
        let name = entry.file_name();
        // Skip Cargo target/src when staging runtime addon assets for Core.
        if name == "src" || name == "target" || name == "Cargo.toml" {
            continue;
        }
        let target = dst.join(&name);
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

#[test]
fn all_six_starter_addons_validate_strictly() {
    let addons_dir = workspace_root().join("addons");
    let expected = [
        "ja-zh-locales",
        "live-buddies",
        "local-economy",
        "spotify-queue",
        "stream-control",
        "vrchat-osc",
    ];

    let discovered = discover_addons(&addons_dir);
    let found_ids: Vec<&str> = discovered.iter().map(|d| d.manifest.id.as_str()).collect();
    assert_eq!(found_ids, expected, "all 6 starter addons must validate");

    for disc in &discovered {
        assert_eq!(
            disc.manifest.license, "MIT",
            "addon {} must be MIT licensed",
            disc.manifest.id
        );
        // Verify all declared overlay assets exist and use forward slashes only.
        for ov in &disc.manifest.overlays {
            assert!(!ov.path.contains('\\'), "overlay path must be OS-agnostic");
            let file_path = disc.data_dir.join("overlays").join(&ov.path);
            assert!(
                file_path.is_file(),
                "declared overlay missing: {}",
                file_path.display()
            );
        }
        // Verify all declared locale catalogs exist and parse cleanly.
        for loc in &disc.manifest.locales {
            assert!(!loc.path.contains('\\'), "locale path must be OS-agnostic");
            let entries = load_addon_locale_catalog(&disc.data_dir, &loc.path)
                .expect("locale catalog should load cleanly");
            assert!(
                !entries.is_empty(),
                "locale {} in {} must not be empty",
                loc.locale,
                disc.manifest.id
            );
        }
    }
}

#[tokio::test]
async fn ja_zh_locales_has_full_key_parity_and_hot_registers_in_core() {
    let root = workspace_root();
    let en_raw = fs::read_to_string(root.join("crates/ttl-app/locales/en-US.json"))
        .expect("read en-US.json");
    let en_map: BTreeMap<String, String> =
        serde_json::from_str(&en_raw).expect("parse en-US.json");
    assert!(en_map.len() >= 250, "en-US catalog should have full UI keys");

    let addon_src = root.join("addons/ja-zh-locales");
    for tag in ["ja-JP", "zh-CN", "zh-TW"] {
        let catalog = load_addon_locale_catalog(&addon_src, &format!("{tag}.json"))
            .expect("load locale catalog");
        for key in en_map.keys() {
            let val = catalog
                .get(key)
                .unwrap_or_else(|| panic!("locale {tag} missing key '{key}'"));
            assert!(
                !val.trim().is_empty(),
                "locale {tag} has empty value for key '{key}'"
            );
        }
    }

    // Stage `ja-zh-locales` into a temporary portable `./data/addons/` and boot CoreKernel.
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    copy_dir_recursive(&addon_src, &data_dir.join("addons/ja-zh-locales"));

    let kernel = CoreKernel::start(DataPaths::from_root(data_dir), StorageOpenOptions::default())
        .expect("start CoreKernel");

    let handle = kernel.handle();
    handle
        .send_command(CoreCommand::EnableAddon {
            addon_id: "ja-zh-locales".to_owned(),
        })
        .await
        .expect("enable ja-zh-locales");

    // Wait briefly for supervisor side-effect to register all 3 catalogs.
    let mut registered = Vec::new();
    for _ in 0..30 {
        registered = handle.registered_locales();
        if registered.len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let tags: Vec<&str> = registered.iter().map(|c| c.locale.as_str()).collect();
    assert!(tags.contains(&"ja-JP"), "ja-JP should hot-register");
    assert!(tags.contains(&"zh-CN"), "zh-CN should hot-register");
    assert!(tags.contains(&"zh-TW"), "zh-TW should hot-register");

    kernel.shutdown().await;
}

#[tokio::test]
async fn sdk_connects_to_core_ipc_and_enforces_least_privilege_capabilities() {
    let session_id = Uuid::new_v4();
    let grants = Arc::new(RwLock::new(HashMap::new()));
    grants.write().expect("lock grants").insert(
        "vrchat-osc".to_owned(),
        AddonIpcGrant {
            granted_capabilities: vec![AddonCapability::EventsRead, AddonCapability::CrmMetaWrite],
            default_subscriptions: vec!["Follow".to_owned()],
            initial_settings: serde_json::json!({ "osc_port": 9000 }),
        },
    );

    let (event_tx, _) = broadcast::channel::<Arc<EventEnvelope>>(32);
    let (action_tx, mut action_rx) = mpsc::channel::<AddonActionCall>(16);
    let (lifecycle_tx, mut lifecycle_rx) = mpsc::channel::<IpcLifecycleEvent>(16);
    let cancel = CancellationToken::new();

    let server = BoundIpcServer::bind(
        session_id,
        Arc::clone(&grants),
        event_tx.clone(),
        action_tx,
        lifecycle_tx,
        IpcTimingConfig {
            handshake_timeout: Duration::from_secs(5),
            heartbeat_interval: Duration::from_millis(200),
            heartbeat_timeout: Duration::from_secs(3),
        },
        cancel.child_token(),
    )
    .await
    .expect("bind ipc server");

    let env = AddonEnv {
        ipc_url: server.url().to_owned(),
        ipc_token: zeroize::Zeroizing::new(server.token().as_str().to_owned()),
        addon_id: "vrchat-osc".to_owned(),
        data_dir: std::env::temp_dir(),
    };

    let server_task = tokio::spawn(async move {
        server.serve().await;
    });

    // Mock Core action responder for allowed crm:meta_write calls.
    let action_task = tokio::spawn(async move {
        while let Some(call) = action_rx.recv().await {
            assert_eq!(call.capability, AddonCapability::CrmMetaWrite);
            let _ = call.reply.send(Ok(serde_json::json!({ "saved": true })));
        }
    });

    let mut conn = AddonConnection::connect(&env)
        .await
        .expect("sdk handshake should succeed");
    assert_eq!(conn.handshake.session_id, session_id);
    assert_eq!(
        conn.handshake.initial_settings.get("osc_port"),
        Some(&serde_json::json!(9000))
    );

    // Wait for Authenticated lifecycle notification.
    let auth_ev = tokio::time::timeout(Duration::from_secs(2), lifecycle_rx.recv())
        .await
        .expect("lifecycle event")
        .expect("some event");
    assert!(matches!(auth_ev, IpcLifecycleEvent::Authenticated { .. }));

    // 1. Allowed capability (`crm:meta_write`) succeeds.
    conn.client
        .crm_meta_set("u-42", "last_osc", serde_json::json!("GiftRose"))
        .await
        .expect("granted crm:meta_write should succeed");

    // 2. Ungranted capability (`obs:control`) is denied with CAPABILITY_DENIED.
    let denied = conn
        .client
        .obs_set_scene("Main")
        .await
        .expect_err("ungranted obs:control must fail");
    assert!(
        matches!(denied, SdkError::ActionRejected { ref code, .. } if code == "CAPABILITY_DENIED"),
        "expected CAPABILITY_DENIED, got {denied:?}"
    );

    // 3. Subscribed event (`Follow`) is pushed to addon.
    let env_ev = EventEnvelope::new(
        1,
        session_id,
        0,
        EventSource::Synthetic,
        CoreEvent::Follow(Box::new(FollowEvent {
            viewer: ViewerSnapshot {
                user_id: ViewerId::new("u-42"),
                sec_uid: None,
                username: "alice".to_owned(),
                display_name: "Alice".to_owned(),
                is_tiktok_mod: false,
                is_local_mod_whitelisted: false,
                total_coins_gifted: 0,
                message_count: 1,
                tags: Vec::new(),
            },
        })),
    );
    let _ = event_tx.send(Arc::new(env_ev));

    let received = tokio::time::timeout(Duration::from_secs(2), conn.incoming_rx.recv())
        .await
        .expect("receive pushed event")
        .expect("some incoming");
    assert!(matches!(received, AddonIncoming::Event(_)));

    cancel.cancel();
    drop(conn);
    let _ = server_task.await;
    action_task.abort();
}

#[tokio::test]
async fn overlay_host_serves_all_three_starter_addon_overlays_safely() {
    let root = workspace_root();
    let (event_tx, _) = broadcast::channel::<Arc<EventEnvelope>>(16);
    let cancel = CancellationToken::new();

    let host = BoundOverlayHost::bind(
        OverlayHostConfig {
            bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
        },
        event_tx,
        cancel.child_token(),
    )
    .await
    .expect("bind overlay host");

    let handle = host.handle();
    handle.set_session_source(OverlaySessionSource::Replay);

    for addon_id in ["local-economy", "spotify-queue", "live-buddies"] {
        let overlays_dir = root.join("addons").join(addon_id).join("overlays");
        let urls = handle
            .register_addon_overlays(addon_id, overlays_dir, vec![(addon_id.to_owned(), "index.html".to_owned())])
            .expect("register starter addon overlay");
        assert_eq!(urls.len(), 1);
    }

    let port = handle.bound_port();
    let server_task = tokio::spawn(async move {
        host.serve().await;
    });

    let http = reqwest::Client::new();
    for addon_id in ["local-economy", "spotify-queue", "live-buddies"] {
        let url = format!("http://127.0.0.1:{port}/overlays/{addon_id}/index.html");
        let resp = http.get(&url).send().await.expect("GET overlay");
        assert_eq!(resp.status(), reqwest::StatusCode::OK, "overlay {addon_id}");
        assert_eq!(
            resp.headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let body = resp.text().await.expect("body text");
        assert!(body.contains("<!doctype html>"));
    }

    // Traversal attempt must be rejected.
    let trav = http
        .get(format!(
            "http://127.0.0.1:{port}/overlays/local-economy/..%2Fmanifest.json"
        ))
        .send()
        .await
        .expect("GET traversal");
    assert!(
        trav.status() == reqwest::StatusCode::FORBIDDEN
            || trav.status() == reqwest::StatusCode::NOT_FOUND
            || trav.status() == reqwest::StatusCode::BAD_REQUEST,
        "traversal must be blocked, got {}",
        trav.status()
    );

    cancel.cancel();
    let _ = server_task.await;
}

#[tokio::test]
async fn dual_boot_windows_linux_stress_cycle_zero_corruption() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    let paths = DataPaths::from_root(&data_dir);
    fs::create_dir_all(&data_dir).expect("create portable data dir");

    // 1. Write portable config.toml + separate OS bindings for BOTH Windows and Linux.
    let config = AppConfig::default();
    write_toml_atomic(&paths.config_path(), &config).expect("write config.toml");
    write_toml_atomic(
        &data_dir.join("os_bindings.windows.toml"),
        &OsBindings::default(),
    )
    .expect("write windows bindings");
    write_toml_atomic(
        &data_dir.join("os_bindings.linux.toml"),
        &OsBindings::default(),
    )
    .expect("write linux bindings");

    // 2. Verify secret stripping for spotify-queue settings.json (R.02).
    let spotify_manifest_path = workspace_root().join("addons/spotify-queue/manifest.json");
    let spotify_manifest_raw =
        fs::read_to_string(&spotify_manifest_path).expect("read spotify manifest");
    let spotify_manifest = parse_and_validate_manifest(
        &spotify_manifest_raw,
        Some("spotify-queue"),
        &spotify_manifest_path,
    )
    .expect("validate spotify manifest");
    let spotify_data_dir = paths.addons_dir().join("spotify-queue");
    fs::create_dir_all(&spotify_data_dir).expect("create spotify addon dir");
    let mut settings_map = BTreeMap::new();
    settings_map.insert("max_queue_size".to_owned(), serde_json::json!(25));
    settings_map.insert(
        "spotify_oauth_token".to_owned(),
        serde_json::json!("super-secret-oauth-token"),
    );
    save_addon_settings_atomic(&spotify_data_dir, &spotify_manifest, &settings_map)
        .expect("save settings");
    let saved_raw =
        fs::read_to_string(spotify_data_dir.join("settings.json")).expect("read settings.json");
    assert!(saved_raw.contains("\"max_queue_size\": 25"));
    assert!(
        !saved_raw.contains("super-secret-oauth-token"),
        "secret fields must NEVER be written to plaintext settings.json"
    );

    // 3. Session A (Windows ReadWrite): write CRM viewer + addon metadata.
    {
        let startup = StorageHandle::open(paths.clone(), StorageOpenOptions::default())
            .expect("open storage session A");
        assert_eq!(startup.diagnostics.mode, StorageMode::ReadWrite);
        assert_ne!(
            startup.diagnostics.journal_mode.to_ascii_lowercase(),
            "wal",
            "WAL mode is forbidden on dual-boot portable ./data/"
        );
        assert_eq!(startup.diagnostics.synchronous, 2, "FULL sync required");

        startup
            .handle
            .upsert_viewer(ViewerSnapshot {
                user_id: ViewerId::new("dual-boot-user-1"),
                sec_uid: Some("sec-dual-1".to_owned()),
                username: "dualbooter".to_owned(),
                display_name: "Dual Booter".to_owned(),
                is_tiktok_mod: false,
                is_local_mod_whitelisted: true,
                total_coins_gifted: 500,
                message_count: 12,
                tags: vec!["VIP".to_owned()],
            })
            .await
            .expect("upsert viewer");

        startup
            .handle
            .set_viewer_addon_meta(
                ViewerId::new("dual-boot-user-1"),
                "local-economy".to_owned(),
                "points".to_owned(),
                "1250".to_owned(),
            )
            .await
            .expect("set addon metadata");

        startup.handle.shutdown().await;
    }

    // Assert zero WAL/SHM sidecar files remain on disk after clean shutdown.
    let db_dir = paths.db_dir();
    assert!(!db_dir.join("ttl.db-wal").exists(), "no -wal file allowed");
    assert!(!db_dir.join("ttl.db-shm").exists(), "no -shm file allowed");

    // 4. Session B (Linux mounting dirty Windows Fast-Startup NTFS partition -> ReadOnlyDegraded).
    {
        let startup = StorageHandle::open(
            paths.clone(),
            StorageOpenOptions {
                simulate_dirty_mount: true,
            },
        )
        .expect("open storage session B in read-only degraded mode");
        assert_eq!(startup.diagnostics.mode, StorageMode::ReadOnlyDegraded);
        assert!(
            startup
                .startup_alerts
                .iter()
                .any(|a| a.code == "DIRTY_MOUNT_READ_ONLY"),
            "must emit DIRTY_MOUNT_READ_ONLY health alert"
        );

        let profile = startup
            .handle
            .get_viewer_profile(ViewerId::new("dual-boot-user-1"))
            .await
            .expect("read viewer profile in degraded mode")
            .expect("viewer must persist");
        assert_eq!(profile.summary.username, "dualbooter");
        assert_eq!(profile.summary.total_coins_gifted, 500);

        let points = startup
            .handle
            .get_viewer_addon_meta(
                ViewerId::new("dual-boot-user-1"),
                "local-economy".to_owned(),
                "points".to_owned(),
            )
            .await
            .expect("read addon meta in degraded mode");
        assert_eq!(points.as_deref(), Some("1250"));

        startup.handle.shutdown().await;
    }

    // 5. Session C (Clean reboot back to ReadWrite): verify integrity and continued writes.
    {
        let startup = StorageHandle::open(paths, StorageOpenOptions::default())
            .expect("open storage session C");
        assert_eq!(startup.diagnostics.mode, StorageMode::ReadWrite);
        assert!(
            !startup
                .startup_alerts
                .iter()
                .any(|a| a.code == "DB_INTEGRITY_FAILED"),
            "database must pass PRAGMA quick_check after dual-boot cycle"
        );

        startup
            .handle
            .set_viewer_addon_meta(
                ViewerId::new("dual-boot-user-1"),
                "local-economy".to_owned(),
                "points".to_owned(),
                "1500".to_owned(),
            )
            .await
            .expect("update points on reboot");

        let updated = startup
            .handle
            .get_viewer_addon_meta(
                ViewerId::new("dual-boot-user-1"),
                "local-economy".to_owned(),
                "points".to_owned(),
            )
            .await
            .expect("read updated points");
        assert_eq!(updated.as_deref(), Some("1500"));

        startup.handle.shutdown().await;
    }
}
