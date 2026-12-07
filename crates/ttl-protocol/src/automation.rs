//! Stage 6 Automation Rule Engine (`./data/rules.toml`) and Context-Aware Profile
//! domain types (SRS Section 5.3).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::audio::TtsPriority;

/// Root structure serialized to `./data/rules.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RulesFile {
    /// Ordered list of portable automation rules.
    pub rules: Vec<AutomationRule>,
}

/// A single IFTTT-style automation rule evaluated in Stage 6 of the pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationRule {
    /// Unique stable rule identifier (e.g. `gift_vr_celebration`).
    pub id: String,
    /// Whether the rule is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional list of profile IDs in which this rule is active; empty means all profiles.
    #[serde(default)]
    pub profile_scope: Vec<String>,
    /// Event trigger matcher.
    pub trigger: RuleTrigger,
    /// All conditions must pass for the rule to fire.
    #[serde(default)]
    pub conditions: Vec<RuleCondition>,
    /// Global and per-viewer cooldown windows.
    #[serde(default)]
    pub cooldown: RuleCooldown,
    /// Ordered list of actions to dispatch when the rule fires.
    #[serde(default)]
    pub actions: Vec<RuleAction>,
}

const fn default_true() -> bool {
    true
}

/// Trigger selector matching a canonical [`crate::CoreEvent`] variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleTrigger {
    /// Canonical `CoreEvent` variant name (`Chat`, `Gift`, `Follow`, `LikeBatch`, `Join`, `Share`, etc.).
    pub event: String,
    /// For `Gift` triggers, optionally require `repeat_end == Some(val)` (recommended `Some(true)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_end: Option<bool>,
}

/// Comparison operator supported by [`RuleCondition`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConditionOp {
    /// Exact equality (`==`).
    #[serde(rename = "==")]
    Eq,
    /// Inequality (`!=`).
    #[serde(rename = "!=")]
    Ne,
    /// Strictly greater than (`>`).
    #[serde(rename = ">")]
    Gt,
    /// Greater than or equal (`>=`).
    #[serde(rename = ">=")]
    Gte,
    /// Strictly less than (`<`).
    #[serde(rename = "<")]
    Lt,
    /// Less than or equal (`<=`).
    #[serde(rename = "<=")]
    Lte,
    /// Substring or list membership (`contains`).
    #[serde(rename = "contains")]
    Contains,
    /// Negated substring or list membership (`not_contains`).
    #[serde(rename = "not_contains")]
    NotContains,
}

impl ConditionOp {
    /// All supported operators in UI display order.
    pub const ALL: [Self; 8] = [
        Self::Eq,
        Self::Ne,
        Self::Gt,
        Self::Gte,
        Self::Lt,
        Self::Lte,
        Self::Contains,
        Self::NotContains,
    ];

    /// Canonical string representation matching `rules.toml`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Gt => ">",
            Self::Gte => ">=",
            Self::Lt => "<",
            Self::Lte => "<=",
            Self::Contains => "contains",
            Self::NotContains => "not_contains",
        }
    }
}

/// Predicate evaluated against an enriched event + Viewer CRM snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleCondition {
    /// Dotted field path (e.g. `gift.diamond_cost`, `viewer.total_coins_gifted`, `viewer.tags`, `chat.text`).
    pub field: String,
    /// Comparison operator.
    pub op: ConditionOp,
    /// Comparison target value (integer, float, string, or boolean).
    pub value: serde_json::Value,
}

/// Global and per-viewer cooldown windows in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RuleCooldown {
    /// Minimum seconds between any two firings of this rule.
    pub global_sec: u64,
    /// Minimum seconds between firings of this rule for the same immutable `ViewerId`.
    pub per_viewer_sec: u64,
}

/// Action dispatched when an [`AutomationRule`] fires.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuleAction {
    /// Speak a templated utterance via offline Piper TTS on a logical audio alias.
    TtsSpeak {
        /// Logical audio alias (`vr_headset`, `obs_alerts`, `desktop_monitor`).
        alias: String,
        /// Optional Piper voice ID (falls back to default voice when empty).
        #[serde(default)]
        voice: String,
        /// Template supporting `{viewer.display_name}`, `{viewer.username}`, `{gift.name}`, `{gift.diamond_cost}`, `{chat.text}`.
        template: String,
        /// Queue scheduling priority (`normal` or `high`).
        #[serde(default)]
        priority: TtsPriority,
    },
    /// Play a local sound effect file relative to `./data/` on a logical audio alias.
    AudioPlaySfx {
        /// Logical audio alias.
        alias: String,
        /// Relative path under `./data/` (e.g. `sfx/chime.ogg`).
        file: String,
        /// Linear volume (`0.0..=1.0`).
        #[serde(default = "default_volume")]
        volume: f32,
    },
    /// Switch the active OBS program scene.
    ObsSwitchScene {
        /// Target OBS scene name.
        scene: String,
    },
    /// Toggle an OBS source's visibility with optional timed auto-revert.
    ObsToggleSource {
        /// Target OBS scene name.
        scene: String,
        /// Target OBS source name.
        source: String,
        /// Desired visibility state.
        visible: bool,
        /// Optional seconds after which visibility is automatically inverted back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_revert_sec: Option<u64>,
    },
    /// Mute or unmute an OBS audio mixer input.
    ObsSetMute {
        /// OBS input name.
        input: String,
        /// Desired mute state.
        muted: bool,
    },
    /// Extension hook for M5 out-of-process addon dispatch (stubbed in M4).
    AddonDispatch {
        /// Target addon ID (e.g. `vrchat-osc`).
        addon_id: String,
        /// Addon action name (e.g. `trigger_param`).
        action: String,
        /// Arbitrary JSON action parameters.
        #[serde(default)]
        params: serde_json::Value,
    },
}

