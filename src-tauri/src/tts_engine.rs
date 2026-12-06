use crate::models::{MutedUser, TtsConfig, TtsModeration};
use regex::Regex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct TtsQueueInner {
    pending: VecDeque<String>,
    shutdown: bool,
    rate: f32,
    volume: u32,
    skip_signal: bool,
}

pub struct TtsEngine {
    mod_path: PathBuf,
    moderation: Mutex<TtsModeration>,
    user_last_tts: Mutex<HashMap<String, Instant>>,
    donors: Mutex<HashSet<String>>,
    last_speaker: Mutex<(Option<String>, Option<Instant>)>,
    worker_state: Arc<(Mutex<TtsQueueInner>, Condvar)>,
    url_re: Regex,
    emoji_re: Regex,
}

impl TtsEngine {
    pub fn new(mod_path: PathBuf) -> Self {
        let moderation = if mod_path.exists() {
            std::fs::read_to_string(&mod_path)
                .ok()
                .and_then(|s| serde_json::from_str::<TtsModeration>(&s).ok())
                .unwrap_or_default()
        } else {
            TtsModeration::default()
        };

        let worker_state = Arc::new((
            Mutex::new(TtsQueueInner {
                pending: VecDeque::new(),
                shutdown: false,
                rate: 1.0,
                volume: 90,
                skip_signal: false,
            }),
            Condvar::new(),
        ));

        let ws_clone = Arc::clone(&worker_state);
        std::thread::spawn(move || {
            let mut engine = match tts::Tts::default() {
                Ok(t) => t,
                Err(_) => return,
            };

            loop {
                let (text, rate, volume) = {
                    let (lock, cvar) = &*ws_clone;
                    let mut inner = lock_unpoisoned(lock);
                    while inner.pending.is_empty() && !inner.shutdown {
                        inner = cvar.wait(inner).unwrap_or_else(|e| e.into_inner());
                    }
                    if inner.shutdown {
                        break;
                    }
                    inner.skip_signal = false;
                    let Some(txt) = inner.pending.pop_front() else {
                        continue;
                    };
                    (txt, inner.rate, inner.volume)
                };

                let min_v = engine.min_volume();
                let max_v = engine.max_volume();
                let v = min_v + (max_v - min_v) * (volume.min(100) as f32 / 100.0);
                let _ = engine.set_volume(v);

                let norm_rate = engine.normal_rate();
                let _ = engine.set_rate((norm_rate * rate).clamp(engine.min_rate(), engine.max_rate()));
                let _ = engine.speak(text, true);

                // Poll until speech finishes or skip_signal is triggered
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                    let speaking = engine.is_speaking().unwrap_or(false);
                    let skip = {
                        let (lock, _) = &*ws_clone;
                        lock_unpoisoned(lock).skip_signal
                    };
                    if skip {
                        let _ = engine.stop();
                        break;
                    }
                    if !speaking {
                        break;
                    }
                }
            }
        });

