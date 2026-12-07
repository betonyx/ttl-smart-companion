//! Out-of-process `spotify-queue` starter addon for TTL Smart Companion (SRS Section 5.6).

use std::collections::VecDeque;

use anyhow::Result;
use async_trait::async_trait;
use serde::Serialize;
use tracing::{info, warn};
use ttl_addon_sdk::{AddonConnection, AddonEnv, AddonIncoming, write_scoped_json_atomic};
use ttl_protocol::{CoreEvent, ViewerSnapshot};
use zeroize::Zeroizing;

/// Resolved track metadata from Spotify Web API (or mock/local fallback).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SpotifyTrack {
    uri: String,
    title: String,
    artist: String,
}

/// Abstract Spotify Web API client so offline unit tests can mock HTTP calls cleanly.
#[async_trait]
trait SpotifyClient: Send + Sync {
    async fn search_track(&self, query: &str) -> Result<Option<SpotifyTrack>, String>;
    async fn enqueue_track(&self, uri: &str) -> Result<(), String>;
}

/// Real `reqwest`-backed Spotify Web API client.
struct HttpSpotifyClient {
    http: reqwest::Client,
    token: Option<Zeroizing<String>>,
}

impl HttpSpotifyClient {
    fn new(token: Option<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            token: token
                .filter(|t| !t.trim().is_empty())
                .map(Zeroizing::new),
        }
    }

    fn set_token(&mut self, token: Option<String>) {
        self.token = token
            .filter(|t| !t.trim().is_empty())
            .map(Zeroizing::new);
    }
}

#[async_trait]
impl SpotifyClient for HttpSpotifyClient {
    async fn search_track(&self, query: &str) -> Result<Option<SpotifyTrack>, String> {
        let Some(token) = &self.token else {
            // Offline / unconfigured fallback so Replay & local demos still work.
            return Ok(Some(SpotifyTrack {
                uri: format!("spotify:track:local_{}", query.len()),
                title: query.to_owned(),
                artist: "Local Queue".to_owned(),
            }));
        };

        let resp = self
            .http
            .get("https://api.spotify.com/v1/search")
            .bearer_auth(token.as_str())
            .query(&[("q", query), ("type", "track"), ("limit", "1")])
            .send()
            .await
            .map_err(|e| format!("Spotify search network error: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("Spotify search HTTP {}", resp.status()));
        }

        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("Spotify search JSON error: {e}"))?;

        let Some(item) = body
            .pointer("/tracks/items/0")
            .and_then(|v| v.as_object())
        else {
            return Ok(None);
        };

        let uri = item
            .get("uri")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let title = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(query)
            .to_owned();
        let artist = item
            .get("artists")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|a| a.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown Artist")
            .to_owned();

        if uri.is_empty() {
            return Ok(None);
        }

        Ok(Some(SpotifyTrack { uri, title, artist }))
    }

    async fn enqueue_track(&self, uri: &str) -> Result<(), String> {
        let Some(token) = &self.token else {
            return Ok(());
        };

        let resp = self
            .http
            .post("https://api.spotify.com/v1/me/player/queue")
            .bearer_auth(token.as_str())
            .query(&[("uri", uri)])
            .send()
            .await
            .map_err(|e| format!("Spotify queue network error: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("Spotify queue HTTP {}", resp.status()));
        }
        Ok(())
    }
}

/// Live declarative settings for `spotify-queue`.
#[derive(Debug, Clone)]
struct QueueSettings {
    max_queue_size: usize,
    per_user_limit: usize,
    vip_bypass: bool,
    banlist: Vec<String>,
}

impl Default for QueueSettings {
    fn default() -> Self {
        Self {
            max_queue_size: 20,
            per_user_limit: 2,
            vip_bypass: true,
            banlist: vec!["rickroll".to_owned(), "baby shark".to_owned()],
        }
    }
}

impl QueueSettings {
    fn apply_json(&mut self, val: &serde_json::Value) {
        if let Some(max_q) = val.get("max_queue_size").and_then(|v| v.as_u64()) {
            self.max_queue_size = (max_q as usize).clamp(1, 100);
        }
        if let Some(limit) = val.get("per_user_limit").and_then(|v| v.as_u64()) {
            self.per_user_limit = (limit as usize).clamp(1, 10);
        }
        if let Some(vip) = val.get("vip_bypass").and_then(|v| v.as_bool()) {
            self.vip_bypass = vip;
        }
        if let Some(ban_str) = val.get("banlist").and_then(|v| v.as_str()) {
            self.banlist = ban_str
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
        }
    }

