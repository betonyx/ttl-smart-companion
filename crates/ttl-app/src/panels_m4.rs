//! Milestone 4 Operate-mode panels:
//! - `core.obs_control` (1 Hz tabular stream health telemetry, scene switcher, source toggles, audio mixer)
//! - `core.audio_tts` (logical audio alias bindings, offline Piper TTS voice selector, queue viewer, Skip/Flush/Mute)
//! - `core.rule_engine` (`./data/rules.toml` list/toggle/test, Trigger -> Condition -> Action builder, execution log)

use egui::{RichText, ScrollArea, Ui};
use ttl_core::CoreHandle;
use ttl_protocol::{
    AUDIO_ALIAS_DESKTOP_MONITOR, AUDIO_ALIAS_OBS_ALERTS, AUDIO_ALIAS_VR_HEADSET,
    AudioAliasBinding, AutomationRule, ConditionOp, CoreCommand, MissingDevicePolicy, ObsCommand,
    ObsConnectionState, RuleAction, RuleCondition, RuleCooldown, RuleExecutionStatus, RuleTrigger,
    TtsPriority,
};
use ttl_storage::{AppConfig, ObsPassword, OsKeyringStore};
use zeroize::Zeroize;

use crate::i18n::I18n;
use crate::theme;

const STANDARD_AUDIO_ALIASES: [&str; 3] = [
    AUDIO_ALIAS_VR_HEADSET,
    AUDIO_ALIAS_OBS_ALERTS,
    AUDIO_ALIAS_DESKTOP_MONITOR,
];

const TRIGGER_EVENTS: [&str; 6] = ["Gift", "Chat", "Follow", "LikeBatch", "Join", "Share"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftActionType {
    TtsSpeak,
    AudioPlaySfx,
    ObsSwitchScene,
    ObsToggleSource,
    ObsSetMute,
    AddonDispatch,
}

impl DraftActionType {
    const ALL: [Self; 6] = [
        Self::TtsSpeak,
        Self::AudioPlaySfx,
        Self::ObsSwitchScene,
        Self::ObsToggleSource,
        Self::ObsSetMute,
        Self::AddonDispatch,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::TtsSpeak => "tts_speak",
            Self::AudioPlaySfx => "audio_play_sfx",
            Self::ObsSwitchScene => "obs_switch_scene",
            Self::ObsToggleSource => "obs_toggle_source",
            Self::ObsSetMute => "obs_set_mute",
            Self::AddonDispatch => "addon_dispatch (M5)",
        }
    }
}

/// UI draft state for Milestone 4 panels. Sensitive OBS password draft is zeroized on connect/drop.
pub struct M4UiState {
    /// Draft OBS WebSocket host.
    pub obs_host_draft: String,
    /// Draft OBS WebSocket port.
    pub obs_port_draft: String,
    /// Masked OBS WebSocket password draft (stored via OS Keyring, never in `config.toml`).
    pub obs_password_draft: String,
    /// Quick test TTS target alias.
    pub tts_test_alias: String,
    /// Quick test TTS text input.
    pub tts_test_text: String,
    /// Quick test TTS priority.
    pub tts_test_priority: TtsPriority,
    /// Rule builder drafts.
    pub rule_id_draft: String,
    /// Optional profile scope filter (empty = all profiles).
    pub rule_profile_scope_draft: String,
    /// Trigger event name.
    pub rule_trigger_event: String,
    /// Optional condition field.
    pub rule_cond_field: String,
    /// Condition operator.
    pub rule_cond_op: ConditionOp,
    /// Condition comparison value text.
    pub rule_cond_value: String,
    /// Global cooldown seconds.
    pub rule_global_cd_sec: u64,
    /// Per-viewer cooldown seconds.
    pub rule_viewer_cd_sec: u64,
    /// Action type selector.
    pub rule_action_type: DraftActionType,
    /// Action target (audio alias / OBS scene / OBS input / addon ID).
    pub rule_action_target: String,
    /// Action payload (TTS template / SFX file / OBS source / addon action).
    pub rule_action_param: String,
    /// Optional auto-revert seconds for `obs_toggle_source`.
    pub rule_auto_revert_sec: u64,
}

