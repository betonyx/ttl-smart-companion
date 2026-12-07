//! Capability-gated routing of out-of-process addon `action_request`s into Core
//! subsystems (`ttl-tiktok`, `ttl-obs`, `ttl-audio`, `ttl-storage`,
//! `ttl-overlay-host`, and runtime `i18n` locale registry).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use serde_json::json;
use tokio::sync::mpsc;
use ttl_addons::AddonActionCall;
use ttl_audio::AudioTtsHandle;
use ttl_overlay_host::OverlayHostHandle;
use ttl_protocol::{
    AddonCapability, CoreEvent, EventSource, HealthSeverity, HealthSubsystem, IpcErrorPayload,
    ModerationStatus, ObsCommand, OutboundAction, RegisteredLocaleCatalog, SystemHealthEvent,
    TtsPriority, ViewerId,
};
use ttl_storage::StorageHandle;
use ttl_tiktok::ActionDispatcher;

use crate::bus::EventBus;
use crate::pipeline::execute_outbound_or_block;

/// Shared references needed to fulfill a capability-verified [`AddonActionCall`].
pub(crate) struct AddonActionRouterContext<'a> {
    pub storage: &'a StorageHandle,
    pub audio: &'a AudioTtsHandle,
    pub obs_cmd_tx: Option<&'a mpsc::Sender<ObsCommand>>,
    pub dispatcher: Option<&'a Arc<ActionDispatcher>>,
    pub active_room_id: Option<&'a str>,
    pub overlay_host: Option<&'a OverlayHostHandle>,
    pub addons_root: &'a std::path::Path,
    pub registered_locales: &'a Arc<RwLock<Vec<RegisteredLocaleCatalog>>>,
    pub bus: &'a EventBus,
}

/// Executes a capability-verified `action_request` from an out-of-process addon and
/// replies over `call.reply`.
pub(crate) async fn handle_addon_action_call(
    ctx: &AddonActionRouterContext<'_>,
    call: AddonActionCall,
) {
    let result = match call.capability {
        AddonCapability::ChatSend => handle_chat_send(ctx, &call).await,
        AddonCapability::ObsControl => handle_obs_control(ctx, &call).await,
        AddonCapability::AudioPlay => handle_audio_play(ctx, &call),
        AddonCapability::CrmMetaWrite => handle_crm_meta(ctx, &call).await,
        AddonCapability::OverlayRegister => handle_overlay_register(ctx, &call),
        AddonCapability::LocaleRegister => handle_locale_register(ctx, &call),
        AddonCapability::EventsRead => Err(ipc_err(
            "INVALID_ACTION",
            "events:read is used for subscribe_events, not action_request",
        )),
    };
    let _ = call.reply.send(result);
}

async fn handle_chat_send(
    ctx: &AddonActionRouterContext<'_>,
    call: &AddonActionCall,
) -> Result<serde_json::Value, IpcErrorPayload> {
    if call.action != "send_chat" {
        return Err(ipc_err("UNKNOWN_ACTION", "Expected action 'send_chat'"));
    }
    let text = call
        .params
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ipc_err("INVALID_PARAMS", "Missing non-empty 'text' string"))?;

    let (status, detail) = execute_outbound_or_block(
        ctx.dispatcher,
        ctx.active_room_id,
        EventSource::Live,
        OutboundAction::SendChat {
            text: text.to_owned(),
            is_mod_priority: false,
        },
    )
    .await;

    if status == ModerationStatus::Applied {
        Ok(json!({ "sent": true }))
    } else {
        Err(ipc_err(
            "OUTBOUND_BLOCKED",
            &detail.unwrap_or_else(|| "Outbound chat blocked by Core safety guards".to_owned()),
        ))
    }
}

