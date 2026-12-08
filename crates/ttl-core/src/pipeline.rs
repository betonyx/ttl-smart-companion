//! Stages 1–5 of the Core event pipeline (SRS Section 4.5):
//! - Stage 2: CRM Enrichment (`ttl-storage`)
//! - Stage 3: AutoMod & Local Anti-Spam (`ttl-automod`)
//! - Stage 4: Whitelisted Mod Command Parser (`ttl-automod`, `R.08`) + Public Live Center Confirmation
//! - Stage 5: Basic Custom Command Engine (`ttl-automod`)

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tracing::warn;
use ttl_automod::{AutoModEngine, ModCommandOutcome, ParsedModCommand, SpamDecision};
use ttl_protocol::{
    CoreEvent, CrmAutoTagConfig, EventSource, HealthSeverity, HealthSubsystem,
    ModerationActionEvent, ModerationActionKind, ModerationActorType, ModerationAuditEntry,
    ModerationStatus, OutboundAction, SystemHealthEvent, TikTokMuteDuration, ViewerId, ViewerQuery,
};
use ttl_storage::{StorageHandle, ViewerEventUpdate};
use ttl_tiktok::{ActionDispatcher, ActionError, DEFAULT_OUTBOUND_WRITE_COOLDOWN};
use uuid::Uuid;

use crate::bus::EventBus;

/// Runs Stage 2 (CRM Enrichment) on an incoming [`CoreEvent`].
pub async fn enrich_event_with_crm(
    storage: &StorageHandle,
    session_id: Uuid,
    room_handle: &str,
    source: EventSource,
    auto_tags: &CrmAutoTagConfig,
    mut payload: CoreEvent,
) -> CoreEvent {
    let update = match &payload {
        CoreEvent::Chat(chat) => Some(ViewerEventUpdate {
            session_id,
            room_handle: room_handle.to_owned(),
            source,
            viewer: chat.viewer.clone(),
            message_delta: 1,
            likes_delta: 0,
            settled_coins_delta: 0,
            auto_tags: auto_tags.clone(),
        }),
        CoreEvent::Gift(gift) => {
            let settled_coins_delta = if gift.repeat_end {
                gift.diamond_cost.saturating_mul(u64::from(gift.repeat_count))
            } else {
                0
            };
            Some(ViewerEventUpdate {
                session_id,
                room_handle: room_handle.to_owned(),
                source,
                viewer: gift.viewer.clone(),
                message_delta: 0,
                likes_delta: 0,
                settled_coins_delta,
                auto_tags: auto_tags.clone(),
            })
        }
        CoreEvent::Follow(follow) => Some(ViewerEventUpdate {
            session_id,
            room_handle: room_handle.to_owned(),
            source,
            viewer: follow.viewer.clone(),
            message_delta: 0,
            likes_delta: 0,
            settled_coins_delta: 0,
            auto_tags: auto_tags.clone(),
        }),
        CoreEvent::LikeBatch(like) => Some(ViewerEventUpdate {
            session_id,
            room_handle: room_handle.to_owned(),
            source,
            viewer: like.viewer.clone(),
            message_delta: 0,
            likes_delta: u64::from(like.like_count),
            settled_coins_delta: 0,
            auto_tags: auto_tags.clone(),
        }),
        CoreEvent::Join(join) => Some(ViewerEventUpdate {
            session_id,
            room_handle: room_handle.to_owned(),
            source,
            viewer: join.viewer.clone(),
            message_delta: 0,
            likes_delta: 0,
            settled_coins_delta: 0,
            auto_tags: auto_tags.clone(),
        }),
        CoreEvent::Share(share) => Some(ViewerEventUpdate {
            session_id,
            room_handle: room_handle.to_owned(),
            source,
            viewer: share.viewer.clone(),
            message_delta: 0,
            likes_delta: 0,
            settled_coins_delta: 0,
            auto_tags: auto_tags.clone(),
        }),
        CoreEvent::ViewerCount(_)
        | CoreEvent::PollUpdate(_)
        | CoreEvent::GoalUpdate(_)
        | CoreEvent::BattleUpdate(_)
        | CoreEvent::ModerationAction(_)
        | CoreEvent::SystemHealth(_) => None,
    };

    let Some(update) = update else {
        return payload;
    };

    match storage.enrich_viewer_event(update).await {
        Ok(enriched) => {
            match &mut payload {
                CoreEvent::Chat(chat) => {
                    chat.crm_tags = enriched.tags.clone();
                    chat.viewer = enriched;
                }
                CoreEvent::Gift(gift) => {
                    gift.viewer = enriched;
                }
                CoreEvent::Follow(follow) => {
                    follow.viewer = enriched;
                }
                CoreEvent::LikeBatch(like) => {
                    like.viewer = enriched;
                }
                CoreEvent::Join(join) => {
                    join.viewer = enriched;
                }
                CoreEvent::Share(share) => {
                    share.viewer = enriched;
                }
                _ => {}
            }
            payload
        }
        Err(err) => {
            warn!(error = %err, "CRM enrichment failed; passing raw event through");
            payload
        }
    }
}

