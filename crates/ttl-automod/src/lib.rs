//! Headless local AutoMod, immutable-ID mod command parser, and custom command
//! engine (`ttl-automod`).
//!
//! Depends strictly on `ttl-protocol`, `regex`, and `chrono` — zero network,
//! database, or UI dependencies.

pub mod custom_cmd;
pub mod mod_cmd;
pub mod spam;

use chrono::{DateTime, Utc};
use ttl_protocol::{
    AutoModConfig, AutoModDisposition, ChatEvent, CustomCommandConfig, ViewerSnapshot,
};

pub use custom_cmd::{CommandReply, CustomCommandEngine};
pub use mod_cmd::{
    DEFAULT_MUTE_MINUTES, MAX_MUTE_MINUTES, MIN_MUTE_MINUTES, ModCommandOutcome, ParsedModCommand,
    RecentViewerCache, TargetLookup, parse_mod_command,
};
pub use spam::{SpamDecision, SpamFilterEngine, SpamRuleKind};

/// Combined output of Stages 3, 4, and 5 for a single incoming [`ChatEvent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatPipelineDecision {
    /// Disposition to attach to `ChatEvent::automod_disposition`.
    pub disposition: AutoModDisposition,
    /// Stage 3 anti-spam result.
    pub spam: SpamDecision,
    /// Stage 4 mod reply command result (skipped if blocked in Stage 3).
    pub mod_command: ModCommandOutcome,
    /// Stage 5 custom command reply (skipped if blocked in Stage 3 or consumed in Stage 4).
    pub custom_reply: Option<CommandReply>,
}

/// Unified stateful engine executing Stages 3, 4, and 5 of the Core chat pipeline.
#[derive(Debug)]
pub struct AutoModEngine {
    spam: SpamFilterEngine,
    custom_commands: CustomCommandEngine,
    recent_viewers: RecentViewerCache,
}

impl AutoModEngine {
    /// Constructs a new [`AutoModEngine`] from portable configuration.
    #[must_use]
    pub fn new(config: AutoModConfig, commands: Vec<CustomCommandConfig>) -> Self {
        Self {
            spam: SpamFilterEngine::new(config),
            custom_commands: CustomCommandEngine::new(commands),
            recent_viewers: RecentViewerCache::default(),
        }
    }

    /// Records any observed viewer into the active session's recent viewer cache
    /// (used for unambiguous `@username` resolution in Stage 4).
    pub fn observe_viewer(&mut self, viewer: &ViewerSnapshot) {
        self.recent_viewers.record(viewer);
    }

    /// Replaces the active [`AutoModConfig`].
    pub fn update_config(&mut self, config: AutoModConfig) {
        self.spam.update_config(config);
    }

    /// Replaces the active custom commands list.
    pub fn update_custom_commands(&mut self, commands: Vec<CustomCommandConfig>) {
        self.custom_commands.update_commands(commands);
    }

    /// Returns the active [`AutoModConfig`].
    #[must_use]
    pub fn config(&self) -> &AutoModConfig {
        self.spam.config()
    }

