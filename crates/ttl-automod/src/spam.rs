//! Stage 3: Local Anti-Spam Filter Engine (SRS Section 4.5).
//!
//! - Bypass rule: viewers with `is_tiktok_mod || is_local_mod_whitelisted` skip all spam checks.
//! - Ordered checks:
//!   (a) Per-user flood/cooldown
//!   (b) Word/substring blacklist (case-insensitive)
//!   (c) Linear-time regex blacklist (`regex` crate with bounded compile limits, zero backtracking DoS)
//!   (d) Link filter
//!   (e) Excessive emoji / caps ratio
//! - Modes: `AutoModMode::DryRun` vs `AutoModMode::Enforce`.

use std::collections::{HashMap, VecDeque};

use chrono::{DateTime, Duration, Utc};
use regex::{Regex, RegexBuilder};
use ttl_protocol::{AutoModConfig, AutoModDisposition, AutoModMode, ChatEvent, ViewerId};

const REGEX_SIZE_LIMIT_BYTES: usize = 256 * 1024;
const MAX_TRACKED_FLOOD_USERS: usize = 2048;

/// Which ordered spam check matched a chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpamRuleKind {
    /// Per-user flood / rate limit exceeded.
    Flood,
    /// Case-insensitive word/substring blacklist matched.
    WordBlacklist,
    /// Linear-time regular expression blacklist matched.
    RegexBlacklist,
    /// URL or domain link detected.
    LinkFilter,
    /// Excessive emoji count detected.
    ExcessiveEmoji,
    /// Excessive uppercase letter ratio detected.
    ExcessiveCaps,
}

impl SpamRuleKind {
    /// Returns a concise human-readable label for audit logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Flood => "flood_cooldown",
            Self::WordBlacklist => "word_blacklist",
            Self::RegexBlacklist => "regex_blacklist",
            Self::LinkFilter => "link_filter",
            Self::ExcessiveEmoji => "excessive_emoji",
            Self::ExcessiveCaps => "excessive_caps",
        }
    }
}

/// Result of Stage 3 evaluation on an incoming chat message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpamDecision {
    /// Viewer bypassed filters because they are a TikTok mod or locally whitelisted mod.
    BypassedMod,
    /// Message passed all configured anti-spam checks.
    Passed,
    /// Message matched a rule while AutoMod is in `DryRun` mode (audit only; no outbound mute).
    DryRun {
        /// Matched rule category.
        rule: SpamRuleKind,
        /// Human-readable reason for the audit log.
        reason: String,
    },
    /// Message matched a rule while AutoMod is in `Enforce` mode (audit + outbound mute).
    Block {
        /// Matched rule category.
        rule: SpamRuleKind,
        /// Human-readable reason for the audit log.
        reason: String,
        /// Mute duration in seconds.
        mute_duration_sec: u32,
    },
}

impl SpamDecision {
    /// Maps this decision to the [`AutoModDisposition`] attached to `ChatEvent`.
    #[must_use]
    pub const fn disposition(&self) -> AutoModDisposition {
        match self {
            Self::BypassedMod | Self::Passed => AutoModDisposition::Passed,
            Self::DryRun { .. } => AutoModDisposition::DryRun,
            Self::Block { .. } => AutoModDisposition::Blocked,
        }
    }
}

/// Stateful Stage 3 anti-spam filter engine.
#[derive(Debug)]
pub struct SpamFilterEngine {
    config: AutoModConfig,
    compiled_words: Vec<String>,
    compiled_regexes: Vec<(String, Regex)>,
    invalid_regex_patterns: Vec<String>,
    link_regex: Option<Regex>,
    user_timestamps: HashMap<ViewerId, VecDeque<DateTime<Utc>>>,
}

impl SpamFilterEngine {
    /// Creates a new anti-spam engine from `config`, compiling all regexes with
    /// linear-time bounded memory limits.
    #[must_use]
    pub fn new(config: AutoModConfig) -> Self {
        let link_regex = RegexBuilder::new(
            r"(?i)(https?://\S+|www\.\S+|\b[a-z0-9][a-z0-9-]{1,61}\.(com|net|org|io|gg|tv|me|xyz|ly|co|ru|cn|tiktok|discord)(/\S*)?\b)",
        )
        .size_limit(REGEX_SIZE_LIMIT_BYTES)
        .dfa_size_limit(REGEX_SIZE_LIMIT_BYTES)
        .build()
        .ok();

        let mut engine = Self {
            config: AutoModConfig::default(),
            compiled_words: Vec::new(),
            compiled_regexes: Vec::new(),
            invalid_regex_patterns: Vec::new(),
            link_regex,
            user_timestamps: HashMap::new(),
        };
        engine.update_config(config);
        engine
    }

    /// Replaces the active [`AutoModConfig`] and recompiles word/regex rules.
    pub fn update_config(&mut self, config: AutoModConfig) {
        self.compiled_words = config
            .word_blacklist
            .iter()
            .map(|w| w.trim().to_lowercase())
            .filter(|w| !w.is_empty())
            .collect();

        self.compiled_regexes.clear();
        self.invalid_regex_patterns.clear();
        for raw in &config.regex_blacklist {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            match RegexBuilder::new(trimmed)
                .size_limit(REGEX_SIZE_LIMIT_BYTES)
                .dfa_size_limit(REGEX_SIZE_LIMIT_BYTES)
                .build()
            {
                Ok(re) => self.compiled_regexes.push((trimmed.to_owned(), re)),
                Err(_) => self.invalid_regex_patterns.push(trimmed.to_owned()),
            }
        }

        self.config = config;
    }