/// Context required to execute Stages 3–5 of the Core chat pipeline.
pub struct PipelineModContext<'a> {
    /// Stateful local AutoMod + mod command + custom command engine.
    pub automod: &'a mut AutoModEngine,
    /// SQLite storage actor handle for moderation audit persistence.
    pub storage: &'a StorageHandle,
    /// Optional outbound dispatcher (`None` when Live Center Browser Bridge is not ready).
    pub dispatcher: Option<&'a Arc<ActionDispatcher>>,
    /// Core Event Bus for emitting `ModerationAction` and `SystemHealth` events.
    pub bus: &'a EventBus,
    /// Current session UUID.
    pub session_id: Uuid,
    /// Timestamp when the current session started (drives `!uptime`).
    pub session_started_at: DateTime<Utc>,
    /// Active TikTok room ID when connected.
    pub room_id: Option<&'a str>,
    /// Event origin (`Live`, `Replay`, or `Synthetic`).
    pub source: EventSource,
    /// Moderation strike threshold for automatic `Troll` CRM tag.
    pub troll_strike_threshold: u64,
}

/// Formats the public chat confirmation sent via Live Center after a successful mod command.
#[must_use]
pub fn format_mod_confirmation(cmd: &ParsedModCommand) -> Option<String> {
    let target = cmd.target_username.trim_start_matches('@');
    let actor = cmd.actor_username.trim_start_matches('@');
    match cmd.action {
        ModerationActionKind::Mute => {
            let dur = cmd
                .mute_duration
                .unwrap_or_else(|| TikTokMuteDuration::from_seconds(cmd.duration_sec.unwrap_or(300)));
            Some(format!(
                "🔇 @{target} fue silenciado por {} (Motivo: {}) — por @{actor}",
                dur.human_label(),
                cmd.reason
            ))
        }
        ModerationActionKind::Ban => Some(format!(
            "🚫 @{target} fue bloqueado del LIVE (Motivo: {}) — por @{actor}",
            cmd.reason
        )),
        ModerationActionKind::Unmute | ModerationActionKind::Unban => Some(format!(
            "✅ Se retiró la sanción a @{target} — por @{actor}"
        )),
        ModerationActionKind::Pin
        | ModerationActionKind::Clear
        | ModerationActionKind::Flag
        | ModerationActionKind::DryRun => None,
    }
}

