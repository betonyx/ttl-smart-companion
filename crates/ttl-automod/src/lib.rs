//! Headless local AutoMod, whitelisted mod command parser, and custom command
//! engine (`ttl-automod`).
//!
//! Depends strictly on `ttl-protocol`, `regex`, and `chrono` — zero network,
//! database, or UI dependencies.

pub mod custom_cmd;
pub mod mod_cmd;
pub mod spam;

use chrono::{DateTime, Utc};
use ttl_protocol::{
    AutoModConfig, AutoModDisposition, ChatEvent, CustomCommandConfig, ModerationConfig, ViewerId,
    ViewerSnapshot,
};

pub use custom_cmd::{CommandReply, CustomCommandEngine};
pub use mod_cmd::{
    ModCommandContext, ModCommandOutcome, ParsedModCommand, RecentViewerCache, TargetLookup,
    normalize_handle, parse_mod_command,
};
pub use spam::{SpamDecision, SpamFilterEngine, SpamRuleKind};

/// Combined output of Stages 3, 4, and 5 for a single incoming [`ChatEvent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatPipelineDecision {
    /// Disposition to attach to `ChatEvent::automod_disposition`.
    pub disposition: AutoModDisposition,
    /// Stage 3 anti-spam result.
    pub spam: SpamDecision,
    /// Stage 4 mod command result (skipped if blocked in Stage 3).
    pub mod_command: ModCommandOutcome,
    /// Stage 5 custom command reply (skipped if blocked in Stage 3 or consumed in Stage 4).
    pub custom_reply: Option<CommandReply>,
}

/// Unified stateful engine executing Stages 3, 4, and 5 of the Core chat pipeline.
#[derive(Debug)]
pub struct AutoModEngine {
    spam: SpamFilterEngine,
    moderation: ModerationConfig,
    broadcaster_handle: String,
    custom_commands: CustomCommandEngine,
    recent_viewers: RecentViewerCache,
}

impl AutoModEngine {
    /// Constructs a new [`AutoModEngine`] from portable configuration.
    #[must_use]
    pub fn new(config: AutoModConfig, commands: Vec<CustomCommandConfig>) -> Self {
        Self::with_moderation(config, ModerationConfig::default(), String::new(), commands)
    }

