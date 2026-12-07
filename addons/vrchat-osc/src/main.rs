//! Out-of-process `vrchat-osc` starter addon for TTL Smart Companion (SRS Section 5.6).

mod osc;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::net::UdpSocket;
use tokio::sync::Semaphore;
use tracing::{info, warn};
use ttl_addon_sdk::{AddonClient, AddonConnection, AddonEnv, AddonIncoming};
use ttl_protocol::{CoreEvent, GiftEvent};

use crate::osc::{OscArg, encode_avatar_param, encode_chatbox_input, send_osc_udp};

const MAX_CONCURRENT_PULSES: usize = 32;

/// Live declarative settings for `vrchat-osc`.
#[derive(Debug, Clone)]
struct VrchatSettings {
    osc_host: String,
    osc_port: u16,
    chatbox_enabled: bool,
    gift_pulse_sec: f64,
    target_mode: String,
    min_coins: u64,
    gift_param_map: HashMap<String, String>,
    default_param: String,
}

impl Default for VrchatSettings {
    fn default() -> Self {
        let mut gift_param_map = HashMap::new();
        gift_param_map.insert("rose".to_owned(), "GiftRose".to_owned());
        gift_param_map.insert("galaxy".to_owned(), "GiftGalaxy".to_owned());
        Self {
            osc_host: "127.0.0.1".to_owned(),
            osc_port: 9000,
            chatbox_enabled: true,
            gift_pulse_sec: 3.0,
            target_mode: "all_gifts".to_owned(),
            min_coins: 50,
            gift_param_map,
            default_param: "GiftSparkle".to_owned(),
        }
    }
}

impl VrchatSettings {
    fn apply_json(&mut self, value: &serde_json::Value) {
        if let Some(host) = value.get("osc_host").and_then(|v| v.as_str())
            && !host.trim().is_empty()
        {
            self.osc_host = host.trim().to_owned();
        }
        if let Some(port) = value.get("osc_port").and_then(|v| v.as_u64())
            && let Ok(port_u16) = u16::try_from(port)
            && port_u16 >= 1024
        {
            self.osc_port = port_u16;
        }
        if let Some(enabled) = value.get("chatbox_enabled").and_then(|v| v.as_bool()) {
            self.chatbox_enabled = enabled;
        }
        if let Some(sec) = value.get("gift_pulse_sec").and_then(|v| v.as_f64()) {
            self.gift_pulse_sec = sec.clamp(0.5, 10.0);
        }
        if let Some(mode) = value.get("target_mode").and_then(|v| v.as_str()) {
            self.target_mode = mode.to_owned();
        }
        if let Some(min_coins) = value.get("min_coins").and_then(|v| v.as_u64()) {
            self.min_coins = min_coins.max(1);
        }
        if let Some(map_str) = value.get("gift_param_map").and_then(|v| v.as_str()) {
            let (parsed, default_param) = parse_gift_param_map(map_str);
            self.gift_param_map = parsed;
            self.default_param = default_param;
        }
    }

    fn target_addr(&self) -> SocketAddr {
        let ip = self
            .osc_host
            .parse::<IpAddr>()
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        SocketAddr::new(ip, self.osc_port)
    }

    fn should_trigger_gift(&self, gift: &GiftEvent) -> bool {
        if !gift.repeat_end && gift.repeat_count > 1 {
            return false;
        }
        match self.target_mode.as_str() {
            "vip_only" => gift
                .viewer
                .tags
                .iter()
                .any(|t| t.eq_ignore_ascii_case("vip")),
            "min_coins" => {
                let total = gift.diamond_cost.saturating_mul(u64::from(gift.repeat_count));
                total >= self.min_coins
            }
            _ => true,
        }
    }

    fn resolve_param_for_gift(&self, gift_name: &str) -> String {
        self.gift_param_map
            .get(&gift_name.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| self.default_param.clone())
    }
}

fn parse_gift_param_map(raw: &str) -> (HashMap<String, String>, String) {
    let mut map = HashMap::new();
    let mut default_param = "GiftSparkle".to_owned();
    for pair in raw.split(',') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if key.is_empty() || val.is_empty() {
            continue;
        }
        if key == "default" {
            default_param = val.to_owned();
        } else {
            map.insert(key, val.to_owned());
        }
    }
    (map, default_param)
}

