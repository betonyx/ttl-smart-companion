//! Out-of-process `local-economy` starter addon for TTL Smart Companion (SRS Section 5.6).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::Result;
use rand::Rng;
use serde::Serialize;
use tracing::{info, warn};
use ttl_addon_sdk::{
    AddonClient, AddonConnection, AddonEnv, AddonIncoming, write_scoped_json_atomic,
};
use ttl_protocol::{CoreEvent, ViewerSnapshot};

/// Live declarative settings for `local-economy`.
#[derive(Debug, Clone)]
struct EconomySettings {
    currency_name: String,
    points_per_message: u64,
    points_per_like: f64,
    points_per_coin: u64,
    duel_cooldown_sec: u64,
    redemption_catalog: HashMap<String, u64>,
    alert_audio_alias: String,
}

impl Default for EconomySettings {
    fn default() -> Self {
        Self {
            currency_name: "pts".to_owned(),
            points_per_message: 5,
            points_per_like: 1.0,
            points_per_coin: 10,
            duel_cooldown_sec: 60,
            redemption_catalog: parse_redemption_catalog("hydrate=100,stretch=250,shoutout=500"),
            alert_audio_alias: "obs_alerts".to_owned(),
        }
    }
}

impl EconomySettings {
    fn apply_json(&mut self, val: &serde_json::Value) {
        if let Some(name) = val.get("currency_name").and_then(|v| v.as_str())
            && !name.trim().is_empty()
        {
            self.currency_name = name.trim().to_owned();
        }
        if let Some(ppm) = val.get("points_per_message").and_then(|v| v.as_f64()) {
            self.points_per_message = ppm.clamp(0.0, 1000.0).round() as u64;
        }
        if let Some(ppl) = val.get("points_per_like").and_then(|v| v.as_f64()) {
            self.points_per_like = ppl.clamp(0.0, 100.0);
        }
        if let Some(ppc) = val.get("points_per_coin").and_then(|v| v.as_f64()) {
            self.points_per_coin = ppc.clamp(0.0, 10000.0).round() as u64;
        }
        if let Some(cd) = val.get("duel_cooldown_sec").and_then(|v| v.as_u64()) {
            self.duel_cooldown_sec = cd.clamp(5, 3600);
        }
        if let Some(cat) = val.get("redemption_catalog").and_then(|v| v.as_str()) {
            self.redemption_catalog = parse_redemption_catalog(cat);
        }
        if let Some(alias) = val.get("alert_audio_alias").and_then(|v| v.as_str())
            && !alias.trim().is_empty()
        {
            self.alert_audio_alias = alias.trim().to_owned();
        }
    }
}

fn parse_redemption_catalog(raw: &str) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    for entry in raw.split(',') {
        let Some((item, cost_str)) = entry.split_once('=') else {
            continue;
        };
        let key = item.trim().to_ascii_lowercase();
        if let Ok(cost) = cost_str.trim().parse::<u64>()
            && !key.is_empty()
            && cost > 0
        {
            map.insert(key, cost);
        }
    }
    map
}

#[derive(Debug, Clone)]
struct ViewerLedgerEntry {
    user_id: String,
    username: String,
    display_name: String,
    points: u64,
    loaded_from_crm: bool,
}

#[derive(Debug, Serialize)]
struct LeaderboardSnapshot {
    currency_name: String,
    entries: Vec<LeaderboardRow>,
}

#[derive(Debug, Serialize)]
struct LeaderboardRow {
    rank: usize,
    user_id: String,
    username: String,
    display_name: String,
    points: u64,
}

/// Pure in-memory economy engine with deterministic duel/redemption logic.
#[derive(Debug, Default)]
struct EconomyEngine {
    /// Keyed by immutable `user_id`.
    ledgers: HashMap<String, ViewerLedgerEntry>,
    /// Case-insensitive `@username` -> immutable `user_id` lookup.
    username_to_id: HashMap<String, String>,
    /// Last duel timestamp per challenger `user_id`.
    duel_cooldowns: HashMap<String, Instant>,
}

impl EconomyEngine {
    fn touch_viewer(&mut self, viewer: &ViewerSnapshot) -> &mut ViewerLedgerEntry {
        let uid = viewer.user_id.as_str().to_owned();
        self.username_to_id
            .insert(viewer.username.to_ascii_lowercase(), uid.clone());
        let entry = self
            .ledgers
            .entry(uid.clone())
            .or_insert_with(|| ViewerLedgerEntry {
                user_id: uid,
                username: viewer.username.clone(),
                display_name: viewer.display_name.clone(),
                points: 0,
                loaded_from_crm: false,
            });
        entry.username.clone_from(&viewer.username);
        entry.display_name.clone_from(&viewer.display_name);
        entry
    }