    /// Constructs a new [`AutoModEngine`] with explicit moderation whitelist and broadcaster handle.
    #[must_use]
    pub fn with_moderation(
        config: AutoModConfig,
        moderation: ModerationConfig,
        broadcaster_handle: String,
        commands: Vec<CustomCommandConfig>,
    ) -> Self {
        Self {
            spam: SpamFilterEngine::new(config),
            moderation,
            broadcaster_handle,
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

    /// Replaces the active [`ModerationConfig`] (mod whitelist, TikTok mod flag, announcements).
    pub fn update_moderation_config(&mut self, moderation: ModerationConfig) {
        self.moderation = moderation;
    }

    /// Updates the connected broadcaster `@handle` for command authorization & self-protection.
    pub fn set_broadcaster_handle(&mut self, handle: impl Into<String>) {
        self.broadcaster_handle = handle.into();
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

    /// Returns the active [`ModerationConfig`].
    #[must_use]
    pub fn moderation_config(&self) -> &ModerationConfig {
        &self.moderation
    }

    /// Resolves a viewer's latest observed display nickname from the session cache.
    #[must_use]
    pub fn nickname_for_target(&self, user_id: &ViewerId, raw_handle: &str) -> Option<&str> {
        self.recent_viewers.nickname_for_target(user_id, raw_handle)
    }

    /// Parses a moderation command typed directly by the broadcaster inside `ttl-app`'s
    /// chat input box (immediate execution without waiting for `PythonBridge` echo).
    #[must_use]
    pub fn parse_local_broadcaster_command(
        &self,
        broadcaster_handle: &str,
        text: &str,
    ) -> ModCommandOutcome {
        let effective_handle = {
            let clean_arg = normalize_handle(broadcaster_handle);
            if !clean_arg.is_empty() {
                clean_arg
            } else {
                let clean_cfg = normalize_handle(&self.broadcaster_handle);
                if !clean_cfg.is_empty() {
                    clean_cfg
                } else {
                    "streamer".to_owned()
                }
            }
        };

        let synthetic_chat = ChatEvent {
            message_id: format!("local_cmd:{}", Utc::now().timestamp_millis()),
            viewer: ViewerSnapshot {
                user_id: ViewerId::new("streamer:local"),
                sec_uid: None,
                username: effective_handle.clone(),
                display_name: effective_handle.clone(),
                is_tiktok_mod: true,
                is_local_mod_whitelisted: true,
                total_coins_gifted: 0,
                message_count: 0,
                tags: Vec::new(),
            },
            text: text.to_owned(),
            reply_to_user_id: None,
            reply_to_message_id: None,
            mentioned_user_ids: Vec::new(),
            badges: Vec::new(),
            crm_tags: Vec::new(),
            automod_disposition: AutoModDisposition::Passed,
        };

        let mod_ctx = ModCommandContext {
            broadcaster_handle: &effective_handle,
            moderation: &self.moderation,
        };
        parse_mod_command(&synthetic_chat, &self.recent_viewers, mod_ctx)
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

        // Stage 4: Mod command parser
        let mod_ctx = ModCommandContext {
            broadcaster_handle: &self.broadcaster_handle,
            moderation: &self.moderation,
        };
        let mod_command = parse_mod_command(chat, &self.recent_viewers, mod_ctx);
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
    use ttl_protocol::{
        AutoModMode, ModerationActionKind, ModerationActorType, TikTokMuteDuration, ViewerId,
    };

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

        let dry = engine.evaluate_chat(&sample_chat(regular.clone(), "buy scamcoin now"), now, now);
        assert_eq!(dry.disposition, AutoModDisposition::DryRun);
        assert!(matches!(
            dry.spam,
            SpamDecision::DryRun {
                rule: SpamRuleKind::WordBlacklist,
                ..
            }
        ));

        cfg.mode = AutoModMode::Enforce;
        engine.update_config(cfg);

        let re_res =
            engine.evaluate_chat(&sample_chat(regular.clone(), "claim FREE   NITRO"), now, now);
        assert_eq!(re_res.disposition, AutoModDisposition::Blocked);
        assert!(matches!(
            re_res.spam,
            SpamDecision::Block {
                rule: SpamRuleKind::RegexBlacklist,
                ..
            }
        ));

        let link_res = engine.evaluate_chat(
            &sample_chat(regular, "visit https://evil.example.com"),
            now,
            now,
        );
        assert!(matches!(
            link_res.spam,
            SpamDecision::Block {
                rule: SpamRuleKind::LinkFilter,
                ..
            }
        ));

        let mod_res = engine.evaluate_chat(
            &sample_chat(mod_user, "BUY SCAMCOIN https://evil.example.com"),
            now,
            now,
        );
        assert_eq!(mod_res.disposition, AutoModDisposition::Passed);
        assert_eq!(mod_res.spam, SpamDecision::BypassedMod);
    }

    #[test]
    fn mod_commands_support_both_argument_orders_durations_and_whitelist_protection() {
        let mod_cfg = ModerationConfig {
            mod_whitelist: vec!["@trusted_mod".to_owned(), "helper_mod".to_owned()],
            allow_tiktok_mods: true,
            announce_actions_in_chat: true,
        };
        let mut engine = AutoModEngine::with_moderation(
            AutoModConfig::default(),
            mod_cfg,
            "@my_channel".to_owned(),
            Vec::new(),
        );
        let now = Utc::now();

        let troll = sample_viewer("501", "troll_user", false, false);
        let non_mod = sample_viewer("600", "random_viewer", false, false);
        let whitelisted_mod = sample_viewer("700", "trusted_mod", false, false);
        let broadcaster = sample_viewer("800", "my_channel", false, false);

        engine.observe_viewer(&troll);

        // 1. Unauthorized non-mod is strictly rejected.
        let unauth = engine.evaluate_chat(&sample_chat(non_mod, "!m @troll_user 1m spam"), now, now);
        assert!(matches!(unauth.mod_command, ModCommandOutcome::Rejected { .. }));

        // 2. Order A: `@target !m 30s <reason>` (legacy duration token accepted, normalized to EntireLive)
        let order_a = engine.evaluate_chat(
            &sample_chat(whitelisted_mod.clone(), "@troll_user !m 30s spam enlaces"),
            now,
            now,
        );
        match order_a.mod_command {
            ModCommandOutcome::Execute(cmd) => {
                assert_eq!(cmd.actor_type, ModerationActorType::LocalWhitelist);
                assert_eq!(cmd.target_user_id, ViewerId::new("501"));
                assert_eq!(cmd.target_username, "troll_user");
                assert_eq!(cmd.action, ModerationActionKind::Mute);
                assert_eq!(cmd.duration_sec, Some(0));
                assert_eq!(cmd.mute_duration, Some(TikTokMuteDuration::EntireLive));
                assert_eq!(cmd.reason, "spam enlaces");
            }
            other => panic!("expected Execute, got {other:?}"),
        }

        // 3. Order B: `!m @target live <reason>`
        let order_b = engine.evaluate_chat(
            &sample_chat(whitelisted_mod.clone(), "!m @troll_user live toxicidad"),
            now,
            now,
        );
        match order_b.mod_command {
            ModCommandOutcome::Execute(cmd) => {
                assert_eq!(cmd.action, ModerationActionKind::Mute);
                assert_eq!(cmd.duration_sec, Some(0));
                assert_eq!(cmd.mute_duration, Some(TikTokMuteDuration::EntireLive));
                assert_eq!(cmd.reason, "toxicidad");
            }
            other => panic!("expected Execute, got {other:?}"),
        }

        // 4. Default mute duration normalizes to EntireLive (0s) when omitted.
        let default_dur = engine.evaluate_chat(
            &sample_chat(broadcaster.clone(), "!m @troll_user comportamiento"),
            now,
            now,
        );
        match default_dur.mod_command {
            ModCommandOutcome::Execute(cmd) => {
                assert_eq!(cmd.actor_type, ModerationActorType::StreamerUi);
                assert_eq!(cmd.duration_sec, Some(0));
                assert_eq!(cmd.mute_duration, Some(TikTokMuteDuration::EntireLive));
                assert_eq!(cmd.reason, "comportamiento");
            }
            other => panic!("expected Execute, got {other:?}"),
        }

        // 5. Ban, Unmute, Unban in both orders + !pin
        let ban_res = engine.evaluate_chat(
            &sample_chat(whitelisted_mod.clone(), "!b @troll_user bot"),
            now,
            now,
        );
        assert!(matches!(
            ban_res.mod_command,
            ModCommandOutcome::Execute(ref c) if c.action == ModerationActionKind::Ban && c.reason == "bot"
        ));

        let unban_res = engine.evaluate_chat(
            &sample_chat(whitelisted_mod.clone(), "@troll_user !unban"),
            now,
            now,
        );
        assert!(matches!(
            unban_res.mod_command,
            ModCommandOutcome::Execute(ref c) if c.action == ModerationActionKind::Unban
        ));

        let pin_res = engine.evaluate_chat(
            &sample_chat(broadcaster, "!pin Sigan el canal para más directo!"),
            now,
            now,
        );
        assert!(matches!(
            pin_res.mod_command,
            ModCommandOutcome::Execute(ref c)
                if c.action == ModerationActionKind::Pin
                    && c.pin_text.as_deref() == Some("Sigan el canal para más directo!")
        ));

        // 6. Self-protection guard: cannot mute/ban broadcaster or another whitelisted mod.
        let hit_broadcaster = engine.evaluate_chat(
            &sample_chat(whitelisted_mod.clone(), "!b @my_channel"),
            now,
            now,
        );
        assert!(matches!(
            hit_broadcaster.mod_command,
            ModCommandOutcome::Rejected { .. }
        ));

        let hit_whitelisted = engine.evaluate_chat(
            &sample_chat(whitelisted_mod, "@helper_mod !m 5m"),
            now,
            now,
        );
        assert!(matches!(
            hit_whitelisted.mod_command,
            ModCommandOutcome::Rejected { .. }
        ));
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

        let up = engine.evaluate_chat(&sample_chat(u1.clone(), "!uptime"), t0, start);
        assert!(
            up.custom_reply
                .as_ref()
                .is_some_and(|r| r.reply_text.contains("42m"))
        );

        let list = engine.evaluate_chat(&sample_chat(u1.clone(), "!commands"), t0, start);
        let list_text = list
            .custom_reply
            .map(|r| r.reply_text)
            .unwrap_or_default();
        assert!(list_text.contains("!discord"));
        assert!(list_text.contains("!uptime"));

        let r1 = engine.evaluate_chat(&sample_chat(u1.clone(), "!discord"), t0, start);
        assert_eq!(
            r1.custom_reply.map(|r| r.reply_text).as_deref(),
            Some("Join our Discord!")
        );

        let r2 = engine.evaluate_chat(
            &sample_chat(u2.clone(), "!discord"),
            t0 + Duration::seconds(5),
            start,
        );
        assert!(r2.custom_reply.is_none());

        let r3 = engine.evaluate_chat(
            &sample_chat(u2, "!discord"),
            t0 + Duration::seconds(11),
            start,
        );
        assert!(r3.custom_reply.is_some());

        let r4 = engine.evaluate_chat(
            &sample_chat(u1.clone(), "!discord"),
            t0 + Duration::seconds(25),
            start,
        );
        assert!(r4.custom_reply.is_none());

        let r5 = engine.evaluate_chat(
            &sample_chat(u1, "!discord"),
            t0 + Duration::seconds(35),
            start,
        );
        assert!(r5.custom_reply.is_some());
    }
}
