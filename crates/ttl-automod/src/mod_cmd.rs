//! Stage 4: Whitelisted Moderator & Streamer Command Parser (`!m`, `!b`, `!unmute`, `!unban`, `!pin`).
//!
//! - Authorizes the broadcaster (`@handle` matching the connected channel), users listed in
//!   `ModerationConfig::mod_whitelist` (or `viewer.is_local_mod_whitelisted`), and optionally
//!   TikTok badge moderators (`is_tiktok_mod && allow_tiktok_mods`).
//! - Supports BOTH argument orders:
//!   - `@target !m [30s|1m|5m|live] [reason]` OR `!m @target [30s|1m|5m|live] [reason]`
//!   - `@target !b [reason]` OR `!b @target [reason]`
//!   - `@target !unmute` OR `!unmute @target`
//!   - `@target !unban` OR `!unban @target`
//!   - `!pin <message text>`
//! - Normalizes mute durations strictly to TikTok's 4 official intervals (`30s`, `1m`, `5m`, `Entire LIVE`).
//! - Enforces self-protection: rejects any mute/ban targeting the broadcaster, self, or any whitelisted mod.

use std::collections::{HashMap, HashSet};

use ttl_protocol::{
    ChatEvent, ModerationActionKind, ModerationActorType, ModerationConfig, TikTokMuteDuration,
    ViewerId, ViewerSnapshot,
};

const MAX_RECENT_HANDLES: usize = 4096;

/// Session-scoped cache mapping lowercase `@username` handles to observed immutable `ViewerId`s
/// and their latest observed display nicknames (for DOM moderation matching).
#[derive(Debug, Default)]
pub struct RecentViewerCache {
    by_username: HashMap<String, HashSet<ViewerId>>,
    by_user_id: HashMap<ViewerId, String>,
    nickname_by_user_id: HashMap<ViewerId, String>,
    nickname_by_username: HashMap<String, String>,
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
    /// Records an observed viewer's `@username <-> user_id` mapping.
    pub fn record(&mut self, viewer: &ViewerSnapshot) {
        let key = normalize_handle(&viewer.username);
        if key.is_empty() {
            return;
        }
        if !self.by_username.contains_key(&key) && self.by_username.len() >= MAX_RECENT_HANDLES {
            self.by_username.clear();
            self.by_user_id.clear();
            self.nickname_by_user_id.clear();
            self.nickname_by_username.clear();
        }
        self.by_username
            .entry(key.clone())
            .or_default()
            .insert(viewer.user_id.clone());
        self.by_user_id.insert(viewer.user_id.clone(), key.clone());
        let nick = viewer.display_name.trim();
        if !nick.is_empty() {
            self.nickname_by_user_id
                .insert(viewer.user_id.clone(), nick.to_owned());
            self.nickname_by_username.insert(key, nick.to_owned());
        }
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

    /// Resolves an immutable `ViewerId` back to its latest observed `@username` handle.
    #[must_use]
    pub fn username_for_id(&self, user_id: &ViewerId) -> Option<&str> {
        self.by_user_id.get(user_id).map(String::as_str)
    }

    /// Resolves an immutable `ViewerId` or `@username` to its latest observed display nickname.
    #[must_use]
    pub fn nickname_for_target(&self, user_id: &ViewerId, raw_handle: &str) -> Option<&str> {
        if let Some(nick) = self.nickname_by_user_id.get(user_id) {
            return Some(nick.as_str());
        }
        let key = normalize_handle(raw_handle);
        self.nickname_by_username.get(&key).map(String::as_str)
    }
}

/// Context used during Stage 4 authorization and self-protection checks.
#[derive(Debug, Clone, Copy)]
pub struct ModCommandContext<'a> {
    /// Connected broadcaster channel handle (e.g. `"@creator"` or `"creator"`).
    pub broadcaster_handle: &'a str,
    /// Whitelist and authorization flags from `config.moderation`.
    pub moderation: &'a ModerationConfig,
}

/// Parsed and authorized moderation command ready for execution by `ttl-core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedModCommand {
    /// Immutable actor `user_id`.
    pub actor_user_id: ViewerId,
    /// Actor `@username` (without leading `@`).
    pub actor_username: String,
    /// Authorization source (`StreamerUi`, `TiktokMod`, or `LocalWhitelist`).
    pub actor_type: ModerationActorType,
    /// Immutable target `user_id` (or normalized handle when unseen in cache).
    pub target_user_id: ViewerId,
    /// Target `@username` (without leading `@`) for Live Center DOM targeting & chat confirmation.
    pub target_username: String,
    /// Action to perform (`Mute`, `Unmute`, `Ban`, `Unban`, `Pin`, `Clear`).
    pub action: ModerationActionKind,
    /// Normalized duration in seconds (`30`, `60`, `300`, or `0` for Entire LIVE) when `Mute`.
    pub duration_sec: Option<u32>,
    /// Normalized TikTok mute interval when `Mute`.
    pub mute_duration: Option<TikTokMuteDuration>,
    /// Human-readable reason supplied by the moderator (or default).
    pub reason: String,
    /// Comment text to post/pin when `action == ModerationActionKind::Pin`.
    pub pin_text: Option<String>,
    /// Originating chat message ID.
    pub trigger_message_id: String,
}