async fn handle_obs_control(
    ctx: &AddonActionRouterContext<'_>,
    call: &AddonActionCall,
) -> Result<serde_json::Value, IpcErrorPayload> {
    let tx = ctx
        .obs_cmd_tx
        .ok_or_else(|| ipc_err("OBS_DISCONNECTED", "OBS Studio is not connected"))?;

    let cmd = match call.action.as_str() {
        "set_scene" => {
            let scene_name = req_str(&call.params, "scene")?;
            ObsCommand::SetCurrentProgramScene { scene_name }
        }
        "set_source_visible" => {
            let scene_name = req_str(&call.params, "scene")?;
            let source_name = req_str(&call.params, "source")?;
            let enabled = call
                .params
                .get("visible")
                .and_then(|v| v.as_bool())
                .ok_or_else(|| ipc_err("INVALID_PARAMS", "Missing boolean 'visible'"))?;
            ObsCommand::SetSceneItemEnabled {
                scene_name,
                source_name,
                enabled,
            }
        }
        "set_input_mute" => {
            let input_name = req_str(&call.params, "input")?;
            let muted = call
                .params
                .get("muted")
                .and_then(|v| v.as_bool())
                .ok_or_else(|| ipc_err("INVALID_PARAMS", "Missing boolean 'muted'"))?;
            ObsCommand::SetInputMute { input_name, muted }
        }
        "set_input_volume" => {
            let input_name = req_str(&call.params, "input")?;
            let volume_mul = call
                .params
                .get("volume_mul")
                .and_then(|v| v.as_f64())
                .ok_or_else(|| ipc_err("INVALID_PARAMS", "Missing float 'volume_mul'"))?
                as f32;
            ObsCommand::SetInputVolume {
                input_name,
                volume_mul: volume_mul.clamp(0.0, 2.0),
            }
        }
        other => {
            return Err(ipc_err(
                "UNKNOWN_ACTION",
                &format!("Unsupported obs:control action '{other}'"),
            ));
        }
    };

    tx.send(cmd)
        .await
        .map_err(|_| ipc_err("OBS_CHANNEL_CLOSED", "OBS command channel closed"))?;
    Ok(json!({ "dispatched": true }))
}

fn handle_audio_play(
    ctx: &AddonActionRouterContext<'_>,
    call: &AddonActionCall,
) -> Result<serde_json::Value, IpcErrorPayload> {
    match call.action.as_str() {
        "play_sfx" => {
            let alias = req_str(&call.params, "alias")?;
            let file = req_str(&call.params, "file")?;
            let volume = call
                .params
                .get("volume")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.8) as f32;
            let queued = ctx.audio.play_sfx(alias, &file, volume.clamp(0.0, 1.0));
            if queued {
                Ok(json!({ "queued": true }))
            } else {
                Err(ipc_err("AUDIO_QUEUE_REJECTED", "SFX request was rejected or muted"))
            }
        }
        "tts_speak" => {
            let alias = req_str(&call.params, "alias")?;
            let text = req_str(&call.params, "text")?;
            let voice = call
                .params
                .get("voice")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let priority = match call.params.get("priority").and_then(|v| v.as_str()) {
                Some("high") => TtsPriority::High,
                _ => TtsPriority::Normal,
            };
            let queued = ctx.audio.enqueue_tts(alias, voice, &text, priority);
            if queued {
                Ok(json!({ "queued": true }))
            } else {
                Err(ipc_err("AUDIO_QUEUE_REJECTED", "TTS utterance was rejected or empty"))
            }
        }
        other => Err(ipc_err(
            "UNKNOWN_ACTION",
            &format!("Unsupported audio:play action '{other}'"),
        )),
    }
}

async fn handle_crm_meta(
    ctx: &AddonActionRouterContext<'_>,
    call: &AddonActionCall,
) -> Result<serde_json::Value, IpcErrorPayload> {
    match call.action.as_str() {
        "meta_set" => {
            let user_id = ViewerId::new(req_str(&call.params, "user_id")?);
            let key = req_str(&call.params, "key")?;
            let value = call
                .params
                .get("value")
                .ok_or_else(|| ipc_err("INVALID_PARAMS", "Missing 'value' JSON payload"))?;
            let value_json = serde_json::to_string(value)
                .map_err(|e| ipc_err("INVALID_PARAMS", &e.to_string()))?;
            ctx.storage
                .set_viewer_addon_meta(user_id, call.addon_id.clone(), key, value_json)
                .await
                .map_err(|e| ipc_err("STORAGE_ERROR", &e.to_string()))?;
            Ok(json!({ "saved": true }))
        }
        "meta_get" => {
            let user_id = ViewerId::new(req_str(&call.params, "user_id")?);
            let key = req_str(&call.params, "key")?;
            let raw = ctx
                .storage
                .get_viewer_addon_meta(user_id, call.addon_id.clone(), key)
                .await
                .map_err(|e| ipc_err("STORAGE_ERROR", &e.to_string()))?;
            let parsed = raw.and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
            Ok(json!({ "value": parsed }))
        }
        "get_viewer" => {
            let user_id = ViewerId::new(req_str(&call.params, "user_id")?);
            let profile = ctx
                .storage
                .get_viewer_profile(user_id)
                .await
                .map_err(|e| ipc_err("STORAGE_ERROR", &e.to_string()))?;
            Ok(serde_json::to_value(profile).unwrap_or(serde_json::Value::Null))
        }
        other => Err(ipc_err(
            "UNKNOWN_ACTION",
            &format!("Unsupported crm:meta_write action '{other}'"),
        )),
    }
}

