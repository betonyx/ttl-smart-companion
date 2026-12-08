//! Non-blocking bridge draining `ttl-core` Event Bus updates into bounded
//! in-memory ring buffers and waking `egui` only when visible state changes.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::broadcast::error::RecvError;
use ttl_core::CoreHandle;
use ttl_protocol::{
    BattleUpdateEvent, CoreEvent, EventEnvelope, EventSource, GiftEvent, GoalUpdateEvent,
    ModerationAuditEntry, PollUpdateEvent, SystemHealthEvent, ViewerId, ViewerProfile, ViewerQuery,
    ViewerSummary,
};

const MAX_FEED_EVENTS: usize = 500;
const MAX_GIFT_EVENTS: usize = 200;
const MAX_HEALTH_ALERTS: usize = 200;
const MAX_MOD_AUDIT_ENTRIES: usize = 200;
const MAX_SESSION_GIFTERS: usize = 500;
const MAX_TRACKED_POLLS: usize = 50;
const MAX_TRACKED_GOALS: usize = 50;
const MAX_CRM_VIEWERS: usize = 200;
const MAX_WHITELISTED_MODS: usize = 500;

/// Timestamped health alert stored for `core.system_health`.
#[derive(Debug, Clone)]
pub struct HealthAlertEntry {
    /// UTC timestamp when the alert was observed.
    pub timestamp_utc: DateTime<Utc>,
    /// Underlying `SystemHealthEvent`.
    pub event: SystemHealthEvent,
}

/// Timestamped gift entry stored for `core.gifts_goals`.
#[derive(Debug, Clone)]
pub struct GiftFeedEntry {
    /// UTC timestamp when the gift event arrived.
    pub timestamp_utc: DateTime<Utc>,
    /// Origin of the event.
    pub source: EventSource,
    /// Gift payload.
    pub event: GiftEvent,
}

/// Aggregated session gifter entry for the Top Gifters leaderboard.
#[derive(Debug, Clone)]
pub struct GifterLeaderboardEntry {
    /// Immutable viewer identifier.
    pub user_id: ViewerId,
    /// Latest observed `@handle`.
    pub username: String,
    /// Latest observed display nickname.
    pub display_name: String,
    /// Total settled coins gifted during this UI session.
    pub total_coins: u64,
    /// Number of settled gift streaks sent.
    pub gift_count: u64,
}

/// Bounded ring buffers and social-monitoring state shared between Tokio and `egui`.
#[derive(Debug, Default)]
pub struct UiSharedState {
    /// Recent event envelopes for `core.chat_feed`.
    pub feed_events: VecDeque<Arc<EventEnvelope>>,
    /// Recent gift events for `core.gifts_goals`.
    pub gift_events: VecDeque<GiftFeedEntry>,
    /// Session Top Gifters leaderboard keyed by immutable `user_id`.
    pub session_gifters: BTreeMap<String, GifterLeaderboardEntry>,
    /// Active/recent native polls keyed by `poll_id`.
    pub polls: BTreeMap<String, PollUpdateEvent>,
    /// Active/recent native goals keyed by `goal_id`.
    pub goals: BTreeMap<String, GoalUpdateEvent>,
    /// Most recently observed PK / Battle state.
    pub battle: Option<BattleUpdateEvent>,
    /// Chronological `SystemHealth` alerts for `core.system_health`.
    pub health_alerts: VecDeque<HealthAlertEntry>,
    /// Most recently observed concurrent viewer count.
    pub latest_viewer_count: Option<u64>,
    /// Total events received by the UI bridge since startup.
    pub total_events_received: u64,
    /// Latest asynchronously loaded Viewer CRM list.
    pub crm_viewers: Vec<ViewerSummary>,
    /// Latest asynchronously loaded Viewer CRM detail profile.
    pub selected_viewer_profile: Option<ViewerProfile>,
    /// Whether an async CRM query is currently in flight.
    pub crm_loading: bool,
    /// Set to `true` whenever a live/synthetic viewer event arrives so the UI
    /// automatically refreshes the Viewer CRM list on a throttled cadence.
    pub crm_dirty: bool,
    /// Recent moderation audit entries for `core.mod_audit`.
    pub mod_audit_entries: Vec<ModerationAuditEntry>,
    /// Locally whitelisted moderators loaded from SQLite.
    pub whitelisted_mods: Vec<ViewerSummary>,
}

