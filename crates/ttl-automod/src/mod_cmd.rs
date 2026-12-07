//! Stage 4: Mod Reply Command Parser (SRS Section 4.5, `R.08`).
//!
//! - Authorizes strictly by immutable `actor.user_id` (`is_tiktok_mod || is_local_mod_whitelisted`).
//!   Display names are NEVER used for authorization.
//! - Resolves targets strictly by immutable `user_id` from native reply/mention payloads,
//!   or unambiguously from the active session's [`RecentViewerCache`].
//! - Rejects ambiguous or unseen targets with an audit warning rather than risking a wrong mute.
//! - Parses `!mute <minutes>` (clamped `1..=1440`), `!unmute`, `!ban`, `!clear`.

use std::collections::{HashMap, HashSet};

use ttl_protocol::{
    ChatEvent, ModerationActionKind, ModerationActorType, ViewerId, ViewerSnapshot,
};

/// Minimum allowed `!mute` duration in minutes.
pub const MIN_MUTE_MINUTES: u32 = 1;
/// Maximum allowed `!mute` duration in minutes (`24h`).
pub const MAX_MUTE_MINUTES: u32 = 1440;
/// Default `!mute` duration in minutes when not explicitly specified.
pub const DEFAULT_MUTE_MINUTES: u32 = 5;

const MAX_RECENT_HANDLES: usize = 4096;

/// Session-scoped cache mapping lowercase `@username` handles to observed immutable `ViewerId`s.
///
/// If two distinct `user_id`s are observed with the same `@username` in a session,
/// lookup returns [`TargetLookup::Ambiguous`] so mod commands never punish the wrong viewer.
#[derive(Debug, Default)]
pub struct RecentViewerCache {
    by_username: HashMap<String, HashSet<ViewerId>>,
}

/// Result of resolving a typed `@username` against [`RecentViewerCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetLookup {
    /// Unambiguously resolved to one immutable `ViewerId`.
    Unique(ViewerId),
    /// Multiple distinct `ViewerId`s share this handle in the active session.
    Ambiguous(usize),
    /// Handle has not been seen in the active session.
    Unseen,
}

impl RecentViewerCache {
    /// Records an observed viewer's `@username -> user_id` mapping.
    pub fn record(&mut self, viewer: &ViewerSnapshot) {
        let key = normalize_handle(&viewer.username);
        if key.is_empty() {
            return;
        }
        if !self.by_username.contains_key(&key) && self.by_username.len() >= MAX_RECENT_HANDLES {
            self.by_username.clear();
        }
        self.by_username
            .entry(key)
            .or_default()
            .insert(viewer.user_id.clone());
    }

    /// Resolves `@username` strictly to a unique immutable `ViewerId`.
    #[must_use]
    pub fn resolve_username(&self, raw_handle: &str) -> TargetLookup {
        let key = normalize_handle(raw_handle);
        let Some(ids) = self.by_username.get(&key) else {
            return TargetLookup::Unseen;
        };
        if ids.len() == 1
            && let Some(only) = ids.iter().next()
        {
            TargetLookup::Unique(only.clone())
        } else {
            TargetLookup::Ambiguous(ids.len())
        }
    }
}

/// Parsed and authorized moderation command ready for execution by `ttl-core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedModCommand {
    /// Immutable actor `user_id`.
    pub actor_user_id: ViewerId,
    /// Authorization source (`TiktokMod` or `LocalWhitelist`).
    pub actor_type: ModerationActorType,
    /// Immutable target `user_id`.
    pub target_user_id: ViewerId,
    /// Action to perform (`Mute`, `Unmute`, `Ban`, `Clear`).
    pub action: ModerationActionKind,
    /// Duration in seconds for `Mute` (`60..=86400`), `None` for other actions.
    pub duration_sec: Option<u32>,
    /// Human-readable audit rationale.
    pub reason: String,
    /// Originating chat message ID.
    pub trigger_message_id: String,
}

/// Outcome of Stage 4 mod reply command evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModCommandOutcome {
    /// Message does not contain a mod command (`!mute`, `!unmute`, `!ban`, `!clear`).
    NotACommand,
    /// Valid authorized command targeting an unambiguously resolved immutable `user_id`.
    Execute(ParsedModCommand),
    /// Command was rejected (unauthorized actor, ambiguous/unseen target, or invalid syntax).
    Rejected {
        /// Actor `user_id`.
        actor_user_id: ViewerId,
        /// Actor type (or `Automod` if unauthorized).
        actor_type: ModerationActorType,
        /// Explanation suitable for audit/health warning.
        reason: String,
        /// Originating chat message ID.
        trigger_message_id: String,
    },
}

