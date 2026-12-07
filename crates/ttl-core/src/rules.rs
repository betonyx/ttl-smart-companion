//! Stage 6 Automation Rule Engine (`./data/rules.toml`, SRS Section 5.3).
//!
//! Evaluates portable `Trigger -> Conditions -> Actions` rules against enriched
//! `CoreEvent`s + Viewer CRM attributes (`total_coins_gifted`, `tags`), enforces
//! `profile_scope` plus global and per-viewer cooldowns, and supports timed
//! `auto_revert_sec` scheduling for `obs_toggle_source`.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use ttl_protocol::{
    AutomationRule, ConditionOp, CoreEvent, ObsCommand, RuleAction, RuleCondition,
    RuleExecutionRecord, RuleExecutionStatus, ViewerSnapshot,
};

const MAX_EXECUTION_HISTORY: usize = 100;

/// Resolved action ready for `ttl-core` to dispatch to `ttl-obs`, `ttl-audio`, or M5 addons.
#[derive(Debug, Clone, PartialEq)]
pub struct DispatchedRuleAction {
    /// ID of the rule that produced this action.
    pub rule_id: String,
    /// Action with any template placeholders already rendered.
    pub action: RuleAction,
}

/// Stateful Stage 6 Automation Rule Engine.
#[derive(Debug, Default)]
pub struct RuleEngine {
    rules: Vec<AutomationRule>,
    global_last_fired: HashMap<String, DateTime<Utc>>,
    per_viewer_last_fired: HashMap<(String, String), DateTime<Utc>>,
    executions: VecDeque<RuleExecutionRecord>,
}

impl RuleEngine {
    /// Creates a new rule engine loaded with `rules`.
    #[must_use]
    pub fn new(rules: Vec<AutomationRule>) -> Self {
        Self {
            rules,
            global_last_fired: HashMap::new(),
            per_viewer_last_fired: HashMap::new(),
            executions: VecDeque::new(),
        }
    }

    /// Returns the currently loaded automation rules.
    #[must_use]
    pub fn rules(&self) -> &[AutomationRule] {
        &self.rules
    }

    /// Replaces the rule list (e.g. after editing `./data/rules.toml`).
    pub fn replace_rules(&mut self, rules: Vec<AutomationRule>) {
        self.rules = rules;
    }

    /// Enables or disables a single rule by ID. Returns `true` if found.
    pub fn set_rule_enabled(&mut self, rule_id: &str, enabled: bool) -> bool {
        if let Some(rule) = self.rules.iter_mut().find(|r| r.id == rule_id) {
            rule.enabled = enabled;
            true
        } else {
            false
        }
    }

    /// Returns recent rule execution records (newest first).
    #[must_use]
    pub fn recent_executions(&self) -> Vec<RuleExecutionRecord> {
        self.executions.iter().cloned().collect()
    }

