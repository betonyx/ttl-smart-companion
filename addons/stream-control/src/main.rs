//! Out-of-process `stream-control` starter addon for TTL Smart Companion (SRS Section 5.6).

use std::collections::HashMap;

use anyhow::Result;
use tracing::{info, warn};
use ttl_addon_sdk::{AddonClient, AddonConnection, AddonEnv, AddonIncoming};
use ttl_protocol::{CoreEvent, ViewerSnapshot};

/// Single atomic step inside a macro preset.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MacroStep {
    ObsScene {
        scene: String,
    },
    ObsSourceVisible {
        scene: String,
        source: String,
        visible: bool,
    },
    ObsInputMute {
        input: String,
        muted: bool,
    },
    PlaySfx {
        file: String,
    },
}

/// Live declarative settings for `stream-control`.
#[derive(Debug, Clone)]
struct StreamControlSettings {
    audio_alias: String,
    sfx_volume: f32,
    soundboard_slots: HashMap<String, String>,
    macro_presets: HashMap<String, Vec<MacroStep>>,
    gift_macro_trigger: String,
    gift_macro_min_coins: u64,
    mod_only_commands: bool,
}

impl Default for StreamControlSettings {
    fn default() -> Self {
        let mut settings = Self {
            audio_alias: "obs_alerts".to_owned(),
            sfx_volume: 0.8,
            soundboard_slots: HashMap::new(),
            macro_presets: HashMap::new(),
            gift_macro_trigger: "confetti".to_owned(),
            gift_macro_min_coins: 100,
            mod_only_commands: true,
        };
        settings.soundboard_slots = parse_soundboard_slots(
            "!airhorn=sfx/airhorn.ogg,!applause=sfx/applause.ogg,!drumroll=sfx/drumroll.ogg",
        );
        settings.macro_presets = parse_macro_presets(
            "brb=scene:BRB;mute:Mic/Aux:true,live=scene:Main;mute:Mic/Aux:false,confetti=source:Main:GiftConfetti:true;sfx:sfx/chime.ogg",
        );
        settings
    }
}

impl StreamControlSettings {
    fn apply_json(&mut self, val: &serde_json::Value) {
        if let Some(alias) = val.get("audio_alias").and_then(|v| v.as_str())
            && !alias.trim().is_empty()
        {
            self.audio_alias = alias.trim().to_owned();
        }
        if let Some(vol) = val.get("sfx_volume").and_then(|v| v.as_f64()) {
            self.sfx_volume = (vol as f32).clamp(0.0, 1.0);
        }
        if let Some(slots) = val.get("soundboard_slots").and_then(|v| v.as_str()) {
            self.soundboard_slots = parse_soundboard_slots(slots);
        }
        if let Some(presets) = val.get("macro_presets").and_then(|v| v.as_str()) {
            self.macro_presets = parse_macro_presets(presets);
        }
        if let Some(trigger) = val.get("gift_macro_trigger").and_then(|v| v.as_str()) {
            self.gift_macro_trigger = trigger.trim().to_ascii_lowercase();
        }
        if let Some(coins) = val.get("gift_macro_min_coins").and_then(|v| v.as_u64()) {
            self.gift_macro_min_coins = coins.max(1);
        }
        if let Some(mod_only) = val.get("mod_only_commands").and_then(|v| v.as_bool()) {
            self.mod_only_commands = mod_only;
        }
    }

    fn is_authorized(&self, viewer: &ViewerSnapshot) -> bool {
        if !self.mod_only_commands {
            return true;
        }
        viewer.is_tiktok_mod
            || viewer.is_local_mod_whitelisted
            || viewer.tags.iter().any(|t| t.eq_ignore_ascii_case("vip"))
    }
}

fn parse_soundboard_slots(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for entry in raw.split(',') {
        let Some((cmd, file)) = entry.split_once('=') else {
            continue;
        };
        let cmd_clean = cmd.trim().to_ascii_lowercase();
        let file_clean = file.trim();
        if !cmd_clean.is_empty() && !file_clean.is_empty() {
            map.insert(cmd_clean, file_clean.to_owned());
        }
    }
    map
}

