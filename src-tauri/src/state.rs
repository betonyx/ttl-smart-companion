use crate::models::{
    AppConfig, BannedSong, ChatMessage, GiftBanner, GifterStat, OverlayNotification,
    OverlayScene, PlaybackState, QueueItem, StateSnapshot, StreamStats,
};
use crate::spotify::{SpotifyClient, TrackInfo};
use crate::tts_engine::TtsEngine;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::Mutex;

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn time_hhmmss() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        % 86400;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{:02}:{:02}:{:02}", h, m, s)
}

#[derive(Clone)]
pub(crate) struct PendingGiftStreak {
    seq: u64,
    user_id: String,
    nickname: String,
    gift: String,
    count: u64,
    coins: u64,
}

pub struct InnerState {
    pub config: AppConfig,
    pub config_path: PathBuf,
    pub banned_path: PathBuf,
    pub app_dir: PathBuf,

    pub queue: Vec<QueueItem>,
    pub history: Vec<QueueItem>,
    pub next_turn: u32,
    pub current_playing_id: Option<String>,
    pub last_detected_uri: Option<String>,
    pub pending_skip_tokens: HashMap<String, usize>,

    pub banned_songs: Vec<BannedSong>,
    pub user_active_requests: HashMap<String, HashSet<String>>,
    pub donor_credits: HashMap<String, usize>,
    pub in_flight: HashSet<(String, String)>,
    pub recent_requests: HashMap<(String, String), f64>,

    pub playback: Option<PlaybackState>,
    pub spotify_authenticated: bool,

    pub tiktok_running: bool,
    pub tiktok_connected: bool,
    pub tiktok_status: String,

    pub chat_feed: VecDeque<ChatMessage>,
    pub stats: StreamStats,
    pub gifter_totals: HashMap<String, (String, u64)>,
    pub like_totals: HashMap<String, (String, u64)>,
    pub viewer_first_seen: HashMap<String, (String, f64)>,
    pub gift_streaks: HashMap<(String, String), PendingGiftStreak>,
    pub streak_seq: u64,

    pub notify_queue: VecDeque<OverlayNotification>,
    pub notify_busy: bool,
    pub active_notification: Option<OverlayNotification>,
    pub latest_follower: String,
    pub goal_alert_fired_target: Option<u64>,

    pub logs: VecDeque<String>,
}

pub struct AppState {
    pub app_dir: PathBuf,
    pub inner: Arc<Mutex<InnerState>>,
    pub spotify: Arc<SpotifyClient>,
    pub tts: Arc<TtsEngine>,
    pub tiktok_child: Arc<Mutex<Option<Child>>>,
}