    /// Evaluates all enabled rules scoped to `active_profile_id` against `event`.
    pub fn evaluate(
        &mut self,
        event: &CoreEvent,
        active_profile_id: &str,
        now: DateTime<Utc>,
    ) -> Vec<DispatchedRuleAction> {
        let event_name = event.variant_name();
        let viewer = extract_viewer(event);
        let mut dispatched = Vec::new();

        for idx in 0..self.rules.len() {
            let rule = &self.rules[idx];
            if !rule.enabled {
                continue;
            }
            if !rule.profile_scope.is_empty()
                && !rule
                    .profile_scope
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(active_profile_id))
            {
                continue;
            }
            if !rule.trigger.event.eq_ignore_ascii_case(event_name) {
                continue;
            }
            if let (CoreEvent::Gift(gift), Some(req_repeat_end)) = (event, rule.trigger.repeat_end)
                && gift.repeat_end != req_repeat_end
            {
                continue;
            }
            if !rule
                .conditions
                .iter()
                .all(|cond| evaluate_condition(cond, event, viewer))
            {
                continue;
            }

            let rule_id = rule.id.clone();
            let global_cd = rule.cooldown.global_sec;
            let per_viewer_cd = rule.cooldown.per_viewer_sec;

            // Check global cooldown
            if global_cd > 0
                && let Some(&last) = self.global_last_fired.get(&rule_id)
                && (now - last).num_seconds() < global_cd as i64
            {
                self.push_execution(RuleExecutionRecord {
                    timestamp_utc: now,
                    rule_id,
                    trigger_event: event_name.to_owned(),
                    status: RuleExecutionStatus::CooldownSkipped,
                    detail: format!("Skipped by global cooldown ({global_cd}s)"),
                });
                continue;
            }

            // Check per-viewer cooldown (strictly by immutable ViewerId)
            if per_viewer_cd > 0
                && let Some(v) = viewer
            {
                let key = (rule_id.clone(), v.user_id.as_str().to_owned());
                if let Some(&last) = self.per_viewer_last_fired.get(&key)
                    && (now - last).num_seconds() < per_viewer_cd as i64
                {
                    self.push_execution(RuleExecutionRecord {
                        timestamp_utc: now,
                        rule_id,
                        trigger_event: event_name.to_owned(),
                        status: RuleExecutionStatus::CooldownSkipped,
                        detail: format!(
                            "Skipped by per-viewer cooldown ({per_viewer_cd}s) for {}",
                            v.username
                        ),
                    });
                    continue;
                }
            }

            // Record cooldown timestamps
            self.global_last_fired.insert(rule_id.clone(), now);
            if let Some(v) = viewer {
                self.per_viewer_last_fired
                    .insert((rule_id.clone(), v.user_id.as_str().to_owned()), now);
            }

            let actions: Vec<RuleAction> = self.rules[idx]
                .actions
                .iter()
                .map(|a| render_action_templates(a, event, viewer))
                .collect();
            let action_count = actions.len();

            for action in actions {
                dispatched.push(DispatchedRuleAction {
                    rule_id: rule_id.clone(),
                    action,
                });
            }

            self.push_execution(RuleExecutionRecord {
                timestamp_utc: now,
                rule_id,
                trigger_event: event_name.to_owned(),
                status: RuleExecutionStatus::Executed,
                detail: format!("Dispatched {action_count} action(s)"),
            });
        }

        dispatched
    }

    /// Manually tests a single rule by ID using a synthetic sample context, bypassing cooldowns.
    pub fn test_rule(&mut self, rule_id: &str, now: DateTime<Utc>) -> Vec<DispatchedRuleAction> {
        let Some(rule) = self.rules.iter().find(|r| r.id == rule_id).cloned() else {
            return Vec::new();
        };

        let sample_viewer = ViewerSnapshot {
            user_id: "test_viewer_01".into(),
            sec_uid: None,
            username: "@test_viewer".to_owned(),
            display_name: "Test Viewer".to_owned(),
            is_tiktok_mod: false,
            is_local_mod_whitelisted: false,
            total_coins_gifted: 250,
            message_count: 15,
            tags: vec!["VIP".to_owned()],
        };
        let sample_event = CoreEvent::Gift(Box::new(ttl_protocol::GiftEvent {
            gift_id: "5655".to_owned(),
            gift_name: "Rose".to_owned(),
            viewer: sample_viewer.clone(),
            diamond_cost: 50,
            repeat_count: 1,
            repeat_end: true,
            combo_group_id: "test-combo".to_owned(),
        }));

        let dispatched: Vec<DispatchedRuleAction> = rule
            .actions
            .iter()
            .map(|a| DispatchedRuleAction {
                rule_id: rule.id.clone(),
                action: render_action_templates(a, &sample_event, Some(&sample_viewer)),
            })
            .collect();

        self.push_execution(RuleExecutionRecord {
            timestamp_utc: now,
            rule_id: rule.id,
            trigger_event: rule.trigger.event,
            status: RuleExecutionStatus::TestExecuted,
            detail: format!("Manual test dispatched {} action(s)", dispatched.len()),
        });

        dispatched
    }

    fn push_execution(&mut self, rec: RuleExecutionRecord) {
        self.executions.push_front(rec);
        while self.executions.len() > MAX_EXECUTION_HISTORY {
            self.executions.pop_back();
        }
    }
}