/// Executes Stages 3 (Anti-Spam), 4 (Whitelisted Mod Commands), and 5 (Custom Commands)
/// on an enriched [`CoreEvent`] before Stage 7 Event Bus broadcast.
pub async fn run_automod_pipeline(
    ctx: &mut PipelineModContext<'_>,
    mut payload: CoreEvent,
) -> CoreEvent {
    // Keep the session recent-viewer cache warm for non-chat social events as well.
    match &payload {
        CoreEvent::Gift(g) => ctx.automod.observe_viewer(&g.viewer),
        CoreEvent::Follow(f) => ctx.automod.observe_viewer(&f.viewer),
        CoreEvent::LikeBatch(l) => ctx.automod.observe_viewer(&l.viewer),
        CoreEvent::Join(j) => ctx.automod.observe_viewer(&j.viewer),
        CoreEvent::Share(s) => ctx.automod.observe_viewer(&s.viewer),
        _ => {}
    }

    let CoreEvent::Chat(chat) = &mut payload else {
        return payload;
    };

    let now = Utc::now();
    let decision = ctx
        .automod
        .evaluate_chat(chat, now, ctx.session_started_at);
    chat.automod_disposition = decision.disposition;

    let trigger_msg_id = Some(chat.message_id.clone());
    let author_id = chat.viewer.user_id.clone();
    let author_username = chat.viewer.username.clone();
    let author_nickname = non_empty_trimmed(&chat.viewer.display_name);

    // Stage 3: Anti-spam actions
    match decision.spam {
        SpamDecision::DryRun { reason, .. } => {
            record_and_emit_moderation(
                ctx.storage,
                ctx.bus,
                ctx.session_id,
                ctx.source,
                ctx.troll_strike_threshold,
                ModerationRecordInput {
                    actor_user_id: "system:automod".to_owned(),
                    actor_type: ModerationActorType::Automod,
                    target_user_id: author_id.clone(),
                    action: ModerationActionKind::DryRun,
                    duration_sec: None,
                    reason,
                    trigger_message_id: trigger_msg_id.clone(),
                    status: ModerationStatus::DryRun,
                    error_detail: None,
                },
            )
            .await;
        }
        SpamDecision::Block {
            reason,
            mute_duration_sec,
            ..
        } => {
            let normalized_sec = TikTokMuteDuration::from_seconds(mute_duration_sec).as_seconds();
            let (status, error_detail) = execute_outbound_or_block(
                ctx.dispatcher,
                ctx.room_id,
                ctx.source,
                OutboundAction::MuteUser {
                    target_user_id: author_id.clone(),
                    target_username: Some(author_username),
                    target_nickname: author_nickname,
                    duration_sec: normalized_sec,
                },
            )
            .await;

            record_and_emit_moderation(
                ctx.storage,
                ctx.bus,
                ctx.session_id,
                ctx.source,
                ctx.troll_strike_threshold,
                ModerationRecordInput {
                    actor_user_id: "system:automod".to_owned(),
                    actor_type: ModerationActorType::Automod,
                    target_user_id: author_id.clone(),
                    action: ModerationActionKind::Mute,
                    duration_sec: Some(normalized_sec),
                    reason,
                    trigger_message_id: trigger_msg_id.clone(),
                    status,
                    error_detail,
                },
            )
            .await;
            return payload;
        }
        SpamDecision::Passed | SpamDecision::BypassedMod => {}
    }

    // Stage 4: Whitelisted Mod & Streamer Commands
    match decision.mod_command {
        ModCommandOutcome::Execute(cmd) => {
            execute_parsed_mod_command(ctx, cmd).await;
            return payload;
        }
        ModCommandOutcome::Rejected {
            actor_user_id,
            actor_type,
            reason,
            trigger_message_id,
        } => {
            record_rejected_mod_command(
                ctx,
                actor_user_id,
                actor_type,
                author_id,
                reason,
                trigger_message_id,
            )
            .await;
            return payload;
        }
        ModCommandOutcome::NotACommand => {}
    }

    // Stage 5: Basic custom command engine
    if let Some(reply) = decision.custom_reply {
        let action = OutboundAction::SendChat {
            text: reply.reply_text,
            is_mod_priority: reply.is_mod_priority,
        };
        let (status, error_detail) =
            execute_outbound_or_block(ctx.dispatcher, ctx.room_id, ctx.source, action).await;
        if status == ModerationStatus::Failed
            && let Some(detail) = error_detail
        {
            warn!(trigger = %reply.trigger, detail = %detail, "Custom command reply not sent");
        }
    }

    payload
}