impl UiSharedState {
    /// Seeds initial startup health alerts captured before the UI subscribed.
    pub fn seed_startup_alerts(&mut self, alerts: &[SystemHealthEvent]) {
        let now = Utc::now();
        for alert in alerts {
            self.push_health(now, alert.clone());
        }
    }

    /// Pushes one event envelope into the bounded ring buffers and social trackers.
    pub fn push_envelope(&mut self, envelope: Arc<EventEnvelope>) {
        self.total_events_received += 1;

        if matches!(
            &envelope.payload,
            CoreEvent::Chat(_)
                | CoreEvent::Gift(_)
                | CoreEvent::Follow(_)
                | CoreEvent::LikeBatch(_)
                | CoreEvent::Join(_)
                | CoreEvent::Share(_)
        ) {
            self.crm_dirty = true;
        }

        match &envelope.payload {
            CoreEvent::Gift(gift) => {
                if self.gift_events.len() >= MAX_GIFT_EVENTS {
                    self.gift_events.pop_front();
                }
                self.gift_events.push_back(GiftFeedEntry {
                    timestamp_utc: envelope.timestamp_utc,
                    source: envelope.source,
                    event: (**gift).clone(),
                });

                // Only count settled combos (`repeat_end == true`) in the leaderboard.
                if gift.repeat_end {
                    let coins = gift.diamond_cost.saturating_mul(u64::from(gift.repeat_count));
                    let entry = self
                        .session_gifters
                        .entry(gift.viewer.user_id.as_str().to_owned())
                        .or_insert_with(|| GifterLeaderboardEntry {
                            user_id: gift.viewer.user_id.clone(),
                            username: gift.viewer.username.clone(),
                            display_name: gift.viewer.display_name.clone(),
                            total_coins: 0,
                            gift_count: 0,
                        });
                    entry.username = gift.viewer.username.clone();
                    entry.display_name = gift.viewer.display_name.clone();
                    entry.total_coins = entry.total_coins.saturating_add(coins);
                    entry.gift_count = entry.gift_count.saturating_add(1);
                    self.prune_session_gifters();
                }
            }
            CoreEvent::PollUpdate(poll) => {
                self.polls.insert(poll.poll_id.clone(), (**poll).clone());
                self.prune_polls();
            }
            CoreEvent::GoalUpdate(goal) => {
                self.goals.insert(goal.goal_id.clone(), (**goal).clone());
                self.prune_goals();
            }
            CoreEvent::BattleUpdate(battle) => {
                self.battle = Some((**battle).clone());
            }
            CoreEvent::ViewerCount(vc) => {
                self.latest_viewer_count = Some(vc.concurrent_viewers);
            }
            CoreEvent::SystemHealth(health) => {
                self.push_health(envelope.timestamp_utc, (**health).clone());
            }
            CoreEvent::ModerationAction(mod_act) => {
                if let Some(existing) = self
                    .mod_audit_entries
                    .iter_mut()
                    .find(|e| e.audit_id == mod_act.audit_id)
                {
                    existing.status = mod_act.status;
                    if mod_act.error_detail.is_some() {
                        existing.error_detail = mod_act.error_detail.clone();
                    }
                } else {
                    self.mod_audit_entries.insert(
                        0,
                        ModerationAuditEntry {
                            audit_id: mod_act.audit_id,
                            session_id: Some(envelope.session_id),
                            timestamp_utc: envelope.timestamp_utc,
                            actor_user_id: mod_act.actor_user_id.clone(),
                            actor_type: mod_act.actor_type,
                            target_user_id: mod_act.target_user_id.clone(),
                            action: mod_act.action,
                            duration_sec: mod_act.duration_sec,
                            reason: mod_act.reason.clone(),
                            trigger_message_id: None,
                            status: mod_act.status,
                            error_detail: mod_act.error_detail.clone(),
                        },
                    );
                    self.mod_audit_entries.truncate(MAX_MOD_AUDIT_ENTRIES);
                }
            }
            _ => {}
        }

        if self.feed_events.len() >= MAX_FEED_EVENTS {
            self.feed_events.pop_front();
        }
        self.feed_events.push_back(envelope);
    }