fn spawn_bool_pulse(
    socket: Arc<UdpSocket>,
    target: SocketAddr,
    param_name: String,
    duration: Duration,
    limiter: Arc<Semaphore>,
) {
    tokio::spawn(async move {
        let Ok(_permit) = limiter.try_acquire_owned() else {
            warn!(param = %param_name, "OSC pulse concurrency limit reached; skipping pulse");
            return;
        };
        let on_pkt = encode_avatar_param(&param_name, OscArg::Bool(true));
        if let Err(err) = send_osc_udp(&socket, target, &on_pkt).await {
            warn!(param = %param_name, error = %err, "Failed sending OSC pulse ON");
            return;
        }
        tokio::time::sleep(duration).await;
        let off_pkt = encode_avatar_param(&param_name, OscArg::Bool(false));
        if let Err(err) = send_osc_udp(&socket, target, &off_pkt).await {
            warn!(param = %param_name, error = %err, "Failed sending OSC pulse OFF");
        }
    });
}

async fn handle_rule_dispatch(
    action: &str,
    params: &serde_json::Value,
    settings: &VrchatSettings,
    socket: &Arc<UdpSocket>,
    limiter: &Arc<Semaphore>,
) {
    let target = settings.target_addr();
    match action {
        "trigger_param" => {
            let Some(name) = params.get("name").and_then(|v| v.as_str()) else {
                return;
            };
            let pulse_sec = params
                .get("pulse_sec")
                .and_then(|v| v.as_f64())
                .unwrap_or(settings.gift_pulse_sec)
                .clamp(0.1, 30.0);

            match params.get("value") {
                Some(serde_json::Value::Bool(true)) | None => {
                    spawn_bool_pulse(
                        Arc::clone(socket),
                        target,
                        name.to_owned(),
                        Duration::from_secs_f64(pulse_sec),
                        Arc::clone(limiter),
                    );
                }
                Some(serde_json::Value::Bool(false)) => {
                    let pkt = encode_avatar_param(name, OscArg::Bool(false));
                    let _ = send_osc_udp(socket, target, &pkt).await;
                }
                Some(serde_json::Value::Number(n)) => {
                    let arg = if let Some(i) = n.as_i64().and_then(|v| i32::try_from(v).ok()) {
                        OscArg::Int(i)
                    } else {
                        OscArg::Float(n.as_f64().unwrap_or(0.0) as f32)
                    };
                    let pkt = encode_avatar_param(name, arg);
                    let _ = send_osc_udp(socket, target, &pkt).await;
                }
                Some(serde_json::Value::String(s)) => {
                    let pkt = encode_avatar_param(name, OscArg::String(s.clone()));
                    let _ = send_osc_udp(socket, target, &pkt).await;
                }
                _ => {}
            }
        }
        "chatbox" => {
            if let Some(text) = params.get("text").and_then(|v| v.as_str()) {
                let pkt = encode_chatbox_input(text, true, true);
                let _ = send_osc_udp(socket, target, &pkt).await;
            }
        }
        other => {
            warn!(action = %other, "Unknown rule_dispatch action for vrchat-osc");
        }
    }
}

