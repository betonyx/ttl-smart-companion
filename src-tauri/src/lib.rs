mod models;
mod overlay_server;
mod spotify;
mod state;
mod tts_engine;

use models::{AppConfig, StateSnapshot};
use state::AppState;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};

fn resolve_app_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("tiktok_bridge.py").exists() || dir.join("config.json").exists() {
                return dir.to_path_buf();
            }
            // During `cargo run` / `target/release`, check project root two levels up
            if let Some(p2) = dir.parent().and_then(|p| p.parent()) {
                if p2.join("tiktok_bridge.py").exists() {
                    return p2.to_path_buf();
                }
                if let Some(p3) = p2.parent() {
                    if p3.join("tiktok_bridge.py").exists() {
                        return p3.to_path_buf();
                    }
                }
            }
            return dir.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

#[tauri::command]
async fn get_snapshot(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<StateSnapshot, String> {
    Ok(state.snapshot(&app).await)
}

#[tauri::command]
async fn save_config(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    config: AppConfig,
    banned_words_text: Option<String>,
) -> Result<(), String> {
    state.save_config(&app, config, banned_words_text).await;
    Ok(())
}

#[tauri::command]
async fn start_spotify_auth(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let cfg = { state.inner.lock().await.config.spotify.clone() };
    state.spotify.start_auth_flow(cfg).await?;
    state.emit_state(&app).await;
    Ok(())
}

#[tauri::command]
async fn start_tiktok(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.start_tiktok_bridge(&app).await
}

#[tauri::command]
async fn stop_tiktok(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.stop_tiktok_bridge(&app).await;
    Ok(())
}

#[tauri::command]
async fn add_manual_song(app: AppHandle, state: State<'_, Arc<AppState>>, query: String) -> Result<(), String> {
    state
        .process_song_request(&app, "host".to_string(), "THIS COMPUTER".to_string(), query, true)
        .await
}

#[tauri::command]
async fn skip_songs(app: AppHandle, state: State<'_, Arc<AppState>>, ids: Vec<String>) -> Result<(), String> {
    state.skip_songs(&app, ids).await;
    Ok(())
}

#[tauri::command]
async fn toggle_playback(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.toggle_spotify_playback(&app).await
}

#[tauri::command]
async fn next_track(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.next_spotify_track(&app).await
}

#[tauri::command]
async fn ban_songs(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    ids: Vec<String>,
    source: String,
) -> Result<(), String> {
    state.ban_songs(&app, ids, source).await;
    Ok(())
}

#[tauri::command]
async fn unban_song(app: AppHandle, state: State<'_, Arc<AppState>>, uri: String) -> Result<(), String> {
    state.unban_song(&app, uri).await;
    Ok(())
}

#[tauri::command]
async fn clear_queue(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.clear_queue(&app).await;
    Ok(())
}

#[tauri::command]
async fn clear_history(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.clear_history(&app).await;
    Ok(())
}

#[tauri::command]
async fn toggle_tts(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<bool, String> {
    let mut cfg = { state.inner.lock().await.config.clone() };
    cfg.tts.enabled = !cfg.tts.enabled;
    let enabled = cfg.tts.enabled;
    if !enabled {
        state.tts.stop_and_clear();
    }
    state.save_config(&app, cfg, None).await;
    Ok(enabled)
}

#[tauri::command]
async fn skip_tts(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.tts.skip_current();
    Ok(())
}

#[tauri::command]
async fn test_tts(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let max_q = { state.inner.lock().await.config.tts.max_queue_size };
    state.tts.enqueue_raw("TTL Smart Companion voice test is working.".to_string(), max_q);
    Ok(())
}

#[tauri::command]
async fn mute_tts_user(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    user_id: String,
    nickname: String,
) -> Result<(), String> {
    state.tts.mute_user(&user_id, &nickname);
    state.emit_state(&app).await;
    Ok(())
}

#[tauri::command]
async fn unmute_tts_user(app: AppHandle, state: State<'_, Arc<AppState>>, user_id: String) -> Result<(), String> {
    state.tts.unmute_user(&user_id);
    state.emit_state(&app).await;
    Ok(())
}

const MAX_ASSET_BYTES: usize = 15 * 1024 * 1024;

fn sanitize_asset_filename(file_name: &str) -> String {
    let clean: String = std::path::Path::new(file_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("asset.bin")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "asset.bin".to_string()
    } else {
        clean
    }
}

#[tauri::command]
async fn upload_overlay_asset(
    state: State<'_, Arc<AppState>>,
    file_name: String,
    bytes_b64: String,
) -> Result<String, String> {
    use base64::Engine as _;
    let raw_b64 = bytes_b64.split(',').next_back().unwrap_or(&bytes_b64);
    let data = base64::engine::general_purpose::STANDARD
        .decode(raw_b64.trim())
        .map_err(|e| format!("Invalid base64: {}", e))?;
    if data.len() > MAX_ASSET_BYTES {
        return Err("Asset exceeds 15 MB limit".to_string());
    }
    let clean = sanitize_asset_filename(&file_name);
    let dir = state.app_dir.join("overlay_assets");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| e.to_string())?;
    let dest = dir.join(&clean);
    tokio::fs::write(&dest, data)
        .await
        .map_err(|e| e.to_string())?;
    Ok(clean)
}

#[tauri::command]
async fn list_addons(state: State<'_, Arc<AppState>>) -> Result<Vec<models::AddonManifest>, String> {
    let dir = state.app_dir.join("addons");
    let _ = tokio::fs::create_dir_all(&dir).await;
    let disabled = { state.inner.lock().await.config.disabled_addons.clone() };
    let mut out = Vec::new();
    let mut rd = tokio::fs::read_dir(&dir).await.map_err(|e| e.to_string())?;
    while let Ok(Some(entry)) = rd.next_entry().await {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let manifest_path = p.join("addon.json");
        if let Ok(raw) = tokio::fs::read_to_string(&manifest_path).await {
            if let Ok(mut m) = serde_json::from_str::<models::AddonManifest>(&raw) {
                if m.id.trim().is_empty() {
                    m.id = entry.file_name().to_string_lossy().to_string();
                }
                let script_name = if m.script.trim().is_empty() { "addon.js" } else { m.script.trim() };
                let script_path = p.join(sanitize_asset_filename(script_name));
                m.script_code = tokio::fs::read_to_string(&script_path).await.unwrap_or_default();
                m.enabled = !disabled.iter().any(|d| d == &m.id);
                out.push(m);
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    Ok(out)
}

#[tauri::command]
async fn install_addon(
    state: State<'_, Arc<AppState>>,
    manifest_json: String,
    script_code: String,
) -> Result<models::AddonManifest, String> {
    let mut m: models::AddonManifest =
        serde_json::from_str(&manifest_json).map_err(|e| format!("Invalid addon.json: {}", e))?;
    let clean_id: String = m
        .id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if clean_id.is_empty() {
        return Err("Addon id must be alphanumeric".to_string());
    }
    m.id = clean_id.clone();
    let dir = state.app_dir.join("addons").join(&clean_id);
    tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
    tokio::fs::write(dir.join("addon.json"), &manifest_json)
        .await
        .map_err(|e| e.to_string())?;
    let script_name = if m.script.trim().is_empty() { "addon.js" } else { m.script.trim() };
    tokio::fs::write(dir.join(sanitize_asset_filename(script_name)), &script_code)
        .await
        .map_err(|e| e.to_string())?;
    m.script_code = script_code;
    m.enabled = true;
    Ok(m)
}

#[tauri::command]
async fn toggle_addon(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    addon_id: String,
    enabled: bool,
) -> Result<(), String> {
    let mut cfg = { state.inner.lock().await.config.clone() };
    cfg.disabled_addons.retain(|id| id != &addon_id);
    if !enabled {
        cfg.disabled_addons.push(addon_id);
    }
    state.save_config(&app, cfg, None).await;
    Ok(())
}

fn sanitize_preset_name(name: &str) -> String {
    let clean: String = name
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' })
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() { "Default".to_string() } else { trimmed.to_string() }
}

#[tauri::command]
async fn list_presets(state: State<'_, Arc<AppState>>) -> Result<Vec<String>, String> {
    let dir = state.app_dir.join("presets");
    let _ = tokio::fs::create_dir_all(&dir).await;
    let mut out = Vec::new();
    let mut rd = tokio::fs::read_dir(&dir).await.map_err(|e| e.to_string())?;
    while let Ok(Some(entry)) = rd.next_entry().await {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("json") {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                out.push(stem.to_string());
            }
        }
    }
    out.sort_by_key(|a| a.to_lowercase());
    Ok(out)
}

#[tauri::command]
async fn save_preset(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    name: String,
    mut config: models::AppConfig,
) -> Result<String, String> {
    let clean_name = sanitize_preset_name(&name);
    config.preset_name = clean_name.clone();
    state.save_config(&app, config.clone(), None).await;

    // Exclude addons state from saved preset archive
    config.disabled_addons.clear();
    let dir = state.app_dir.join("presets");
    tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    tokio::fs::write(dir.join(format!("{}.json", clean_name)), json)
        .await
        .map_err(|e| e.to_string())?;
    Ok(clean_name)
}

#[tauri::command]
async fn load_preset(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    name: String,
) -> Result<(), String> {
    let clean_name = sanitize_preset_name(&name);
    let path = state.app_dir.join("presets").join(format!("{}.json", clean_name));
    let raw = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("Failed to read preset '{}': {}", clean_name, e))?;
    let mut cfg: models::AppConfig =
        serde_json::from_str(&raw).map_err(|e| format!("Invalid preset JSON: {}", e))?;
    let current_disabled = { state.inner.lock().await.config.disabled_addons.clone() };
    cfg.disabled_addons = current_disabled;
    if cfg.preset_name.trim().is_empty() {
        cfg.preset_name = clean_name;
    }
    state.save_config(&app, cfg, None).await;
    Ok(())
}

#[tauri::command]
async fn import_preset_json(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    json_str: String,
    name_hint: String,
) -> Result<String, String> {
    let mut cfg: models::AppConfig =
        serde_json::from_str(&json_str).map_err(|e| format!("Invalid preset JSON: {}", e))?;
    let current_disabled = { state.inner.lock().await.config.disabled_addons.clone() };
    cfg.disabled_addons = current_disabled;
    let clean_name = if cfg.preset_name.trim().is_empty() || cfg.preset_name == "Default" {
        sanitize_preset_name(&name_hint)
    } else {
        sanitize_preset_name(&cfg.preset_name)
    };
    cfg.preset_name = clean_name.clone();
    state.save_config(&app, cfg, None).await;
    Ok(clean_name)
}

#[tauri::command]
async fn simulate_event(app: AppHandle, state: State<'_, Arc<AppState>>, kind: String) -> Result<(), String> {
    let payload = match kind.as_str() {
        "follow" => serde_json::json!({"type":"follow","user_id":"demo_f","nickname":"AlexVR"}),
        "sub" => serde_json::json!({"type":"subscribe","user_id":"demo_s","nickname":"MariaLive"}),
        "gift" => serde_json::json!({"type":"gift","user_id":"demo_g","nickname":"Jacqueline","gift":"Rose","coins":1,"repeat_count":36}),
        "goal_reached" => serde_json::json!({"type":"goal_reached"}),
        "comment" => serde_json::json!({"type":"comment","user_id":"demo_c","nickname":"Betonyx","text":"Saludos desde el chat en vivo!"}),
        _ => return Err("Unknown event".to_string()),
    };
    state.handle_tiktok_json(&app, payload).await;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app_dir = resolve_app_dir();
    let app_state = Arc::new(AppState::new(app_dir));
    let sync_state = Arc::clone(&app_state);
    let srv_state = Arc::clone(&app_state);

    tauri::Builder::default()
        .manage(app_state)
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed = event {
                    window.app_handle().exit(0);
                }
            }
        })
        .setup(|app| {
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                overlay_server::start_server(srv_state);
                loop {
                    sync_state.sync_playback_tick(&handle).await;
                    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            save_config,
            start_spotify_auth,
            start_tiktok,
            stop_tiktok,
            add_manual_song,
            skip_songs,
            toggle_playback,
            next_track,
            ban_songs,
            unban_song,
            clear_queue,
            clear_history,
            toggle_tts,
            skip_tts,
            test_tts,
            mute_tts_user,
            unmute_tts_user,
            upload_overlay_asset,
            list_addons,
            install_addon,
            toggle_addon,
            list_presets,
            save_preset,
            load_preset,
            import_preset_json,
            simulate_event,
        ])
        .run(tauri::generate_context!())
        .expect("error while running TTL Smart Companion");
}

#[cfg(test)]
mod tests {
    use super::sanitize_asset_filename;

    #[test]
    fn sanitize_asset_filename_blocks_traversal_and_specials() {
        assert_eq!(sanitize_asset_filename("../../evil/file name!.gif"), "file_name_.gif");
        assert_eq!(sanitize_asset_filename(".."), "asset.bin");
        assert_eq!(sanitize_asset_filename(""), "asset.bin");
    }
}
