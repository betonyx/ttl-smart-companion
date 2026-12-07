//! Stage 1 (Ingestion) and Stage 2 (CRM Enrichment) of the Core event pipeline
//! (SRS Section 4.5).

use tracing::warn;
use ttl_protocol::{CoreEvent, CrmAutoTagConfig, EventSource};
use ttl_storage::{StorageHandle, ViewerEventUpdate};
use uuid::Uuid;

/// Runs Stage 2 (CRM Enrichment) on an incoming [`CoreEvent`].
///
/// - Upserts viewers on `Chat`, `Gift`, `Follow`, `LikeBatch`, `Join`, and `Share`.
/// - Passes `settled_coins_delta` strictly when `gift.repeat_end == true`.
/// - Storage enforces `EventSource::Live`-only coin accounting and zero DB mutation on
///   `EventSource::Replay`.
/// - Attaches the enriched [`ttl_protocol::ViewerSnapshot`] and `crm_tags` to the event
///   before Event Bus broadcast and `.jsonl` recording.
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
