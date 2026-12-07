//! Stage 5: Basic Custom Command Engine (SRS Section 4.5).
//!
//! Evaluates built-in (`!commands`, `!uptime`) and user-defined text commands
//! from `config.toml`, enforcing per-command global cooldown and per-user cooldown.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use ttl_protocol::{ChatEvent, CustomCommandConfig, ViewerId};

const BUILTIN_GLOBAL_COOLDOWN_SEC: u32 = 10;
const BUILTIN_USER_COOLDOWN_SEC: u32 = 20;

/// Reply action emitted by Stage 5 when a command triggers and passes cooldown checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandReply {
    /// Matched trigger (e.g. `"!uptime"`, `"!discord"`).
    pub trigger: String,
    /// Formatted reply message to send to chat.
    pub reply_text: String,
    /// `true` if triggered by a moderator (sets `is_mod_priority` on `SendChat`).
    pub is_mod_priority: bool,
}

/// Stateful Stage 5 custom command engine with per-command global and per-user cooldowns.
#[derive(Debug, Default)]
pub struct CustomCommandEngine {
    commands: Vec<CustomCommandConfig>,
    last_global_use: HashMap<String, DateTime<Utc>>,
    last_user_use: HashMap<(String, ViewerId), DateTime<Utc>>,
}

impl CustomCommandEngine {
    /// Creates a new custom command engine from `config.toml` commands.
    #[must_use]
    pub fn new(commands: Vec<CustomCommandConfig>) -> Self {
        let mut engine = Self::default();
        engine.update_commands(commands);
        engine
    }

    /// Replaces the active user-defined custom commands list.
    pub fn update_commands(&mut self, commands: Vec<CustomCommandConfig>) {
        self.commands = commands
            .into_iter()
            .filter(|c| !c.trigger.trim().is_empty() && !c.response.trim().is_empty())
            .map(|mut c| {
                let trimmed = c.trigger.trim();
                c.trigger = if trimmed.starts_with('!') {
                    trimmed.to_ascii_lowercase()
                } else {
                    format!("!{}", trimmed.to_ascii_lowercase())
                };
                c
            })
            .collect();
    }

    /// Returns the active custom commands list.
    #[must_use]
    pub fn commands(&self) -> &[CustomCommandConfig] {
        &self.commands
    }

    /// Evaluates a chat message against built-in (`!commands`, `!uptime`) and
    /// user-defined custom commands, enforcing global and per-user cooldowns.
    pub fn evaluate(
        &mut self,
        chat: &ChatEvent,
        now: DateTime<Utc>,
        session_started_at: DateTime<Utc>,
    ) -> Option<CommandReply> {
        let first_token = chat.text.split_whitespace().next()?;
        if !first_token.starts_with('!') {
            return None;
        }
        let trigger = first_token.to_ascii_lowercase();
        let is_mod = chat.viewer.is_tiktok_mod || chat.viewer.is_local_mod_whitelisted;

        if trigger == "!commands" {
            if !self.check_and_stamp_cooldown(
                "!commands",
                &chat.viewer.user_id,
                BUILTIN_GLOBAL_COOLDOWN_SEC,
                BUILTIN_USER_COOLDOWN_SEC,
                now,
            ) {
                return None;
            }
            let mut list = vec!["!commands".to_owned(), "!uptime".to_owned()];
            for cmd in &self.commands {
                if cmd.enabled {
                    list.push(cmd.trigger.clone());
                }
            }
            return Some(CommandReply {
                trigger,
                reply_text: format!("Available commands: {}", list.join(", ")),
                is_mod_priority: is_mod,
            });
        }

        if trigger == "!uptime" {
            if !self.check_and_stamp_cooldown(
                "!uptime",
                &chat.viewer.user_id,
                BUILTIN_GLOBAL_COOLDOWN_SEC,
                BUILTIN_USER_COOLDOWN_SEC,
                now,
            ) {
                return None;
            }
            let elapsed = now.signed_duration_since(session_started_at).max(Duration::zero());
            let total_secs = elapsed.num_seconds();
            let hours = total_secs / 3600;
            let mins = (total_secs % 3600) / 60;
            let secs = total_secs % 60;
            let formatted = if hours > 0 {
                format!("{hours}h {mins}m {secs}s")
            } else if mins > 0 {
                format!("{mins}m {secs}s")
            } else {
                format!("{secs}s")
            };
            return Some(CommandReply {
                trigger,
                reply_text: format!("Stream uptime: {formatted}"),
                is_mod_priority: is_mod,
            });
        }

        // User-defined text commands
        let matched = self
            .commands
            .iter()
            .find(|c| c.enabled && c.trigger == trigger)
            .cloned()?;

        if !self.check_and_stamp_cooldown(
            &matched.trigger,
            &chat.viewer.user_id,
            matched.global_cooldown_sec,
            matched.user_cooldown_sec,
            now,
        ) {
            return None;
        }

        Some(CommandReply {
            trigger: matched.trigger,
            reply_text: matched.response,
            is_mod_priority: is_mod,
        })
    }

    fn check_and_stamp_cooldown(
        &mut self,
        trigger: &str,
        user_id: &ViewerId,
        global_cd_sec: u32,
        user_cd_sec: u32,
        now: DateTime<Utc>,
    ) -> bool {
        if global_cd_sec > 0
            && let Some(&last) = self.last_global_use.get(trigger)
            && now.signed_duration_since(last) < Duration::seconds(i64::from(global_cd_sec))
        {
            return false;
        }

        let user_key = (trigger.to_owned(), user_id.clone());
        if user_cd_sec > 0
            && let Some(&last) = self.last_user_use.get(&user_key)
            && now.signed_duration_since(last) < Duration::seconds(i64::from(user_cd_sec))
        {
            return false;
        }

        self.last_global_use.insert(trigger.to_owned(), now);
        self.last_user_use.insert(user_key, now);
        true
    }
}