impl M4UiState {
    /// Initializes M4 drafts from loaded portable config.
    #[must_use]
    pub fn from_config(config: &AppConfig) -> Self {
        Self {
            obs_host_draft: config.obs_host.clone(),
            obs_port_draft: config.obs_port.to_string(),
            obs_password_draft: String::new(),
            tts_test_alias: AUDIO_ALIAS_VR_HEADSET.to_owned(),
            tts_test_text: String::new(),
            tts_test_priority: TtsPriority::Normal,
            rule_id_draft: "gift_celebration".to_owned(),
            rule_profile_scope_draft: String::new(),
            rule_trigger_event: "Gift".to_owned(),
            rule_cond_field: "gift.diamond_cost".to_owned(),
            rule_cond_op: ConditionOp::Gte,
            rule_cond_value: "50".to_owned(),
            rule_global_cd_sec: 5,
            rule_viewer_cd_sec: 30,
            rule_action_type: DraftActionType::TtsSpeak,
            rule_action_target: AUDIO_ALIAS_VR_HEADSET.to_owned(),
            rule_action_param: "{viewer.display_name} sent {gift.name}".to_owned(),
            rule_auto_revert_sec: 4,
        }
    }

    /// Zeroizes sensitive password draft from memory.
    pub fn zeroize_secrets(&mut self) {
        self.obs_password_draft.zeroize();
    }
}

impl Drop for M4UiState {
    fn drop(&mut self) {
        self.zeroize_secrets();
    }
}