fn non_empty_trimmed(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

/// Resolves a target viewer's display nickname from the Viewer CRM (or session cache)
/// so the Browser Bridge can match TikTok DOM rows showing nicknames/emojis instead of `@handles`.
async fn resolve_target_nickname_from_crm(
    storage: &StorageHandle,
    automod: &AutoModEngine,
    target_user_id: &ViewerId,
    target_username: &str,
) -> Option<String> {
    if let Ok(Some(profile)) = storage.get_viewer_profile(target_user_id.clone()).await
        && let Some(nick) = non_empty_trimmed(&profile.summary.display_name)
    {
        return Some(nick);
    }

    let clean_handle = target_username.trim().trim_start_matches('@');
    if !clean_handle.is_empty()
        && let Ok(matches) = storage
            .query_viewers(ViewerQuery {
                search: Some(clean_handle.to_owned()),
                limit: 10,
                ..ViewerQuery::default()
            })
            .await
        && let Some(exact) = matches.into_iter().find(|v| {
            v.username
                .trim()
                .trim_start_matches('@')
                .eq_ignore_ascii_case(clean_handle)
        })
        && let Some(nick) = non_empty_trimmed(&exact.display_name)
    {
        return Some(nick);
    }

    automod
        .nickname_for_target(target_user_id, target_username)
        .and_then(non_empty_trimmed)
}

async fn execute_parsed_mod_command(ctx: &mut PipelineModContext<'_>, cmd: ParsedModCommand) {
    let announce_actions = ctx.automod.moderation_config().announce_actions_in_chat;
    let target_nickname = if matches!(
        cmd.action,
        ModerationActionKind::Mute
            | ModerationActionKind::Unmute
            | ModerationActionKind::Ban
            | ModerationActionKind::Unban
    ) {
        resolve_target_nickname_from_crm(
            ctx.storage,
            ctx.automod,
            &cmd.target_user_id,
            &cmd.target_username,
        )
        .await
    } else {
        None
    };

    let outbound = match cmd.action {
        ModerationActionKind::Mute => Some(OutboundAction::MuteUser {
            target_user_id: cmd.target_user_id.clone(),
            target_username: Some(cmd.target_username.clone()),
            target_nickname,
            duration_sec: cmd.duration_sec.unwrap_or(300),
        }),
        ModerationActionKind::Unmute => Some(OutboundAction::UnmuteUser {
            target_user_id: cmd.target_user_id.clone(),
            target_username: Some(cmd.target_username.clone()),
            target_nickname,
        }),
        ModerationActionKind::Ban => Some(OutboundAction::BanUser {
            target_user_id: cmd.target_user_id.clone(),
            target_username: Some(cmd.target_username.clone()),
            target_nickname,
        }),
        ModerationActionKind::Unban => Some(OutboundAction::UnbanUser {
            target_user_id: cmd.target_user_id.clone(),
            target_username: Some(cmd.target_username.clone()),
            target_nickname,
        }),
        ModerationActionKind::Pin => cmd
            .pin_text
            .clone()
            .map(|text| OutboundAction::PinComment { text }),
        ModerationActionKind::Clear | ModerationActionKind::Flag | ModerationActionKind::DryRun => {
            None
        }
    };

    let (status, error_detail) = match outbound {
        Some(action) => {
            execute_outbound_or_block(ctx.dispatcher, ctx.room_id, ctx.source, action).await
        }
        None => (ModerationStatus::Applied, None),
    };

    // Upon confirmed action_result.ok == true, dispatch public chat confirmation via Browser Bridge.
    if status == ModerationStatus::Applied
        && announce_actions
        && ctx.source != EventSource::Replay
        && let Some(dispatcher) = ctx.dispatcher
        && let Some(confirmation) = format_mod_confirmation(&cmd)
    {
        let disp = Arc::clone(dispatcher);
        let room_id = ctx.room_id.map(str::to_owned);
        tokio::spawn(async move {
            tokio::time::sleep(DEFAULT_OUTBOUND_WRITE_COOLDOWN + Duration::from_millis(100)).await;
            let msg = OutboundAction::SendChat {
                text: confirmation,
                is_mod_priority: true,
            };
            if let Err(ActionError::WriteRateLimited { retry_after_ms }) =
                disp.dispatch(room_id.as_deref(), msg.clone()).await
            {
                tokio::time::sleep(Duration::from_millis(retry_after_ms + 100)).await;
                let _ = disp.dispatch(room_id.as_deref(), msg).await;
            }
        });
    }

    record_and_emit_moderation(
        ctx.storage,
        ctx.bus,
        ctx.session_id,
        ctx.source,
        ctx.troll_strike_threshold,
        ModerationRecordInput {
            actor_user_id: cmd.actor_user_id.to_string(),
            actor_type: cmd.actor_type,
            target_user_id: cmd.target_user_id,
            action: cmd.action,
            duration_sec: cmd.duration_sec,
            reason: cmd.reason,
            trigger_message_id: Some(cmd.trigger_message_id),
            status,
            error_detail,
        },
    )
    .await;
}

async fn record_rejected_mod_command(
    ctx: &PipelineModContext<'_>,
    actor_user_id: ViewerId,
    actor_type: ModerationActorType,
    target_user_id: ViewerId,
    reason: String,
    trigger_message_id: String,
) {
    ctx.bus.emit(
        ctx.source,
        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Warn,
            code: "MOD_CMD_REJECTED".to_owned(),
            message: reason.clone(),
        })),
    );
    record_and_emit_moderation(
        ctx.storage,
        ctx.bus,
        ctx.session_id,
        ctx.source,
        ctx.troll_strike_threshold,
        ModerationRecordInput {
            actor_user_id: actor_user_id.to_string(),
            actor_type,
            target_user_id,
            action: ModerationActionKind::Flag,
            duration_sec: None,
            reason,
            trigger_message_id: Some(trigger_message_id),
            status: ModerationStatus::Failed,
            error_detail: Some("Mod command rejected".to_owned()),
        },
    )
    .await;
}

