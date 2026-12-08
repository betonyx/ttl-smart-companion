//! Inbound [`CoreCommand`] handler for the `ttl-core` microkernel router.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use ttl_addons::AddonSupervisorHandle;
use ttl_automod::AutoModEngine;
use ttl_obs::{ObsClient, ObsClientConfig, ObsClientEvent};
use ttl_overlay_host::OverlayHostHandle;
use ttl_protocol::{
    CircuitBreakerState, ConnectionState, CoreCommand, CoreEvent, EventSource, HealthSeverity,
    HealthSubsystem, ModerationActionEvent, ModerationActionKind, ModerationActorType,
    ModerationStatus, ObsCommand, ObsConnectionState, OutboundAction, OverlaySessionSource,
    RulesFile, StorageMode, SystemHealthEvent, TagSource, TikTokMuteDuration,
};
use ttl_storage::{AppConfig, OsKeyringStore, load_or_default_toml, write_toml_atomic};
use ttl_tiktok::{ActionDispatcher, IngestSession, PythonBridgeConfig};
use zeroize::Zeroizing;

use crate::bridge_server::BridgeRuntime;
use crate::crm_sync::{CrmSyncState, is_crm_mutating_event};
use crate::ingest_router::{
    dispatch_rule_actions, emit_profile_switch, resolve_python_bridge_script,
    sync_breaker_snapshot, sync_profile_snapshot, sync_rule_executions,
};
use crate::kernel::{OBS_CMD_CHANNEL_CAPACITY, RouterContext};
use crate::pipeline::{
    ModerationRecordInput, PipelineModContext, enrich_event_with_crm, execute_outbound_or_block,
    record_and_emit_moderation, run_automod_pipeline, try_execute_local_broadcaster_command,
};
use crate::profiles::ProfileEngine;
use crate::recorder::SessionRecorder;
use crate::replayer::SessionReplayer;
use crate::rules::RuleEngine;
use crate::synthetic::SyntheticEmitter;

/// Mutable runtime state owned by `run_command_router` and passed to command handlers.
pub(crate) struct RouterState<'a> {
    pub ctx: &'a mut RouterContext,
    pub emitter: &'a mut SyntheticEmitter,
    pub automod: &'a mut AutoModEngine,
    pub rule_engine: &'a mut RuleEngine,
    pub profile_engine: &'a mut ProfileEngine,
    pub recorder: &'a mut Option<SessionRecorder>,
    pub active_replay_cancel: &'a mut Option<CancellationToken>,
    pub active_ingest_cancel: &'a mut Option<CancellationToken>,
    pub active_dispatcher: &'a mut Option<Arc<ActionDispatcher>>,
    pub bridge_runtime: &'a BridgeRuntime,
    pub active_obs_cancel: &'a mut Option<CancellationToken>,
    pub active_obs_cmd_tx: &'a mut Option<mpsc::Sender<ObsCommand>>,
    pub child_tasks: &'a mut JoinSet<()>,
    pub ingest_tx: &'a mpsc::Sender<CoreEvent>,
    pub obs_event_tx: &'a mpsc::Sender<ObsClientEvent>,
    pub state_tx: &'a watch::Sender<ConnectionState>,
    pub active_room_handle: &'a mut String,
    pub active_room_id: &'a mut Option<String>,
    pub crm_sync: &'a mut CrmSyncState,
    pub overlay_handle: &'a Option<OverlayHostHandle>,
    pub addons_handle: &'a Option<AddonSupervisorHandle>,
    pub session_started_at: DateTime<Utc>,
}