/// Evaluates an incoming chat message as a potential moderator reply/mention command.
#[must_use]
pub fn parse_mod_command(chat: &ChatEvent, cache: &RecentViewerCache) -> ModCommandOutcome {
    let tokens: Vec<&str> = chat.text.split_whitespace().collect();
    if tokens.is_empty() {
        return ModCommandOutcome::NotACommand;
    }

    // Locate the first recognized mod command token (`!mute`, `!unmute`, `!ban`, `!clear`).
    let Some((cmd_idx, action)) = tokens.iter().enumerate().find_map(|(idx, tok)| {
        let lower = tok.to_ascii_lowercase();
        let kind = match lower.as_str() {
            "!mute" => Some(ModerationActionKind::Mute),
            "!unmute" => Some(ModerationActionKind::Unmute),
            "!ban" => Some(ModerationActionKind::Ban),
            "!clear" => Some(ModerationActionKind::Clear),
            _ => None,
        };
        kind.map(|k| (idx, k))
    }) else {
        return ModCommandOutcome::NotACommand;
    };

    // Strict R.08 authorization: immutable platform flags only, NEVER display_name.
    let actor_type = if chat.viewer.is_tiktok_mod {
        ModerationActorType::TiktokMod
    } else if chat.viewer.is_local_mod_whitelisted {
        ModerationActorType::LocalWhitelist
    } else {
        return ModCommandOutcome::Rejected {
            actor_user_id: chat.viewer.user_id.clone(),
            actor_type: ModerationActorType::Automod,
            reason: format!(
                "Unauthorized mod command '{}' from non-mod user_id={}",
                tokens[cmd_idx], chat.viewer.user_id
            ),
            trigger_message_id: chat.message_id.clone(),
        };
    };

    // Parse optional duration for !mute (clamped 1..=1440 minutes).
    let duration_sec = if action == ModerationActionKind::Mute {
        let mut parsed_minutes: Option<u32> = None;
        for tok in tokens.iter().skip(cmd_idx + 1) {
            if tok.starts_with('@') {
                continue;
            }
            if let Ok(raw_min) = tok.parse::<i64>() {
                let clamped = raw_min.clamp(i64::from(MIN_MUTE_MINUTES), i64::from(MAX_MUTE_MINUTES));
                parsed_minutes = u32::try_from(clamped).ok();
                break;
            }
        }
        let minutes = parsed_minutes.unwrap_or(DEFAULT_MUTE_MINUTES);
        Some(minutes.saturating_mul(60))
    } else {
        None
    };

    // Target resolution priority (R.08):
    // 1. Native TikTok reply reference (`reply_to_user_id`)
    // 2. Native TikTok mention metadata (`mentioned_user_ids` when unambiguous)
    // 3. Unambiguous `@username` lookup in active session's RecentViewerCache
    let target_user_id = if let Some(reply_uid) = &chat.reply_to_user_id {
        reply_uid.clone()
    } else if chat.mentioned_user_ids.len() == 1 {
        chat.mentioned_user_ids[0].clone()
    } else if chat.mentioned_user_ids.len() > 1 {
        return ModCommandOutcome::Rejected {
            actor_user_id: chat.viewer.user_id.clone(),
            actor_type,
            reason: format!(
                "Ambiguous mod command '{}': {} mentioned user IDs",
                tokens[cmd_idx],
                chat.mentioned_user_ids.len()
            ),
            trigger_message_id: chat.message_id.clone(),
        };
    } else if let Some(mention_tok) = tokens.iter().find(|t| t.starts_with('@') && t.len() > 1) {
        match cache.resolve_username(mention_tok) {
            TargetLookup::Unique(uid) => uid,
            TargetLookup::Ambiguous(count) => {
                return ModCommandOutcome::Rejected {
                    actor_user_id: chat.viewer.user_id.clone(),
                    actor_type,
                    reason: format!(
                        "Ambiguous target '{mention_tok}': matched {count} distinct user_ids in session cache"
                    ),
                    trigger_message_id: chat.message_id.clone(),
                };
            }
            TargetLookup::Unseen => {
                return ModCommandOutcome::Rejected {
                    actor_user_id: chat.viewer.user_id.clone(),
                    actor_type,
                    reason: format!(
                        "Unseen target '{mention_tok}': viewer not present in active session cache"
                    ),
                    trigger_message_id: chat.message_id.clone(),
                };
            }
        }
    } else {
        return ModCommandOutcome::Rejected {
            actor_user_id: chat.viewer.user_id.clone(),
            actor_type,
            reason: format!(
                "Mod command '{}' missing reply reference or @target",
                tokens[cmd_idx]
            ),
            trigger_message_id: chat.message_id.clone(),
        };
    };

    // Prevent accidental self-moderation via reply/mention edge cases.
    if target_user_id == chat.viewer.user_id {
        return ModCommandOutcome::Rejected {
            actor_user_id: chat.viewer.user_id.clone(),
            actor_type,
            reason: "Mod command rejected: cannot target self".to_owned(),
            trigger_message_id: chat.message_id.clone(),
        };
    }

    let reason = match (action, duration_sec) {
        (ModerationActionKind::Mute, Some(sec)) => {
            format!("Mod command !mute {}m by user_id={}", sec / 60, chat.viewer.user_id)
        }
        (ModerationActionKind::Unmute, _) => {
            format!("Mod command !unmute by user_id={}", chat.viewer.user_id)
        }
        (ModerationActionKind::Ban, _) => {
            format!("Mod command !ban by user_id={}", chat.viewer.user_id)
        }
        (ModerationActionKind::Clear, _) => {
            format!("Mod command !clear by user_id={}", chat.viewer.user_id)
        }
        _ => format!("Mod command by user_id={}", chat.viewer.user_id),
    };

    ModCommandOutcome::Execute(ParsedModCommand {
        actor_user_id: chat.viewer.user_id.clone(),
        actor_type,
        target_user_id,
        action,
        duration_sec,
        reason,
        trigger_message_id: chat.message_id.clone(),
    })
}

fn normalize_handle(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('@')
        .trim_end_matches([',', ':', ';', '.', '!', '?'])
        .to_ascii_lowercase()
}