    fn is_banned(&self, text: &str) -> bool {
        let lower = text.to_ascii_lowercase();
        self.banlist.iter().any(|term| lower.contains(term))
    }
}

#[derive(Debug, Clone, Serialize)]
struct QueuedSong {
    track: SpotifyTrack,
    requester_id: String,
    requester_name: String,
    is_vip: bool,
}

#[derive(Debug, Serialize)]
struct QueueOverlayState {
    now_playing: Option<QueuedSong>,
    queue: Vec<QueuedSong>,
}

/// Pure in-memory song queue enforcing caps, banlists, and VIP priority.
#[derive(Debug, Default)]
struct SongQueue {
    now_playing: Option<QueuedSong>,
    queue: VecDeque<QueuedSong>,
}

impl SongQueue {
    async fn handle_request(
        &mut self,
        viewer: &ViewerSnapshot,
        query: &str,
        settings: &QueueSettings,
        spotify: &dyn SpotifyClient,
    ) -> Result<QueuedSong, String> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err("Usage: !sr <song name or artist>".to_owned());
        }
        if settings.is_banned(trimmed) {
            return Err("That song or artist is on the channel banlist.".to_owned());
        }

        let is_vip = viewer.tags.iter().any(|t| t.eq_ignore_ascii_case("vip"))
            || viewer.is_tiktok_mod
            || viewer.is_local_mod_whitelisted;
        let can_bypass = is_vip && settings.vip_bypass;

        if !can_bypass && self.queue.len() >= settings.max_queue_size {
            return Err(format!("Queue is full (max {}).", settings.max_queue_size));
        }

        let user_count = self
            .queue
            .iter()
            .filter(|q| q.requester_id == viewer.user_id.as_str())
            .count();
        if !can_bypass && user_count >= settings.per_user_limit {
            return Err(format!(
                "You already have {} song(s) in the queue (limit {}).",
                user_count, settings.per_user_limit
            ));
        }

        let Some(track) = spotify.search_track(trimmed).await? else {
            return Err(format!("No Spotify track found for '{trimmed}'."));
        };

        if settings.is_banned(&track.title) || settings.is_banned(&track.artist) {
            return Err(format!(
                "'{} — {}' is on the channel banlist.",
                track.title, track.artist
            ));
        }

        spotify.enqueue_track(&track.uri).await?;

        let entry = QueuedSong {
            track,
            requester_id: viewer.user_id.as_str().to_owned(),
            requester_name: viewer.display_name.clone(),
            is_vip,
        };

        if self.now_playing.is_none() {
            self.now_playing = Some(entry.clone());
        } else if can_bypass {
            // Insert after existing VIP entries, ahead of standard viewers.
            let insert_idx = self
                .queue
                .iter()
                .position(|q| !q.is_vip)
                .unwrap_or(self.queue.len());
            self.queue.insert(insert_idx, entry.clone());
        } else {
            self.queue.push_back(entry.clone());
        }

        Ok(entry)
    }

    fn overlay_state(&self) -> QueueOverlayState {
        QueueOverlayState {
            now_playing: self.now_playing.clone(),
            queue: self.queue.iter().cloned().collect(),
        }
    }
}