async fn record_viewer_trigger(client: &AddonClient, user_id: &str, trigger: &str) {
    let payload = serde_json::json!({
        "last_trigger": trigger,
    });
    if let Err(err) = client.crm_meta_set(user_id, "last_osc_trigger", payload).await {
        warn!(user_id = %user_id, error = %err, "Failed persisting vrchat-osc metadata");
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
    let mut settings = VrchatSettings::default();
    settings.apply_json(&conn.handshake.initial_settings);

    let socket = Arc::new(UdpSocket::bind("0.0.0.0:0").await?);
    let pulse_limiter = Arc::new(Semaphore::new(MAX_CONCURRENT_PULSES));

    info!(
        target = %settings.target_addr(),
        chatbox = settings.chatbox_enabled,
        "vrchat-osc ready"
    );

    while let Some(msg) = conn.incoming_rx.recv().await {
        match msg {
            AddonIncoming::SettingsUpdated(val) => {
                settings.apply_json(&val);
                info!(target = %settings.target_addr(), "Updated vrchat-osc settings");
            }
            AddonIncoming::RuleDispatch { action, params, .. } => {
                handle_rule_dispatch(&action, &params, &settings, &socket, &pulse_limiter).await;
            }
            AddonIncoming::Event(envelope) => match &envelope.payload {
                CoreEvent::Gift(gift) if settings.should_trigger_gift(gift) => {
                    let param = settings.resolve_param_for_gift(&gift.gift_name);
                    let target = settings.target_addr();
                    spawn_bool_pulse(
                        Arc::clone(&socket),
                        target,
                        param.clone(),
                        Duration::from_secs_f64(settings.gift_pulse_sec),
                        Arc::clone(&pulse_limiter),
                    );
                    if settings.chatbox_enabled {
                        let msg_text = format!(
                            "{} sent {} x{}!",
                            gift.viewer.display_name, gift.gift_name, gift.repeat_count
                        );
                        let pkt = encode_chatbox_input(&msg_text, true, true);
                        let _ = send_osc_udp(&socket, target, &pkt).await;
                    }
                    record_viewer_trigger(
                        &conn.client,
                        gift.viewer.user_id.as_str(),
                        &format!("gift:{}:{param}", gift.gift_name),
                    )
                    .await;
                }
                CoreEvent::Follow(follow) => {
                    let target = settings.target_addr();
                    spawn_bool_pulse(
                        Arc::clone(&socket),
                        target,
                        "NewFollower".to_owned(),
                        Duration::from_secs_f64(settings.gift_pulse_sec),
                        Arc::clone(&pulse_limiter),
                    );
                    if settings.chatbox_enabled {
                        let msg_text = format!("New follower: {}!", follow.viewer.display_name);
                        let pkt = encode_chatbox_input(&msg_text, true, true);
                        let _ = send_osc_udp(&socket, target, &pkt).await;
                    }
                    record_viewer_trigger(&conn.client, follow.viewer.user_id.as_str(), "follow")
                        .await;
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
    use ttl_protocol::{ViewerId, ViewerSnapshot};

    fn sample_gift(name: &str, coins: u64, vip: bool) -> GiftEvent {
        GiftEvent {
            gift_id: "g1".to_owned(),
            gift_name: name.to_owned(),
            viewer: ViewerSnapshot {
                user_id: ViewerId::new("u-1"),
                sec_uid: None,
                username: "alice".to_owned(),
                display_name: "Alice".to_owned(),
                is_tiktok_mod: false,
                is_local_mod_whitelisted: false,
                total_coins_gifted: coins,
                message_count: 1,
                tags: if vip {
                    vec!["VIP".to_owned()]
                } else {
                    Vec::new()
                },
            },
            diamond_cost: coins,
            repeat_count: 1,
            repeat_end: true,
            combo_group_id: "c1".to_owned(),
        }
    }

    #[test]
    fn target_mode_filtering_works() {
        let mut settings = VrchatSettings::default();
        settings.apply_json(&serde_json::json!({
            "target_mode": "vip_only",
            "min_coins": 100
        }));
        assert!(!settings.should_trigger_gift(&sample_gift("Rose", 1, false)));
        assert!(settings.should_trigger_gift(&sample_gift("Rose", 1, true)));

        settings.apply_json(&serde_json::json!({
            "target_mode": "min_coins",
            "min_coins": 100
        }));
        assert!(!settings.should_trigger_gift(&sample_gift("Rose", 10, false)));
        assert!(settings.should_trigger_gift(&sample_gift("Galaxy", 1000, false)));
    }

    #[test]
    fn gift_param_map_falls_back_to_default() {
        let mut settings = VrchatSettings::default();
        settings.apply_json(&serde_json::json!({
            "gift_param_map": "Rose=MyRose,default=FallbackParam"
        }));
        assert_eq!(settings.resolve_param_for_gift("rose"), "MyRose");
        assert_eq!(settings.resolve_param_for_gift("Unknown"), "FallbackParam");
    }
}
