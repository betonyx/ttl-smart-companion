//! PythonBridge script resolution, DOM-failover chat deduplication, Stage 6 rule-action
//! dispatch, and microkernel snapshot synchronization helpers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use ttl_addons::AddonSupervisorHandle;
use ttl_audio::AudioTtsHandle;
use ttl_protocol::{
    CircuitBreakerState, CoreEvent, EventSource, HealthSeverity, HealthSubsystem, ObsCommand,
    ProfileStateSnapshot, RuleAction, RuleExecutionRecord, SystemHealthEvent,
};
use ttl_storage::DataPaths;
use ttl_tiktok::ActionDispatcher;

use crate::bus::EventBus;
use crate::kernel::CoreStatusSnapshot;
use crate::profiles::{ProfileEngine, ProfileSwitchEvent};
use crate::rules::{DispatchedRuleAction, RuleEngine, schedule_obs_source_auto_revert};

const DEDUP_WINDOW: Duration = Duration::from_secs(3);
const DEDUP_MAX_ENTRIES: usize = 512;

/// Deduplicates chat events across `PythonBridge` and `DomChatEvent` failover using a
/// `(normalized_user, normalized_text)` key within a 3-second sliding window.
#[derive(Debug, Default)]
pub(crate) struct ChatDeduplicator {
    recent: HashMap<(String, String), Instant>,
}

impl ChatDeduplicator {
    /// Creates an empty deduplicator.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a chat message seen from `PythonBridge` so failover never double-processes it.
    pub fn record(&mut self, user: &str, text: &str, now: Instant) {
        self.prune_if_needed(now);
        let key = make_dedup_key(user, text);
        self.recent.insert(key, now);
    }

    /// Returns `true` if `(user, text)` has NOT been seen within the 3-second dedup window,
    /// and records it atomically.
    pub fn should_accept(&mut self, user: &str, text: &str, now: Instant) -> bool {
        self.prune_if_needed(now);
        let key = make_dedup_key(user, text);
        if let Some(&seen_at) = self.recent.get(&key)
            && now.saturating_duration_since(seen_at) < DEDUP_WINDOW
        {
            return false;
        }
        self.recent.insert(key, now);
        true
    }

    fn prune_if_needed(&mut self, now: Instant) {
        if self.recent.len() >= DEDUP_MAX_ENTRIES {
            self.recent
                .retain(|_, &mut seen_at| now.saturating_duration_since(seen_at) < DEDUP_WINDOW);
        }
    }
}

fn make_dedup_key(user: &str, text: &str) -> (String, String) {
    (
        user.trim().trim_start_matches('@').to_ascii_lowercase(),
        text.trim().to_owned(),
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_deduplicator_suppresses_duplicates_within_3s_window() {
        let mut dedup = ChatDeduplicator::new();
        let t0 = Instant::now();

        dedup.record("@Alice", "hola!", t0);
        assert!(!dedup.should_accept("alice", "hola!", t0 + Duration::from_secs(1)));
        assert!(!dedup.should_accept("ALICE", "hola!", t0 + Duration::from_millis(2900)));
        assert!(dedup.should_accept("alice", "hola!", t0 + Duration::from_secs(3)));
        assert!(dedup.should_accept("alice", "otro mensaje", t0 + Duration::from_secs(1)));
    }
}
