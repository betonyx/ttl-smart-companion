use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpotifyConfig {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
}

impl Default for SpotifyConfig {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            client_secret: String::new(),
            redirect_uri: "http://127.0.0.1:8888/callback".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TikTokConfig {
    pub username: String,
    pub session_id: String,
    pub command_prefix: String,
}

impl Default for TikTokConfig {
    fn default() -> Self {
        Self {
            username: String::new(),
            session_id: String::new(),
            command_prefix: "!sr, !rola, !song".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RulesConfig {
    pub donor_only: bool,
    pub min_gift_coins: u32,
    pub max_songs_per_user: usize,
    pub max_duration_seconds: u64,
    pub filter_explicit: bool,
    pub prevent_duplicates: bool,
    pub prevent_stream_repeats: bool,
}

impl Default for RulesConfig {
    fn default() -> Self {
        Self {
            donor_only: false,
            min_gift_coins: 1,
            max_songs_per_user: 2,
            max_duration_seconds: 270,
            filter_explicit: true,
            prevent_duplicates: true,
            prevent_stream_repeats: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
    pub enabled: bool,
    pub rate: f32,
    pub volume: u32,
    pub ignore_commands: bool,
    pub ignored_prefixes: String,
    pub require_command: bool,
    pub tts_command: String,
    pub read_username: bool,
    pub donor_only: bool,
    pub read_gifts: bool,
    pub gift_template: String,
    pub gift_streak_delay: f64,
    pub strip_emojis_urls: bool,
    pub cooldown_seconds: u64,
    pub max_chars: usize,
    pub max_queue_size: usize,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            rate: 1.0,
            volume: 90,
            ignore_commands: true,
            ignored_prefixes: "!, /".to_string(),
            require_command: false,
            tts_command: "!tts".to_string(),
            read_username: true,
            donor_only: false,
            read_gifts: false,
            gift_template: "Gracias {user} por {count} {gift}".to_string(),
            gift_streak_delay: 2.5,
            strip_emojis_urls: true,
            cooldown_seconds: 6,
            max_chars: 120,
            max_queue_size: 5,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalConfig {
    pub follower_goal: u64,
    pub current_followers: u64,
    pub goal_label: String,
    pub goal_show_bar: bool,
    pub goal_type: String, // "followers", "coins", "likes", "manual"
}

impl Default for GoalConfig {
    fn default() -> Self {
        Self {
            follower_goal: 100,
            current_followers: 0,
            goal_label: "Follower Goal".to_string(),
            goal_show_bar: true,
            goal_type: "followers".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetBox {
    pub enabled: bool,
    pub x: f64, // 0..1080
    pub y: f64, // 0..1920
    pub w: f64,
    pub h: f64,
    pub accent_color: String,
    pub has_bg: bool,
    pub bg_opacity: u8,
    pub font_family: String,
    pub font_size: u8,
    pub border_radius: u8,
    pub show_border: bool,
    pub anim: String, // "none", "slide-in", "pop", "glow", "fade"
    pub align: String, // "left", "center", "right"
    pub max_songs: u8,
    pub show_also_requested: bool,
    pub top_tier_mode: String, // "overall", "gifts", "likes", "watch_time", "latest_follower"
    pub locked: bool,
    pub removed: bool,
}

impl Default for WidgetBox {
    fn default() -> Self {
        Self {
            enabled: true,
            x: 60.0,
            y: 220.0,
            w: 620.0,
            h: 340.0,
            accent_color: "#fe2c55".to_string(),
            has_bg: true,
            bg_opacity: 90,
            font_family: "Segoe UI".to_string(),
            font_size: 22,
            border_radius: 16,
            show_border: true,
            anim: "slide-in".to_string(),
            align: "left".to_string(),
            max_songs: 4,
            show_also_requested: true,
            top_tier_mode: "overall".to_string(),
            locked: false,
            removed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertRule {
    pub enabled: bool,
    pub image_file: String,
    pub sound_file: String,
    pub volume: u8,
    pub layout: String, // "row", "column", "overlap"
    pub message: String,
    pub duration_sec: f64,
    pub font_family: String,
    pub font_color: String,
    pub accent_color: String,
    pub font_size: u8,
    pub text_shadow: bool,
    pub enter_anim: String, // "fade-in-right", "fade-in", "pop", "slide-up"
    pub exit_anim: String,  // "fade-out-right", "fade-out", "slide-down"
    pub anim_sec: f64,
    pub tts_enabled: bool,
}

impl AlertRule {
    pub fn default_for(kind: &str) -> Self {
        let message = match kind {
            "follow" => "{name} Es parte de la familia!".to_string(),
            "sub" => "{name} se suscribió!".to_string(),
            "goal_reached" => "Goal reached! {count} followers!".to_string(),
            _ => "{name} mandó {count}x {gift}!".to_string(),
        };
        Self {
            enabled: true,
            image_file: String::new(),
            sound_file: String::new(),
            volume: 60,
            layout: "row".to_string(),
            message,
            duration_sec: 3.5,
            font_family: "Impact".to_string(),
            font_color: "#ffffff".to_string(),
            accent_color: "#fe2c55".to_string(),
            font_size: 30,
            text_shadow: true,
            enter_anim: "fade-in-right".to_string(),
            exit_anim: "fade-out-right".to_string(),
            anim_sec: 0.45,
            tts_enabled: false,
        }
    }
}

impl Default for AlertRule {
    fn default() -> Self {
        Self::default_for("follow")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsConfig {
    pub follow: AlertRule,
    pub sub: AlertRule,
    pub gift: AlertRule,
    pub goal_reached: AlertRule,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            follow: AlertRule::default_for("follow"),
            sub: AlertRule::default_for("sub"),
            gift: AlertRule::default_for("gift"),
            goal_reached: AlertRule::default_for("goal_reached"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomViewConfig {
    pub show_queue: bool,
    pub show_comments: bool,
    pub show_goal: bool,
    pub left_tab: String,
    pub right_tab: String,
}

impl Default for CustomViewConfig {
    fn default() -> Self {
        Self {
            show_queue: true,
            show_comments: true,
            show_goal: true,
            left_tab: "actual".to_string(),
            right_tab: "comments".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtraGoalWidget {
    pub id: String,
    pub name: String,
    pub goal_type: String, // "followers", "coins", "likes", "manual"
    pub goal_label: String,
    pub current: u64,
    pub target: u64,
    pub show_bar: bool,
    pub box_style: WidgetBox,
}

impl Default for ExtraGoalWidget {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: "Goal".to_string(),
            goal_type: "coins".to_string(),
            goal_label: "Coin Goal".to_string(),
            current: 0,
            target: 500,
            show_bar: true,
            box_style: WidgetBox {
                x: 60.0,
                y: 1520.0,
                w: 840.0,
                h: 88.0,
                accent_color: "#f5c451".to_string(),
                font_size: 28,
                ..WidgetBox::default()
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtraTopTierWidget {
    pub id: String,
    pub name: String,
    pub mode: String, // "overall", "gifts", "likes", "watch_time", "latest_follower"
    pub box_style: WidgetBox,
}

impl Default for ExtraTopTierWidget {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: "Top Tier".to_string(),
            mode: "gifts".to_string(),
            box_style: WidgetBox {
                x: 40.0,
                y: 900.0,
                w: 580.0,
                h: 130.0,
                accent_color: "#1ed760".to_string(),
                font_size: 20,
                ..WidgetBox::default()
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AddonWidgetInstance {
    pub id: String,
    pub addon_id: String,
    pub widget_type: String,
    pub name: String,
    pub settings: serde_json::Value,
    pub box_style: WidgetBox,
}

impl Default for AddonWidgetInstance {
    fn default() -> Self {
        Self {
            id: String::new(),
            addon_id: String::new(),
            widget_type: String::new(),
            name: "Addon Widget".to_string(),
            settings: serde_json::json!({}),
            box_style: WidgetBox::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayCanvasConfig {
    pub show_rulers: bool,
    pub show_tiktok_bounds: bool,
    pub master_alert_volume: u8,
    pub music: WidgetBox,
    pub notify: WidgetBox,
    pub goal: WidgetBox,
    pub latest_follower: WidgetBox,
    pub alerts: AlertsConfig,
    pub extra_goals: Vec<ExtraGoalWidget>,
    pub extra_top_tiers: Vec<ExtraTopTierWidget>,
    pub addon_widgets: Vec<AddonWidgetInstance>,
}

impl Default for OverlayCanvasConfig {
    fn default() -> Self {
        Self {
            show_rulers: true,
            show_tiktok_bounds: true,
            master_alert_volume: 100,
            music: WidgetBox {
                enabled: true,
                x: 40.0,
                y: 200.0,
                w: 580.0,
                h: 340.0,
                accent_color: "#1ed760".to_string(),
                font_size: 22,
                ..WidgetBox::default()
            },
            notify: WidgetBox {
                enabled: true,
                x: 190.0,
                y: 620.0,
                w: 700.0,
                h: 220.0,
                accent_color: "#fe2c55".to_string(),
                has_bg: false,
                show_border: false,
                ..WidgetBox::default()
            },
            goal: WidgetBox {
                enabled: true,
                x: 40.0,
                y: 120.0,
                w: 520.0,
                h: 90.0,
                accent_color: "#fe2c55".to_string(),
                font_size: 20,
                ..WidgetBox::default()
            },
            latest_follower: WidgetBox {
                enabled: false,
                x: 580.0,
                y: 120.0,
                w: 440.0,
                h: 70.0,
                accent_color: "#1ed760".to_string(),
                font_size: 20,
                ..WidgetBox::default()
            },
            alerts: AlertsConfig::default(),
            extra_goals: Vec::new(),
            extra_top_tiers: Vec::new(),
            addon_widgets: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayStyleConfig {
    pub accent_color: String,
    pub bg_opacity: u8,
    pub font_size: u8,
    pub border_radius: u8,
    pub show_border: bool,
}

impl Default for OverlayStyleConfig {
    fn default() -> Self {
        Self {
            accent_color: "#fe2c55".to_string(),
            bg_opacity: 92,
            font_size: 13,
            border_radius: 12,
            show_border: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverlayScene {
    pub name: String,
    pub canvas: OverlayCanvasConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub language: String,
    pub preset_name: String,
    pub spotify: SpotifyConfig,
    pub tiktok: TikTokConfig,
    pub rules: RulesConfig,
    pub tts: TtsConfig,
    pub goal: GoalConfig,
    pub overlay_style: OverlayStyleConfig,
    pub overlay_canvas: OverlayCanvasConfig,
    pub overlay_scenes: Vec<OverlayScene>,
    pub active_overlay_scene: String,
    pub custom_view: CustomViewConfig,
    pub disabled_addons: Vec<String>,
    pub theme_overrides: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AddonManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub script: String,
    pub max_instances: usize,
    pub enabled: bool,
    pub script_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SpotifyTokens {
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub token_expires_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueItem {
    pub id: String,
    pub turn: u32,
    pub title: String,
    pub artist: String,
    pub duration_sec: u64,
    pub duration_str: String,
    pub uri: String,
    pub explicit: bool,
    pub requester_id: String,
    pub requester_name: String,
    pub status: String, // "On Queue", "Playing", "Played", "Skipped", "Banned"
    #[serde(default)]
    pub also_requested_by: Vec<String>,
    #[serde(default)]
    pub already_played_in_stream: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BannedSong {
    pub uri: String,
    pub title: String,
    pub artist: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutedUser {
    pub user_id: String,
    pub nickname: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TtsModeration {
    pub banned_words: Vec<String>,
    pub muted_users: Vec<MutedUser>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackState {
    pub device: String,
    pub is_playing: bool,
    pub track_name: String,
    pub artists: String,
    pub uri: String,
    pub explicit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GifterStat {
    pub user_id: String,
    pub nickname: String,
    pub coins: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GiftBanner {
    pub id: String,
    pub nickname: String,
    pub gift: String,
    pub count: u64,
    pub coins: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub kind: String, // "chat", "gift", "follow", "sub"
    pub user_id: String,
    pub nickname: String,
    pub text: String,
    pub time: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StreamStats {
    pub total_coins: u64,
    pub viewers: u64,
    pub new_followers: u64,
    pub likes: u64,
    pub top_gifters: Vec<GifterStat>,
    pub pinned_gifts: Vec<GiftBanner>,
    #[serde(default)]
    pub top_likes: Vec<GifterStat>,
    #[serde(default)]
    pub top_watch_time: Vec<GifterStat>,
    #[serde(default)]
    pub top_overall: Vec<GifterStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverlayNotification {
    pub id: String,
    pub kind: String, // "follow", "gift", "sub"
    pub title: String,
    pub subtitle: String,
    pub name: String,
    pub gift: String,
    pub count: u64,
    pub coins: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateSnapshot {
    pub config: AppConfig,
    pub spotify_authenticated: bool,
    pub playback: Option<PlaybackState>,
    pub tiktok_running: bool,
    pub tiktok_connected: bool,
    pub tiktok_status: String,
    pub queue: Vec<QueueItem>,
    pub history: Vec<QueueItem>,
    pub banned_songs: Vec<BannedSong>,
    pub banned_words_text: String,
    pub muted_users: Vec<MutedUser>,
    pub chat_feed: Vec<ChatMessage>,
    pub stats: StreamStats,
    pub latest_follower: String,
    pub logs: Vec<String>,
}