    /// Returns session Top Gifters sorted by total settled coins descending.
    #[must_use]
    pub fn top_gifters(&self, limit: usize) -> Vec<GifterLeaderboardEntry> {
        let mut ranked: Vec<GifterLeaderboardEntry> =
            self.session_gifters.values().cloned().collect();
        ranked.sort_by(|a, b| {
            b.total_coins
                .cmp(&a.total_coins)
                .then_with(|| a.username.cmp(&b.username))
        });
        ranked.truncate(limit);
        ranked
    }

    fn push_health(&mut self, timestamp_utc: DateTime<Utc>, event: SystemHealthEvent) {
        if self.health_alerts.len() >= MAX_HEALTH_ALERTS {
            self.health_alerts.pop_front();
        }
        self.health_alerts.push_back(HealthAlertEntry {
            timestamp_utc,
            event,
        });
    }

    fn prune_session_gifters(&mut self) {
        while self.session_gifters.len() > MAX_SESSION_GIFTERS {
            let lowest_key = self
                .session_gifters
                .iter()
                .min_by_key(|(_, entry)| (entry.total_coins, entry.gift_count))
                .map(|(k, _)| k.clone());
            if let Some(key) = lowest_key {
                self.session_gifters.remove(&key);
            } else {
                break;
            }
        }
    }

    fn prune_polls(&mut self) {
        while self.polls.len() > MAX_TRACKED_POLLS {
            let evict_key = self
                .polls
                .iter()
                .find(|(_, p)| p.status != ttl_protocol::PollStatus::Active)
                .map(|(k, _)| k.clone())
                .or_else(|| self.polls.keys().next().cloned());
            if let Some(key) = evict_key {
                self.polls.remove(&key);
            } else {
                break;
            }
        }
    }

    fn prune_goals(&mut self) {
        while self.goals.len() > MAX_TRACKED_GOALS {
            let Some(key) = self.goals.keys().next().cloned() else {
                break;
            };
            self.goals.remove(&key);
        }
    }

    /// Clears the event feed ring buffer.
    pub fn clear_feed(&mut self) {
        self.feed_events.clear();
    }

    /// Clears the session gifts and leaderboard state.
    pub fn clear_gifts(&mut self) {
        self.gift_events.clear();
        self.session_gifters.clear();
    }
}