/// Schedules an automatic visibility revert for `obs_toggle_source` after `delay`.
/// Cancels cleanly if `cancel` is triggered before the timer elapses.
pub fn schedule_obs_source_auto_revert(
    delay: Duration,
    obs_cmd_tx: mpsc::Sender<ObsCommand>,
    scene_name: String,
    source_name: String,
    applied_visible: bool,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::select! {
            () = cancel.cancelled() => {}
            () = tokio::time::sleep(delay) => {
                let _ = obs_cmd_tx
                    .send(ObsCommand::SetSceneItemEnabled {
                        scene_name,
                        source_name,
                        enabled: !applied_visible,
                    })
                    .await;
            }
        }
    })
}

fn extract_viewer(event: &CoreEvent) -> Option<&ViewerSnapshot> {
    match event {
        CoreEvent::Chat(e) => Some(&e.viewer),
        CoreEvent::Gift(e) => Some(&e.viewer),
        CoreEvent::Follow(e) => Some(&e.viewer),
        CoreEvent::LikeBatch(e) => Some(&e.viewer),
        CoreEvent::Join(e) => Some(&e.viewer),
        CoreEvent::Share(e) => Some(&e.viewer),
        _ => None,
    }
}

enum FieldValue<'a> {
    Number(f64),
    Bool(bool),
    Text(&'a str),
    StringList(&'a [String]),
}

fn resolve_field<'a>(
    field: &str,
    event: &'a CoreEvent,
    viewer: Option<&'a ViewerSnapshot>,
) -> Option<FieldValue<'a>> {
    match field {
        "viewer.user_id" => viewer.map(|v| FieldValue::Text(v.user_id.as_str())),
        "viewer.username" => viewer.map(|v| FieldValue::Text(&v.username)),
        "viewer.display_name" => viewer.map(|v| FieldValue::Text(&v.display_name)),
        "viewer.total_coins_gifted" => viewer.map(|v| FieldValue::Number(v.total_coins_gifted as f64)),
        "viewer.message_count" => viewer.map(|v| FieldValue::Number(v.message_count as f64)),
        "viewer.tags" => viewer.map(|v| FieldValue::StringList(&v.tags)),
        "viewer.is_tiktok_mod" => viewer.map(|v| FieldValue::Bool(v.is_tiktok_mod)),
        "viewer.is_local_mod_whitelisted" => {
            viewer.map(|v| FieldValue::Bool(v.is_local_mod_whitelisted))
        }
        "gift.gift_id" => match event {
            CoreEvent::Gift(g) => Some(FieldValue::Text(&g.gift_id)),
            _ => None,
        },
        "gift.name" | "gift.gift_name" => match event {
            CoreEvent::Gift(g) => Some(FieldValue::Text(&g.gift_name)),
            _ => None,
        },
        "gift.diamond_cost" => match event {
            CoreEvent::Gift(g) => Some(FieldValue::Number(g.diamond_cost as f64)),
            _ => None,
        },
        "gift.repeat_count" => match event {
            CoreEvent::Gift(g) => Some(FieldValue::Number(f64::from(g.repeat_count))),
            _ => None,
        },
        "gift.total_coins" => match event {
            CoreEvent::Gift(g) => Some(FieldValue::Number(
                g.diamond_cost.saturating_mul(u64::from(g.repeat_count)) as f64,
            )),
            _ => None,
        },
        "gift.repeat_end" => match event {
            CoreEvent::Gift(g) => Some(FieldValue::Bool(g.repeat_end)),
            _ => None,
        },
        "chat.text" => match event {
            CoreEvent::Chat(c) => Some(FieldValue::Text(&c.text)),
            _ => None,
        },
        "chat.badges" => match event {
            CoreEvent::Chat(c) => Some(FieldValue::StringList(&c.badges)),
            _ => None,
        },
        "like.like_count" => match event {
            CoreEvent::LikeBatch(l) => Some(FieldValue::Number(f64::from(l.like_count))),
            _ => None,
        },
        "like.total_room_likes" => match event {
            CoreEvent::LikeBatch(l) => Some(FieldValue::Number(l.total_room_likes as f64)),
            _ => None,
        },
        "viewer_count.concurrent_viewers" => match event {
            CoreEvent::ViewerCount(vc) => Some(FieldValue::Number(vc.concurrent_viewers as f64)),
            _ => None,
        },
        _ => None,
    }
}