/// Renders `core.obs_control` (1 Hz tabular telemetry, connection controls, scene switcher,
/// source visibility toggles, and audio mixer).
pub fn render_obs_control_panel(
    ui: &mut Ui,
    core: &CoreHandle,
    i18n: &I18n,
    state: &mut M4UiState,
    config: &mut AppConfig,
    persist_config: &mut bool,
    status_toast: &mut Option<String>,
) {
    let obs = core.obs_snapshot();

    ScrollArea::vertical().id_salt("obs_control_scroll").show(ui, |ui| {
        // 1. Connection & Credentials
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(i18n.t("obs.section.connection"))
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            let (badge_key, badge_color) = obs_state_badge(&obs.connection_state);
            ui.label(
                RichText::new(format!("[{}]", i18n.t(badge_key)))
                    .monospace()
                    .strong()
                    .small()
                    .color(badge_color),
            );
        });
        if let ObsConnectionState::AuthFailed { ref reason } = obs.connection_state {
            ui.label(RichText::new(reason).small().color(theme::ACCENT_ALERT));
        }

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(i18n.t("obs.host")).small().color(theme::TEXT_MUTED));
            ui.add(egui::TextEdit::singleline(&mut state.obs_host_draft).desired_width(110.0));

            ui.label(RichText::new(i18n.t("obs.port")).small().color(theme::TEXT_MUTED));
            ui.add(egui::TextEdit::singleline(&mut state.obs_port_draft).desired_width(56.0));

            ui.label(RichText::new(i18n.t("obs.password")).small().color(theme::TEXT_MUTED));
            ui.add(
                egui::TextEdit::singleline(&mut state.obs_password_draft)
                    .password(true)
                    .desired_width(110.0),
            );

            let connected = matches!(
                obs.connection_state,
                ObsConnectionState::Connected
                    | ObsConnectionState::Connecting
                    | ObsConnectionState::Authenticating
                    | ObsConnectionState::Reconnecting { .. }
            );
            if connected {
                if ui
                    .button(RichText::new(i18n.t("obs.disconnect")).color(theme::ACCENT_ALERT))
                    .clicked()
                {
                    let _ = core.try_send_command(CoreCommand::DisconnectObs);
                }
                if ui.button(i18n.t("obs.refresh")).clicked() {
                    let _ = core.try_send_command(CoreCommand::ObsControl {
                        command: ObsCommand::RefreshState,
                    });
                }
            } else if ui
                .button(RichText::new(i18n.t("obs.connect")).strong().color(theme::ACCENT_INFO))
                .clicked()
            {
                let host = state.obs_host_draft.trim().to_owned();
                let port = state.obs_port_draft.trim().parse::<u16>().unwrap_or(4455);
                config.obs_host = host.clone();
                config.obs_port = port;
                *persist_config = true;

                let pwd_opt = if !state.obs_password_draft.is_empty() {
                    let pwd = ObsPassword::new(state.obs_password_draft.clone());
                    if let Err(err) = OsKeyringStore::default().save_obs_password(&pwd) {
                        *status_toast = Some(err.to_string());
                    }
                    state.zeroize_secrets();
                    Some(pwd)
                } else {
                    OsKeyringStore::default().load_obs_password().ok().flatten()
                };

                let _ = core.try_connect_obs_with_password(host, port, pwd_opt);
            }
        });
        ui.label(
            RichText::new(i18n.t("obs.password_note"))
                .small()
                .color(theme::TEXT_MUTED),
        );

        ui.add_space(10.0);
        ui.separator();

        // 2. 1 Hz Stream Health Telemetry (tabular monospace numerals)
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(i18n.t("obs.section.telemetry"))
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            if obs.telemetry.streaming {
                ui.label(
                    RichText::new(format!("[{}]", i18n.t("obs.badge.live")))
                        .monospace()
                        .strong()
                        .small()
                        .color(theme::ACCENT_ALERT),
                );
            } else {
                ui.label(
                    RichText::new(format!("[{}]", i18n.t("obs.badge.offline")))
                        .monospace()
                        .small()
                        .color(theme::TEXT_MUTED),
                );
            }
            if obs.telemetry.recording {
                ui.label(
                    RichText::new(format!("[{}]", i18n.t("obs.badge.rec")))
                        .monospace()
                        .strong()
                        .small()
                        .color(theme::ACCENT_WARN),
                );
            }
            if !obs.telemetry.stream_timecode.is_empty() {
                ui.label(
                    RichText::new(&obs.telemetry.stream_timecode)
                        .monospace()
                        .small()
                        .color(theme::TEXT_MUTED),
                );
            }
        });

        ui.add_space(4.0);
        egui::Grid::new("obs_telemetry_grid")
            .num_columns(5)
            .spacing([18.0, 4.0])
            .show(ui, |ui| {
                ui.label(RichText::new(i18n.t("obs.metric.fps")).small().color(theme::TEXT_MUTED));
                ui.label(
                    RichText::new(i18n.t("obs.metric.bitrate"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.label(RichText::new(i18n.t("obs.metric.cpu")).small().color(theme::TEXT_MUTED));
                ui.label(
                    RichText::new(i18n.t("obs.metric.dropped"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.label(
                    RichText::new(i18n.t("obs.metric.render_missed"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.end_row();

                let fps_color = if obs.telemetry.fps >= 55.0 || obs.telemetry.fps == 0.0 {
                    theme::TEXT_PRIMARY
                } else if obs.telemetry.fps >= 29.0 {
                    theme::ACCENT_WARN
                } else {
                    theme::ACCENT_ALERT
                };
                ui.label(
                    RichText::new(format!("{:5.1}", obs.telemetry.fps))
                        .monospace()
                        .strong()
                        .color(fps_color),
                );
                ui.label(
                    RichText::new(format!("{:6.0} kbps", obs.telemetry.output_bitrate_kbps))
                        .monospace()
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(format!("{:4.1}%", obs.telemetry.cpu_usage_pct))
                        .monospace()
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                let drop_color = if obs.telemetry.output_skipped_frames > 0 {
                    theme::ACCENT_WARN
                } else {
                    theme::ACCENT_SUCCESS
                };
                ui.label(
                    RichText::new(format!(
                        "{} / {}",
                        obs.telemetry.output_skipped_frames, obs.telemetry.output_total_frames
                    ))
                    .monospace()
                    .color(drop_color),
                );
                ui.label(
                    RichText::new(format!(
                        "{} / {}",
                        obs.telemetry.render_missed_frames, obs.telemetry.render_total_frames
                    ))
                    .monospace()
                    .color(theme::TEXT_MUTED),
                );
                ui.end_row();
            });

        ui.add_space(10.0);
        ui.separator();

        // 3. Scene Switcher
        ui.label(
            RichText::new(i18n.t("obs.section.scenes"))
                .strong()
                .color(theme::TEXT_PRIMARY),
        );
        if obs.scenes.is_empty() {
            ui.label(
                RichText::new(i18n.t("obs.scenes.empty"))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        } else {
            ui.horizontal_wrapped(|ui| {
                for scene in &obs.scenes {
                    let is_active = obs.current_scene.as_deref() == Some(scene.as_str());
                    if ui.selectable_label(is_active, scene).clicked() && !is_active {
                        let _ = core.try_send_command(CoreCommand::ObsControl {
                            command: ObsCommand::SetCurrentProgramScene {
                                scene_name: scene.clone(),
                            },
                        });
                    }
                }
            });
        }

        ui.add_space(10.0);
        ui.separator();

        // 4. Active Scene Source Visibility Toggles
        ui.label(
            RichText::new(i18n.t("obs.section.sources"))
                .strong()
                .color(theme::TEXT_PRIMARY),
        );
        if let Some(active_scene) = &obs.current_scene
            && let Some(items) = obs.scene_items.get(active_scene)
            && !items.is_empty()
        {
            for item in items {
                let mut visible = item.enabled;
                if ui.checkbox(&mut visible, &item.source_name).changed() {
                    let _ = core.try_send_command(CoreCommand::ObsControl {
                        command: ObsCommand::SetSceneItemEnabled {
                            scene_name: active_scene.clone(),
                            source_name: item.source_name.clone(),
                            enabled: visible,
                        },
                    });
                }
            }
        } else {
            ui.label(
                RichText::new(i18n.t("obs.sources.empty"))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        }

        ui.add_space(10.0);
        ui.separator();

        // 5. Audio Mixer Controls
        ui.label(
            RichText::new(i18n.t("obs.section.mixer"))
                .strong()
                .color(theme::TEXT_PRIMARY),
        );
        if obs.audio_inputs.is_empty() {
            ui.label(
                RichText::new(i18n.t("obs.mixer.empty"))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        } else {
            for input in &obs.audio_inputs {
                ui.horizontal(|ui| {
                    let mute_label = if input.muted {
                        RichText::new(i18n.t("obs.mixer.unmute"))
                            .small()
                            .strong()
                            .color(theme::ACCENT_ALERT)
                    } else {
                        RichText::new(i18n.t("obs.mixer.mute"))
                            .small()
                            .color(theme::TEXT_PRIMARY)
                    };
                    if ui.button(mute_label).clicked() {
                        let _ = core.try_send_command(CoreCommand::ObsControl {
                            command: ObsCommand::SetInputMute {
                                input_name: input.input_name.clone(),
                                muted: !input.muted,
                            },
                        });
                    }
                    ui.label(RichText::new(&input.input_name).color(theme::TEXT_PRIMARY));
                    let mut vol = input.volume_mul;
                    if ui
                        .add(egui::Slider::new(&mut vol, 0.0..=1.0).show_value(false))
                        .changed()
                    {
                        let _ = core.try_send_command(CoreCommand::ObsControl {
                            command: ObsCommand::SetInputVolume {
                                input_name: input.input_name.clone(),
                                volume_mul: vol,
                            },
                        });
                    }
                    ui.label(
                        RichText::new(format!("{:5.1} dB", input.volume_db))
                            .monospace()
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                });
            }
        }
    });
}

/// Renders `core.audio_tts` (logical audio alias binding editor, Piper TTS voice selector,
/// live priority queue viewer, and instant Skip / Flush / Mute buttons).
pub fn render_audio_tts_panel(
    ui: &mut Ui,
    core: &CoreHandle,
    i18n: &I18n,
    state: &mut M4UiState,
    config: &mut AppConfig,
    persist_config: &mut bool,
) {
    let snap = core.audio_snapshot();

    ScrollArea::vertical().id_salt("audio_tts_scroll").show(ui, |ui| {
        // 1. Logical Audio Alias Bindings (R.03)
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(i18n.t("audio.section.aliases"))
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            if ui.button(i18n.t("audio.refresh_devices")).clicked() {
                let _ = core.try_send_command(CoreCommand::RefreshAudioDevices);
            }
        });
        ui.add_space(4.0);

        for alias in STANDARD_AUDIO_ALIASES {
            let current = snap.aliases.get(alias).cloned().unwrap_or_else(|| AudioAliasBinding {
                device_id: String::new(),
                missing_device_policy: if alias == AUDIO_ALIAS_VR_HEADSET {
                    MissingDevicePolicy::Mute
                } else {
                    MissingDevicePolicy::FallbackDefault
                },
            });

            let mut selected_dev = current.device_id.clone();
            let mut selected_policy = current.missing_device_policy;

            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(alias)
                        .monospace()
                        .strong()
                        .color(theme::ACCENT_INFO),
                );

                let dev_label = if selected_dev.is_empty() {
                    i18n.t("audio.device.unbound").to_owned()
                } else {
                    selected_dev.clone()
                };
                egui::ComboBox::from_id_salt(format!("audio_dev_{alias}"))
                    .width(210.0)
                    .selected_text(dev_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut selected_dev,
                            String::new(),
                            i18n.t("audio.device.unbound"),
                        );
                        for dev in &snap.devices {
                            let label = if dev.is_default {
                                format!("{} (default)", dev.name)
                            } else {
                                dev.name.clone()
                            };
                            ui.selectable_value(&mut selected_dev, dev.id.clone(), label);
                        }
                    });

                let policy_label = match selected_policy {
                    MissingDevicePolicy::Mute => i18n.t("audio.policy.mute"),
                    MissingDevicePolicy::FallbackDefault => i18n.t("audio.policy.fallback"),
                };
                egui::ComboBox::from_id_salt(format!("audio_policy_{alias}"))
                    .width(150.0)
                    .selected_text(policy_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut selected_policy,
                            MissingDevicePolicy::Mute,
                            i18n.t("audio.policy.mute"),
                        );
                        ui.selectable_value(
                            &mut selected_policy,
                            MissingDevicePolicy::FallbackDefault,
                            i18n.t("audio.policy.fallback"),
                        );
                    });
            });

            if alias == AUDIO_ALIAS_VR_HEADSET {
                ui.label(
                    RichText::new(i18n.t("audio.vr_privacy_hint"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
            }

            if selected_dev != current.device_id
                || selected_policy != current.missing_device_policy
            {
                let _ = core.try_send_command(CoreCommand::UpdateAudioAlias {
                    alias: alias.to_owned(),
                    binding: AudioAliasBinding {
                        device_id: selected_dev,
                        missing_device_policy: selected_policy,
                    },
                });
            }
            ui.add_space(4.0);
        }

        ui.add_space(8.0);
        ui.separator();

        // 2. Offline Piper TTS Controls
        ui.label(
            RichText::new(i18n.t("audio.section.tts"))
                .strong()
                .color(theme::TEXT_PRIMARY),
        );
        ui.add_space(4.0);

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(i18n.t("audio.tts.voice")).small().color(theme::TEXT_MUTED));
            if snap.voices.is_empty() {
                ui.label(
                    RichText::new(i18n.t("audio.tts.no_voices"))
                        .small()
                        .color(theme::ACCENT_WARN),
                );
            } else {
                let mut selected_voice = snap.default_voice.clone();
                egui::ComboBox::from_id_salt("piper_voice_selector")
                    .width(210.0)
                    .selected_text(&selected_voice)
                    .show_ui(ui, |ui| {
                        for v in &snap.voices {
                            ui.selectable_value(
                                &mut selected_voice,
                                v.id.clone(),
                                format!("{} ({} Hz)", v.name, v.sample_rate),
                            );
                        }
                    });
                if selected_voice != snap.default_voice {
                    config.tts_default_voice = selected_voice.clone();
                    *persist_config = true;
                    let _ = core.try_send_command(CoreCommand::TtsSetDefaultVoice {
                        voice: selected_voice,
                    });
                }
            }
        });

        // Instant Playback Controls (Skip / Mute separated from destructive Flush Queue)
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button(i18n.t("audio.tts.skip")).clicked() {
                let _ = core.try_send_command(CoreCommand::TtsSkipCurrent);
            }
            let mute_text = if snap.muted {
                RichText::new(i18n.t("audio.tts.unmute"))
                    .strong()
                    .color(theme::ACCENT_WARN)
            } else {
                RichText::new(i18n.t("audio.tts.mute")).color(theme::TEXT_PRIMARY)
            };
            if ui.button(mute_text).clicked() {
                let _ = core.try_send_command(CoreCommand::TtsToggleMute);
            }
            ui.separator();
            if ui
                .button(
                    RichText::new(i18n.t("audio.tts.flush"))
                        .strong()
                        .color(theme::ACCENT_ALERT),
                )
                .clicked()
            {
                let _ = core.try_send_command(CoreCommand::TtsFlushQueue);
            }
        });

        // Quick Test Utterance Input
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("tts_test_alias")
                .width(125.0)
                .selected_text(&state.tts_test_alias)
                .show_ui(ui, |ui| {
                    for alias in STANDARD_AUDIO_ALIASES {
                        ui.selectable_value(&mut state.tts_test_alias, alias.to_owned(), alias);
                    }
                });
            egui::ComboBox::from_id_salt("tts_test_priority")
                .width(78.0)
                .selected_text(match state.tts_test_priority {
                    TtsPriority::Normal => i18n.t("audio.tts.priority_normal"),
                    TtsPriority::High => i18n.t("audio.tts.priority_high"),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut state.tts_test_priority,
                        TtsPriority::Normal,
                        i18n.t("audio.tts.priority_normal"),
                    );
                    ui.selectable_value(
                        &mut state.tts_test_priority,
                        TtsPriority::High,
                        i18n.t("audio.tts.priority_high"),
                    );
                });
            let hint = i18n.t("audio.tts.test_placeholder").to_owned();
            ui.add(
                egui::TextEdit::singleline(&mut state.tts_test_text)
                    .hint_text(hint)
                    .desired_width(180.0),
            );
            if ui
                .button(RichText::new(i18n.t("audio.tts.speak")).color(theme::ACCENT_INFO))
                .clicked()
                && !state.tts_test_text.trim().is_empty()
            {
                let _ = core.try_send_command(CoreCommand::TtsSpeak {
                    alias: state.tts_test_alias.clone(),
                    voice: String::new(),
                    text: state.tts_test_text.clone(),
                    priority: state.tts_test_priority,
                });
                state.tts_test_text.clear();
            }
        });

        ui.add_space(10.0);
        ui.separator();

        // 3. Live TTS Priority Queue Viewer
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(i18n.t("audio.section.queue"))
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(format!("({} / 32)", snap.queued.len()))
                    .monospace()
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        });

        if let Some(active) = &snap.in_flight {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("[{}]", i18n.t("audio.queue.in_flight")))
                        .monospace()
                        .strong()
                        .small()
                        .color(theme::ACCENT_SUCCESS),
                );
                ui.label(
                    RichText::new(format!("[{}]", active.alias))
                        .monospace()
                        .small()
                        .color(theme::ACCENT_INFO),
                );
                ui.label(RichText::new(&active.text).color(theme::TEXT_PRIMARY));
            });
        }

        if snap.queued.is_empty() && snap.in_flight.is_none() {
            ui.label(
                RichText::new(i18n.t("audio.queue.empty"))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        } else {
            for item in &snap.queued {
                let (prio_tag, prio_color) = match item.priority {
                    TtsPriority::High => ("HIGH", theme::ACCENT_GIFT),
                    TtsPriority::Normal => ("NORM", theme::TEXT_MUTED),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("[{prio_tag}]"))
                            .monospace()
                            .small()
                            .color(prio_color),
                    );
                    ui.label(
                        RichText::new(format!("[{}]", item.alias))
                            .monospace()
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                    ui.label(RichText::new(&item.text).small().color(theme::TEXT_PRIMARY));
                });
            }
        }
    });
}

