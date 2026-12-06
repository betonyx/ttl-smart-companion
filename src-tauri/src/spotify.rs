use crate::models::{PlaybackState, SpotifyConfig, SpotifyTokens};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const SPOTIFY_AUTH_URL: &str = "https://accounts.spotify.com/authorize";
const SPOTIFY_TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
const SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1";
const SCOPES: &str = "user-modify-playback-state user-read-playback-state user-read-currently-playing";

#[derive(Debug, Clone)]
pub struct TrackInfo {
    pub name: String,
    pub artists: String,
    pub uri: String,
    pub duration_sec: u64,
    pub explicit: bool,
}

pub struct SpotifyClient {
    http: Client,
    tokens_path: PathBuf,
    tokens: Arc<Mutex<SpotifyTokens>>,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

impl SpotifyClient {
    pub fn new(tokens_path: PathBuf) -> Self {
        let tokens = if tokens_path.exists() {
            std::fs::read_to_string(&tokens_path)
                .ok()
                .and_then(|s| serde_json::from_str::<SpotifyTokens>(&s).ok())
                .unwrap_or_default()
        } else {
            SpotifyTokens::default()
        };

        Self {
            http: Client::builder()
                .timeout(std::time::Duration::from_secs(6))
                .build()
                .unwrap_or_else(|_| Client::new()),
            tokens_path,
            tokens: Arc::new(Mutex::new(tokens)),
        }
    }

    async fn save_tokens(&self, t: &SpotifyTokens) {
        if let Ok(json) = serde_json::to_string_pretty(t) {
            let _ = tokio::fs::write(&self.tokens_path, json).await;
        }
    }

    pub async fn is_authenticated(&self) -> bool {
        let t = self.tokens.lock().await;
        t.access_token.is_some() && (t.refresh_token.is_some() || now_secs() < t.token_expires_at)
    }

    pub async fn clear_tokens(&self) {
        let mut t = self.tokens.lock().await;
        *t = SpotifyTokens::default();
        self.save_tokens(&t).await;
    }

    pub async fn ensure_valid_token(&self, cfg: &SpotifyConfig) -> Option<String> {
        let (access, refresh, expires_at) = {
            let t = self.tokens.lock().await;
            (t.access_token.clone(), t.refresh_token.clone(), t.token_expires_at)
        };

        let access_tok = access?;
        if now_secs() < expires_at {
            return Some(access_tok);
        }

        let refresh_tok = refresh?;
        let mut form = HashMap::new();
        form.insert("grant_type", "refresh_token".to_string());
        form.insert("refresh_token", refresh_tok.clone());

        let mut req = self.http.post(SPOTIFY_TOKEN_URL);
        if !cfg.client_secret.trim().is_empty() {
            let auth = STANDARD.encode(format!("{}:{}", cfg.client_id.trim(), cfg.client_secret.trim()));
            req = req.header("Authorization", format!("Basic {}", auth));
        } else {
            form.insert("client_id", cfg.client_id.trim().to_string());
        }

        let resp = req.form(&form).send().await.ok()?;
        let status = resp.status();
        if status.is_success() {
            let val: Value = resp.json().await.ok()?;
            let new_access = val.get("access_token")?.as_str()?.to_string();
            let new_refresh = val
                .get("refresh_token")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or(refresh_tok);
            let exp = val.get("expires_in").and_then(|v| v.as_f64()).unwrap_or(3600.0);
            let mut t = self.tokens.lock().await;
            t.access_token = Some(new_access.clone());
            t.refresh_token = Some(new_refresh);
            t.token_expires_at = now_secs() + exp - 60.0;
            self.save_tokens(&t).await;
            Some(new_access)
        } else {
            if status.as_u16() == 400 || status.as_u16() == 401 {
                self.clear_tokens().await;
            }
            None
        }
    }

    pub async fn start_auth_flow(&self, cfg: SpotifyConfig) -> Result<(), String> {
        if cfg.client_id.trim().is_empty() {
            return Err("Client ID is missing".to_string());
        }

        let listener = TcpListener::bind("127.0.0.1:8888")
            .await
            .map_err(|e| format!("Failed to bind 127.0.0.1:8888: {}", e))?;

        let auth_url = format!(
            "{}?client_id={}&response_type=code&redirect_uri={}&scope={}&show_dialog=true",
            SPOTIFY_AUTH_URL,
            urlencoding::encode(cfg.client_id.trim()),
            urlencoding::encode(cfg.redirect_uri.trim()),
            urlencoding::encode(SCOPES)
        );

        #[cfg(target_os = "windows")]
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &auth_url])
            .spawn();
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open").arg(&auth_url).spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        let _ = std::process::Command::new("xdg-open").arg(&auth_url).spawn();