fn evaluate_condition(
    cond: &RuleCondition,
    event: &CoreEvent,
    viewer: Option<&ViewerSnapshot>,
) -> bool {
    let Some(actual) = resolve_field(&cond.field, event, viewer) else {
        return false;
    };

    match actual {
        FieldValue::Number(lhs) => {
            let Some(rhs) = cond.value.as_f64() else {
                return false;
            };
            match cond.op {
                ConditionOp::Eq => (lhs - rhs).abs() < f64::EPSILON,
                ConditionOp::Ne => (lhs - rhs).abs() >= f64::EPSILON,
                ConditionOp::Gt => lhs > rhs,
                ConditionOp::Gte => lhs >= rhs,
                ConditionOp::Lt => lhs < rhs,
                ConditionOp::Lte => lhs <= rhs,
                ConditionOp::Contains | ConditionOp::NotContains => false,
            }
        }
        FieldValue::Bool(lhs) => {
            let Some(rhs) = cond.value.as_bool() else {
                return false;
            };
            match cond.op {
                ConditionOp::Eq => lhs == rhs,
                ConditionOp::Ne => lhs != rhs,
                _ => false,
            }
        }
        FieldValue::Text(lhs) => {
            let Some(rhs) = cond.value.as_str() else {
                return false;
            };
            let lhs_l = lhs.to_lowercase();
            let rhs_l = rhs.to_lowercase();
            match cond.op {
                ConditionOp::Eq => lhs_l == rhs_l,
                ConditionOp::Ne => lhs_l != rhs_l,
                ConditionOp::Contains => lhs_l.contains(&rhs_l),
                ConditionOp::NotContains => !lhs_l.contains(&rhs_l),
                _ => false,
            }
        }
        FieldValue::StringList(list) => {
            let Some(rhs) = cond.value.as_str() else {
                return false;
            };
            let has = list.iter().any(|item| item.eq_ignore_ascii_case(rhs));
            match cond.op {
                ConditionOp::Contains | ConditionOp::Eq => has,
                ConditionOp::NotContains | ConditionOp::Ne => !has,
                _ => false,
            }
        }
    }
}