fn parse_macro_presets(raw: &str) -> HashMap<String, Vec<MacroStep>> {
    let mut map = HashMap::new();
    for entry in raw.split(',') {
        let Some((name, steps_raw)) = entry.split_once('=') else {
            continue;
        };
        let preset_name = name.trim().to_ascii_lowercase();
        if preset_name.is_empty() {
            continue;
        }
        let mut steps = Vec::new();
        for step_raw in steps_raw.split(';') {
            let parts: Vec<&str> = step_raw.trim().split(':').collect();
            match parts.as_slice() {
                ["scene", scene] if !scene.is_empty() => {
                    steps.push(MacroStep::ObsScene {
                        scene: (*scene).to_owned(),
                    });
                }
                ["source", scene, source, vis] if !scene.is_empty() && !source.is_empty() => {
                    steps.push(MacroStep::ObsSourceVisible {
                        scene: (*scene).to_owned(),
                        source: (*source).to_owned(),
                        visible: *vis == "true" || *vis == "1",
                    });
                }
                ["mute", input, muted] if !input.is_empty() => {
                    steps.push(MacroStep::ObsInputMute {
                        input: (*input).to_owned(),
                        muted: *muted == "true" || *muted == "1",
                    });
                }
                ["sfx", file] if !file.is_empty() => {
                    steps.push(MacroStep::PlaySfx {
                        file: (*file).to_owned(),
                    });
                }
                _ => {}
            }
        }
        if !steps.is_empty() {
            map.insert(preset_name, steps);
        }
    }
    map
}

async fn execute_macro(
    client: &AddonClient,
    settings: &StreamControlSettings,
    preset_name: &str,
) {
    let key = preset_name.trim().to_ascii_lowercase();
    let Some(steps) = settings.macro_presets.get(&key) else {
        warn!(preset = %preset_name, "Unknown stream-control macro preset");
        return;
    };
    for step in steps {
        let res = match step {
            MacroStep::ObsScene { scene } => client.obs_set_scene(scene).await,
            MacroStep::ObsSourceVisible {
                scene,
                source,
                visible,
            } => client.obs_set_source_visible(scene, source, *visible).await,
            MacroStep::ObsInputMute { input, muted } => {
                client.obs_set_input_mute(input, *muted).await
            }
            MacroStep::PlaySfx { file } => {
                client
                    .play_sfx(&settings.audio_alias, file, settings.sfx_volume)
                    .await
            }
        };
        if let Err(err) = res {
            warn!(preset = %preset_name, step = ?step, error = %err, "Macro step failed");
        }
    }
}

