//! Out-of-process `live-buddies` starter addon for TTL Smart Companion (SRS Section 5.6).
//!
//! Synchronizes declarative `ttl-app` settings atomically to `./overlays/config.json`
//! while the Canvas overlay renders viewer avatars directly from `/ws/events`.

use anyhow::Result;
use serde::Serialize;
use tracing::{info, warn};
use ttl_addon_sdk::{AddonConnection, AddonEnv, AddonIncoming, write_scoped_json_atomic};

/// Overlay configuration synced to `overlays/config.json`.
#[derive(Debug, Clone, Serialize)]
struct BuddiesConfig {
    avatar_scale: f64,
    idle_timeout_sec: u64,
    max_buddies: usize,
    gift_reaction_intensity: f64,
}

impl Default for BuddiesConfig {
    fn default() -> Self {
        Self {
            avatar_scale: 1.0,
            idle_timeout_sec: 120,
            max_buddies: 20,
            gift_reaction_intensity: 1.5,
        }
    }
}

impl BuddiesConfig {
    fn apply_json(&mut self, val: &serde_json::Value) {
        if let Some(scale) = val.get("avatar_scale").and_then(|v| v.as_f64()) {
            self.avatar_scale = scale.clamp(0.5, 2.5);
        }
        if let Some(timeout) = val.get("idle_timeout_sec").and_then(|v| v.as_u64()) {
            self.idle_timeout_sec = timeout.clamp(15, 600);
        }
        if let Some(max) = val.get("max_buddies").and_then(|v| v.as_u64()) {
            self.max_buddies = (max as usize).clamp(1, 60);
        }
        if let Some(intensity) = val.get("gift_reaction_intensity").and_then(|v| v.as_f64()) {
            self.gift_reaction_intensity = intensity.clamp(0.5, 3.0);
        }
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
    let mut cfg = BuddiesConfig::default();
    cfg.apply_json(&conn.handshake.initial_settings);

    if let Err(err) = write_scoped_json_atomic(conn.client.data_dir(), "overlays/config.json", &cfg)
    {
        warn!(error = %err, "Failed writing initial overlays/config.json");
    }

    info!(
        scale = cfg.avatar_scale,
        max_buddies = cfg.max_buddies,
        "live-buddies ready"
    );

    while let Some(msg) = conn.incoming_rx.recv().await {
        if let AddonIncoming::SettingsUpdated(val) = msg {
            cfg.apply_json(&val);
            if let Err(err) =
                write_scoped_json_atomic(conn.client.data_dir(), "overlays/config.json", &cfg)
            {
                warn!(error = %err, "Failed updating overlays/config.json");
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_overlay_settings_safely() {
        let mut cfg = BuddiesConfig::default();
        cfg.apply_json(&serde_json::json!({
            "avatar_scale": 9.9,
            "idle_timeout_sec": 5,
            "max_buddies": 500,
            "gift_reaction_intensity": 0.1
        }));
        assert!((cfg.avatar_scale - 2.5).abs() < f64::EPSILON);
        assert_eq!(cfg.idle_timeout_sec, 15);
        assert_eq!(cfg.max_buddies, 60);
        assert!((cfg.gift_reaction_intensity - 0.5).abs() < f64::EPSILON);
    }
}