fn parse_song_command(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    for prefix in ["!sr ", "!rola "] {
        if let Some(rest) = trimmed
            .get(..prefix.len())
            .filter(|p| p.eq_ignore_ascii_case(prefix))
            .and_then(|_| trimmed.get(prefix.len()..))
        {
            return Some(rest.trim());
        }
    }
    None
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let env = AddonEnv::from_process_env()?;
    let mut conn = AddonConnection::connect(&env).await?;
    let mut settings = QueueSettings::default();
    settings.apply_json(&conn.handshake.initial_settings);

    let initial_token = conn
        .handshake
        .initial_settings
        .get("spotify_oauth_token")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var("SPOTIFY_OAUTH_TOKEN").ok());
    let mut spotify = HttpSpotifyClient::new(initial_token);
    let mut song_queue = SongQueue::default();

    let _ = write_scoped_json_atomic(
        conn.client.data_dir(),
        "overlays/queue.json",
        &song_queue.overlay_state(),
    );

    info!(
        max_queue = settings.max_queue_size,
        per_user = settings.per_user_limit,
        "spotify-queue ready"
    );

    while let Some(msg) = conn.incoming_rx.recv().await {
        match msg {
            AddonIncoming::SettingsUpdated(val) => {
                settings.apply_json(&val);
                if let Some(tok) = val.get("spotify_oauth_token").and_then(|v| v.as_str()) {
                    spotify.set_token(Some(tok.to_owned()));
                }
            }
            AddonIncoming::RuleDispatch { .. } => {}
            AddonIncoming::Event(envelope) => {
                if let CoreEvent::Chat(chat) = &envelope.payload
                    && let Some(query) = parse_song_command(&chat.text)
                {
                    match song_queue
                        .handle_request(&chat.viewer, query, &settings, &spotify)
                        .await
                    {
                        Ok(added) => {
                            let _ = write_scoped_json_atomic(
                                conn.client.data_dir(),
                                "overlays/queue.json",
                                &song_queue.overlay_state(),
                            );
                            if let Err(err) = conn
                                .client
                                .crm_meta_set(
                                    chat.viewer.user_id.as_str(),
                                    "last_song_request",
                                    serde_json::json!({
                                        "title": added.track.title,
                                        "artist": added.track.artist,
                                    }),
                                )
                                .await
                            {
                                warn!(error = %err, "Failed saving song request CRM metadata");
                            }
                            let _ = conn
                                .client
                                .send_chat(&format!(
                                    "Queued '{} — {}' for @{}!",
                                    added.track.title, added.track.artist, chat.viewer.username
                                ))
                                .await;
                        }
                        Err(reason) => {
                            let _ = conn
                                .client
                                .send_chat(&format!("@{}: {reason}", chat.viewer.username))
                                .await;
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ttl_protocol::ViewerId;

    struct MockSpotify;

    #[async_trait]
    impl SpotifyClient for MockSpotify {
        async fn search_track(&self, query: &str) -> Result<Option<SpotifyTrack>, String> {
            if query.eq_ignore_ascii_case("missing") {
                return Ok(None);
            }
            Ok(Some(SpotifyTrack {
                uri: format!("spotify:track:{query}"),
                title: query.to_owned(),
                artist: "Mock Artist".to_owned(),
            }))
        }

        async fn enqueue_track(&self, _uri: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn viewer(id: &str, name: &str, vip: bool) -> ViewerSnapshot {
        ViewerSnapshot {
            user_id: ViewerId::new(id),
            sec_uid: None,
            username: name.to_owned(),
            display_name: name.to_owned(),
            is_tiktok_mod: false,
            is_local_mod_whitelisted: false,
            total_coins_gifted: 0,
            message_count: 1,
            tags: if vip {
                vec!["VIP".to_owned()]
            } else {
                Vec::new()
            },
        }
    }

    #[test]
    fn parses_sr_and_rola_commands() {
        assert_eq!(parse_song_command("!sr Daft Punk"), Some("Daft Punk"));
        assert_eq!(parse_song_command("!ROLA Caifanes"), Some("Caifanes"));
        assert_eq!(parse_song_command("hello chat"), None);
    }

    #[tokio::test]
    async fn enforces_banlist_per_user_cap_and_vip_priority() {
        let mut settings = QueueSettings {
            max_queue_size: 3,
            per_user_limit: 1,
            vip_bypass: true,
            banlist: vec!["rickroll".to_owned()],
        };
        let mut q = SongQueue::default();
        let mock = MockSpotify;
        let regular = viewer("u-1", "regular", false);
        let vip = viewer("u-2", "vipuser", true);

        // First song becomes now_playing.
        let first = q
            .handle_request(&regular, "Track Zero", &settings, &mock)
            .await
            .expect("first song");
        assert_eq!(first.track.title, "Track Zero");

        // Banlist blocks banned song.
        let ban_err = q
            .handle_request(&regular, "Never Gonna Rickroll", &settings, &mock)
            .await
            .expect_err("banned track must fail");
        assert!(ban_err.contains("banlist"));

        // Regular adds 1 queued song, second hits per-user cap.
        q.handle_request(&regular, "Track One", &settings, &mock)
            .await
            .expect("regular queued 1");
        let cap_err = q
            .handle_request(&regular, "Track Two", &settings, &mock)
            .await
            .expect_err("per-user cap must block");
        assert!(cap_err.contains("limit 1"));

        // VIP jumps ahead of regular in queue.
        q.handle_request(&vip, "VIP Track", &settings, &mock)
            .await
            .expect("vip track");
        let state = q.overlay_state();
        assert_eq!(state.queue.len(), 2);
        assert_eq!(state.queue[0].track.title, "VIP Track");
        assert_eq!(state.queue[1].track.title, "Track One");

        // Sanity check settings update
        settings.apply_json(&serde_json::json!({ "max_queue_size": 10 }));
        assert_eq!(settings.max_queue_size, 10);
    }
}