    /// Evaluates Stages 3 -> 4 -> 5 deterministically on an enriched [`ChatEvent`].
    pub fn evaluate_chat(
        &mut self,
        chat: &ChatEvent,
        now: DateTime<Utc>,
        session_started_at: DateTime<Utc>,
    ) -> ChatPipelineDecision {
        self.recent_viewers.record(&chat.viewer);

        // Stage 3: Anti-spam filter
        let spam = self.spam.evaluate(chat, now);
        let disposition = spam.disposition();

        // If blocked in Enforce mode, skip Stages 4 and 5 (SRS Section 4.5 diagram).
        if matches!(spam, SpamDecision::Block { .. }) {
            return ChatPipelineDecision {
                disposition,
                spam,
                mod_command: ModCommandOutcome::NotACommand,
                custom_reply: None,
            };
        }

        // Stage 4: Mod reply command parser
        let mod_command = parse_mod_command(chat, &self.recent_viewers);
        if !matches!(mod_command, ModCommandOutcome::NotACommand) {
            return ChatPipelineDecision {
                disposition,
                spam,
                mod_command,
                custom_reply: None,
            };
        }

        // Stage 5: Basic custom command engine
        let custom_reply = self
            .custom_commands
            .evaluate(chat, now, session_started_at);

        ChatPipelineDecision {
            disposition,
            spam,
            mod_command,
            custom_reply,
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use ttl_protocol::{AutoModMode, ModerationActionKind, ModerationActorType, ViewerId};

    use super::*;

    fn sample_viewer(id: &str, username: &str, tt_mod: bool, local_mod: bool) -> ViewerSnapshot {
        ViewerSnapshot {
            user_id: ViewerId::new(id),
            sec_uid: None,
            username: username.to_owned(),
            display_name: username.to_owned(),
            is_tiktok_mod: tt_mod,
            is_local_mod_whitelisted: local_mod,
            total_coins_gifted: 0,
            message_count: 1,
            tags: Vec::new(),
        }
    }

    fn sample_chat(viewer: ViewerSnapshot, text: &str) -> ChatEvent {
        ChatEvent {
            message_id: "msg_1".to_owned(),
            viewer,
            text: text.to_owned(),
            reply_to_user_id: None,
            reply_to_message_id: None,
            mentioned_user_ids: Vec::new(),
            badges: Vec::new(),
            crm_tags: Vec::new(),
            automod_disposition: AutoModDisposition::Passed,
        }
    }

    #[test]
    fn spam_filters_respect_dry_run_enforce_and_mod_bypass() {
        let mut cfg = AutoModConfig {
            mode: AutoModMode::DryRun,
            word_blacklist: vec!["scamcoin".to_owned()],
            regex_blacklist: vec![r"(?i)free\s+nitro".to_owned()],
            block_links: true,
            max_caps_ratio: 0.75,
            max_caps_min_len: 10,
            max_emoji_count: 3,
            ..AutoModConfig::default()
        };
        let mut engine = AutoModEngine::new(cfg.clone(), Vec::new());
        let now = Utc::now();

        let regular = sample_viewer("100", "viewer1", false, false);
        let mod_user = sample_viewer("200", "localmod", false, true);

        // DryRun flags without blocking.
        let dry = engine.evaluate_chat(&sample_chat(regular.clone(), "buy scamcoin now"), now, now);
        assert_eq!(dry.disposition, AutoModDisposition::DryRun);
        assert!(matches!(
            dry.spam,
            SpamDecision::DryRun {
                rule: SpamRuleKind::WordBlacklist,
                ..
            }
        ));

        // Switch to Enforce mode: regex, links, caps, and emoji all block.
        cfg.mode = AutoModMode::Enforce;
        engine.update_config(cfg);

        let re_res = engine.evaluate_chat(&sample_chat(regular.clone(), "claim FREE   NITRO"), now, now);
        assert_eq!(re_res.disposition, AutoModDisposition::Blocked);
        assert!(matches!(
            re_res.spam,
            SpamDecision::Block {
                rule: SpamRuleKind::RegexBlacklist,
                ..
            }
        ));

        let link_res =
            engine.evaluate_chat(&sample_chat(regular, "visit https://evil.example.com"), now, now);
        assert!(matches!(
            link_res.spam,
            SpamDecision::Block {
                rule: SpamRuleKind::LinkFilter,
                ..
            }
        ));

        // Whitelisted mod bypasses all spam filters even in Enforce mode.
        let mod_res = engine.evaluate_chat(
            &sample_chat(mod_user, "BUY SCAMCOIN https://evil.example.com"),
            now,
            now,
        );
        assert_eq!(mod_res.disposition, AutoModDisposition::Passed);
        assert_eq!(mod_res.spam, SpamDecision::BypassedMod);
    }

    #[test]
    fn mod_commands_authorize_by_immutable_id_clamp_minutes_and_reject_ambiguous_targets() {
        let mut engine = AutoModEngine::new(AutoModConfig::default(), Vec::new());
        let now = Utc::now();

        let target_a = sample_viewer("501", "troll_user", false, false);
        let target_b = sample_viewer("502", "dup_handle", false, false);
        let target_c = sample_viewer("503", "dup_handle", false, false);
        let non_mod = sample_viewer("600", "Moderator", false, false); // Spoofed display_name!
        let local_mod = sample_viewer("700", "trusted_mod", false, true);

        engine.observe_viewer(&target_a);
        engine.observe_viewer(&target_b);
        engine.observe_viewer(&target_c);

        // 1. Non-mod with spoofed display name "Moderator" is strictly REJECTED.
        let mut spoofed = sample_chat(non_mod, "!mute 10");
        spoofed.reply_to_user_id = Some(ViewerId::new("501"));
        let res_spoof = engine.evaluate_chat(&spoofed, now, now);
        assert!(matches!(res_spoof.mod_command, ModCommandOutcome::Rejected { .. }));

        // 2. Local whitelisted mod replying with !mute 99999 clamps to 1440m (86400s).
        let mut valid_reply = sample_chat(local_mod.clone(), "!mute 99999");
        valid_reply.reply_to_user_id = Some(ViewerId::new("501"));
        let res_valid = engine.evaluate_chat(&valid_reply, now, now);
        match res_valid.mod_command {
            ModCommandOutcome::Execute(cmd) => {
                assert_eq!(cmd.actor_user_id, ViewerId::new("700"));
                assert_eq!(cmd.actor_type, ModerationActorType::LocalWhitelist);
                assert_eq!(cmd.target_user_id, ViewerId::new("501"));
                assert_eq!(cmd.action, ModerationActionKind::Mute);
                assert_eq!(cmd.duration_sec, Some(1440 * 60));
            }
            other => panic!("expected Execute, got {other:?}"),
        }

        // 3. Ambiguous @dup_handle (maps to 502 and 503) is REJECTED.
        let ambig = sample_chat(local_mod.clone(), "@dup_handle !ban");
        let res_ambig = engine.evaluate_chat(&ambig, now, now);
        assert!(matches!(res_ambig.mod_command, ModCommandOutcome::Rejected { .. }));

        // 4. Unambiguous @troll_user resolves strictly to user_id=501.
        let unique = sample_chat(local_mod, "@troll_user !unmute");
        let res_unique = engine.evaluate_chat(&unique, now, now);
        match res_unique.mod_command {
            ModCommandOutcome::Execute(cmd) => {
                assert_eq!(cmd.target_user_id, ViewerId::new("501"));
                assert_eq!(cmd.action, ModerationActionKind::Unmute);
            }
            other => panic!("expected Execute, got {other:?}"),
        }
    }

    #[test]
    fn custom_commands_support_builtins_and_enforce_global_and_user_cooldowns() {
        let cmds = vec![CustomCommandConfig {
            trigger: "!discord".to_owned(),
            response: "Join our Discord!".to_owned(),
            global_cooldown_sec: 10,
            user_cooldown_sec: 30,
            enabled: true,
        }];
        let mut engine = AutoModEngine::new(AutoModConfig::default(), cmds);
        let start = Utc::now() - Duration::minutes(42);
        let t0 = Utc::now();

        let u1 = sample_viewer("1", "alice", false, false);
        let u2 = sample_viewer("2", "bob", false, false);

        // !uptime built-in works
        let up = engine.evaluate_chat(&sample_chat(u1.clone(), "!uptime"), t0, start);
        assert!(up.custom_reply.unwrap().reply_text.contains("42m"));

        // !commands lists built-ins + custom
        let list = engine.evaluate_chat(&sample_chat(u1.clone(), "!commands"), t0, start);
        let list_text = list.custom_reply.unwrap().reply_text;
        assert!(list_text.contains("!discord"));
        assert!(list_text.contains("!uptime"));

        // !discord fires for u1 at t0
        let r1 = engine.evaluate_chat(&sample_chat(u1.clone(), "!discord"), t0, start);
        assert_eq!(r1.custom_reply.unwrap().reply_text, "Join our Discord!");

        // Blocked by global cooldown (10s) for u2 at t0 + 5s
        let r2 = engine.evaluate_chat(
            &sample_chat(u2.clone(), "!discord"),
            t0 + Duration::seconds(5),
            start,
        );
        assert!(r2.custom_reply.is_none());

        // Allowed for u2 after global cooldown (t0 + 11s)
        let r3 = engine.evaluate_chat(
            &sample_chat(u2, "!discord"),
            t0 + Duration::seconds(11),
            start,
        );
        assert!(r3.custom_reply.is_some());

        // Still blocked for u1 by user cooldown (30s) at t0 + 25s
        let r4 = engine.evaluate_chat(
            &sample_chat(u1.clone(), "!discord"),
            t0 + Duration::seconds(25),
            start,
        );
        assert!(r4.custom_reply.is_none());

        // Allowed for u1 after user cooldown (t0 + 35s)
        let r5 = engine.evaluate_chat(
            &sample_chat(u1, "!discord"),
            t0 + Duration::seconds(35),
            start,
        );
        assert!(r5.custom_reply.is_some());
    }
}
