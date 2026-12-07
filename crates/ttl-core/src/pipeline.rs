//! Stages 1–5 of the Core event pipeline (SRS Section 4.5):
//! - Stage 2: CRM Enrichment (`ttl-storage`)
//! - Stage 3: AutoMod & Local Anti-Spam (`ttl-automod`)
//! - Stage 4: Mod Reply Command Parser (`ttl-automod`, `R.08`)
//! - Stage 5: Basic Custom Command Engine (`ttl-automod`)

use std::sync::Arc;

use chrono::{DateTime, Utc};
use tracing::warn;
use ttl_automod::{AutoModEngine, ModCommandOutcome, SpamDecision};
use ttl_protocol::{
    CoreEvent, CrmAutoTagConfig, EventSource, HealthSeverity, HealthSubsystem,
    ModerationActionEvent, ModerationActionKind, ModerationActorType, ModerationAuditEntry,
    ModerationStatus, OutboundAction, SystemHealthEvent, ViewerId,
};
use ttl_storage::{StorageHandle, ViewerEventUpdate};
use ttl_tiktok::ActionDispatcher;
use uuid::Uuid;

use crate::bus::EventBus;

/// Runs Stage 2 (CRM Enrichment) on an incoming [`CoreEvent`].
///
/// - Upserts viewers on `Chat`, `Gift`, `Follow`, `LikeBatch`, `Join`, and `Share`.
/// - Passes `settled_coins_delta` strictly when `gift.repeat_end == true`.
/// - Storage enforces `EventSource::Live`-only coin accounting and zero DB mutation on
///   `EventSource::Replay`.
/// - Attaches the enriched [`ttl_protocol::ViewerSnapshot`] and `crm_tags` to the event
///   before Stages 3–5, Event Bus broadcast, and `.jsonl` recording.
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
    /// Optional authenticated outbound dispatcher (`None` in Read-Only mode).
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

/// Executes Stages 3 (Anti-Spam), 4 (Mod Reply Commands), and 5 (Custom Commands)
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
            let (status, error_detail) = execute_outbound_or_block(
                ctx.dispatcher,
                ctx.room_id,
                ctx.source,
                OutboundAction::MuteUser {
                    target_user_id: author_id.clone(),
                    duration_sec: mute_duration_sec,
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
                    duration_sec: Some(mute_duration_sec),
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

    // Stage 4: Mod reply commands
    match decision.mod_command {
        ModCommandOutcome::Execute(cmd) => {
            let outbound = match cmd.action {
                ModerationActionKind::Mute => Some(OutboundAction::MuteUser {
                    target_user_id: cmd.target_user_id.clone(),
                    duration_sec: cmd.duration_sec.unwrap_or(300),
                }),
                ModerationActionKind::Unmute => Some(OutboundAction::UnmuteUser {
                    target_user_id: cmd.target_user_id.clone(),
                }),
                ModerationActionKind::Ban => Some(OutboundAction::BanUser {
                    target_user_id: cmd.target_user_id.clone(),
                }),
                ModerationActionKind::Clear
                | ModerationActionKind::Flag
                | ModerationActionKind::DryRun => None,
            };

            let (status, error_detail) = match outbound {
                Some(action) => {
                    execute_outbound_or_block(ctx.dispatcher, ctx.room_id, ctx.source, action).await
                }
                None => (ModerationStatus::Applied, None),
            };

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
            return payload;
        }
        ModCommandOutcome::Rejected {
            actor_user_id,
            actor_type,
            reason,
            trigger_message_id,
        } => {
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
                    target_user_id: author_id,
                    action: ModerationActionKind::Flag,
                    duration_sec: None,
                    reason,
                    trigger_message_id: Some(trigger_message_id),
                    status: ModerationStatus::Failed,
                    error_detail: Some("Mod command rejected".to_owned()),
                },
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

/// Executes an outbound TikTok action cleanly, blocking if in `EventSource::Replay`
/// or `ReadOnly` mode (`dispatcher.is_none()`).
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
            Some("Blocked outbound action: session is in Read-Only mode".to_owned()),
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