/// Processes a single [`CoreCommand`]. Returns `true` if `Shutdown` was requested.
pub(crate) async fn handle_core_command(state: &mut RouterState<'_>, cmd: CoreCommand) -> bool {
    match cmd {
        CoreCommand::ConnectTikTok { room_handle } => {
            if let Some(prev) = state.active_ingest_cancel.take() {
                prev.cancel();
            }
            let ingest_cancel = state.ctx.cancel.child_token();
            *state.active_ingest_cancel = Some(ingest_cancel.clone());
            *state.active_room_handle = room_handle.clone();
            state.automod.set_broadcaster_handle(room_handle.clone());
            if let Ok(mut guard) = state.ctx.status.write() {
                guard.active_room_handle = Some(room_handle.clone());
            }

            let ev_tx = state.ingest_tx.clone();
            let st_tx = state.state_tx.clone();

            let bridge_config = PythonBridgeConfig {
                script_path: resolve_python_bridge_script(&state.ctx.paths),
                python_executable: None,
                api_key: None,
            };
            let session = IngestSession::new_read_only(state.ctx.ingest_config.clone());
            state.child_tasks.spawn(async move {
                session
                    .run_python_bridge(room_handle, bridge_config, ev_tx, st_tx, ingest_cancel)
                    .await;
            });
        }
        CoreCommand::DisconnectTikTok => {
            if let Some(prev) = state.active_ingest_cancel.take() {
                prev.cancel();
            }
            *state.active_room_id = None;
            let _ = state.state_tx.send(ConnectionState::Disconnected);
            if let Ok(mut guard) = state.ctx.status.write() {
                guard.connection_state = ConnectionState::Disconnected;
                guard.active_room_id = None;
            }
        }
        CoreCommand::UpdateModerationConfig { config } => {
            state.automod.update_moderation_config(config.clone());
            if state.ctx.storage.mode() == StorageMode::ReadWrite {
                let config_path = state.ctx.paths.config_path();
                let mut persisted: AppConfig =
                    load_or_default_toml(&config_path).unwrap_or_default();
                persisted.moderation = config;
                if let Err(err) = write_toml_atomic(&config_path, &persisted) {
                    warn!(error = %err, "Failed persisting moderation config to config.toml");
                }
            }
        }
        CoreCommand::UpdateViewerNotes { user_id, notes } => {
            if let Err(err) = state.ctx.storage.update_viewer_notes(user_id, notes).await {
                warn!(error = %err, "Failed updating viewer notes");
            }
        }
        CoreCommand::AddViewerTag { user_id, tag } => {
            if let Err(err) = state
                .ctx
                .storage
                .add_viewer_tag(user_id, tag, TagSource::Manual)
                .await
            {
                warn!(error = %err, "Failed adding manual viewer tag");
            } else {
                state
                    .crm_sync
                    .refresh_now(&state.ctx.storage, &state.ctx.crm_cache)
                    .await;
            }
        }
        CoreCommand::RemoveViewerTag { user_id, tag } => {
            if let Err(err) = state.ctx.storage.remove_viewer_tag(user_id, tag).await {
                warn!(error = %err, "Failed removing viewer tag");
            } else {
                state
                    .crm_sync
                    .refresh_now(&state.ctx.storage, &state.ctx.crm_cache)
                    .await;
            }
        }
        CoreCommand::QueryViewers { query } => {
            state.crm_sync.last_query = query;
            state
                .crm_sync
                .refresh_now(&state.ctx.storage, &state.ctx.crm_cache)
                .await;
        }
        CoreCommand::EmitSynthetic { kind } => {
            for payload in state.emitter.generate(kind) {
                let is_crm_event = is_crm_mutating_event(&payload);
                let enriched = enrich_event_with_crm(
                    &state.ctx.storage,
                    state.ctx.bus.session_id(),
                    state.active_room_handle,
                    EventSource::Synthetic,
                    &state.ctx.auto_tags,
                    payload,
                )
                .await;
                if is_crm_event {
                    state
                        .crm_sync
                        .notify_mutation(&state.ctx.storage, &state.ctx.crm_cache)
                        .await;
                }
                let effective = state
                    .bridge_runtime
                    .effective_dispatcher(state.active_dispatcher);
                let processed = {
                    let mut mod_ctx = PipelineModContext {
                        automod: state.automod,
                        storage: &state.ctx.storage,
                        dispatcher: effective,
                        bus: &state.ctx.bus,
                        session_id: state.ctx.bus.session_id(),
                        session_started_at: state.session_started_at,
                        room_id: state.active_room_id.as_deref(),
                        source: EventSource::Synthetic,
                        troll_strike_threshold: state.ctx.auto_tags.troll_strike_threshold,
                    };
                    run_automod_pipeline(&mut mod_ctx, enriched).await
                };
                sync_breaker_snapshot(effective, &state.ctx.status);
                let actions = state.rule_engine.evaluate(
                    &processed,
                    state.profile_engine.active_profile_id(),
                    Utc::now(),
                );
                sync_rule_executions(state.rule_engine, &state.ctx.rule_executions_cache);
                dispatch_rule_actions(
                    actions,
                    state.active_obs_cmd_tx.as_ref(),
                    &state.ctx.audio,
                    state.addons_handle.as_ref(),
                    &state.ctx.bus,
                    &state.ctx.cancel,
                )
                .await;
                state.ctx.bus.emit(EventSource::Synthetic, processed);
            }
        }
        CoreCommand::StartRecording { room_handle } => {
            if state.ctx.storage.mode() == StorageMode::ReadOnlyDegraded {
                state.ctx.bus.emit(
                    EventSource::Synthetic,
                    CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                        subsystem: HealthSubsystem::Storage,
                        severity: HealthSeverity::Warn,
                        code: "RECORDING_BLOCKED_READ_ONLY".to_owned(),
                        message: "Cannot start session recording while storage is read-only."
                            .to_owned(),
                    })),
                );
                return false;
            }
            if let Some(existing) = state.recorder.take() {
                let _ = existing.finish().await;
            }
            match SessionRecorder::start(
                &state.ctx.paths.sessions_dir(),
                state.ctx.bus.session_id(),
                room_handle,
            )
            .await
            {
                Ok(new_rec) => {
                    let file_path = new_rec.file_path().to_path_buf();
                    info!(path = %file_path.display(), "Session recording started");
                    if let Ok(mut guard) = state.ctx.status.write() {
                        guard.recording_path = Some(file_path.clone());
                        guard.recorded_events = 0;
                    }
                    *state.recorder = Some(new_rec);
                    state.ctx.bus.emit(
                        EventSource::Synthetic,
                        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                            subsystem: HealthSubsystem::Storage,
                            severity: HealthSeverity::Info,
                            code: "RECORDING_STARTED".to_owned(),
                            message: format!("Recording session to '{}'", file_path.display()),
                        })),
                    );
                }
                Err(err) => {
                    error!(error = %err, "Failed to start session recording");
                    state.ctx.bus.emit(
                        EventSource::Synthetic,
                        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                            subsystem: HealthSubsystem::Storage,
                            severity: HealthSeverity::Warn,
                            code: "RECORDING_START_FAILED".to_owned(),
                            message: err.to_string(),
                        })),
                    );
                }
            }
        }
        CoreCommand::StopRecording => {
            if let Some(active) = state.recorder.take() {
                match active.finish().await {
                    Ok((path, count)) => {
                        info!(path = %path.display(), count, "Session recording finished");
                        if let Ok(mut guard) = state.ctx.status.write() {
                            guard.recording_path = None;
                            guard.recorded_events = count;
                        }
                        state.ctx.bus.emit(
                            EventSource::Synthetic,
                            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                subsystem: HealthSubsystem::Storage,
                                severity: HealthSeverity::Info,
                                code: "RECORDING_STOPPED".to_owned(),
                                message: format!("Saved {count} events to '{}'", path.display()),
                            })),
                        );
                    }
                    Err(err) => warn!(error = %err, "Failed flushing session recording"),
                }
            }
        }
        CoreCommand::StartReplay {
            file_path,
            speed_multiplier,
        } => {
            if let Some(prev_cancel) = state.active_replay_cancel.take() {
                prev_cancel.cancel();
            }
            let replay_cancel = state.ctx.cancel.child_token();
            *state.active_replay_cancel = Some(replay_cancel.clone());

            let path = PathBuf::from(file_path);
            if let Ok(mut guard) = state.ctx.status.write() {
                guard.replaying_path = Some(path.clone());
            }
            if let Some(host) = state.overlay_handle {
                host.set_session_source(OverlaySessionSource::Replay);
            }

            let bus_clone = state.ctx.bus.clone();
            let status_clone = Arc::clone(&state.ctx.status);
            let overlay_clone = state.overlay_handle.clone();
            state.child_tasks.spawn(async move {
                match SessionReplayer::replay_file(&path, speed_multiplier, &bus_clone, replay_cancel)
                    .await
                {
                    Ok(summary) => {
                        bus_clone.emit(
                            EventSource::Synthetic,
                            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                subsystem: HealthSubsystem::EventBus,
                                severity: HealthSeverity::Info,
                                code: if summary.cancelled {
                                    "REPLAY_CANCELLED"
                                } else {
                                    "REPLAY_COMPLETED"
                                }
                                .to_owned(),
                                message: format!(
                                    "Replayed {} events from '{}'",
                                    summary.emitted_events,
                                    path.display()
                                ),
                            })),
                        );
                    }
                    Err(err) => {
                        warn!(error = %err, "Session replay failed");
                        bus_clone.emit(
                            EventSource::Synthetic,
                            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                subsystem: HealthSubsystem::EventBus,
                                severity: HealthSeverity::Warn,
                                code: "REPLAY_FAILED".to_owned(),
                                message: err.to_string(),
                            })),
                        );
                    }
                }
                if let Ok(mut guard) = status_clone.write() {
                    guard.replaying_path = None;
                }
                if let Some(host) = &overlay_clone {
                    let is_live = status_clone.read().is_ok_and(|g| {
                        matches!(g.connection_state, ConnectionState::Connected { .. })
                    });
                    host.set_session_source(if is_live {
                        OverlaySessionSource::Live
                    } else {
                        OverlaySessionSource::Idle
                    });
                }
            });
        }
        CoreCommand::StopReplay => {
            if let Some(prev_cancel) = state.active_replay_cancel.take() {
                prev_cancel.cancel();
            }
            if let Ok(mut guard) = state.ctx.status.write() {
                guard.replaying_path = None;
            }
            if let Some(host) = state.overlay_handle {
                let is_live = state.ctx.status.read().is_ok_and(|g| {
                    matches!(g.connection_state, ConnectionState::Connected { .. })
                });
                host.set_session_source(if is_live {
                    OverlaySessionSource::Live
                } else {
                    OverlaySessionSource::Idle
                });
            }
        }
        CoreCommand::UndoModerationAction { audit_id } => {
            match state.ctx.storage.get_moderation_audit_entry(audit_id).await {
                Ok(Some(entry)) => {
                    if let Err(err) = state.ctx.storage.mark_moderation_undone(audit_id).await {
                        warn!(error = %err, %audit_id, "Failed marking moderation audit undone");
                        return false;
                    }
                    let effective = state
                        .bridge_runtime
                        .effective_dispatcher(state.active_dispatcher);
                    let viewer_profile = state
                        .ctx
                        .storage
                        .get_viewer_profile(entry.target_user_id.clone())
                        .await
                        .ok()
                        .flatten();
                    let target_username = viewer_profile.as_ref().map(|p| p.summary.username.clone());
                    let target_nickname = viewer_profile
                        .as_ref()
                        .map(|p| p.summary.display_name.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    if entry.action == ModerationActionKind::Mute
                        && let Some(dispatcher) = effective
                        && let Err(err) = dispatcher
                            .dispatch(
                                state.active_room_id.as_deref(),
                                OutboundAction::UnmuteUser {
                                    target_user_id: entry.target_user_id.clone(),
                                    target_username,
                                    target_nickname,
                                },
                            )
                            .await
                    {
                        warn!(error = %err, "Remote unmute failed during UndoModerationAction");
                    }
                    sync_breaker_snapshot(effective, &state.ctx.status);
                    state.ctx.bus.emit(
                        EventSource::Synthetic,
                        CoreEvent::ModerationAction(Box::new(ModerationActionEvent {
                            audit_id,
                            actor_user_id: "streamer:local".to_owned(),
                            actor_type: ModerationActorType::StreamerUi,
                            target_user_id: entry.target_user_id,
                            action: ModerationActionKind::Unmute,
                            duration_sec: None,
                            reason: format!("Undid audit {audit_id}"),
                            status: ModerationStatus::Undone,
                            error_detail: None,
                        })),
                    );
                }
                Ok(None) => warn!(%audit_id, "UndoModerationAction: audit entry not found"),
                Err(err) => warn!(error = %err, %audit_id, "UndoModerationAction lookup failed"),
            }
        }
        CoreCommand::ResetCircuitBreaker => {
            let effective = state
                .bridge_runtime
                .effective_dispatcher(state.active_dispatcher);
            if let Some(dispatcher) = effective {
                dispatcher.manual_reset_circuit_breaker().await;
                sync_breaker_snapshot(effective, &state.ctx.status);
            } else if let Ok(mut guard) = state.ctx.status.write() {
                guard.circuit_breaker_state = CircuitBreakerState::Closed;
            }
        }
        CoreCommand::UpdateAutoModConfig { config } => {
            let new_mode = config.mode;
            state.automod.update_config(*config);
            if let Ok(mut guard) = state.ctx.status.write() {
                guard.automod_mode = new_mode;
            }
        }
        CoreCommand::UpdateCustomCommands { commands } => {
            state.automod.update_custom_commands(commands);
        }
        CoreCommand::SetLocalModWhitelist {
            user_id,
            whitelisted,
        } => {
            if let Err(err) = state
                .ctx
                .storage
                .set_local_mod_whitelisted(user_id, whitelisted)
                .await
            {
                warn!(error = %err, "Failed toggling local mod whitelist");
            } else {
                state
                    .crm_sync
                    .refresh_now(&state.ctx.storage, &state.ctx.crm_cache)
                    .await;
            }
        }
        CoreCommand::SendChatMessage { text } => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return false;
            }
            let effective = state
                .bridge_runtime
                .effective_dispatcher(state.active_dispatcher);

            // Intercept broadcaster moderation commands typed directly in ttl-app's chat box
            // and execute them immediately via mod_cmd + Browser Bridge.
            let intercepted = {
                let mut mod_ctx = PipelineModContext {
                    automod: state.automod,
                    storage: &state.ctx.storage,
                    dispatcher: effective,
                    bus: &state.ctx.bus,
                    session_id: state.ctx.bus.session_id(),
                    session_started_at: state.session_started_at,
                    room_id: state.active_room_id.as_deref(),
                    source: EventSource::Live,
                    troll_strike_threshold: state.ctx.auto_tags.troll_strike_threshold,
                };
                try_execute_local_broadcaster_command(
                    &mut mod_ctx,
                    state.active_room_handle,
                    trimmed,
                )
                .await
            };
            if intercepted {
                sync_breaker_snapshot(effective, &state.ctx.status);
                return false;
            }

            let (status, err_detail) = execute_outbound_or_block(
                effective,
                state.active_room_id.as_deref(),
                EventSource::Live,
                OutboundAction::SendChat {
                    text: trimmed.to_owned(),
                    is_mod_priority: true,
                },
            )
            .await;
            sync_breaker_snapshot(effective, &state.ctx.status);
            if status == ModerationStatus::Failed {
                state.ctx.bus.emit(
                    EventSource::Synthetic,
                    CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                        subsystem: HealthSubsystem::RateLimiter,
                        severity: HealthSeverity::Warn,
                        code: "SEND_CHAT_BLOCKED".to_owned(),
                        message: err_detail
                            .unwrap_or_else(|| "Outbound chat send failed".to_owned()),
                    })),
                );
            }
        }
        CoreCommand::ManualModerationAction {
            target_user_id,
            action,
            duration_sec,
            reason,
        } => {
            let viewer_profile = state
                .ctx
                .storage
                .get_viewer_profile(target_user_id.clone())
                .await
                .ok()
                .flatten();
            let target_username = viewer_profile.as_ref().map(|p| p.summary.username.clone());
            let target_nickname = viewer_profile
                .as_ref()
                .map(|p| p.summary.display_name.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let normalized_dur = duration_sec.map(|_| TikTokMuteDuration::EntireLive.as_seconds());
            let outbound = match action {
                ModerationActionKind::Mute => Some(OutboundAction::MuteUser {
                    target_user_id: target_user_id.clone(),
                    target_username,
                    target_nickname,
                    duration_sec: normalized_dur
                        .unwrap_or_else(|| TikTokMuteDuration::EntireLive.as_seconds()),
                }),
                ModerationActionKind::Unmute => Some(OutboundAction::UnmuteUser {
                    target_user_id: target_user_id.clone(),
                    target_username,
                    target_nickname,
                }),
                ModerationActionKind::Ban => Some(OutboundAction::BanUser {
                    target_user_id: target_user_id.clone(),
                    target_username,
                    target_nickname,
                }),
                ModerationActionKind::Unban => Some(OutboundAction::UnbanUser {
                    target_user_id: target_user_id.clone(),
                    target_username,
                    target_nickname,
                }),
                ModerationActionKind::Pin => Some(OutboundAction::PinComment {
                    text: reason.clone(),
                }),
                ModerationActionKind::Clear
                | ModerationActionKind::Flag
                | ModerationActionKind::DryRun => None,
            };
            let effective = state
                .bridge_runtime
                .effective_dispatcher(state.active_dispatcher);
            let (status, error_detail) = match outbound {
                Some(act) => {
                    execute_outbound_or_block(
                        effective,
                        state.active_room_id.as_deref(),
                        EventSource::Live,
                        act,
                    )
                    .await
                }
                None => (ModerationStatus::Applied, None),
            };
            sync_breaker_snapshot(effective, &state.ctx.status);
            record_and_emit_moderation(
                &state.ctx.storage,
                &state.ctx.bus,
                state.ctx.bus.session_id(),
                EventSource::Live,
                state.ctx.auto_tags.troll_strike_threshold,
                ModerationRecordInput {
                    actor_user_id: "streamer:local".to_owned(),
                    actor_type: ModerationActorType::StreamerUi,
                    target_user_id,
                    action,
                    duration_sec: normalized_dur,
                    reason,
                    trigger_message_id: None,
                    status,
                    error_detail,
                },
            )
            .await;
        }
        CoreCommand::RegenerateBridgeToken => {
            state.bridge_runtime.rotate_token(
                &state.ctx.storage,
                &state.ctx.paths,
                &state.ctx.bridge_token,
                &state.ctx.bus,
            );
        }
        CoreCommand::ConnectObs { host, port } => {
            if let Some(prev) = state.active_obs_cancel.take() {
                prev.cancel();
            }
            let obs_cancel = state.ctx.cancel.child_token();
            *state.active_obs_cancel = Some(obs_cancel.clone());
            let (cmd_tx, cmd_rx) = mpsc::channel(OBS_CMD_CHANNEL_CAPACITY);
            *state.active_obs_cmd_tx = Some(cmd_tx);
            let password = OsKeyringStore::default()
                .load_obs_password()
                .ok()
                .flatten()
                .map(|p| Zeroizing::new(p.as_str().to_owned()));
            let cfg = ObsClientConfig {
                host,
                port,
                password,
                telemetry_interval: Duration::from_secs(1),
            };
            let snap = Arc::clone(&state.ctx.obs_snapshot);
            let ev_tx = state.obs_event_tx.clone();
            state.child_tasks.spawn(async move {
                ObsClient::run(cfg, cmd_rx, snap, ev_tx, obs_cancel).await;
            });
        }
        CoreCommand::DisconnectObs => {
            if let Some(prev) = state.active_obs_cancel.take() {
                prev.cancel();
            }
            *state.active_obs_cmd_tx = None;
            if let Ok(mut guard) = state.ctx.obs_snapshot.write() {
                guard.connection_state = ObsConnectionState::Disconnected;
            }
        }
        CoreCommand::ObsControl { command } => {
            if let Some(tx) = state.active_obs_cmd_tx.as_ref() {
                if tx.send(command).await.is_err() {
                    warn!("OBS command channel closed");
                }
            } else {
                warn!("Ignored ObsControl command while OBS is disconnected");
            }
        }
        CoreCommand::UpdateAudioAlias { alias, binding } => {
            state.ctx.audio.update_alias(alias.clone(), binding.clone());
            state.ctx.os_bindings.audio_aliases.insert(alias, binding);
            if state.ctx.storage.mode() == StorageMode::ReadWrite {
                let _ = write_toml_atomic(&state.ctx.paths.os_bindings_path(), &state.ctx.os_bindings);
            }
        }
        CoreCommand::RefreshAudioDevices => state.ctx.audio.refresh_devices_and_voices(),
        CoreCommand::TtsSpeak {
            alias,
            voice,
            text,
            priority,
        } => {
            let _ = state.ctx.audio.enqueue_tts(alias, voice, &text, priority);
        }
        CoreCommand::TtsSkipCurrent => state.ctx.audio.skip_current(),
        CoreCommand::TtsFlushQueue => {
            let _ = state.ctx.audio.flush_queue();
        }
        CoreCommand::TtsToggleMute => {
            let _ = state.ctx.audio.toggle_mute();
        }
        CoreCommand::TtsSetDefaultVoice { voice } => state.ctx.audio.set_default_voice(voice),
        CoreCommand::PlaySfx {
            alias,
            file,
            volume,
        } => {
            let _ = state.ctx.audio.play_sfx(alias, &file, volume);
        }
        CoreCommand::SaveRules { rules } => {
            state.rule_engine.replace_rules(rules.clone());
            if let Ok(mut guard) = state.ctx.rules_cache.write() {
                *guard = rules.clone();
            }
            if state.ctx.storage.mode() == StorageMode::ReadWrite {
                let file = RulesFile { rules };
                if let Err(err) = write_toml_atomic(&state.ctx.paths.rules_path(), &file) {
                    warn!(error = %err, "Failed persisting ./data/rules.toml");
                }
            }
        }
        CoreCommand::ToggleRule { rule_id, enabled } => {
            if state.rule_engine.set_rule_enabled(&rule_id, enabled) {
                let rules = state.rule_engine.rules().to_vec();
                if let Ok(mut guard) = state.ctx.rules_cache.write() {
                    *guard = rules.clone();
                }
                if state.ctx.storage.mode() == StorageMode::ReadWrite {
                    let _ = write_toml_atomic(&state.ctx.paths.rules_path(), &RulesFile { rules });
                }
            }
        }
        CoreCommand::TestRule { rule_id } => {
            let actions = state.rule_engine.test_rule(&rule_id, Utc::now());
            sync_rule_executions(state.rule_engine, &state.ctx.rule_executions_cache);
            dispatch_rule_actions(
                actions,
                state.active_obs_cmd_tx.as_ref(),
                &state.ctx.audio,
                state.addons_handle.as_ref(),
                &state.ctx.bus,
                &state.ctx.cancel,
            )
            .await;
        }
        CoreCommand::SetActiveProfile { profile_id } => {
            if let Some(ev) = state.profile_engine.set_active_profile_manual(&profile_id) {
                sync_profile_snapshot(state.profile_engine, &state.ctx.profile_snapshot);
                emit_profile_switch(&state.ctx.bus, &ev);
                if let Some(sup) = state.addons_handle {
                    sup.sync_profile_addons(ev.desired_addons);
                }
            }
        }
        CoreCommand::SetProfileManualLock { locked } => {
            state.profile_engine.set_manual_lock(locked);
            sync_profile_snapshot(state.profile_engine, &state.ctx.profile_snapshot);
        }
        CoreCommand::UpdateContextProfiles { profiles } => {
            state.profile_engine.update_profiles(profiles);
            sync_profile_snapshot(state.profile_engine, &state.ctx.profile_snapshot);
        }
        CoreCommand::EnableAddon { addon_id } => {
            if let Some(sup) = state.addons_handle {
                sup.enable_addon(addon_id);
            }
        }
        CoreCommand::DisableAddon { addon_id } => {
            if let Some(sup) = state.addons_handle {
                sup.disable_addon(addon_id);
            }
        }
        CoreCommand::RestartAddon { addon_id } => {
            if let Some(sup) = state.addons_handle {
                sup.restart_addon(addon_id);
            }
        }
        CoreCommand::RefreshAddons => {
            if let Some(sup) = state.addons_handle {
                sup.refresh_addons();
            }
        }
        CoreCommand::UpdateAddonSettings { addon_id, settings } => {
            if let Some(sup) = state.addons_handle {
                sup.update_settings(addon_id, settings);
            }
        }
        CoreCommand::Shutdown => {
            state.ctx.cancel.cancel();
            return true;
        }
    }
    false
}