fn handle_overlay_register(
    ctx: &AddonActionRouterContext<'_>,
    call: &AddonActionCall,
) -> Result<serde_json::Value, IpcErrorPayload> {
    let host = ctx
        .overlay_host
        .ok_or_else(|| ipc_err("OVERLAY_HOST_UNAVAILABLE", "External Overlay Host is not running"))?;

    match call.action.as_str() {
        "register" => {
            let name = call
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Overlay")
                .to_owned();
            let entry = req_str(&call.params, "path")?;
            let overlays_dir: PathBuf = ctx.addons_root.join(&call.addon_id).join("overlays");
            let urls = host
                .register_addon_overlays(&call.addon_id, overlays_dir, vec![(name, entry)])
                .map_err(|e| ipc_err("OVERLAY_REGISTER_FAILED", &e.to_string()))?;
            Ok(json!({ "urls": urls }))
        }
        "unregister" => {
            host.unregister_addon_overlays(&call.addon_id);
            Ok(json!({ "unregistered": true }))
        }
        other => Err(ipc_err(
            "UNKNOWN_ACTION",
            &format!("Unsupported overlay:register action '{other}'"),
        )),
    }
}

fn handle_locale_register(
    ctx: &AddonActionRouterContext<'_>,
    call: &AddonActionCall,
) -> Result<serde_json::Value, IpcErrorPayload> {
    if call.action != "register_locale" {
        return Err(ipc_err(
            "UNKNOWN_ACTION",
            "Expected action 'register_locale'",
        ));
    }
    let locale = req_str(&call.params, "locale")?;
    let obj = call
        .params
        .get("entries")
        .and_then(|v| v.as_object())
        .ok_or_else(|| ipc_err("INVALID_PARAMS", "Missing 'entries' JSON object"))?;

    let mut entries = BTreeMap::new();
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            entries.insert(k.clone(), s.to_owned());
        }
    }

    let catalog = RegisteredLocaleCatalog {
        addon_id: call.addon_id.clone(),
        locale: locale.clone(),
        entries,
    };
    upsert_registered_locale(ctx.registered_locales, catalog);
    ctx.bus.emit(
        EventSource::Synthetic,
        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
            subsystem: HealthSubsystem::AddonSupervisor,
            severity: HealthSeverity::Info,
            code: "LOCALE_REGISTERED".to_owned(),
            message: format!("Addon '{}' registered locale '{locale}'", call.addon_id),
        })),
    );
    Ok(json!({ "registered": locale }))
}

/// Inserts or replaces a runtime locale catalog in the shared Core registry.
pub(crate) fn upsert_registered_locale(
    registry: &Arc<RwLock<Vec<RegisteredLocaleCatalog>>>,
    catalog: RegisteredLocaleCatalog,
) {
    if let Ok(mut guard) = registry.write() {
        guard.retain(|c| !(c.addon_id == catalog.addon_id && c.locale == catalog.locale));
        guard.push(catalog);
    }
}

fn req_str(params: &serde_json::Value, key: &str) -> Result<String, IpcErrorPayload> {
    params
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| ipc_err("INVALID_PARAMS", &format!("Missing non-empty '{key}' string")))
}

fn ipc_err(code: &str, message: &str) -> IpcErrorPayload {
    IpcErrorPayload {
        code: code.to_owned(),
        message: message.to_owned(),
    }
}