/// Spawns the async UI bridge task on the isolated Tokio runtime.
///
/// Calls `ctx.request_repaint()` exclusively when an event arrives or lag occurs,
/// keeping idle CPU/GPU usage near zero.
pub fn spawn_ui_bridge(
    rt: &TokioHandle,
    core: &CoreHandle,
    shared: Arc<Mutex<UiSharedState>>,
    ctx: egui::Context,
) {
    let mut rx = core.subscribe();
    rt.spawn(async move {
        loop {
            match rx.recv().await {
                Ok(envelope) => {
                    if let Ok(mut guard) = shared.lock() {
                        guard.push_envelope(envelope);
                    }
                    ctx.request_repaint();
                }
                Err(RecvError::Lagged(skipped)) => {
                    if let Ok(mut guard) = shared.lock() {
                        guard.push_health(
                            Utc::now(),
                            SystemHealthEvent {
                                subsystem: ttl_protocol::HealthSubsystem::EventBus,
                                severity: ttl_protocol::HealthSeverity::Warn,
                                code: "UI_SUBSCRIBER_LAGGED".to_owned(),
                                message: format!("UI bridge skipped {skipped} events under burst."),
                            },
                        );
                    }
                    ctx.request_repaint();
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// Triggers an asynchronous Viewer CRM list query on the Tokio runtime and wakes `egui`.
pub fn spawn_crm_query(
    rt: &TokioHandle,
    core: &CoreHandle,
    shared: Arc<Mutex<UiSharedState>>,
    ctx: egui::Context,
    query: ViewerQuery,
) {
    if let Ok(mut guard) = shared.lock() {
        guard.crm_loading = true;
    }
    let core = core.clone();
    rt.spawn(async move {
        let mut rows = core.query_viewers(query).await.unwrap_or_default();
        rows.truncate(MAX_CRM_VIEWERS);
        if let Ok(mut guard) = shared.lock() {
            guard.crm_viewers = rows;
            guard.crm_loading = false;
        }
        ctx.request_repaint();
    });
}

/// Triggers an asynchronous Viewer CRM profile load on the Tokio runtime and wakes `egui`.
pub fn spawn_viewer_profile_load(
    rt: &TokioHandle,
    core: &CoreHandle,
    shared: Arc<Mutex<UiSharedState>>,
    ctx: egui::Context,
    user_id: ViewerId,
) {
    let core = core.clone();
    rt.spawn(async move {
        let profile = core.get_viewer_profile(user_id).await.ok().flatten();
        if let Ok(mut guard) = shared.lock() {
            guard.selected_viewer_profile = profile;
        }
        ctx.request_repaint();
    });
}

/// Triggers an asynchronous load of recent moderation audit entries and whitelisted mods.
pub fn spawn_mod_audit_refresh(
    rt: &TokioHandle,
    core: &CoreHandle,
    shared: Arc<Mutex<UiSharedState>>,
    ctx: egui::Context,
) {
    let core = core.clone();
    rt.spawn(async move {
        let mut audits = core.query_moderation_audit(100).await.unwrap_or_default();
        audits.truncate(MAX_MOD_AUDIT_ENTRIES);
        let mut mods = core.list_whitelisted_mods().await.unwrap_or_default();
        mods.truncate(MAX_WHITELISTED_MODS);
        if let Ok(mut guard) = shared.lock() {
            guard.mod_audit_entries = audits;
            guard.whitelisted_mods = mods;
        }
        ctx.request_repaint();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ttl_protocol::{GoalType, PollStatus, ViewerSnapshot};
    use uuid::Uuid;

    fn make_envelope(seq: u64, payload: CoreEvent) -> Arc<EventEnvelope> {
        Arc::new(EventEnvelope {
            event_id: Uuid::now_v7(),
            session_id: Uuid::now_v7(),
            seq,
            timestamp_utc: Utc::now(),
            offset_ms: seq,
            source: EventSource::Synthetic,
            payload,
        })
    }

    #[test]
    fn ui_shared_state_enforces_strict_bounds_on_all_ring_buffers() {
        let mut state = UiSharedState::default();
        let mut seq = 0u64;

        for i in 0..(MAX_SESSION_GIFTERS + 50) {
            seq += 1;
            let viewer = ViewerSnapshot {
                user_id: ViewerId::new(format!("uid_{i}")),
                sec_uid: None,
                username: format!("user_{i}"),
                display_name: format!("User {i}"),
                is_tiktok_mod: false,
                is_local_mod_whitelisted: false,
                total_coins_gifted: 0,
                message_count: 0,
                tags: Vec::new(),
            };
            let gift = GiftEvent {
                viewer,
                gift_id: "1".to_owned(),
                gift_name: "Rose".to_owned(),
                diamond_cost: (i as u64) + 1,
                repeat_count: 1,
                repeat_end: true,
                combo_group_id: format!("grp_{i}"),
            };
            state.push_envelope(make_envelope(seq, CoreEvent::Gift(Box::new(gift))));
        }

        for i in 0..(MAX_TRACKED_POLLS + 20) {
            seq += 1;
            let poll = PollUpdateEvent {
                poll_id: format!("poll_{i:04}"),
                question: "Q?".to_owned(),
                options: Vec::new(),
                status: PollStatus::Ended,
            };
            state.push_envelope(make_envelope(seq, CoreEvent::PollUpdate(Box::new(poll))));
        }

        for i in 0..(MAX_TRACKED_GOALS + 20) {
            seq += 1;
            let goal = GoalUpdateEvent {
                goal_id: format!("goal_{i:04}"),
                goal_type: GoalType::Gift,
                description: "Goal".to_owned(),
                current_value: 1,
                target_value: 10,
                completed: false,
            };
            state.push_envelope(make_envelope(seq, CoreEvent::GoalUpdate(Box::new(goal))));
        }

        assert!(state.feed_events.len() <= MAX_FEED_EVENTS);
        assert!(state.gift_events.len() <= MAX_GIFT_EVENTS);
        assert!(state.session_gifters.len() <= MAX_SESSION_GIFTERS);
        assert!(state.polls.len() <= MAX_TRACKED_POLLS);
        assert!(state.goals.len() <= MAX_TRACKED_GOALS);
        assert!(state.health_alerts.len() <= MAX_HEALTH_ALERTS);
    }
}