        let code = tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                let (mut socket, _) = listener.accept().await.map_err(|e| e.to_string())?;
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                if let Some(first_line) = req_str.lines().next() {
                    if let Some(path) = first_line.split_whitespace().nth(1) {
                        if path.starts_with("/callback") {
                            if let Some(code_pos) = path.find("code=") {
                                let after = &path[code_pos + 5..];
                                let raw_code = after.split('&').next().unwrap_or("");
                                let decoded = urlencoding::decode(raw_code)
                                    .map(|c| c.into_owned())
                                    .unwrap_or_else(|_| raw_code.to_string());
                                let body = "<html><body style='font-family:sans-serif;text-align:center;padding:50px;background:#121417;color:#1ED760;'><h2>Connected to TTL Smart Companion!</h2><p style='color:#ccc;'>You can close this tab now.</p></body></html>";
                                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}", body.len(), body);
                                let _ = socket.write_all(resp.as_bytes()).await;
                                return Ok::<String, String>(decoded);
                            }
                        }
                    }
                }
                let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\n\r\n").await;
            }
        })
        .await
        .map_err(|_| "Spotify authorization timed out".to_string())??;

        let mut form = HashMap::new();
        form.insert("grant_type", "authorization_code".to_string());
        form.insert("code", code);
        form.insert("redirect_uri", cfg.redirect_uri.trim().to_string());

        let mut req = self.http.post(SPOTIFY_TOKEN_URL);
        if !cfg.client_secret.trim().is_empty() {
            let auth = STANDARD.encode(format!("{}:{}", cfg.client_id.trim(), cfg.client_secret.trim()));
            req = req.header("Authorization", format!("Basic {}", auth));
        } else {
            form.insert("client_id", cfg.client_id.trim().to_string());
        }

        let resp = req.form(&form).send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Token exchange failed: {}", txt));
        }

        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let access = val.get("access_token").and_then(|v| v.as_str()).ok_or("Missing access_token")?.to_string();
        let refresh = val.get("refresh_token").and_then(|v| v.as_str()).map(|s| s.to_string());
        let exp = val.get("expires_in").and_then(|v| v.as_f64()).unwrap_or(3600.0);

        let mut t = self.tokens.lock().await;
        t.access_token = Some(access);
        if refresh.is_some() {
            t.refresh_token = refresh;
        }
        t.token_expires_at = now_secs() + exp - 60.0;
        self.save_tokens(&t).await;
        Ok(())
    }

    pub async fn search_track(&self, cfg: &SpotifyConfig, query: &str) -> Result<TrackInfo, String> {
        let token = self.ensure_valid_token(cfg).await.ok_or("Not authenticated with Spotify")?;
        let resp = self
            .http
            .get(format!("{}/search", SPOTIFY_API_BASE))
            .bearer_auth(token)
            .query(&[("q", query), ("type", "track"), ("limit", "1")])
            .send()
            .await
            .map_err(|e| format!("Search error: {}", e))?;

        if !resp.status().is_success() {
            return Err(format!("Spotify search error: {}", resp.status()));
        }

        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let track = val
            .get("tracks")
            .and_then(|t| t.get("items"))
            .and_then(|arr| arr.as_array())
            .and_then(|arr| arr.first())
            .ok_or_else(|| "No matching tracks found".to_string())?;

        let artists = track
            .get("artists")
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.get("name").and_then(|n| n.as_str()))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();

        let duration_ms = track.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0);
        Ok(TrackInfo {
            name: track.get("name").and_then(|v| v.as_str()).unwrap_or("Unknown").to_string(),
            artists,
            uri: track.get("uri").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            duration_sec: duration_ms / 1000,
            explicit: track.get("explicit").and_then(|v| v.as_bool()).unwrap_or(false),
        })
    }

    pub async fn add_to_queue(&self, cfg: &SpotifyConfig, uri: &str) -> Result<(), String> {
        let token = self.ensure_valid_token(cfg).await.ok_or("Not authenticated with Spotify")?;
        let resp = self
            .http
            .post(format!("{}/me/player/queue", SPOTIFY_API_BASE))
            .bearer_auth(token)
            .header("Content-Length", "0")
            .body("")
            .query(&[("uri", uri)])
            .send()
            .await
            .map_err(|e| format!("Queue network error: {}", e))?;

        let status = resp.status().as_u16();
        if status == 200 || status == 204 {
            Ok(())
        } else if status == 404 {
            Err("No active Spotify player found (open Spotifast)".to_string())
        } else {
            Err(format!("Spotify queue error: {}", status))
        }
    }

    pub async fn skip_to_next(&self, cfg: &SpotifyConfig) -> Result<(), String> {
        let token = self.ensure_valid_token(cfg).await.ok_or("Not authenticated")?;
        let resp = self
            .http
            .post(format!("{}/me/player/next", SPOTIFY_API_BASE))
            .bearer_auth(token)
            .header("Content-Length", "0")
            .body("")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("Skip error: {}", resp.status()))
        }
    }

    pub async fn toggle_playback(&self, cfg: &SpotifyConfig, pause: bool) -> Result<(), String> {
        let token = self.ensure_valid_token(cfg).await.ok_or("Not authenticated")?;
        let endpoint = if pause { "pause" } else { "play" };
        let resp = self
            .http
            .put(format!("{}/me/player/{}", SPOTIFY_API_BASE, endpoint))
            .bearer_auth(token)
            .header("Content-Length", "0")
            .body("")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("Playback {} error: {}", endpoint, resp.status()))
        }
    }

    pub async fn get_current_playback(&self, cfg: &SpotifyConfig) -> Option<PlaybackState> {
        let token = self.ensure_valid_token(cfg).await?;
        let resp = self
            .http
            .get(format!("{}/me/player", SPOTIFY_API_BASE))
            .bearer_auth(token)
            .send()
            .await
            .ok()?;

        if resp.status().as_u16() != 200 {
            return None;
        }
        let data: Value = resp.json().await.ok()?;
        let device = data
            .get("device")
            .and_then(|d| d.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or("Spotifast")
            .to_string();
        let is_playing = data.get("is_playing").and_then(|v| v.as_bool()).unwrap_or(false);

        if let Some(item) = data.get("item").filter(|v| !v.is_null()) {
            let artists = item
                .get("artists")
                .and_then(|a| a.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.get("name").and_then(|n| n.as_str()))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            Some(PlaybackState {
                device,
                is_playing,
                track_name: item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                artists,
                uri: item.get("uri").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                explicit: item.get("explicit").and_then(|v| v.as_bool()).unwrap_or(false),
            })
        } else {
            Some(PlaybackState {
                device,
                is_playing: false,
                track_name: "Nothing playing".to_string(),
                artists: String::new(),
                uri: String::new(),
                explicit: false,
            })
        }
    }
}