    fn award_points(&mut self, viewer: &ViewerSnapshot, delta: u64) -> u64 {
        let entry = self.touch_viewer(viewer);
        entry.points = entry.points.saturating_add(delta);
        entry.points
    }

    fn resolve_duel(
        &mut self,
        challenger_id: &str,
        target_handle: &str,
        wager: u64,
        cooldown: Duration,
        now: Instant,
        challenger_wins: bool,
    ) -> Result<(String, String, u64, u64), String> {
        if wager == 0 {
            return Err("Duel wager must be greater than 0.".to_owned());
        }
        if let Some(&last) = self.duel_cooldowns.get(challenger_id)
            && now.duration_since(last) < cooldown
        {
            let rem = cooldown.saturating_sub(now.duration_since(last)).as_secs();
            return Err(format!("Duel is on cooldown ({rem}s remaining)."));
        }

        let clean_handle = target_handle.trim().trim_start_matches('@').to_ascii_lowercase();
        let Some(opponent_id) = self.username_to_id.get(&clean_handle).cloned() else {
            return Err(format!("Could not find @{clean_handle} in this session."));
        };
        if opponent_id == challenger_id {
            return Err("You cannot duel yourself.".to_owned());
        }

        let challenger_pts = self.ledgers.get(challenger_id).map_or(0, |e| e.points);
        let opponent_pts = self.ledgers.get(&opponent_id).map_or(0, |e| e.points);
        if challenger_pts < wager {
            return Err(format!("Insufficient balance (you have {challenger_pts})."));
        }
        if opponent_pts < wager {
            return Err(format!(
                "@{clean_handle} does not have enough points ({opponent_pts})."
            ));
        }

        self.duel_cooldowns.insert(challenger_id.to_owned(), now);

        let (winner_id, loser_id) = if challenger_wins {
            (challenger_id.to_owned(), opponent_id)
        } else {
            (opponent_id, challenger_id.to_owned())
        };

        let winner_bal = if let Some(w) = self.ledgers.get_mut(&winner_id) {
            w.points = w.points.saturating_add(wager);
            w.points
        } else {
            0
        };
        let loser_bal = if let Some(l) = self.ledgers.get_mut(&loser_id) {
            l.points = l.points.saturating_sub(wager);
            l.points
        } else {
            0
        };

        Ok((winner_id, loser_id, winner_bal, loser_bal))
    }

    fn redeem(&mut self, user_id: &str, item: &str, cost: u64) -> Result<u64, String> {
        let Some(entry) = self.ledgers.get_mut(user_id) else {
            return Err("Viewer ledger not found.".to_owned());
        };
        if entry.points < cost {
            return Err(format!(
                "Need {cost} to redeem '{item}' (you have {}).",
                entry.points
            ));
        }
        entry.points = entry.points.saturating_sub(cost);
        Ok(entry.points)
    }

    fn leaderboard_snapshot(&self, currency_name: &str, limit: usize) -> LeaderboardSnapshot {
        let mut sorted: Vec<&ViewerLedgerEntry> = self.ledgers.values().collect();
        sorted.sort_by(|a, b| b.points.cmp(&a.points).then_with(|| a.user_id.cmp(&b.user_id)));
        let entries = sorted
            .into_iter()
            .take(limit)
            .enumerate()
            .map(|(idx, e)| LeaderboardRow {
                rank: idx + 1,
                user_id: e.user_id.clone(),
                username: e.username.clone(),
                display_name: e.display_name.clone(),
                points: e.points,
            })
            .collect();
        LeaderboardSnapshot {
            currency_name: currency_name.to_owned(),
            entries,
        }
    }
}

async fn ensure_loaded_from_crm(
    client: &AddonClient,
    engine: &mut EconomyEngine,
    viewer: &ViewerSnapshot,
) {
    let uid = viewer.user_id.as_str();
    let needs_load = engine
        .ledgers
        .get(uid)
        .is_none_or(|entry| !entry.loaded_from_crm);
    if !needs_load {
        return;
    }

    let entry = engine.touch_viewer(viewer);
    if let Ok(Some(val)) = client.crm_meta_get(uid, "points").await
        && let Some(saved) = val.as_u64()
    {
        entry.points = entry.points.max(saved);
    }
    entry.loaded_from_crm = true;
}