    /// Returns the currently active [`AutoModConfig`].
    #[must_use]
    pub fn config(&self) -> &AutoModConfig {
        &self.config
    }

    /// Returns any regex patterns from `config.regex_blacklist` that failed to compile.
    #[must_use]
    pub fn invalid_regex_patterns(&self) -> &[String] {
        &self.invalid_regex_patterns
    }

    /// Evaluates a chat message at `now` following the strict SRS Section 4.5 order.
    pub fn evaluate(&mut self, chat: &ChatEvent, now: DateTime<Utc>) -> SpamDecision {
        // Bypass rule: TikTok mods and locally whitelisted mods bypass anti-spam filters.
        if chat.viewer.is_tiktok_mod || chat.viewer.is_local_mod_whitelisted {
            return SpamDecision::BypassedMod;
        }

        // (a) Per-user flood / cooldown check
        if let Some(reason) = self.check_flood(&chat.viewer.user_id, now) {
            return self.make_match_decision(SpamRuleKind::Flood, reason);
        }

        // (b) Word / substring blacklist (case-insensitive)
        if !self.compiled_words.is_empty() {
            let lower = chat.text.to_lowercase();
            if let Some(word) = self.compiled_words.iter().find(|w| lower.contains(w.as_str())) {
                return self.make_match_decision(
                    SpamRuleKind::WordBlacklist,
                    format!("Matched blacklisted term '{word}'"),
                );
            }
        }

        // (c) Linear-time regex blacklist (zero backtracking DoS)
        for (pattern, re) in &self.compiled_regexes {
            if re.is_match(&chat.text) {
                return self.make_match_decision(
                    SpamRuleKind::RegexBlacklist,
                    format!("Matched regex filter /{pattern}/"),
                );
            }
        }

        // (d) Link filter
        if self.config.block_links
            && let Some(re) = &self.link_regex
            && re.is_match(&chat.text)
        {
            return self.make_match_decision(
                SpamRuleKind::LinkFilter,
                "Blocked unauthorized link".to_owned(),
            );
        }

        // (e) Excessive emoji / caps ratio filter
        if self.config.max_emoji_count > 0 {
            let emoji_count = count_emojis(&chat.text);
            if emoji_count > self.config.max_emoji_count {
                return self.make_match_decision(
                    SpamRuleKind::ExcessiveEmoji,
                    format!(
                        "Excessive emojis ({emoji_count} > {})",
                        self.config.max_emoji_count
                    ),
                );
            }
        }

        if self.config.max_caps_ratio > 0.0 && self.config.max_caps_ratio < 1.0 {
            let (alpha_count, upper_count) = count_alpha_and_upper(&chat.text);
            if alpha_count >= self.config.max_caps_min_len && alpha_count > 0 {
                let ratio = (upper_count as f32) / (alpha_count as f32);
                if ratio > self.config.max_caps_ratio {
                    return self.make_match_decision(
                        SpamRuleKind::ExcessiveCaps,
                        format!(
                            "Excessive caps ({:.0}% > {:.0}%)",
                            ratio * 100.0,
                            self.config.max_caps_ratio * 100.0
                        ),
                    );
                }
            }
        }

        SpamDecision::Passed
    }

    fn check_flood(&mut self, user_id: &ViewerId, now: DateTime<Utc>) -> Option<String> {
        if self.config.flood_window_sec == 0 || self.config.flood_max_messages == 0 {
            return None;
        }

        // Bound memory usage across very large rooms.
        if !self.user_timestamps.contains_key(user_id)
            && self.user_timestamps.len() >= MAX_TRACKED_FLOOD_USERS
        {
            let cutoff = now - Duration::seconds(i64::from(self.config.flood_window_sec));
            self.user_timestamps.retain(|_, q| {
                while let Some(&front) = q.front() {
                    if front < cutoff {
                        q.pop_front();
                    } else {
                        break;
                    }
                }
                !q.is_empty()
            });
            if self.user_timestamps.len() >= MAX_TRACKED_FLOOD_USERS {
                self.user_timestamps.clear();
            }
        }

        let cutoff = now - Duration::seconds(i64::from(self.config.flood_window_sec));
        let queue = self.user_timestamps.entry(user_id.clone()).or_default();
        while let Some(&front) = queue.front() {
            if front < cutoff {
                queue.pop_front();
            } else {
                break;
            }
        }
        queue.push_back(now);

        if queue.len() > self.config.flood_max_messages as usize {
            Some(format!(
                "Message flood ({} msgs in {}s window)",
                queue.len(),
                self.config.flood_window_sec
            ))
        } else {
            None
        }
    }

    fn make_match_decision(&self, rule: SpamRuleKind, reason: String) -> SpamDecision {
        match self.config.mode {
            AutoModMode::DryRun => SpamDecision::DryRun { rule, reason },
            AutoModMode::Enforce => SpamDecision::Block {
                rule,
                reason,
                mute_duration_sec: self.config.default_mute_duration_sec.max(60),
            },
        }
    }
}

fn count_alpha_and_upper(text: &str) -> (usize, usize) {
    let mut alpha = 0usize;
    let mut upper = 0usize;
    for ch in text.chars() {
        if ch.is_alphabetic() {
            alpha += 1;
            if ch.is_uppercase() {
                upper += 1;
            }
        }
    }
    (alpha, upper)
}

fn count_emojis(text: &str) -> usize {
    text.chars().filter(|&ch| is_emoji_char(ch)).count()
}

fn is_emoji_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1F300..=0x1F9FF
            | 0x1FA00..=0x1FAFF
            | 0x2600..=0x26FF
            | 0x2700..=0x27BF
    )
}