/// Outcome of Stage 4 mod command evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModCommandOutcome {
    /// Message does not contain a recognized mod command.
    NotACommand,
    /// Valid authorized command ready for dispatch.
    Execute(ParsedModCommand),
    /// Command was rejected (unauthorized actor, protected target, ambiguous target, or bad syntax).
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

/// Normalizes a TikTok handle by trimming whitespace, stripping leading `@` and trailing punctuation,
/// and converting to ASCII lowercase.
#[must_use]
pub fn normalize_handle(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('@')
        .trim_end_matches([',', ':', ';', '.', '!', '?'])
        .to_ascii_lowercase()
}

fn is_handle_in_whitelist(handle: &str, whitelist: &[String]) -> bool {
    let target = normalize_handle(handle);
    if target.is_empty() {
        return false;
    }
    whitelist.iter().any(|entry| normalize_handle(entry) == target)
}

/// Evaluates an incoming chat message as a potential streamer or whitelisted-mod command.
#[must_use]
pub fn parse_mod_command(
    chat: &ChatEvent,
    cache: &RecentViewerCache,
    ctx: ModCommandContext<'_>,
) -> ModCommandOutcome {
    let tokens: Vec<&str> = chat.text.split_whitespace().collect();
    if tokens.is_empty() {
        return ModCommandOutcome::NotACommand;
    }

    // Locate the first recognized command token.
    // Supported orders:
    // - `!cmd ...` (index 0)
    // - `@target !cmd ...` (index 1, when token 0 starts with `@`)
    let found_cmd = tokens.iter().enumerate().find_map(|(idx, tok)| {
        if idx > 1 {
            return None;
        }
        if idx == 1 && !tokens[0].starts_with('@') {
            return None;
        }
        let lower = tok.to_ascii_lowercase();
        let kind = match lower.as_str() {
            "!m" | "!mute" => Some(ModerationActionKind::Mute),
            "!b" | "!ban" => Some(ModerationActionKind::Ban),
            "!unmute" => Some(ModerationActionKind::Unmute),
            "!unban" => Some(ModerationActionKind::Unban),
            "!pin" => Some(ModerationActionKind::Pin),
            "!clear" => Some(ModerationActionKind::Clear),
            _ => None,
        };
        kind.map(|k| (idx, k))
    });

    let Some((cmd_idx, action)) = found_cmd else {
        return ModCommandOutcome::NotACommand;
    };

    let actor_handle = normalize_handle(&chat.viewer.username);
    let broadcaster = normalize_handle(ctx.broadcaster_handle);

    // Authorization check: broadcaster OR mod_whitelist / local_mod_whitelisted OR (allow_tiktok_mods && is_tiktok_mod).
    let actor_type = if !broadcaster.is_empty() && actor_handle == broadcaster {
        ModerationActorType::StreamerUi
    } else if chat.viewer.is_local_mod_whitelisted
        || is_handle_in_whitelist(&actor_handle, &ctx.moderation.mod_whitelist)
    {
        ModerationActorType::LocalWhitelist
    } else if ctx.moderation.allow_tiktok_mods && chat.viewer.is_tiktok_mod {
        ModerationActorType::TiktokMod
    } else {
        return ModCommandOutcome::Rejected {
            actor_user_id: chat.viewer.user_id.clone(),
            actor_type: ModerationActorType::Automod,
            reason: format!(
                "Unauthorized mod command '{}' from @{} (user_id={})",
                tokens[cmd_idx], actor_handle, chat.viewer.user_id
            ),
            trigger_message_id: chat.message_id.clone(),
        };
    };

    // `!pin <message text>` does not require a target user.
    if action == ModerationActionKind::Pin {
        let pin_body = tokens
            .iter()
            .skip(cmd_idx + 1)
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        let trimmed = pin_body.trim();
        if trimmed.is_empty() {
            return ModCommandOutcome::Rejected {
                actor_user_id: chat.viewer.user_id.clone(),
                actor_type,
                reason: "Pin command requires message text: !pin <message>".to_owned(),
                trigger_message_id: chat.message_id.clone(),
            };
        }
        return ModCommandOutcome::Execute(ParsedModCommand {
            actor_user_id: chat.viewer.user_id.clone(),
            actor_username: actor_handle,
            actor_type,
            target_user_id: chat.viewer.user_id.clone(),
            target_username: String::new(),
            action: ModerationActionKind::Pin,
            duration_sec: None,
            mute_duration: None,
            reason: format!("Pin comment: {trimmed}"),
            pin_text: Some(trimmed.to_owned()),
            trigger_message_id: chat.message_id.clone(),
        });
    }

    // Collect mention token (either before command at index 0, or immediately after command).
    let mut mention_idx: Option<usize> = None;
    if cmd_idx == 1 && tokens[0].starts_with('@') && tokens[0].len() > 1 {
        mention_idx = Some(0);
    } else if let Some(tok) = tokens.get(cmd_idx + 1)
        && tok.starts_with('@')
        && tok.len() > 1
    {
        mention_idx = Some(cmd_idx + 1);
    } else if let Some((idx, _)) = tokens
        .iter()
        .enumerate()
        .find(|(idx, t)| *idx != cmd_idx && t.starts_with('@') && t.len() > 1)
    {
        mention_idx = Some(idx);
    }

    // Target resolution:
    // 1. Explicit `@target` token (supports both `@target !m` and `!m @target`)
    // 2. Native TikTok reply reference (`reply_to_user_id`)
    // 3. Unambiguous native TikTok mention metadata (`mentioned_user_ids`)
    let (target_user_id, target_username) = if let Some(m_idx) = mention_idx {
        let raw_mention = tokens[m_idx];
        let clean_target = normalize_handle(raw_mention);
        if clean_target.is_empty() {
            return ModCommandOutcome::Rejected {
                actor_user_id: chat.viewer.user_id.clone(),
                actor_type,
                reason: format!("Invalid target handle '{raw_mention}'"),
                trigger_message_id: chat.message_id.clone(),
            };
        }
        match cache.resolve_username(raw_mention) {
            TargetLookup::Unique(uid) => (uid, clean_target),
            TargetLookup::Ambiguous(count) => {
                return ModCommandOutcome::Rejected {
                    actor_user_id: chat.viewer.user_id.clone(),
                    actor_type,
                    reason: format!(
                        "Ambiguous target '{raw_mention}': matched {count} distinct user_ids in session cache"
                    ),
                    trigger_message_id: chat.message_id.clone(),
                };
            }
            TargetLookup::Unseen => {
                // Live Center DOM targeting operates by `@handle`, so allow explicit `@target`
                // even if the viewer hasn't chatted yet in the current process session.
                (ViewerId::new(clean_target.clone()), clean_target)
            }
        }
    } else if let Some(reply_uid) = &chat.reply_to_user_id {
        let handle = cache
            .username_for_id(reply_uid)
            .map(str::to_owned)
            .unwrap_or_else(|| reply_uid.as_str().to_owned());
        (reply_uid.clone(), handle)
    } else if chat.mentioned_user_ids.len() == 1 {
        let uid = chat.mentioned_user_ids[0].clone();
        let handle = cache
            .username_for_id(&uid)
            .map(str::to_owned)
            .unwrap_or_else(|| uid.as_str().to_owned());
        (uid, handle)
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

    // Self-Protection Guard: never mute/ban self, broadcaster, or any whitelisted moderator.
    if matches!(action, ModerationActionKind::Mute | ModerationActionKind::Ban) {
        let target_is_self =
            target_user_id == chat.viewer.user_id || (!actor_handle.is_empty() && target_username == actor_handle);
        let target_is_broadcaster = !broadcaster.is_empty() && target_username == broadcaster;
        let target_is_whitelisted =
            is_handle_in_whitelist(&target_username, &ctx.moderation.mod_whitelist);

        if target_is_self || target_is_broadcaster || target_is_whitelisted {
            return ModCommandOutcome::Rejected {
                actor_user_id: chat.viewer.user_id.clone(),
                actor_type,
                reason: format!(
                    "Protected target @{target_username}: cannot mute or ban self, broadcaster, or whitelisted moderators"
                ),
                trigger_message_id: chat.message_id.clone(),
            };
        }
    }

    // Extract remaining argument tokens after the command (excluding the target mention token).
    let arg_tokens: Vec<&str> = tokens
        .iter()
        .enumerate()
        .filter(|(idx, _)| *idx > cmd_idx && Some(*idx) != mention_idx)
        .map(|(_, tok)| *tok)
        .collect();

    // Parse optional mute duration token & trailing reason text.
    let (mute_duration, duration_sec, reason_tokens) = if action == ModerationActionKind::Mute {
        if let Some((first, rest)) = arg_tokens.split_first() {
            if let Some(parsed) = TikTokMuteDuration::parse_token(first) {
                (Some(parsed), Some(parsed.as_seconds()), rest)
            } else {
                let default_dur = TikTokMuteDuration::Minutes5;
                (Some(default_dur), Some(default_dur.as_seconds()), arg_tokens.as_slice())
            }
        } else {
            let default_dur = TikTokMuteDuration::Minutes5;
            (Some(default_dur), Some(default_dur.as_seconds()), arg_tokens.as_slice())
        }
    } else {
        (None, None, arg_tokens.as_slice())
    };

    let custom_reason = reason_tokens.join(" ").trim().to_owned();
    let reason = if custom_reason.is_empty() {
        "moderación del chat".to_owned()
    } else {
        custom_reason
    };

    ModCommandOutcome::Execute(ParsedModCommand {
        actor_user_id: chat.viewer.user_id.clone(),
        actor_username: actor_handle,
        actor_type,
        target_user_id,
        target_username,
        action,
        duration_sec,
        mute_duration,
        reason,
        pin_text: None,
        trigger_message_id: chat.message_id.clone(),
    })
}