fn render_action_templates(
    action: &RuleAction,
    event: &CoreEvent,
    viewer: Option<&ViewerSnapshot>,
) -> RuleAction {
    match action {
        RuleAction::TtsSpeak {
            alias,
            voice,
            template,
            priority,
        } => {
            let mut rendered = template.clone();
            if let Some(v) = viewer {
                rendered = rendered
                    .replace("{viewer.display_name}", &v.display_name)
                    .replace("{viewer.username}", &v.username)
                    .replace("{viewer.total_coins_gifted}", &v.total_coins_gifted.to_string());
            }
            match event {
                CoreEvent::Gift(g) => {
                    rendered = rendered
                        .replace("{gift.name}", &g.gift_name)
                        .replace("{gift.diamond_cost}", &g.diamond_cost.to_string())
                        .replace("{gift.repeat_count}", &g.repeat_count.to_string());
                }
                CoreEvent::Chat(c) => {
                    rendered = rendered.replace("{chat.text}", &c.text);
                }
                _ => {}
            }
            RuleAction::TtsSpeak {
                alias: alias.clone(),
                voice: voice.clone(),
                template: rendered,
                priority: *priority,
            }
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration as ChronoDuration;
    use serde_json::json;
    use ttl_protocol::{GiftEvent, RuleCooldown, RuleTrigger, TtsPriority};

    use super::*;

    fn sample_gift_event(user_id: &str, diamond_cost: u64, tags: Vec<&str>, repeat_end: bool) -> CoreEvent {
        CoreEvent::Gift(Box::new(GiftEvent {
            gift_id: "g1".to_owned(),
            gift_name: "Galaxy".to_owned(),
            viewer: ViewerSnapshot {
                user_id: user_id.into(),
                sec_uid: None,
                username: format!("@{user_id}"),
                display_name: format!("User {user_id}"),
                is_tiktok_mod: false,
                is_local_mod_whitelisted: false,
                total_coins_gifted: 500,
                message_count: 10,
                tags: tags.into_iter().map(ToOwned::to_owned).collect(),
            },
            diamond_cost,
            repeat_count: 1,
            repeat_end,
            combo_group_id: "c1".to_owned(),
        }))
    }

    fn gift_vr_rule() -> AutomationRule {
        AutomationRule {
            id: "gift_vr_celebration".to_owned(),
            enabled: true,
            profile_scope: vec!["vrchat_creator".to_owned()],
            trigger: RuleTrigger {
                event: "Gift".to_owned(),
                repeat_end: Some(true),
            },
            conditions: vec![
                RuleCondition {
                    field: "gift.diamond_cost".to_owned(),
                    op: ConditionOp::Gte,
                    value: json!(50),
                },
                RuleCondition {
                    field: "viewer.tags".to_owned(),
                    op: ConditionOp::NotContains,
                    value: json!("Troll"),
                },
            ],
            cooldown: RuleCooldown {
                global_sec: 5,
                per_viewer_sec: 30,
            },
            actions: vec![
                RuleAction::TtsSpeak {
                    alias: "vr_headset".to_owned(),
                    voice: "es_MX-claude".to_owned(),
                    template: "{viewer.display_name} sent {gift.name}".to_owned(),
                    priority: TtsPriority::High,
                },
                RuleAction::ObsToggleSource {
                    scene: "VR_Main".to_owned(),
                    source: "GiftConfetti".to_owned(),
                    visible: true,
                    auto_revert_sec: Some(4),
                },
            ],
        }
    }

    #[test]
    fn evaluates_conditions_profile_scope_and_cooldowns() {
        let mut engine = RuleEngine::new(vec![gift_vr_rule()]);
        let t0 = Utc::now();

        // Wrong profile -> filtered out
        let ev = sample_gift_event("u1", 100, vec!["VIP"], true);
        assert!(engine.evaluate(&ev, "desktop_moderation", t0).is_empty());

        // Troll tag -> condition fails
        let troll_ev = sample_gift_event("u2", 100, vec!["Troll"], true);
        assert!(engine.evaluate(&troll_ev, "vrchat_creator", t0).is_empty());

        // Below diamond threshold -> condition fails
        let small_ev = sample_gift_event("u1", 10, vec!["VIP"], true);
        assert!(engine.evaluate(&small_ev, "vrchat_creator", t0).is_empty());

        // Unsettled streak (repeat_end = false) -> trigger fails
        let mid_ev = sample_gift_event("u1", 100, vec!["VIP"], false);
        assert!(engine.evaluate(&mid_ev, "vrchat_creator", t0).is_empty());

        // Valid match -> fires and renders template
        let actions = engine.evaluate(&ev, "vrchat_creator", t0);
        assert_eq!(actions.len(), 2);
        match &actions[0].action {
            RuleAction::TtsSpeak { template, .. } => assert_eq!(template, "User u1 sent Galaxy"),
            other => panic!("expected TtsSpeak, got {other:?}"),
        }

        // Global cooldown (5s) blocks another viewer at t0 + 2s
        let ev_u3 = sample_gift_event("u3", 100, vec![], true);
        assert!(
            engine
                .evaluate(&ev_u3, "vrchat_creator", t0 + ChronoDuration::seconds(2))
                .is_empty()
        );

        // After 6s, u3 passes global cooldown, but u1 is still blocked by per_viewer_sec (30s)
        assert_eq!(
            engine
                .evaluate(&ev_u3, "vrchat_creator", t0 + ChronoDuration::seconds(6))
                .len(),
            2
        );
        assert!(
            engine
                .evaluate(&ev, "vrchat_creator", t0 + ChronoDuration::seconds(15))
                .is_empty()
        );

        // After 31s, u1 can fire again
        assert_eq!(
            engine
                .evaluate(&ev, "vrchat_creator", t0 + ChronoDuration::seconds(31))
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn auto_revert_sec_dispatches_inverted_visibility_command() {
        let (tx, mut rx) = mpsc::channel(4);
        let cancel = CancellationToken::new();

        let handle = schedule_obs_source_auto_revert(
            Duration::from_millis(30),
            tx,
            "VR_Main".to_owned(),
            "GiftConfetti".to_owned(),
            true,
            cancel,
        );

        let cmd = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            cmd,
            ObsCommand::SetSceneItemEnabled {
                scene_name: "VR_Main".to_owned(),
                source_name: "GiftConfetti".to_owned(),
                enabled: false,
            }
        );
        handle.await.unwrap();
    }
}