impl AppState {
    pub fn new(app_dir: PathBuf) -> Self {
        let config_path = app_dir.join("config.json");
        let tokens_path = app_dir.join("tokens.json");
        let banned_path = app_dir.join("banned_songs.json");
        let tts_mod_path = app_dir.join("tts_moderation.json");

        let mut config: AppConfig = if config_path.exists() {
            std::fs::read_to_string(&config_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            AppConfig::default()
        };
        if config.overlay_scenes.is_empty() {
            config.overlay_scenes.push(OverlayScene {
                name: "Default".to_string(),
                canvas: config.overlay_canvas.clone(),
            });
            config.active_overlay_scene = "Default".to_string();
        }

        let banned_songs: Vec<BannedSong> = if banned_path.exists() {
            std::fs::read_to_string(&banned_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let tts = Arc::new(TtsEngine::new(tts_mod_path));
        tts.update_audio_params(&config.tts);

        let spotify = Arc::new(SpotifyClient::new(tokens_path));

        let inner = InnerState {
            config,
            config_path,
            banned_path,
            app_dir: app_dir.clone(),
            queue: Vec::new(),
            history: Vec::new(),
            next_turn: 1,
            current_playing_id: None,
            last_detected_uri: None,
            pending_skip_tokens: HashMap::new(),
            banned_songs,
            user_active_requests: HashMap::new(),
            donor_credits: HashMap::new(),
            in_flight: HashSet::new(),
            recent_requests: HashMap::new(),
            playback: None,
            spotify_authenticated: false,
            tiktok_running: false,
            tiktok_connected: false,
            tiktok_status: "Offline".to_string(),
            chat_feed: VecDeque::with_capacity(120),
            stats: StreamStats::default(),
            gifter_totals: HashMap::new(),
            like_totals: HashMap::new(),
            viewer_first_seen: HashMap::new(),
            gift_streaks: HashMap::new(),
            streak_seq: 0,
            notify_queue: VecDeque::new(),
            notify_busy: false,
            active_notification: None,
            latest_follower: String::new(),
            goal_alert_fired_target: None,
            logs: VecDeque::with_capacity(120),
        };

        let _ = std::fs::create_dir_all(app_dir.join("overlay_assets"));
        Self {
            app_dir,
            inner: Arc::new(Mutex::new(inner)),
            spotify,
            tts,
            tiktok_child: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn snapshot(&self, _app: &AppHandle) -> StateSnapshot {
        let auth = self.spotify.is_authenticated().await;
        let mut st = self.inner.lock().await;
        st.spotify_authenticated = auth;
        let log_skip = st.logs.len().saturating_sub(40);

        StateSnapshot {
            config: st.config.clone(),
            spotify_authenticated: auth,
            playback: st.playback.clone(),
            tiktok_running: st.tiktok_running,
            tiktok_connected: st.tiktok_connected,
            tiktok_status: st.tiktok_status.clone(),
            queue: st.queue.clone(),
            history: st.history.clone(),
            banned_songs: st.banned_songs.clone(),
            banned_words_text: self.tts.get_banned_words_text(),
            muted_users: self.tts.get_muted_users(),
            chat_feed: st.chat_feed.iter().cloned().collect(),
            stats: st.stats.clone(),
            latest_follower: st.latest_follower.clone(),
            logs: st.logs.iter().skip(log_skip).cloned().collect(),
        }
    }

    pub async fn emit_state(&self, app: &AppHandle) {
        let snap = self.snapshot(app).await;
        let _ = app.emit("state-updated", &snap);
    }

    pub async fn push_log(&self, msg: String) {
        let mut st = self.inner.lock().await;
        if st.logs.len() >= 120 {
            st.logs.pop_front();
        }
        st.logs.push_back(format!("[{}] {}", time_hhmmss(), msg));
    }

    pub async fn save_config(&self, app: &AppHandle, new_cfg: AppConfig, banned_words_text: Option<String>) {
        self.tts.update_audio_params(&new_cfg.tts);
        if let Some(bw) = banned_words_text {
            self.tts.set_banned_words_text(&bw);
        }
        let path = {
            let mut st = self.inner.lock().await;
            st.config = new_cfg.clone();
            st.config_path.clone()
        };
        if let Ok(json) = serde_json::to_string_pretty(&new_cfg) {
            let _ = tokio::fs::write(path, json).await;
        }
        self.emit_state(app).await;
    }

    async fn save_banned(path: PathBuf, list: Vec<BannedSong>) {
        if let Ok(json) = serde_json::to_string_pretty(&list) {
            let _ = tokio::fs::write(path, json).await;
        }
    }

    pub async fn process_song_request(
        &self,
        app: &AppHandle,
        user_id: String,
        nickname: String,
        query: String,
        bypass_rules: bool,
    ) -> Result<(), String> {
        let clean_query = query.trim().to_string();
        if clean_query.is_empty() {
            return Err("Empty query".to_string());
        }
        let qkey = clean_query.to_lowercase();
        let req_key = (user_id.clone(), qkey.clone());
        let cooldown = if bypass_rules { 1.5 } else { 6.0 };

        let cfg = {
            let mut st = self.inner.lock().await;
            let now = now_secs();
            st.recent_requests.retain(|_, ts| now - *ts < 30.0);
            if st.in_flight.contains(&req_key) {
                return Err("Duplicate request".to_string());
            }
            if let Some(last) = st.recent_requests.get(&req_key) {
                if now - *last < cooldown {
                    return Err("Duplicate request".to_string());
                }
            }
            st.in_flight.insert(req_key.clone());
            st.config.clone()
        };

        let result = self
            .process_song_request_inner(app, &cfg, &user_id, &nickname, &clean_query, bypass_rules)
            .await;

        {
            let mut st = self.inner.lock().await;
            st.in_flight.remove(&req_key);
            if result.is_ok() {
                st.recent_requests.insert(req_key, now_secs());
            }
        }
        self.emit_state(app).await;
        result
    }

    async fn process_song_request_inner(
        &self,
        _app: &AppHandle,
        cfg: &AppConfig,
        user_id: &str,
        nickname: &str,
        clean_query: &str,
        bypass_rules: bool,
    ) -> Result<(), String> {
        let track: TrackInfo = match self.spotify.search_track(&cfg.spotify, clean_query).await {
            Ok(t) => t,
            Err(e) => {
                self.push_log(format!("❌ '{}' not found: {}", clean_query, e)).await;
                return Err(e);
            }
        };

        let req_id = uuid::Uuid::new_v4().to_string()[..8].to_string();
        let mut already_played_in_stream = false;
        {
            let mut st = self.inner.lock().await;
            if cfg.rules.prevent_duplicates {
                if let Some(existing) = st.queue.iter_mut().find(|q| q.uri == track.uri) {
                    let nick_l = nickname.to_lowercase();
                    let already_listed = existing.requester_name.to_lowercase() == nick_l
                        || existing.also_requested_by.iter().any(|u| u.to_lowercase() == nick_l);
                    if !already_listed {
                        existing.also_requested_by.push(nickname.to_string());
                    }
                    drop(st);
                    self.push_log(format!("🔁 '{}' already in queue — added @{} to requesters", track.name, nickname)).await;
                    return Ok(());
                }
            }
            if let Some(hist) = st.history.iter_mut().find(|h| h.uri == track.uri) {
                already_played_in_stream = true;
                if cfg.rules.prevent_stream_repeats && !bypass_rules {
                    let nick_l = nickname.to_lowercase();
                    let already_listed = hist.requester_name.to_lowercase() == nick_l
                        || hist.also_requested_by.iter().any(|u| u.to_lowercase() == nick_l);
                    if !already_listed {
                        hist.also_requested_by.push(nickname.to_string());
                    }
                    drop(st);
                    self.push_log(format!("⏮️ '{}' already played this stream — skipped for @{}", track.name, nickname)).await;
                    return Ok(());
                }
            }
            if !bypass_rules {
                if st.banned_songs.iter().any(|b| b.uri == track.uri) {
                    let msg = format!("⛔ Rejected '{}': Blacklisted", track.name);
                    drop(st);
                    self.push_log(msg.clone()).await;
                    return Err(msg);
                }
                if cfg.rules.donor_only {
                    let creds = st.donor_credits.get(user_id).copied().unwrap_or(0);
                    if creds == 0 {
                        let msg = format!("⛔ Rejected '{}' for @{}: Donors only", track.name, nickname);
                        drop(st);
                        self.push_log(msg.clone()).await;
                        return Err(msg);
                    }
                }
                let active_count = st.user_active_requests.get(user_id).map(|s| s.len()).unwrap_or(0);
                if active_count >= cfg.rules.max_songs_per_user {
                    let msg = format!("⛔ Rejected '{}' for @{}: Max {}/{} songs", track.name, nickname, active_count, cfg.rules.max_songs_per_user);
                    drop(st);
                    self.push_log(msg.clone()).await;
                    return Err(msg);
                }
                if track.duration_sec > cfg.rules.max_duration_seconds {
                    let msg = format!("⛔ Rejected '{}': Too long ({}s)", track.name, track.duration_sec);
                    drop(st);
                    self.push_log(msg.clone()).await;
                    return Err(msg);
                }
                if cfg.rules.filter_explicit && track.explicit {
                    let msg = format!("⛔ Rejected '{}': Explicit track blocked", track.name);
                    drop(st);
                    self.push_log(msg.clone()).await;
                    return Err(msg);
                }
                if cfg.rules.donor_only {
                    if let Some(c) = st.donor_credits.get_mut(user_id) {
                        *c = c.saturating_sub(1);
                    }
                }
                st.user_active_requests
                    .entry(user_id.to_string())
                    .or_default()
                    .insert(req_id.clone());
            }
        }

        if let Err(e) = self.spotify.add_to_queue(&cfg.spotify, &track.uri).await {
            if !bypass_rules {
                let mut st = self.inner.lock().await;
                if let Some(set) = st.user_active_requests.get_mut(user_id) {
                    set.remove(&req_id);
                }
            }
            self.push_log(format!("⚠️ Spotify queue failed: {}", e)).await;
            return Err(e);
        }

        let dur_str = format!("{}:{:02}", track.duration_sec / 60, track.duration_sec % 60);
        let turn_num = {
            let mut st = self.inner.lock().await;
            let t = st.next_turn;
            st.next_turn += 1;
            st.queue.push(QueueItem {
                id: req_id,
                turn: t,
                title: track.name.clone(),
                artist: track.artists.clone(),
                duration_sec: track.duration_sec,
                duration_str: dur_str.clone(),
                uri: track.uri,
                explicit: track.explicit,
                requester_id: user_id.to_string(),
                requester_name: nickname.to_string(),
                status: "On Queue".to_string(),
                also_requested_by: Vec::new(),
                already_played_in_stream,
            });
            t
        };

        self.push_log(format!("✅ #{} Queued '{}' [{}] for {}", turn_num, track.name, dur_str, nickname)).await;
        Ok(())
    }

    pub async fn skip_songs(&self, app: &AppHandle, ids: Vec<String>) {
        let id_set: HashSet<String> = ids.into_iter().collect();
        let (need_skip, cfg) = {
            let mut st = self.inner.lock().await;
            let mut remaining = Vec::new();
            let mut skipped = Vec::new();
            let mut need_spotify_skip = false;

            let old_queue = std::mem::take(&mut st.queue);
            for mut item in old_queue {
                if id_set.contains(&item.id) {
                    if let Some(set) = st.user_active_requests.get_mut(&item.requester_id) {
                        set.remove(&item.id);
                    }
                    let is_active = st.current_playing_id.as_deref() == Some(&item.id)
                        || (st.current_playing_id.is_none()
                            && st.last_detected_uri.as_deref() == Some(&item.uri));
                    if st.current_playing_id.as_deref() == Some(&item.id) {
                        st.current_playing_id = None;
                    }
                    if is_active {
                        need_spotify_skip = true;
                    } else {
                        *st.pending_skip_tokens.entry(item.uri.clone()).or_insert(0) += 1;
                    }
                    item.status = "Skipped".to_string();
                    skipped.push(item);
                } else {
                    remaining.push(item);
                }
            }
            st.queue = remaining;
            for item in skipped.into_iter().rev() {
                st.history.insert(0, item);
            }
            if st.history.len() > 60 {
                st.history.truncate(60);
            }
            (need_spotify_skip, st.config.spotify.clone())
        };

        if need_skip {
            let _ = self.spotify.skip_to_next(&cfg).await;
        }
        self.emit_state(app).await;
    }

    pub async fn toggle_spotify_playback(&self, app: &AppHandle) -> Result<(), String> {
        let (cfg, is_playing) = {
            let st = self.inner.lock().await;
            (
                st.config.spotify.clone(),
                st.playback.as_ref().map(|p| p.is_playing).unwrap_or(false),
            )
        };
        self.spotify.toggle_playback(&cfg, is_playing).await?;
        {
            let mut st = self.inner.lock().await;
            if let Some(ref mut pb) = st.playback {
                pb.is_playing = !is_playing;
            }
        }
        self.emit_state(app).await;
        Ok(())
    }

    pub async fn next_spotify_track(&self, app: &AppHandle) -> Result<(), String> {
        let cfg = {
            let st = self.inner.lock().await;
            st.config.spotify.clone()
        };
        self.spotify.skip_to_next(&cfg).await?;
        self.emit_state(app).await;
        Ok(())
    }

    pub async fn ban_songs(&self, app: &AppHandle, ids: Vec<String>, source: String) {
        let id_set: HashSet<String> = ids.into_iter().collect();
        let (need_skip, cfg, banned_path, banned_list) = {
            let mut st = self.inner.lock().await;
            let mut need_spotify_skip = false;
            let mut new_bans = Vec::new();

            if source == "active" {
                let mut remaining = Vec::new();
                let mut banned_items = Vec::new();
                let old_queue = std::mem::take(&mut st.queue);
            for mut item in old_queue {
                    if id_set.contains(&item.id) {
                        if let Some(set) = st.user_active_requests.get_mut(&item.requester_id) {
                            set.remove(&item.id);
                        }
                        let is_active = st.current_playing_id.as_deref() == Some(&item.id)
                            || st.last_detected_uri.as_deref() == Some(&item.uri);
                        if st.current_playing_id.as_deref() == Some(&item.id) {
                            st.current_playing_id = None;
                        }
                        if is_active {
                            need_spotify_skip = true;
                        }
                        item.status = "Banned".to_string();
                        new_bans.push(BannedSong {
                            uri: item.uri.clone(),
                            title: item.title.clone(),
                            artist: item.artist.clone(),
                        });
                        banned_items.push(item);
                    } else {
                        remaining.push(item);
                    }
                }
                st.queue = remaining;
                for item in banned_items.into_iter().rev() {
                    st.history.insert(0, item);
                }
            } else {
                for item in st.history.iter_mut() {
                    if id_set.contains(&item.id) {
                        item.status = "Banned".to_string();
                        new_bans.push(BannedSong {
                            uri: item.uri.clone(),
                            title: item.title.clone(),
                            artist: item.artist.clone(),
                        });
                    }
                }
            }

            for b in new_bans {
                if !st.banned_songs.iter().any(|x| x.uri == b.uri) {
                    st.banned_songs.push(b);
                }
            }
            (
                need_spotify_skip,
                st.config.spotify.clone(),
                st.banned_path.clone(),
                st.banned_songs.clone(),
            )
        };

        Self::save_banned(banned_path, banned_list).await;
        if need_skip {
            let _ = self.spotify.skip_to_next(&cfg).await;
        }
        self.emit_state(app).await;
    }

    pub async fn unban_song(&self, app: &AppHandle, uri: String) {
        let (banned_path, banned_list) = {
            let mut st = self.inner.lock().await;
            st.banned_songs.retain(|b| b.uri != uri);
            (st.banned_path.clone(), st.banned_songs.clone())
        };
        Self::save_banned(banned_path, banned_list).await;
        self.emit_state(app).await;
    }

    pub async fn clear_queue(&self, app: &AppHandle) {
        {
            let mut st = self.inner.lock().await;
            let old_queue = std::mem::take(&mut st.queue);
            for mut item in old_queue {
                if let Some(set) = st.user_active_requests.get_mut(&item.requester_id) {
                    set.remove(&item.id);
                }
                *st.pending_skip_tokens.entry(item.uri.clone()).or_insert(0) += 1;
                item.status = "Skipped".to_string();
                st.history.insert(0, item);
            }
            st.current_playing_id = None;
            st.next_turn = 1; // Reset turn counter to #1 on Clear Queue!
        }
        self.push_log("🧹 Queue cleared (turn counter reset to #1)".to_string()).await;
        self.emit_state(app).await;
    }

    pub async fn clear_history(&self, app: &AppHandle) {
        {
            let mut st = self.inner.lock().await;
            st.history.clear();
        }
        self.emit_state(app).await;
    }

    pub async fn sync_playback_tick(&self, app: &AppHandle) {
        let cfg = { self.inner.lock().await.config.spotify.clone() };
        if !self.spotify.is_authenticated().await {
            let mut st = self.inner.lock().await;
            st.playback = None;
            st.spotify_authenticated = false;
            return;
        }

        let pb = self.spotify.get_current_playback(&cfg).await;
        let mut need_skip = false;
        let mut changed = false;

        {
            let mut st = self.inner.lock().await;
            st.spotify_authenticated = true;
            let prev_uri = st.playback.as_ref().map(|p| p.uri.clone());
            let new_uri = pb.as_ref().map(|p| p.uri.clone());
            if prev_uri != new_uri {
                changed = true;
            }
            st.playback = pb.clone();

            if let Some(ref current_pb) = pb {
                if !current_pb.uri.is_empty() {
                    st.last_detected_uri = Some(current_pb.uri.clone());
                    if st.banned_songs.iter().any(|b| b.uri == current_pb.uri) {
                        need_skip = true;
                    } else if let Some(cnt) = st.pending_skip_tokens.get_mut(&current_pb.uri) {
                        if *cnt > 0 {
                            *cnt -= 1;
                            if *cnt == 0 {
                                st.pending_skip_tokens.remove(&current_pb.uri);
                            }
                            need_skip = true;
                        }
                    } else {
                        let matched_id = st
                            .queue
                            .iter()
                            .find(|q| q.uri == current_pb.uri)
                            .map(|q| q.id.clone());

                        if let Some(mid) = matched_id {
                            if st.current_playing_id.as_deref() != Some(&mid) {
                                if let Some(prev_id) = st.current_playing_id.take() {
                                    Self::finish_song_locked(&mut st, &prev_id);
                                }
                                if let Some(item) = st.queue.iter_mut().find(|q| q.id == mid) {
                                    item.status = "Playing".to_string();
                                }
                                st.current_playing_id = Some(mid);
                                changed = true;
                            }
                        } else if let Some(prev_id) = st.current_playing_id.take() {
                            Self::finish_song_locked(&mut st, &prev_id);
                            changed = true;
                        }
                    }
                }
            }
        }

        if need_skip {
            let _ = self.spotify.skip_to_next(&cfg).await;
        }
        if changed {
            self.emit_state(app).await;
        }
    }

    fn finish_song_locked(st: &mut InnerState, song_id: &str) {
        if let Some(pos) = st.queue.iter().position(|q| q.id == song_id) {
            let mut finished = st.queue.remove(pos);
            finished.status = "Played".to_string();
            if let Some(set) = st.user_active_requests.get_mut(&finished.requester_id) {
                set.remove(&finished.id);
            }
            st.history.insert(0, finished);
            if st.history.len() > 60 {
                st.history.truncate(60);
            }
        }
    }

    pub async fn enqueue_notification(&self, app: &AppHandle, notif: OverlayNotification) {
        let should_start = {
            let mut st = self.inner.lock().await;
            st.notify_queue.push_back(notif);
            if !st.notify_busy {
                st.notify_busy = true;
                true
            } else {
                false
            }
        };

        if should_start {
            let inner_arc = Arc::clone(&self.inner);
            let app_clone = app.clone();
            tokio::spawn(async move {
                loop {
                    let next_item = {
                        let mut st = inner_arc.lock().await;
                        st.notify_queue.pop_front()
                    };
                    match next_item {
                        Some(n) => {
                            let wait_ms = {
                                let mut st = inner_arc.lock().await;
                                st.active_notification = Some(n.clone());
                                let rule = match n.kind.as_str() {
                                    "follow" => &st.config.overlay_canvas.alerts.follow,
                                    "sub" => &st.config.overlay_canvas.alerts.sub,
                                    "goal_reached" => &st.config.overlay_canvas.alerts.goal_reached,
                                    _ => &st.config.overlay_canvas.alerts.gift,
                                };
                                let total_sec = rule.duration_sec.clamp(0.5, 90.0)
                                    + rule.anim_sec.clamp(0.0, 3.0);
                                (total_sec * 1000.0) as u64
                            };
                            let _ = app_clone.emit("notify-event", &n);
                            tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
                            {
                                let mut st = inner_arc.lock().await;
                                st.active_notification = None;
                            }
                            let _ = app_clone.emit("notify-clear", ());
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        }
                        None => {
                            let mut st = inner_arc.lock().await;
                            st.notify_busy = false;
                            break;
                        }
                    }
                }
            });
        }
    }

    pub async fn handle_tiktok_json(self: &Arc<Self>, app: &AppHandle, val: serde_json::Value) {
        let kind = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "status" => {
                let connected = val.get("connected").and_then(|v| v.as_bool()).unwrap_or(false);
                let text = val.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
                {
                    let mut st = self.inner.lock().await;
                    st.tiktok_connected = connected;
                    st.tiktok_status = text;
                }
                self.emit_state(app).await;
            }
            "streamer_info" => {
                let fc = val.get("follower_count").and_then(|v| v.as_u64()).unwrap_or(0);
                if fc > 0 {
                    let cfg_clone = {
                        let mut st = self.inner.lock().await;
                        st.config.goal.current_followers = fc;
                        st.config.clone()
                    };
                    self.save_config(app, cfg_clone, None).await;
                }
            }
            "viewers" => {
                let count = val.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                {
                    let mut st = self.inner.lock().await;
                    st.stats.viewers = count;
                }
                self.emit_state(app).await;
            }
            "join" => {
                let uid = val.get("user_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let nick = val.get("nickname").and_then(|v| v.as_str()).unwrap_or(&uid).to_string();
                if !uid.is_empty() {
                    let mut st = self.inner.lock().await;
                    let now = now_secs();
                    st.viewer_first_seen.entry(uid).or_insert((nick, now));
                    Self::recompute_top_tiers(&mut st, now);
                }
                self.emit_state(app).await;
            }
            "room_ranks" => {
                if let Some(arr) = val.get("ranks").and_then(|v| v.as_array()) {
                    let mut top = Vec::new();
                    for item in arr.iter().take(3) {
                        let uid = item.get("user_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let nick = item.get("nickname").and_then(|v| v.as_str()).unwrap_or(&uid).to_string();
                        let score = item.get("coins").and_then(|v| v.as_u64()).unwrap_or(0);
                        if !nick.is_empty() {
                            top.push(GifterStat { user_id: uid, nickname: nick, coins: score });
                        }
                    }
                    if !top.is_empty() {
                        let mut st = self.inner.lock().await;
                        st.stats.top_overall = top;
                    }
                    self.emit_state(app).await;
                }
            }
            "like" => {
                let count = val.get("count").and_then(|v| v.as_u64()).unwrap_or(1);
                let total = val.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
                let uid = val.get("user_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let nick = val.get("nickname").and_then(|v| v.as_str()).unwrap_or(&uid).to_string();
                {
                    let mut st = self.inner.lock().await;
                    if total > st.stats.likes {
                        st.stats.likes = total;
                    } else {
                        st.stats.likes += count;
                    }
                    if !uid.is_empty() {
                        let now = now_secs();
                        st.viewer_first_seen.entry(uid.clone()).or_insert((nick.clone(), now));
                        let e = st.like_totals.entry(uid).or_insert((nick.clone(), 0));
                        e.0 = nick;
                        e.1 += count;
                        Self::recompute_top_tiers(&mut st, now);
                    }
                }
                self.emit_state(app).await;
            }
            "follow" => {
                let uid = val.get("user_id").and_then(|v| v.as_str()).unwrap_or("anon").to_string();
                let nick = val.get("nickname").and_then(|v| v.as_str()).unwrap_or(&uid).to_string();
                let (alert_enabled, alert_tts, alert_msg, max_q, reached_info) = {
                    let mut st = self.inner.lock().await;
                    st.stats.new_followers += 1;
                    st.config.goal.current_followers += 1;
                    st.latest_follower = nick.clone();
                    if st.chat_feed.len() >= 120 {
                        st.chat_feed.pop_front();
                    }
                    st.chat_feed.push_back(ChatMessage {
                        id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                        kind: "follow".to_string(),
                        user_id: uid,
                        nickname: nick.clone(),
                        text: "started following!".to_string(),
                        time: time_hhmmss(),
                    });
                    let reached_info = if st.config.goal.follower_goal > 0
                        && st.config.goal.current_followers >= st.config.goal.follower_goal
                        && st.goal_alert_fired_target != Some(st.config.goal.follower_goal)
                    {
                        st.goal_alert_fired_target = Some(st.config.goal.follower_goal);
                        let gr = &st.config.overlay_canvas.alerts.goal_reached;
                        Some((gr.enabled, gr.tts_enabled, gr.message.clone(), st.config.goal.current_followers))
                    } else {
                        None
                    };
                    let r = &st.config.overlay_canvas.alerts.follow;
                    (r.enabled, r.tts_enabled, r.message.clone(), st.config.tts.max_queue_size, reached_info)
                };
                if alert_tts {
                    let phrase = alert_msg.replace("{name}", &nick);
                    self.tts.enqueue_raw(phrase, max_q);
                }
                if alert_enabled {
                    self.enqueue_notification(
                        app,
                        OverlayNotification {
                            id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                            kind: "follow".to_string(),
                            title: format!("+1 Follower: {}", nick),
                            subtitle: "Welcome to the stream!".to_string(),
                            name: nick.clone(),
                            gift: String::new(),
                            count: 1,
                            coins: 0,
                        },
                    )
                    .await;
                }
                if let Some((g_en, g_tts, g_msg, g_count)) = reached_info {
                    if g_tts {
                        let phrase = g_msg.replace("{name}", &nick).replace("{count}", &g_count.to_string());
                        self.tts.enqueue_raw(phrase, max_q);
                    }
                    if g_en {
                        self.enqueue_notification(
                            app,
                            OverlayNotification {
                                id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                                kind: "goal_reached".to_string(),
                                title: format!("Goal Reached: {}!", g_count),
                                subtitle: "Follower Goal Completed!".to_string(),
                                name: nick.clone(),
                                gift: String::new(),
                                count: g_count,
                                coins: 0,
                            },
                        )
                        .await;
                    }
                }
                self.emit_state(app).await;
            }
            "goal_reached" => {
                let (g_en, g_tts, g_msg, g_count, max_q, lf) = {
                    let st = self.inner.lock().await;
                    let gr = &st.config.overlay_canvas.alerts.goal_reached;
                    let cnt = st.config.goal.follower_goal.max(st.config.goal.current_followers);
                    let lf = if st.latest_follower.is_empty() { "Community".to_string() } else { st.latest_follower.clone() };
                    (gr.enabled, gr.tts_enabled, gr.message.clone(), cnt, st.config.tts.max_queue_size, lf)
                };
                if g_tts {
                    let phrase = g_msg.replace("{name}", &lf).replace("{count}", &g_count.to_string());
                    self.tts.enqueue_raw(phrase, max_q);
                }
                if g_en {
                    self.enqueue_notification(
                        app,
                        OverlayNotification {
                            id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                            kind: "goal_reached".to_string(),
                            title: format!("Goal Reached: {}!", g_count),
                            subtitle: "Follower Goal Completed!".to_string(),
                            name: lf,
                            gift: String::new(),
                            count: g_count,
                            coins: 0,
                        },
                    )
                    .await;
                }
                self.emit_state(app).await;
            }
            "subscribe" => {
                let uid = val.get("user_id").and_then(|v| v.as_str()).unwrap_or("anon").to_string();
                let nick = val.get("nickname").and_then(|v| v.as_str()).unwrap_or(&uid).to_string();
                let (alert_enabled, alert_tts, alert_msg, max_q) = {
                    let mut st = self.inner.lock().await;
                    if st.chat_feed.len() >= 120 {
                        st.chat_feed.pop_front();
                    }
                    st.chat_feed.push_back(ChatMessage {
                        id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                        kind: "sub".to_string(),
                        user_id: uid,
                        nickname: nick.clone(),
                        text: "subscribed!".to_string(),
                        time: time_hhmmss(),
                    });
                    let r = &st.config.overlay_canvas.alerts.sub;
                    (r.enabled, r.tts_enabled, r.message.clone(), st.config.tts.max_queue_size)
                };
                if alert_tts {
                    let phrase = alert_msg.replace("{name}", &nick);
                    self.tts.enqueue_raw(phrase, max_q);
                }
                if alert_enabled {
                    self.enqueue_notification(
                        app,
                        OverlayNotification {
                            id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                            kind: "sub".to_string(),
                            title: format!("New Subscriber: {}", nick),
                            subtitle: "Thank you for subscribing!".to_string(),
                            name: nick.clone(),
                            gift: String::new(),
                            count: 1,
                            coins: 0,
                        },
                    )
                    .await;
                }
                self.emit_state(app).await;
            }
            "comment" => {
                let uid = val.get("user_id").and_then(|v| v.as_str()).unwrap_or("anon").to_string();
                let nick = val.get("nickname").and_then(|v| v.as_str()).unwrap_or(&uid).to_string();
                let text = val.get("text").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                if text.is_empty() {
                    return;
                }

                let (cmd_prefix_str, tts_cfg) = {
                    let mut st = self.inner.lock().await;
                    if st.chat_feed.len() >= 120 {
                        st.chat_feed.pop_front();
                    }
                    st.chat_feed.push_back(ChatMessage {
                        id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                        kind: "chat".to_string(),
                        user_id: uid.clone(),
                        nickname: nick.clone(),
                        text: text.clone(),
                        time: time_hhmmss(),
                    });
                    (st.config.tiktok.command_prefix.clone(), st.config.tts.clone())
                };

                self.tts.process_comment(&tts_cfg, &uid, &nick, &text);

                let trimmed = text.trim_start();
                let lower = trimmed.to_lowercase();
                for prefix in cmd_prefix_str.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) {
                    if let Some(rest) = lower.strip_prefix(&prefix) {
                        if rest.starts_with(char::is_whitespace) {
                            let query: String = trimmed.chars().skip(prefix.chars().count()).collect::<String>().trim().to_string();
                            if !query.is_empty() {
                                let this = Arc::clone(self);
                                let app_c = app.clone();
                                let u = uid.clone();
                                let n = nick.clone();
                                tokio::spawn(async move {
                                    let _ = this.process_song_request(&app_c, u, n, query, false).await;
                                });
                            }
                            break;
                        }
                    }
                }
                self.emit_state(app).await;
            }
            "gift" => {
                let uid = val.get("user_id").and_then(|v| v.as_str()).unwrap_or("anon").to_string();
                let nick = val.get("nickname").and_then(|v| v.as_str()).unwrap_or(&uid).to_string();
                let gift_name = val.get("gift").and_then(|v| v.as_str()).unwrap_or("Gift").to_string();
                let coins = val.get("coins").and_then(|v| v.as_u64()).unwrap_or(1);
                let repeat_count = val.get("repeat_count").and_then(|v| v.as_u64()).unwrap_or(1);
                let total_coins = coins * repeat_count;

                self.tts.register_donor(&uid);

                let (seq, delay, key) = {
                    let mut st = self.inner.lock().await;
                    if total_coins >= st.config.rules.min_gift_coins as u64 {
                        *st.donor_credits.entry(uid.clone()).or_insert(0) += 1;
                    }
                    st.streak_seq += 1;
                    let seq = st.streak_seq;
                    let delay = st.config.tts.gift_streak_delay.max(0.3);
                    let key = (uid.clone(), gift_name.clone());
                    let prev = st.gift_streaks.get(&key);
                    let max_count = prev.map(|p| p.count).unwrap_or(0).max(repeat_count);
                    let max_coins = prev.map(|p| p.coins).unwrap_or(0).max(total_coins);

                    st.gift_streaks.insert(
                        key.clone(),
                        PendingGiftStreak {
                            seq,
                            user_id: uid,
                            nickname: nick,
                            gift: gift_name,
                            count: max_count,
                            coins: max_coins,
                        },
                    );
                    (seq, delay, key)
                };

                let this = Arc::clone(self);
                let app_c = app.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs_f64(delay)).await;
                    this.flush_gift_streak(&app_c, key, seq).await;
                });
            }
            _ => {}
        }
    }

    async fn flush_gift_streak(&self, app: &AppHandle, key: (String, String), seq: u64) {
        let (info, tts_cfg, gift_alert) = {
            let mut st = self.inner.lock().await;
            match st.gift_streaks.get(&key) {
                Some(p) if p.seq == seq => {
                    let item = st.gift_streaks.remove(&key).unwrap();
                    st.stats.total_coins += item.coins;
                    let entry = st
                        .gifter_totals
                        .entry(item.user_id.clone())
                        .or_insert_with(|| (item.nickname.clone(), 0));
                    entry.0 = item.nickname.clone();
                    entry.1 += item.coins;

                    let mut top: Vec<GifterStat> = st
                        .gifter_totals
                        .iter()
                        .map(|(uid, (n, c))| GifterStat {
                            user_id: uid.clone(),
                            nickname: n.clone(),
                            coins: *c,
                        })
                        .collect();
                    top.sort_by_key(|a| std::cmp::Reverse(a.coins));
                    top.truncate(3);
                    st.stats.top_gifters = top;
                    Self::recompute_top_tiers(&mut st, now_secs());

                    st.stats.pinned_gifts.insert(
                        0,
                        GiftBanner {
                            id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                            nickname: item.nickname.clone(),
                            gift: item.gift.clone(),
                            count: item.count,
                            coins: item.coins,
                        },
                    );
                    if st.stats.pinned_gifts.len() > 3 {
                        st.stats.pinned_gifts.truncate(3);
                    }

                    if st.chat_feed.len() >= 120 {
                        st.chat_feed.pop_front();
                    }
                    st.chat_feed.push_back(ChatMessage {
                        id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                        kind: "gift".to_string(),
                        user_id: item.user_id.clone(),
                        nickname: item.nickname.clone(),
                        text: format!("sent {} x{} ({} coins)", item.gift, item.count, item.coins),
                        time: time_hhmmss(),
                    });
                    (
                        item,
                        st.config.tts.clone(),
                        st.config.overlay_canvas.alerts.gift.clone(),
                    )
                }
                _ => return,
            }
        };

        if tts_cfg.enabled && tts_cfg.read_gifts {
            let phrase = tts_cfg
                .gift_template
                .replace("{user}", &info.nickname)
                .replace("{gift}", &info.gift)
                .replace("{count}", &info.count.to_string())
                .replace("{coins}", &info.coins.to_string());
            self.tts.enqueue_raw(phrase, tts_cfg.max_queue_size);
        } else if gift_alert.tts_enabled {
            let phrase = gift_alert
                .message
                .replace("{name}", &info.nickname)
                .replace("{gift}", &info.gift)
                .replace("{count}", &info.count.to_string())
                .replace("{coins}", &info.coins.to_string());
            self.tts.enqueue_raw(phrase, tts_cfg.max_queue_size);
        }

        if gift_alert.enabled {
            self.enqueue_notification(
                app,
                OverlayNotification {
                    id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
                    kind: "gift".to_string(),
                    title: format!("{} sent {} x{}", info.nickname, info.gift, info.count),
                    subtitle: format!("+{} coins", info.coins),
                    name: info.nickname,
                    gift: info.gift,
                    count: info.count,
                    coins: info.coins,
                },
            )
            .await;
        }
        self.emit_state(app).await;
    }

    fn recompute_top_tiers(st: &mut InnerState, now: f64) {
        let mut likes: Vec<GifterStat> = st
            .like_totals
            .iter()
            .map(|(uid, (n, c))| GifterStat {
                user_id: uid.clone(),
                nickname: n.clone(),
                coins: *c,
            })
            .collect();
        likes.sort_by_key(|a| std::cmp::Reverse(a.coins));
        likes.truncate(3);
        st.stats.top_likes = likes;

        let mut watch: Vec<GifterStat> = st
            .viewer_first_seen
            .iter()
            .map(|(uid, (n, ts))| GifterStat {
                user_id: uid.clone(),
                nickname: n.clone(),
                coins: ((now - ts).max(1.0) / 60.0).ceil() as u64,
            })
            .collect();
        watch.sort_by_key(|a| std::cmp::Reverse(a.coins));
        watch.truncate(3);
        st.stats.top_watch_time = watch;

        if st.stats.top_overall.is_empty() {
            let mut scores: HashMap<String, (String, u64)> = HashMap::new();
            for (uid, (n, c)) in &st.gifter_totals {
                let e = scores.entry(uid.clone()).or_insert((n.clone(), 0));
                e.1 += c * 10;
            }
            for (uid, (n, l)) in &st.like_totals {
                let e = scores.entry(uid.clone()).or_insert((n.clone(), 0));
                e.1 += *l;
            }
            for (uid, (n, ts)) in &st.viewer_first_seen {
                let e = scores.entry(uid.clone()).or_insert((n.clone(), 0));
                e.1 += ((now - ts).max(0.0) / 10.0) as u64;
            }
            let mut overall: Vec<GifterStat> = scores
                .into_iter()
                .map(|(uid, (n, s))| GifterStat {
                    user_id: uid,
                    nickname: n,
                    coins: s,
                })
                .collect();
            overall.sort_by_key(|a| std::cmp::Reverse(a.coins));
            overall.truncate(3);
            st.stats.top_overall = overall;
        }
    }

    pub async fn start_tiktok_bridge(self: &Arc<Self>, app: &AppHandle) -> Result<(), String> {
        self.stop_tiktok_bridge(app).await;

        let (username, session_id, bridge_path) = {
            let mut st = self.inner.lock().await;
            if st.config.tiktok.username.trim().is_empty() {
                return Err("TikTok username is required".to_string());
            }
            st.tiktok_running = true;
            st.tiktok_connected = false;
            st.tiktok_status = format!("Starting @{}...", st.config.tiktok.username);
            (
                st.config.tiktok.username.clone(),
                st.config.tiktok.session_id.clone(),
                st.app_dir.join("tiktok_bridge.py"),
            )
        };
        self.emit_state(app).await;

        #[cfg(target_os = "windows")]
        let py_bin = "python";
        #[cfg(not(target_os = "windows"))]
        let py_bin = "python3";
        let mut cmd = tokio::process::Command::new(py_bin);
        cmd.arg(bridge_path)
            .arg(&username)
            .arg(&session_id)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());

        #[cfg(target_os = "windows")]
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW

        let mut child = cmd.spawn().map_err(|e| format!("Failed to start TikTok bridge: {}", e))?;
        let stdout = child.stdout.take().ok_or("Failed to capture bridge stdout")?;
        *self.tiktok_child.lock().await = Some(child);

        let this = Arc::clone(self);
        let app_c = app.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) {
                    this.handle_tiktok_json(&app_c, val).await;
                }
            }
            {
                let mut st = this.inner.lock().await;
                st.tiktok_running = false;
                st.tiktok_connected = false;
                st.tiktok_status = "Offline".to_string();
            }
            this.emit_state(&app_c).await;
        });

        Ok(())
    }

    pub async fn stop_tiktok_bridge(&self, app: &AppHandle) {
        let mut child_guard = self.tiktok_child.lock().await;
        if let Some(mut child) = child_guard.take() {
            let _ = child.kill().await;
        }
        {
            let mut st = self.inner.lock().await;
            st.tiktok_running = false;
            st.tiktok_connected = false;
            st.tiktok_status = "Offline".to_string();
        }
        self.emit_state(app).await;
    }
}