/// Intercepts moderation commands (`@user !m 1m reason`, `!m @user 5m`, `@user !b`, `!pin text`,
/// `@user !unmute`, `@user !unban`) typed directly by the broadcaster in `ttl-app`'s chat box
/// and executes them immediately via `mod_cmd` + Browser Bridge without waiting for `PythonBridge` echo.
///
/// Returns `true` if `text` was intercepted as a moderation command (executed or rejected),
/// or `false` if it is a regular chat message that should be sent normally.
pub async fn try_execute_local_broadcaster_command(
    ctx: &mut PipelineModContext<'_>,
    broadcaster_handle: &str,
    text: &str,
) -> bool {
    match ctx
        .automod
        .parse_local_broadcaster_command(broadcaster_handle, text)
    {
        ModCommandOutcome::NotACommand => false,
        ModCommandOutcome::Execute(cmd) => {
            execute_parsed_mod_command(ctx, cmd).await;
            true
        }
        ModCommandOutcome::Rejected {
            actor_user_id,
            actor_type,
            reason,
            trigger_message_id,
        } => {
            record_rejected_mod_command(
                ctx,
                actor_user_id.clone(),
                actor_type,
                actor_user_id,
                reason,
                trigger_message_id,
            )
            .await;
            true
        }
    }
}

/// Executes an outbound TikTok action cleanly, blocking if in `EventSource::Replay`
/// or when Live Center Browser Bridge is not ready (`dispatcher.is_none()`).
pub(crate) async fn execute_outbound_or_block(
    dispatcher: Option<&Arc<ActionDispatcher>>,
    room_id: Option<&str>,
    source: EventSource,
    action: OutboundAction,
) -> (ModerationStatus, Option<String>) {
    if source == EventSource::Replay {
        return (
            ModerationStatus::DryRun,
            Some("Blocked outbound action during offline Replay".to_owned()),
        );
    }
    let Some(dispatcher) = dispatcher else {
        return (
            ModerationStatus::Failed,
            Some("Blocked outbound action: Live Center Browser Bridge is not ready".to_owned()),
        );
    };

    match dispatcher.dispatch(room_id, action).await {
        Ok(()) => (ModerationStatus::Applied, None),
        Err(err) => (ModerationStatus::Failed, Some(err.to_string())),
    }
}

pub(crate) struct ModerationRecordInput {
    pub actor_user_id: String,
    pub actor_type: ModerationActorType,
    pub target_user_id: ViewerId,
    pub action: ModerationActionKind,
    pub duration_sec: Option<u32>,
    pub reason: String,
    pub trigger_message_id: Option<String>,
    pub status: ModerationStatus,
    pub error_detail: Option<String>,
}