/// Renders `core.rule_engine` (list/toggle/test rules from `./data/rules.toml`,
/// create Trigger -> Condition -> Action rules, and inspect recent executions).
pub fn render_rule_engine_panel(
    ui: &mut Ui,
    core: &CoreHandle,
    i18n: &I18n,
    state: &mut M4UiState,
) {
    let rules = core.rules_snapshot();
    let executions = core.rule_executions_snapshot();

    ScrollArea::vertical().id_salt("rule_engine_scroll").show(ui, |ui| {
        // 1. Rules List
        ui.label(
            RichText::new(i18n.t("rules.section.list"))
                .strong()
                .color(theme::TEXT_PRIMARY),
        );
        ui.add_space(4.0);

        if rules.is_empty() {
            ui.label(
                RichText::new(i18n.t("rules.empty"))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        } else {
            let mut delete_idx: Option<usize> = None;
            for (idx, rule) in rules.iter().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    let mut enabled = rule.enabled;
                    if ui.checkbox(&mut enabled, "").changed() {
                        let _ = core.try_send_command(CoreCommand::ToggleRule {
                            rule_id: rule.id.clone(),
                            enabled,
                        });
                    }
                    ui.label(
                        RichText::new(&rule.id)
                            .monospace()
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    let scope_text = if rule.profile_scope.is_empty() {
                        i18n.t("rules.scope.all").to_owned()
                    } else {
                        rule.profile_scope.join(", ")
                    };
                    ui.label(
                        RichText::new(format!(
                            "on {} | {} | {} cond | {} act | CD {}s/{}s",
                            rule.trigger.event,
                            scope_text,
                            rule.conditions.len(),
                            rule.actions.len(),
                            rule.cooldown.global_sec,
                            rule.cooldown.per_viewer_sec
                        ))
                        .monospace()
                        .small()
                        .color(theme::TEXT_MUTED),
                    );
                    if ui.small_button(i18n.t("rules.test")).clicked() {
                        let _ = core.try_send_command(CoreCommand::TestRule {
                            rule_id: rule.id.clone(),
                        });
                    }
                    if ui
                        .small_button(
                            RichText::new(i18n.t("rules.delete")).color(theme::ACCENT_ALERT),
                        )
                        .clicked()
                    {
                        delete_idx = Some(idx);
                    }
                });
            }

            if let Some(idx) = delete_idx {
                let mut updated = rules.clone();
                updated.remove(idx);
                let _ = core.try_send_command(CoreCommand::SaveRules { rules: updated });
            }
        }

        ui.add_space(10.0);
        ui.separator();

        // 2. Basic Trigger -> Condition -> Action Rule Builder
        ui.label(
            RichText::new(i18n.t("rules.section.builder"))
                .strong()
                .color(theme::TEXT_PRIMARY),
        );
        ui.add_space(4.0);

        egui::Grid::new("rule_builder_grid")
            .num_columns(2)
            .spacing([10.0, 4.0])
            .show(ui, |ui| {
                ui.label(RichText::new(i18n.t("rules.field.id")).small().color(theme::TEXT_MUTED));
                ui.add(egui::TextEdit::singleline(&mut state.rule_id_draft).desired_width(180.0));
                ui.end_row();

                ui.label(
                    RichText::new(i18n.t("rules.field.profile_scope"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut state.rule_profile_scope_draft)
                        .desired_width(180.0),
                );
                ui.end_row();

                ui.label(
                    RichText::new(i18n.t("rules.field.trigger"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                egui::ComboBox::from_id_salt("rule_trigger_event")
                    .width(140.0)
                    .selected_text(&state.rule_trigger_event)
                    .show_ui(ui, |ui| {
                        for ev in TRIGGER_EVENTS {
                            ui.selectable_value(&mut state.rule_trigger_event, ev.to_owned(), ev);
                        }
                    });
                ui.end_row();

                ui.label(
                    RichText::new(i18n.t("rules.field.cond_field"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.rule_cond_field).desired_width(135.0),
                    );
                    egui::ComboBox::from_id_salt("rule_cond_op")
                        .width(88.0)
                        .selected_text(state.rule_cond_op.as_str())
                        .show_ui(ui, |ui| {
                            for op in ConditionOp::ALL {
                                ui.selectable_value(&mut state.rule_cond_op, op, op.as_str());
                            }
                        });
                    ui.add(
                        egui::TextEdit::singleline(&mut state.rule_cond_value).desired_width(72.0),
                    );
                });
                ui.end_row();

                ui.label(
                    RichText::new(i18n.t("rules.field.global_cd"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut state.rule_global_cd_sec).range(0..=3600));
                    ui.label(
                        RichText::new(i18n.t("rules.field.viewer_cd"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                    ui.add(egui::DragValue::new(&mut state.rule_viewer_cd_sec).range(0..=3600));
                });
                ui.end_row();

                ui.label(
                    RichText::new(i18n.t("rules.field.action_type"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                egui::ComboBox::from_id_salt("rule_action_type")
                    .width(160.0)
                    .selected_text(state.rule_action_type.label())
                    .show_ui(ui, |ui| {
                        for kind in DraftActionType::ALL {
                            ui.selectable_value(&mut state.rule_action_type, kind, kind.label());
                        }
                    });
                ui.end_row();

                ui.label(
                    RichText::new(i18n.t("rules.field.action_target"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut state.rule_action_target).desired_width(180.0),
                );
                ui.end_row();

                ui.label(
                    RichText::new(i18n.t("rules.field.action_param"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut state.rule_action_param).desired_width(240.0),
                );
                ui.end_row();
            });

        ui.add_space(6.0);
        if ui
            .button(
                RichText::new(i18n.t("rules.add_save"))
                    .strong()
                    .color(theme::ACCENT_SUCCESS),
            )
            .clicked()
            && !state.rule_id_draft.trim().is_empty()
        {
            let new_rule = build_rule_from_draft(state);
            let mut updated = rules;
            if let Some(pos) = updated.iter().position(|r| r.id == new_rule.id) {
                updated[pos] = new_rule;
            } else {
                updated.push(new_rule);
            }
            let _ = core.try_send_command(CoreCommand::SaveRules { rules: updated });
        }

        ui.add_space(10.0);
        ui.separator();

        // 3. Recent Rule Execution Inspector
        ui.label(
            RichText::new(i18n.t("rules.section.executions"))
                .strong()
                .color(theme::TEXT_PRIMARY),
        );
        if executions.is_empty() {
            ui.label(
                RichText::new(i18n.t("rules.executions.empty"))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        } else {
            for rec in executions.iter().take(25) {
                let (st_label, st_color) = match rec.status {
                    RuleExecutionStatus::Executed => ("EXEC", theme::ACCENT_SUCCESS),
                    RuleExecutionStatus::CooldownSkipped => ("CD", theme::ACCENT_WARN),
                    RuleExecutionStatus::TestExecuted => ("TEST", theme::ACCENT_INFO),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(rec.timestamp_utc.format("%H:%M:%S").to_string())
                            .monospace()
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(format!("[{st_label}]"))
                            .monospace()
                            .small()
                            .strong()
                            .color(st_color),
                    );
                    ui.label(
                        RichText::new(&rec.rule_id)
                            .monospace()
                            .small()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.label(RichText::new(&rec.detail).small().color(theme::TEXT_MUTED));
                });
            }
        }
    });
}

fn obs_state_badge(state: &ObsConnectionState) -> (&'static str, egui::Color32) {
    match state {
        ObsConnectionState::Disconnected => ("obs.status.disconnected", theme::TEXT_MUTED),
        ObsConnectionState::Connecting => ("obs.status.connecting", theme::ACCENT_INFO),
        ObsConnectionState::Authenticating => ("obs.status.authenticating", theme::ACCENT_INFO),
        ObsConnectionState::Connected => ("obs.status.connected", theme::ACCENT_SUCCESS),
        ObsConnectionState::Reconnecting { .. } => ("obs.status.reconnecting", theme::ACCENT_WARN),
        ObsConnectionState::AuthFailed { .. } => ("obs.status.auth_failed", theme::ACCENT_ALERT),
    }
}

fn parse_condition_value(raw: &str) -> serde_json::Value {
    let trimmed = raw.trim();
    if let Ok(n) = trimmed.parse::<i64>() {
        serde_json::Value::Number(n.into())
    } else if let Ok(f) = trimmed.parse::<f64>()
        && let Some(num) = serde_json::Number::from_f64(f)
    {
        serde_json::Value::Number(num)
    } else if trimmed.eq_ignore_ascii_case("true") {
        serde_json::Value::Bool(true)
    } else if trimmed.eq_ignore_ascii_case("false") {
        serde_json::Value::Bool(false)
    } else {
        serde_json::Value::String(trimmed.to_owned())
    }
}

fn build_rule_from_draft(state: &M4UiState) -> AutomationRule {
    let profile_scope: Vec<String> = state
        .rule_profile_scope_draft
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    let conditions = if state.rule_cond_field.trim().is_empty() {
        Vec::new()
    } else {
        vec![RuleCondition {
            field: state.rule_cond_field.trim().to_owned(),
            op: state.rule_cond_op,
            value: parse_condition_value(&state.rule_cond_value),
        }]
    };

    let action = match state.rule_action_type {
        DraftActionType::TtsSpeak => RuleAction::TtsSpeak {
            alias: state.rule_action_target.trim().to_owned(),
            voice: String::new(),
            template: state.rule_action_param.clone(),
            priority: TtsPriority::High,
        },
        DraftActionType::AudioPlaySfx => RuleAction::AudioPlaySfx {
            alias: state.rule_action_target.trim().to_owned(),
            file: state.rule_action_param.trim().to_owned(),
            volume: 0.8,
        },
        DraftActionType::ObsSwitchScene => RuleAction::ObsSwitchScene {
            scene: state.rule_action_target.trim().to_owned(),
        },
        DraftActionType::ObsToggleSource => RuleAction::ObsToggleSource {
            scene: state.rule_action_target.trim().to_owned(),
            source: state.rule_action_param.trim().to_owned(),
            visible: true,
            auto_revert_sec: (state.rule_auto_revert_sec > 0).then_some(state.rule_auto_revert_sec),
        },
        DraftActionType::ObsSetMute => RuleAction::ObsSetMute {
            input: state.rule_action_target.trim().to_owned(),
            muted: true,
        },
        DraftActionType::AddonDispatch => RuleAction::AddonDispatch {
            addon_id: state.rule_action_target.trim().to_owned(),
            action: state.rule_action_param.trim().to_owned(),
            params: serde_json::json!({}),
        },
    };

    AutomationRule {
        id: state.rule_id_draft.trim().to_owned(),
        enabled: true,
        profile_scope,
        trigger: RuleTrigger {
            event: state.rule_trigger_event.clone(),
            repeat_end: (state.rule_trigger_event == "Gift").then_some(true),
        },
        conditions,
        cooldown: RuleCooldown {
            global_sec: state.rule_global_cd_sec,
            per_viewer_sec: state.rule_viewer_cd_sec,
        },
        actions: vec![action],
    }
}