async fn persist_points_and_overlay(
    client: &AddonClient,
    engine: &EconomyEngine,
    settings: &EconomySettings,
    user_ids: &[&str],
) {
    for &uid in user_ids {
        if let Some(entry) = engine.ledgers.get(uid)
            && let Err(err) = client
                .crm_meta_set(uid, "points", serde_json::json!(entry.points))
                .await
        {
            warn!(user_id = %uid, error = %err, "Failed saving viewer points to CRM metadata");
        }
    }
    let snapshot = engine.leaderboard_snapshot(&settings.currency_name, 10);
    if let Err(err) =
        write_scoped_json_atomic(client.data_dir(), "overlays/leaderboard.json", &snapshot)
    {
        warn!(error = %err, "Failed writing overlays/leaderboard.json");
    }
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
    let mut settings = EconomySettings::default();
    settings.apply_json(&conn.handshake.initial_settings);
    let mut engine = EconomyEngine::default();

    // Write initial empty leaderboard snapshot so overlay loads cleanly on startup.
    let _ = write_scoped_json_atomic(
        conn.client.data_dir(),
        "overlays/leaderboard.json",
        &engine.leaderboard_snapshot(&settings.currency_name, 10),
    );

    info!(currency = %settings.currency_name, "local-economy ready");

    while let Some(msg) = conn.incoming_rx.recv().await {
        match msg {
            AddonIncoming::SettingsUpdated(val) => {
                settings.apply_json(&val);
                let _ = write_scoped_json_atomic(
                    conn.client.data_dir(),
                    "overlays/leaderboard.json",
                    &engine.leaderboard_snapshot(&settings.currency_name, 10),
                );
            }
            AddonIncoming::RuleDispatch { .. } => {}
            AddonIncoming::Event(envelope) => match &envelope.payload {
                CoreEvent::LikeBatch(like) => {
                    ensure_loaded_from_crm(&conn.client, &mut engine, &like.viewer).await;
                    let delta = (f64::from(like.like_count) * settings.points_per_like).round() as u64;
                    if delta > 0 {
                        engine.award_points(&like.viewer, delta);
                        persist_points_and_overlay(
                            &conn.client,
                            &engine,
                            &settings,
                            &[like.viewer.user_id.as_str()],
                        )
                        .await;
                    }
                }
                CoreEvent::Gift(gift) if gift.repeat_end => {
                    ensure_loaded_from_crm(&conn.client, &mut engine, &gift.viewer).await;
                    let total_coins =
                        gift.diamond_cost.saturating_mul(u64::from(gift.repeat_count));
                    let delta = total_coins.saturating_mul(settings.points_per_coin);
                    if delta > 0 {
                        engine.award_points(&gift.viewer, delta);
                        persist_points_and_overlay(
                            &conn.client,
                            &engine,
                            &settings,
                            &[gift.viewer.user_id.as_str()],
                        )
                        .await;
                    }
                }
                CoreEvent::Chat(chat) => {
                    ensure_loaded_from_crm(&conn.client, &mut engine, &chat.viewer).await;
                    if settings.points_per_message > 0 {
                        engine.award_points(&chat.viewer, settings.points_per_message);
                        persist_points_and_overlay(
                            &conn.client,
                            &engine,
                            &settings,
                            &[chat.viewer.user_id.as_str()],
                        )
                        .await;
                    }

                    let parts: Vec<&str> = chat.text.split_whitespace().collect();
                    let Some(&cmd) = parts.first() else {
                        continue;
                    };
                    match cmd.to_ascii_lowercase().as_str() {
                        "!points" => {
                            let bal = engine
                                .ledgers
                                .get(chat.viewer.user_id.as_str())
                                .map_or(0, |e| e.points);
                            let reply = format!(
                                "@{} has {} {}.",
                                chat.viewer.username, bal, settings.currency_name
                            );
                            let _ = conn.client.send_chat(&reply).await;
                        }
                        "!duel" => {
                            if parts.len() < 3 {
                                let _ = conn
                                    .client
                                    .send_chat("Usage: !duel @username <amount>")
                                    .await;
                                continue;
                            }
                            let Ok(wager) = parts[2].parse::<u64>() else {
                                let _ = conn
                                    .client
                                    .send_chat("Usage: !duel @username <positive number>")
                                    .await;
                                continue;
                            };
                            let challenger_wins = rand::rng().random_bool(0.5);
                            match engine.resolve_duel(
                                chat.viewer.user_id.as_str(),
                                parts[1],
                                wager,
                                Duration::from_secs(settings.duel_cooldown_sec),
                                Instant::now(),
                                challenger_wins,
                            ) {
                                Ok((winner_id, loser_id, winner_bal, _loser_bal)) => {
                                    let winner_name = engine
                                        .ledgers
                                        .get(&winner_id)
                                        .map_or("winner", |e| e.username.as_str())
                                        .to_owned();
                                    persist_points_and_overlay(
                                        &conn.client,
                                        &engine,
                                        &settings,
                                        &[winner_id.as_str(), loser_id.as_str()],
                                    )
                                    .await;
                                    let _ = conn
                                        .client
                                        .send_chat(&format!(
                                            "Duel won by @{winner_name} (+{wager} {} -> {winner_bal} total)!",
                                            settings.currency_name
                                        ))
                                        .await;
                                    let _ = conn
                                        .client
                                        .play_sfx(&settings.alert_audio_alias, "sfx/duel_win.ogg", 0.8)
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
                        "!redeem" => {
                            let Some(&item_raw) = parts.get(1) else {
                                continue;
                            };
                            let item = item_raw.to_ascii_lowercase();
                            let Some(&cost) = settings.redemption_catalog.get(&item) else {
                                let _ = conn
                                    .client
                                    .send_chat(&format!(
                                        "@{}: Unknown redemption '{item}'.",
                                        chat.viewer.username
                                    ))
                                    .await;
                                continue;
                            };
                            match engine.redeem(chat.viewer.user_id.as_str(), &item, cost) {
                                Ok(remaining) => {
                                    persist_points_and_overlay(
                                        &conn.client,
                                        &engine,
                                        &settings,
                                        &[chat.viewer.user_id.as_str()],
                                    )
                                    .await;
                                    let _ = conn
                                        .client
                                        .send_chat(&format!(
                                            "@{} redeemed '{item}' for {cost} {} ({remaining} left)!",
                                            chat.viewer.username, settings.currency_name
                                        ))
                                        .await;
                                    let _ = conn
                                        .client
                                        .play_sfx(&settings.alert_audio_alias, "sfx/redeem.ogg", 0.8)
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
                        _ => {}
                    }
                }
                _ => {}
            },
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ttl_protocol::ViewerId;

    fn viewer(id: &str, username: &str) -> ViewerSnapshot {
        ViewerSnapshot {
            user_id: ViewerId::new(id),
            sec_uid: None,
            username: username.to_owned(),
            display_name: username.to_owned(),
            is_tiktok_mod: false,
            is_local_mod_whitelisted: false,
            total_coins_gifted: 0,
            message_count: 1,
            tags: Vec::new(),
        }
    }

    #[test]
    fn duel_transfers_points_and_enforces_cooldown() {
        let mut engine = EconomyEngine::default();
        let alice = viewer("u-1", "alice");
        let bob = viewer("u-2", "bob");
        engine.award_points(&alice, 100);
        engine.award_points(&bob, 100);

        let now = Instant::now();
        let (winner, loser, w_bal, l_bal) = engine
            .resolve_duel("u-1", "@bob", 40, Duration::from_secs(60), now, true)
            .expect("duel should succeed");
        assert_eq!(winner, "u-1");
        assert_eq!(loser, "u-2");
        assert_eq!(w_bal, 140);
        assert_eq!(l_bal, 60);

        let cd_err = engine
            .resolve_duel("u-1", "@bob", 10, Duration::from_secs(60), now, true)
            .expect_err("second immediate duel must hit cooldown");
        assert!(cd_err.contains("cooldown"));
    }

    #[test]
    fn redemption_deducts_balance_and_builds_sorted_leaderboard() {
        let mut engine = EconomyEngine::default();
        let alice = viewer("u-1", "alice");
        let bob = viewer("u-2", "bob");
        engine.award_points(&alice, 150);
        engine.award_points(&bob, 300);

        let remaining = engine
            .redeem("u-1", "hydrate", 100)
            .expect("redeem should succeed");
        assert_eq!(remaining, 50);

        let snap = engine.leaderboard_snapshot("pts", 5);
        assert_eq!(snap.entries.len(), 2);
        assert_eq!(snap.entries[0].username, "bob");
        assert_eq!(snap.entries[0].points, 300);
        assert_eq!(snap.entries[1].username, "alice");
        assert_eq!(snap.entries[1].points, 50);
    }
}