        Self {
            mod_path,
            moderation: Mutex::new(moderation),
            user_last_tts: Mutex::new(HashMap::new()),
            donors: Mutex::new(HashSet::new()),
            last_speaker: Mutex::new((None, None)),
            worker_state,
            url_re: Regex::new(r"(?i)https?://\S+|www\.\S+").unwrap(),
            emoji_re: Regex::new(r"[\x{1F300}-\x{1FAFF}\x{2600}-\x{27BF}\x{1F1E0}-\x{1F1FF}]+").unwrap(),
        }
    }

    fn save_mod(&self, m: &TtsModeration) {
        if let Ok(json) = serde_json::to_string_pretty(m) {
            let _ = std::fs::write(&self.mod_path, json);
        }
    }

    pub fn update_audio_params(&self, cfg: &TtsConfig) {
        let (lock, _) = &*self.worker_state;
        let mut inner = lock_unpoisoned(lock);
        inner.rate = cfg.rate;
        inner.volume = cfg.volume;
    }

    pub fn register_donor(&self, user_id: &str) {
        lock_unpoisoned(&self.donors).insert(user_id.to_string());
    }

    pub fn get_banned_words_text(&self) -> String {
        lock_unpoisoned(&self.moderation).banned_words.join(", ")
    }

    pub fn set_banned_words_text(&self, text: &str) {
        let words: Vec<String> = text
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let mut m = lock_unpoisoned(&self.moderation);
        m.banned_words = words;
        self.save_mod(&m);
    }

    pub fn get_muted_users(&self) -> Vec<MutedUser> {
        lock_unpoisoned(&self.moderation).muted_users.clone()
    }

    pub fn mute_user(&self, user_id: &str, nickname: &str) -> bool {
        if user_id.is_empty() || user_id == "anon" {
            return false;
        }
        let mut m = lock_unpoisoned(&self.moderation);
        if !m.muted_users.iter().any(|u| u.user_id == user_id) {
            m.muted_users.push(MutedUser {
                user_id: user_id.to_string(),
                nickname: nickname.to_string(),
            });
            self.save_mod(&m);
        }
        true
    }

    pub fn unmute_user(&self, user_id: &str) -> bool {
        let mut m = lock_unpoisoned(&self.moderation);
        let before = m.muted_users.len();
        m.muted_users.retain(|u| u.user_id != user_id);
        let changed = m.muted_users.len() != before;
        if changed {
            self.save_mod(&m);
        }
        changed
    }

    pub fn skip_current(&self) {
        let (lock, _) = &*self.worker_state;
        let mut inner = lock_unpoisoned(lock);
        inner.skip_signal = true;
    }

    pub fn stop_and_clear(&self) {
        let (lock, _) = &*self.worker_state;
        let mut inner = lock_unpoisoned(lock);
        inner.pending.clear();
        inner.skip_signal = true;
    }

    pub fn enqueue_raw(&self, text: String, max_queue: usize) {
        let (lock, cvar) = &*self.worker_state;
        let mut inner = lock_unpoisoned(lock);
        while inner.pending.len() >= max_queue.max(1) {
            inner.pending.pop_front();
        }
        inner.pending.push_back(text);
        cvar.notify_one();
    }

    pub fn process_comment(&self, cfg: &TtsConfig, user_id: &str, nickname: &str, comment_text: &str) {
        if !cfg.enabled {
            return;
        }
        let mut raw = comment_text.trim().to_string();
        if raw.is_empty() {
            return;
        }

        if cfg.require_command && !cfg.tts_command.trim().is_empty() {
            let cmd = cfg.tts_command.trim().to_lowercase();
            if !raw.to_lowercase().starts_with(&cmd) {
                return;
            }
            raw = raw[cmd.len()..].trim().to_string();
            if raw.is_empty() {
                return;
            }
        } else if cfg.ignore_commands {
            for p in cfg.ignored_prefixes.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if raw.starts_with(p) {
                    return;
                }
            }
        }

        {
            let m = lock_unpoisoned(&self.moderation);
            if m.muted_users.iter().any(|u| u.user_id == user_id) {
                return;
            }
            let lower = raw.to_lowercase();
            if m.banned_words.iter().any(|bw| !bw.is_empty() && lower.contains(bw)) {
                return;
            }
        }

        if cfg.donor_only && !lock_unpoisoned(&self.donors).contains(user_id) {
            return;
        }

        if cfg.cooldown_seconds > 0 {
            let mut map = lock_unpoisoned(&self.user_last_tts);
            if let Some(last) = map.get(user_id) {
                if last.elapsed().as_secs() < cfg.cooldown_seconds {
                    return;
                }
            }
            map.insert(user_id.to_string(), Instant::now());
        }

        let mut cleaned = raw;
        if cfg.strip_emojis_urls {
            cleaned = self.url_re.replace_all(&cleaned, "").to_string();
            cleaned = self.emoji_re.replace_all(&cleaned, "").to_string();
            cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        if cleaned.chars().count() > cfg.max_chars {
            cleaned = cleaned.chars().take(cfg.max_chars).collect();
        }
        if cleaned.is_empty() {
            return;
        }

        let spoken = if cfg.read_username {
            let mut ls = lock_unpoisoned(&self.last_speaker);
            let same = ls.0.as_deref() == Some(user_id)
                && ls.1.map(|t| t.elapsed().as_secs() < 25).unwrap_or(false);
            *ls = (Some(user_id.to_string()), Some(Instant::now()));
            if same {
                cleaned
            } else {
                format!("{} dice: {}", nickname, cleaned)
            }
        } else {
            cleaned
        };

        self.enqueue_raw(spoken, cfg.max_queue_size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_engine() -> TtsEngine {
        let p = std::env::temp_dir().join(format!("ttl_tts_test_{}.json", uuid::Uuid::new_v4()));
        TtsEngine::new(p)
    }

    #[test]
    fn banned_words_roundtrip_normalizes_and_filters() {
        let eng = test_engine();
        eng.set_banned_words_text(" Spam , , BADWORD ");
        assert_eq!(eng.get_banned_words_text(), "spam, badword");
    }

    #[test]
    fn mute_user_ignores_anon_and_toggles_valid_user() {
        let eng = test_engine();
        assert!(!eng.mute_user("anon", "Anon"));
        assert!(eng.mute_user("u1", "UserOne"));
        assert_eq!(eng.get_muted_users().len(), 1);
        assert!(eng.unmute_user("u1"));
        assert!(eng.get_muted_users().is_empty());
    }
}
