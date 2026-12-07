//! Live ingestion provider builders, Stage 6 rule-action dispatch, and
//! microkernel snapshot synchronization helpers.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use ttl_addons::AddonSupervisorHandle;
use ttl_audio::AudioTtsHandle;
use ttl_protocol::{
    CircuitBreakerState, CoreEvent, EventSource, HealthSeverity, HealthSubsystem, ObsCommand,
    ProfileStateSnapshot, RuleAction, RuleExecutionRecord, SystemHealthEvent, TikTokSignerMode,
};
use ttl_storage::{DataPaths, SignerApiKey, TikTokCredentials};
use ttl_tiktok::{
    ActionDispatcher, AuthSessionCookies, CustomSignerProvider, DirectLocalProvider,
    EulerStreamProvider, SignatureProvider,
};
use zeroize::Zeroizing;

use crate::bus::EventBus;
use crate::kernel::CoreStatusSnapshot;
use crate::profiles::{ProfileEngine, ProfileSwitchEvent};
use crate::rules::{DispatchedRuleAction, RuleEngine, schedule_obs_source_auto_revert};

/// Builds the concrete [`SignatureProvider`] for non-PythonBridge connection modes.
pub(crate) fn build_signature_provider(
    mode: TikTokSignerMode,
    signer_url: &str,
    signer_api_key: Option<&SignerApiKey>,
    active_creds: Option<&TikTokCredentials>,
) -> Arc<dyn SignatureProvider> {
    let api_key = signer_api_key
        .filter(|k| !k.is_empty())
        .map(|k| Zeroizing::new(k.as_str().to_owned()));
    let cookies = active_creds.map(|c| {
        AuthSessionCookies::new(c.session_id.clone(), c.tt_target_idc.clone())
    });

    match mode {
        TikTokSignerMode::DirectLocal => Arc::new(DirectLocalProvider::new(cookies)),
        TikTokSignerMode::EulerStream => {
            Arc::new(EulerStreamProvider::new(signer_url, api_key).with_session_cookies(cookies))
        }
        TikTokSignerMode::CustomSigner => {
            Arc::new(CustomSignerProvider::new(signer_url, api_key))
        }
        TikTokSignerMode::PythonBridge => Arc::new(DirectLocalProvider::new(cookies)),
    }
}

/// Resolves the path to `tiktok_bridge.py` in portable `./data/scripts/`,
/// next to the executable, or in a development checkout's `./scripts/` directory.
pub(crate) fn resolve_python_bridge_script(paths: &DataPaths) -> PathBuf {
    let data_script = paths.python_bridge_script();
    if data_script.is_file() {
        return data_script;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let sibling = exe_dir.join("scripts").join("tiktok_bridge.py");
        if sibling.is_file() {
            return sibling;
        }
    }
    let dev_script = PathBuf::from("scripts").join("tiktok_bridge.py");
    if dev_script.is_file() {
        return dev_script;
    }
    data_script
}

pub(crate) fn sync_breaker_snapshot(
    dispatcher: Option<&Arc<ActionDispatcher>>,
    status: &Arc<RwLock<CoreStatusSnapshot>>,
) {
    let cb_state = dispatcher.map_or(CircuitBreakerState::Closed, |d| d.circuit_breaker_state());
    if let Ok(mut guard) = status.write() {
        guard.circuit_breaker_state = cb_state;
    }
}

pub(crate) fn sync_profile_snapshot(
    profile_engine: &ProfileEngine,
    snapshot: &Arc<RwLock<ProfileStateSnapshot>>,
) {
    if let Ok(mut guard) = snapshot.write() {
        *guard = profile_engine.snapshot();
    }
}

pub(crate) fn sync_rule_executions(
    rule_engine: &RuleEngine,
    cache: &Arc<RwLock<Vec<RuleExecutionRecord>>>,
) {
    if let Ok(mut guard) = cache.write() {
        *guard = rule_engine.recent_executions();
    }
}

pub(crate) fn emit_profile_switch(bus: &EventBus, ev: &ProfileSwitchEvent) {
    info!(
        profile = %ev.profile_id,
        layout = %ev.layout_name,
        reason = %ev.reason,
        "Context-Aware Profile switched atomically"
    );
    bus.emit(
        EventSource::Synthetic,
        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
            subsystem: HealthSubsystem::ProfileEngine,
            severity: HealthSeverity::Info,
            code: "PROFILE_SWITCHED".to_owned(),
            message: format!(
                "Switched profile to '{}' (layout '{}'): {}",
                ev.profile_id, ev.layout_name, ev.reason
            ),
        })),
    );
}

/// Dispatches evaluated Stage 6 rule actions to OBS, Audio/TTS, and Addon IPC.
pub(crate) async fn dispatch_rule_actions(
    actions: Vec<DispatchedRuleAction>,
    obs_cmd_tx: Option<&mpsc::Sender<ObsCommand>>,
    audio: &AudioTtsHandle,
    addons: Option<&AddonSupervisorHandle>,
    bus: &EventBus,
    cancel: &CancellationToken,
) {
    for item in actions {
        match item.action {
            RuleAction::TtsSpeak {
                alias,
                voice,
                template,
                priority,
            } => {
                let _ = audio.enqueue_tts(alias, voice, &template, priority);
            }
            RuleAction::AudioPlaySfx {
                alias,
                file,
                volume,
            } => {
                let _ = audio.play_sfx(alias, &file, volume);
            }
            RuleAction::ObsSwitchScene { scene } => {
                if let Some(tx) = obs_cmd_tx {
                    let _ = tx
                        .send(ObsCommand::SetCurrentProgramScene { scene_name: scene })
                        .await;
                }
            }
            RuleAction::ObsToggleSource {
                scene,
                source,
                visible,
                auto_revert_sec,
            } => {
                if let Some(tx) = obs_cmd_tx {
                    let _ = tx
                        .send(ObsCommand::SetSceneItemEnabled {
                            scene_name: scene.clone(),
                            source_name: source.clone(),
                            enabled: visible,
                        })
                        .await;
                    if let Some(secs) = auto_revert_sec
                        && secs > 0
                    {
                        drop(schedule_obs_source_auto_revert(
                            Duration::from_secs(secs),
                            tx.clone(),
                            scene,
                            source,
                            visible,
                            cancel.child_token(),
                        ));
                    }
                }
            }
            RuleAction::ObsSetMute { input, muted } => {
                if let Some(tx) = obs_cmd_tx {
                    let _ = tx
                        .send(ObsCommand::SetInputMute {
                            input_name: input,
                            muted,
                        })
                        .await;
                }
            }
            RuleAction::AddonDispatch {
                addon_id,
                action,
                params,
            } => {
                if let Some(sup) = addons {
                    sup.dispatch_rule_action(
                        addon_id.clone(),
                        item.rule_id.clone(),
                        action.clone(),
                        params,
                    );
                    bus.emit(
                        EventSource::Synthetic,
                        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                            subsystem: HealthSubsystem::RuleEngine,
                            severity: HealthSeverity::Info,
                            code: "ADDON_DISPATCH_SENT".to_owned(),
                            message: format!(
                                "Rule '{}' dispatched '{addon_id}.{action}' over IPC.",
                                item.rule_id
                            ),
                        })),
                    );
                } else {
                    warn!(
                        rule_id = %item.rule_id,
                        %addon_id,
                        %action,
                        "Addon Supervisor unavailable for rule addon_dispatch"
                    );
                }
            }
        }
    }
}