pub(crate) async fn record_and_emit_moderation(
    storage: &StorageHandle,
    bus: &EventBus,
    session_id: Uuid,
    source: EventSource,
    troll_strike_threshold: u64,
    input: ModerationRecordInput,
) -> Uuid {
    let audit_id = Uuid::now_v7();
    let entry = ModerationAuditEntry {
        audit_id,
        session_id: Some(session_id),
        timestamp_utc: Utc::now(),
        actor_user_id: input.actor_user_id.clone(),
        actor_type: input.actor_type,
        target_user_id: input.target_user_id.clone(),
        action: input.action,
        duration_sec: input.duration_sec,
        reason: input.reason.clone(),
        trigger_message_id: input.trigger_message_id,
        status: input.status,
        error_detail: input.error_detail,
    };

    if source != EventSource::Replay
        && let Err(err) = storage
            .insert_moderation_audit(entry, troll_strike_threshold)
            .await
    {
        warn!(error = %err, "Failed persisting moderation_audit_log entry");
    }

    bus.emit(
        source,
        CoreEvent::ModerationAction(Box::new(ModerationActionEvent {
            audit_id,
            actor_user_id: input.actor_user_id,
            actor_type: input.actor_type,
            target_user_id: input.target_user_id,
            action: input.action,
            duration_sec: input.duration_sec,
            reason: input.reason,
            status: input.status,
        })),
    );

    audit_id
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use chrono::Utc;
    use ttl_automod::AutoModEngine;
    use ttl_protocol::{AutoModConfig, ModerationConfig, ViewerSnapshot};
    use ttl_storage::{DataPaths, StorageOpenOptions};
    use ttl_tiktok::{ActionDispatcher, MockActionTransport};

    use super::*;

    #[tokio::test]
    async fn intercepts_local_broadcaster_commands_and_populates_crm_nickname() {
        let dir = tempfile::tempdir().ok();
        let Some(dir) = dir else {
            panic!("failed to create tempdir");
        };
        let storage_startup = StorageHandle::open(
            DataPaths::from_root(dir.path().to_path_buf()),
            StorageOpenOptions::default(),
        )
        .ok();
        let Some(storage_startup) = storage_startup else {
            panic!("failed to open test storage");
        };
        let storage = storage_startup.handle;

        // Seed Viewer CRM with a user whose display nickname includes emojis.
        let troll = ViewerSnapshot {
            user_id: ViewerId::new("778899"),
            sec_uid: None,
            username: "spammer_x".to_owned(),
            display_name: "El Spammer 🔥".to_owned(),
            is_tiktok_mod: false,
            is_local_mod_whitelisted: false,
            total_coins_gifted: 0,
            message_count: 3,
            tags: Vec::new(),
        };
        let _ = storage.upsert_viewer(troll.clone()).await;

        let mut automod = AutoModEngine::with_moderation(
            AutoModConfig::default(),
            ModerationConfig {
                announce_actions_in_chat: false,
                ..ModerationConfig::default()
            },
            "@creator_host".to_owned(),
            Vec::new(),
        );
        automod.observe_viewer(&troll);

        let transport = Arc::new(MockActionTransport::always_ok());
        let dispatcher = Arc::new(ActionDispatcher::with_write_cooldown(
            transport.clone(),
            Duration::from_secs(2),
            None,
        ));
        let bus = EventBus::new();

        let mut ctx = PipelineModContext {
            automod: &mut automod,
            storage: &storage,
            dispatcher: Some(&dispatcher),
            bus: &bus,
            session_id: bus.session_id(),
            session_started_at: Utc::now(),
            room_id: Some("room_123"),
            source: EventSource::Live,
            troll_strike_threshold: 3,
        };

        // Regular chat message must NOT be intercepted.
        let handled_chat =
            try_execute_local_broadcaster_command(&mut ctx, "@creator_host", "Hola a todos!").await;
        assert!(!handled_chat);
        assert!(transport.executed_actions().is_empty());

        // Local broadcaster mute command must be intercepted immediately with CRM nickname.
        let handled_mute = try_execute_local_broadcaster_command(
            &mut ctx,
            "@creator_host",
            "@spammer_x !m 1m flooding chat",
        )
        .await;
        assert!(handled_mute);

        let actions = transport.executed_actions();
        assert_eq!(actions.len(), 1);
        assert_eq!(
            actions[0],
            OutboundAction::MuteUser {
                target_user_id: ViewerId::new("778899"),
                target_username: Some("spammer_x".to_owned()),
                target_nickname: Some("El Spammer 🔥".to_owned()),
                duration_sec: 60,
            }
        );

        // Wait past write cooldown and verify !pin interception too.
        tokio::time::sleep(Duration::from_millis(2050)).await;
        let handled_pin = try_execute_local_broadcaster_command(
            &mut ctx,
            "@creator_host",
            "!pin Bienvenidos al stream!",
        )
        .await;
        assert!(handled_pin);
        let actions = transport.executed_actions();
        assert_eq!(actions.len(), 2);
        assert_eq!(
            actions[1],
            OutboundAction::PinComment {
                text: "Bienvenidos al stream!".to_owned(),
            }
        );

        storage.shutdown().await;
    }
}