async fn handle_rule_dispatch(
    client: &AddonClient,
    settings: &StreamControlSettings,
    action: &str,
    params: &serde_json::Value,
) {
    match action {
        "play_sfx" => {
            if let Some(file) = params.get("file").and_then(|v| v.as_str()) {
                let alias = params
                    .get("alias")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&settings.audio_alias);
                let vol = params
                    .get("volume")
                    .and_then(|v| v.as_f64())
                    .map_or(settings.sfx_volume, |v| (v as f32).clamp(0.0, 1.0));
                if let Err(err) = client.play_sfx(alias, file, vol).await {
                    warn!(file = %file, error = %err, "play_sfx failed");
                }
            }
        }
        "trigger_macro" => {
            if let Some(preset) = params.get("preset").and_then(|v| v.as_str()) {
                execute_macro(client, settings, preset).await;
            }
        }
        "obs_scene" => {
            if let Some(scene) = params.get("scene").and_then(|v| v.as_str())
                && let Err(err) = client.obs_set_scene(scene).await
            {
                warn!(scene = %scene, error = %err, "obs_scene failed");
            }
        }
        "obs_toggle_source" => {
            if let (Some(scene), Some(source), Some(visible)) = (
                params.get("scene").and_then(|v| v.as_str()),
                params.get("source").and_then(|v| v.as_str()),
                params.get("visible").and_then(|v| v.as_bool()),
            ) && let Err(err) = client.obs_set_source_visible(scene, source, visible).await
            {
                warn!(scene = %scene, source = %source, error = %err, "obs_toggle_source failed");
            }
        }
        "obs_mute" => {
            if let (Some(input), Some(muted)) = (
                params.get("input").and_then(|v| v.as_str()),
                params.get("muted").and_then(|v| v.as_bool()),
            ) && let Err(err) = client.obs_set_input_mute(input, muted).await
            {
                warn!(input = %input, error = %err, "obs_mute failed");
            }
        }
        "obs_volume" => {
            if let (Some(input), Some(vol)) = (
                params.get("input").and_then(|v| v.as_str()),
                params.get("volume_mul").and_then(|v| v.as_f64()),
            ) && let Err(err) = client.obs_set_input_volume(input, vol as f32).await
            {
                warn!(input = %input, error = %err, "obs_volume failed");
            }
        }
        "tts_speak" => {
            if let Some(text) = params.get("text").and_then(|v| v.as_str()) {
                let alias = params
                    .get("alias")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&settings.audio_alias);
                let voice = params.get("voice").and_then(|v| v.as_str()).unwrap_or("");
                let priority = params
                    .get("priority")
                    .and_then(|v| v.as_str())
                    .unwrap_or("normal");
                if let Err(err) = client.tts_speak(alias, text, voice, priority).await {
                    warn!(error = %err, "tts_speak failed");
                }
            }
        }
        other => {
            warn!(action = %other, "Unknown rule_dispatch action for stream-control");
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
    let mut settings = StreamControlSettings::default();
    settings.apply_json(&conn.handshake.initial_settings);

    info!(
        alias = %settings.audio_alias,
        slots = settings.soundboard_slots.len(),
        macros = settings.macro_presets.len(),
        "stream-control ready"
    );

    while let Some(msg) = conn.incoming_rx.recv().await {
        match msg {
            AddonIncoming::SettingsUpdated(val) => {
                settings.apply_json(&val);
                info!(alias = %settings.audio_alias, "Updated stream-control settings");
            }
            AddonIncoming::RuleDispatch { action, params, .. } => {
                handle_rule_dispatch(&conn.client, &settings, &action, &params).await;
            }
            AddonIncoming::Event(envelope) => match &envelope.payload {
                CoreEvent::Chat(chat) if settings.is_authorized(&chat.viewer) => {
                    let mut parts = chat.text.split_whitespace();
                    let Some(cmd) = parts.next() else {
                        continue;
                    };
                    let cmd_lower = cmd.to_ascii_lowercase();
                    if cmd_lower == "!macro" {
                        if let Some(preset) = parts.next() {
                            execute_macro(&conn.client, &settings, preset).await;
                        }
                    } else if let Some(file) = settings.soundboard_slots.get(&cmd_lower)
                        && let Err(err) = conn
                            .client
                            .play_sfx(&settings.audio_alias, file, settings.sfx_volume)
                            .await
                    {
                        warn!(cmd = %cmd_lower, error = %err, "Soundboard SFX failed");
                    }
                }
                CoreEvent::Gift(gift) if gift.repeat_end => {
                    let total = gift.diamond_cost.saturating_mul(u64::from(gift.repeat_count));
                    if total >= settings.gift_macro_min_coins
                        && !settings.gift_macro_trigger.is_empty()
                    {
                        execute_macro(&conn.client, &settings, &settings.gift_macro_trigger).await;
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

    #[test]
    fn parses_soundboard_slots_and_macro_presets() {
        let slots = parse_soundboard_slots("!airhorn=sfx/airhorn.ogg, !boom=sfx/boom.wav");
        assert_eq!(
            slots.get("!airhorn").map(String::as_str),
            Some("sfx/airhorn.ogg")
        );
        assert_eq!(slots.get("!boom").map(String::as_str), Some("sfx/boom.wav"));

        let presets = parse_macro_presets(
            "brb=scene:BRB;mute:Mic:true,hype=source:Main:Confetti:true;sfx:sfx/hype.ogg",
        );
        assert_eq!(
            presets.get("brb"),
            Some(&vec![
                MacroStep::ObsScene {
                    scene: "BRB".to_owned(),
                },
                MacroStep::ObsInputMute {
                    input: "Mic".to_owned(),
                    muted: true,
                },
            ])
        );
        assert_eq!(
            presets.get("hype"),
            Some(&vec![
                MacroStep::ObsSourceVisible {
                    scene: "Main".to_owned(),
                    source: "Confetti".to_owned(),
                    visible: true,
                },
                MacroStep::PlaySfx {
                    file: "sfx/hype.ogg".to_owned(),
                },
            ])
        );
    }
}