const fn default_volume() -> f32 {
    0.8
}

/// Execution outcome of a rule evaluation for inspection in `core.rule_engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleExecutionStatus {
    /// Rule matched and all actions were dispatched.
    Executed,
    /// Rule was skipped due to global or per-viewer cooldown.
    CooldownSkipped,
    /// Rule executed via manual UI test trigger.
    TestExecuted,
}

/// Recent rule execution entry displayed in `core.rule_engine`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleExecutionRecord {
    /// UTC timestamp of the rule evaluation.
    pub timestamp_utc: DateTime<Utc>,
    /// Identifier of the rule that ran.
    pub rule_id: String,
    /// Trigger event variant name.
    pub trigger_event: String,
    /// Outcome status.
    pub status: RuleExecutionStatus,
    /// Concise summary of dispatched actions or skip rationale.
    pub detail: String,
}

/// Declarative Context-Aware Profile binding dock layouts, VR-HUD Mode, active rules,
/// desired addons, OS app aliases, and OBS scenes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextProfileConfig {
    /// Stable profile identifier (e.g. `desktop_moderation`, `work_music`, `vrchat_creator`).
    pub id: String,
    /// Human-readable display label.
    pub name: String,
    /// Portable dock layout name under `./data/layouts/<layout_name>.json`.
    pub layout_name: String,
    /// Whether switching to this profile activates borderless high-contrast VR-HUD Mode.
    #[serde(default)]
    pub vr_hud_mode: bool,
    /// Addon IDs that should be running while this profile is active.
    #[serde(default)]
    pub desired_addons: Vec<String>,
    /// Logical OS app aliases (resolved via `os_bindings.<os>.toml`) that activate this profile.
    #[serde(default)]
    pub app_aliases: Vec<String>,
    /// OBS scene names that reactively activate this profile.
    #[serde(default)]
    pub obs_scenes: Vec<String>,
}

/// Returns the default starter Context-Aware Profiles matching the built-in Workspace Presets.
#[must_use]
pub fn default_context_profiles() -> Vec<ContextProfileConfig> {
    vec![
        ContextProfileConfig {
            id: "desktop_moderation".to_owned(),
            name: "Desktop Moderation".to_owned(),
            layout_name: "desktop_moderation".to_owned(),
            vr_hud_mode: false,
            desired_addons: Vec::new(),
            app_aliases: vec!["competitive_game".to_owned()],
            obs_scenes: vec!["Main".to_owned(), "Gaming".to_owned()],
        },
        ContextProfileConfig {
            id: "work_music".to_owned(),
            name: "Work & Music".to_owned(),
            layout_name: "work_music".to_owned(),
            vr_hud_mode: false,
            desired_addons: Vec::new(),
            app_aliases: vec!["work_cad".to_owned()],
            obs_scenes: vec!["Work".to_owned(), "CoWorking".to_owned()],
        },
        ContextProfileConfig {
            id: "vrchat_creator".to_owned(),
            name: "VRChat Creator".to_owned(),
            layout_name: "vrchat_creator".to_owned(),
            vr_hud_mode: true,
            desired_addons: vec!["vrchat-osc".to_owned()],
            app_aliases: vec!["vrchat".to_owned()],
            obs_scenes: vec!["VR_Main".to_owned(), "VRChat".to_owned()],
        },
    ]
}

/// Non-blocking snapshot of the Context-Aware Profile Engine for toolbar & UI display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileStateSnapshot {
    /// Currently active profile ID.
    pub active_profile_id: String,
    /// Currently active portable dock layout name for the profile.
    pub active_layout_name: String,
    /// Whether the active profile requests VR-HUD Mode.
    pub vr_hud_mode: bool,
    /// When `true`, automatic OS app and OBS scene switching is paused.
    pub manual_lock: bool,
    /// Most recently matched logical OS app alias, if any.
    pub last_detected_app_alias: Option<String>,
    /// Most recently observed OBS active scene, if any.
    pub last_detected_obs_scene: Option<String>,
    /// Profile currently waiting for the `2.0s` hysteresis debounce window to elapse.
    pub pending_profile_id: Option<String>,
    /// All configured profiles.
    pub available_profiles: Vec<ContextProfileConfig>,
}

impl Default for ProfileStateSnapshot {
    fn default() -> Self {
        Self {
            active_profile_id: "desktop_moderation".to_owned(),
            active_layout_name: "desktop_moderation".to_owned(),
            vr_hud_mode: false,
            manual_lock: false,
            last_detected_app_alias: None,
            last_detected_obs_scene: None,
            pending_profile_id: None,
            available_profiles: default_context_profiles(),
        }
    }
}
