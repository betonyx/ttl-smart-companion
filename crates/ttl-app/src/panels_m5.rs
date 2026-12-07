//! Milestone 5 UI surfaces:
//! - Borderless high-contrast VR-HUD Mode (SRS Section 5.2)
//! - `core.addon_manager` panel (SRS Sections 5.2, 5.4, 5.5)
//! - Declarative `addon.<id>.settings` renderer (SRS Section 5.5)

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use egui::{Color32, FontId, RichText, ScrollArea, Ui, Vec2};
use ttl_core::CoreHandle;
use ttl_protocol::{
    AddonSettingType, AddonState, CoreCommand, CoreEvent, ModerationStatus, OverlaySessionSource,
    PanelId,
};
use ttl_storage::OsKeyringStore;
use zeroize::Zeroize;

use crate::bridge::UiSharedState;
use crate::i18n::I18n;
use crate::theme;

/// Local UI draft state for M5 VR-HUD Mode, Addon Manager, and declarative addon settings.
#[derive(Default)]
pub struct M5UiState {
    /// Whether borderless high-contrast VR-HUD Mode is currently active.
    pub vr_hud_mode: bool,
    /// Last applied viewport borderless state (avoids redundant OS viewport commands).
    pub applied_vr_hud_viewport: bool,
    /// Optional Always-on-Top toggle while in VR-HUD Mode.
    pub vr_always_on_top: bool,
    /// Draft non-secret setting edits keyed by `addon_id -> (key -> Value)`.
    pub setting_drafts: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
    /// Transient password-masked secret input drafts keyed by `(addon_id, key)`.
    /// Zeroized immediately after saving to OS Keyring.
    pub secret_drafts: BTreeMap<(String, String), String>,
}

impl M5UiState {
    /// Initializes M5 UI state from persisted `AppConfig`.
    #[must_use]
    pub fn from_config(vr_hud_mode: bool) -> Self {
        Self {
            vr_hud_mode,
            applied_vr_hud_viewport: false,
            vr_always_on_top: false,
            setting_drafts: BTreeMap::new(),
            secret_drafts: BTreeMap::new(),
        }
    }
}

/// Actions emitted from M5 panels back to `TtlApp`.
#[derive(Debug, Clone)]
pub enum M5UiAction {
    /// Open or focus a panel (e.g. `addon.<id>.settings`).
    OpenPanel(PanelId),
    /// Copy a string to the OS clipboard and show a toast.
    CopyUrl(String),
    /// Show a status toast message in the toolbar.
    Toast(String),
    /// Persist the updated `enabled_addons` list in `config.toml`.
    AddonToggled { addon_id: String, enabled: bool },
}

/// Renders the focused 3-zone pure-black high-contrast VR-HUD Mode (SRS Section 5.2).
///
/// Enforces:
/// - Pure black (`#000000`) canvas, >= 12:1 contrast (`#FFFFFF` on `#000000`)
/// - >= 20 pt body typography, 26 pt alert strip
/// - >= 56 x 56 logical px hit targets with >= 12 px gaps
pub fn render_vr_hud_mode(
    ctx: &egui::Context,
    core: &CoreHandle,
    shared: &Arc<Mutex<UiSharedState>>,
    i18n: &I18n,
    m5: &mut M5UiState,
) {
    let status = core.status_snapshot();
    let audio_snap = core.audio_snapshot();

    // Top VR-HUD Bar (Exit VR-HUD + Always-on-Top + Live Viewer Count)
    egui::TopBottomPanel::top("vr_hud_top_bar")
        .frame(
            egui::Frame::new()
                .fill(theme::VR_HUD_BG)
                .inner_margin(egui::Margin::symmetric(16, 12)),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(theme::VR_HUD_GAP);
            ui.horizontal(|ui| {
                let exit_btn = egui::Button::new(
                    RichText::new(i18n.t("vr_hud.exit"))
                        .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                        .strong()
                        .color(theme::VR_HUD_TEXT),
                )
                .min_size(Vec2::new(150.0, theme::VR_HUD_MIN_TARGET));
                if ui.add(exit_btn).clicked() {
                    m5.vr_hud_mode = false;
                }

                let aot_label = if m5.vr_always_on_top {
                    i18n.t("vr_hud.pinned_on")
                } else {
                    i18n.t("vr_hud.pinned_off")
                };
                let aot_btn = egui::Button::new(
                    RichText::new(aot_label)
                        .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                        .color(if m5.vr_always_on_top {
                            theme::ACCENT_SUCCESS
                        } else {
                            theme::VR_HUD_TEXT
                        }),
                )
                .min_size(Vec2::new(160.0, theme::VR_HUD_MIN_TARGET));
                if ui.add(aot_btn).clicked() {
                    m5.vr_always_on_top = !m5.vr_always_on_top;
                    let level = if m5.vr_always_on_top {
                        egui::WindowLevel::AlwaysOnTop
                    } else {
                        egui::WindowLevel::Normal
                    };
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let viewer_count = shared
                        .lock()
                        .ok()
                        .and_then(|g| g.latest_viewer_count)
                        .unwrap_or(0);
                    ui.label(
                        RichText::new(format!("{}: {:>5}", i18n.t("chat.viewers_label"), viewer_count))
                            .font(FontId::monospace(22.0))
                            .strong()
                            .color(theme::ACCENT_INFO),
                    );
                    let mode_tag = if status.replaying_path.is_some() {
                        i18n.t("toolbar.status.replaying")
                    } else if status.connection_state.is_active() {
                        i18n.t("toolbar.conn.connected")
                    } else {
                        i18n.t("toolbar.status.idle")
                    };
                    ui.label(
                        RichText::new(format!("[{mode_tag}]"))
                            .font(FontId::monospace(20.0))
                            .strong()
                            .color(theme::ACCENT_GIFT),
                    );
                });
            });
        });

    // Zone 1: High-Contrast Gift / Alert Strip (26 pt)
    egui::TopBottomPanel::top("vr_hud_alert_strip")
        .frame(
            egui::Frame::new()
                .fill(theme::VR_HUD_SURFACE)
                .stroke(egui::Stroke::new(2.0_f32, theme::ACCENT_GIFT))
                .inner_margin(egui::Margin::symmetric(20, 14)),
        )
        .show(ctx, |ui| {
            let latest_banner: Option<(String, Color32)> = shared.lock().ok().and_then(|g| {
                if let Some(gift) = g.gift_events.back() {
                    let coins = gift
                        .event
                        .diamond_cost
                        .saturating_mul(u64::from(gift.event.repeat_count));
                    return Some((
                        format!(
                            "GIFT: @{} — {} x{} ({} {})",
                            gift.event.viewer.username,
                            gift.event.gift_name,
                            gift.event.repeat_count,
                            coins,
                            i18n.t("gifts.coins_unit")
                        ),
                        theme::ACCENT_GIFT,
                    ));
                }
                if let Some(alert) = g.health_alerts.back() {
                    return Some((
                        format!("[{}] {}", alert.event.code, alert.event.message),
                        theme::ACCENT_ALERT,
                    ));
                }
                None
            });

            let (text, color) = latest_banner
                .unwrap_or_else(|| (i18n.t("vr_hud.alert_empty").to_owned(), theme::VR_HUD_TEXT));
            ui.label(
                RichText::new(text)
                    .font(FontId::proportional(theme::VR_HUD_ALERT_PT))
                    .strong()
                    .color(color),
            );
        });

    // Zone 3: Quick Action Rail (>= 56x56 px buttons, >= 12 px gaps)
    egui::SidePanel::right("vr_hud_quick_actions")
        .resizable(false)
        .min_width(240.0)
        .frame(
            egui::Frame::new()
                .fill(theme::VR_HUD_BG)
                .inner_margin(egui::Margin::same(16)),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(theme::VR_HUD_GAP);
            ui.label(
                RichText::new(i18n.t("vr_hud.controls_title"))
                    .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                    .strong()
                    .color(theme::ACCENT_INFO),
            );

            let btn_size = Vec2::new(208.0, 64.0);

            // Skip Current TTS
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(i18n.t("audio.tts.skip"))
                            .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                            .strong()
                            .color(theme::VR_HUD_TEXT),
                    )
                    .min_size(btn_size),
                )
                .clicked()
            {
                let _ = core.try_send_command(CoreCommand::TtsSkipCurrent);
            }

            // Mute / Unmute TTS
            let mute_label = if audio_snap.muted {
                i18n.t("audio.tts.unmute")
            } else {
                i18n.t("audio.tts.mute")
            };
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(mute_label)
                            .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                            .strong()
                            .color(if audio_snap.muted {
                                theme::ACCENT_WARN
                            } else {
                                theme::VR_HUD_TEXT
                            }),
                    )
                    .min_size(btn_size),
                )
                .clicked()
            {
                let _ = core.try_send_command(CoreCommand::TtsToggleMute);
            }

            // Flush TTS Queue
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(i18n.t("audio.tts.flush"))
                            .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                            .strong()
                            .color(theme::ACCENT_ALERT),
                    )
                    .min_size(btn_size),
                )
                .clicked()
            {
                let _ = core.try_send_command(CoreCommand::TtsFlushQueue);
            }

            ui.add_space(theme::VR_HUD_GAP);

            // Quick Mod Undo (undoes most recent Applied moderation entry)
            let latest_applied_audit = shared.lock().ok().and_then(|g| {
                g.mod_audit_entries
                    .iter()
                    .find(|e| e.status == ModerationStatus::Applied)
                    .map(|e| (e.audit_id, e.target_user_id.as_str().to_owned()))
            });

            let undo_btn = egui::Button::new(
                RichText::new(i18n.t("vr_hud.mod_undo"))
                    .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                    .strong()
                    .color(if latest_applied_audit.is_some() {
                        theme::ACCENT_SUCCESS
                    } else {
                        theme::TEXT_MUTED
                    }),
            )
            .min_size(btn_size);

            if ui
                .add_enabled(latest_applied_audit.is_some(), undo_btn)
                .clicked()
                && let Some((audit_id, _)) = latest_applied_audit
            {
                let _ = core.try_send_command(CoreCommand::UndoModerationAction { audit_id });
            }
        });

    // Zone 2: Live Chat & Mentions Feed (>= 20 pt pure white on #000000)
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::VR_HUD_BG)
                .inner_margin(egui::Margin::same(20)),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(theme::VR_HUD_GAP);
            ui.label(
                RichText::new(i18n.t("vr_hud.chat_title"))
                    .font(FontId::proportional(22.0))
                    .strong()
                    .color(theme::ACCENT_INFO),
            );

            let chat_lines: Vec<(String, String, bool, bool)> = shared
                .lock()
                .map(|g| {
                    g.feed_events
                        .iter()
                        .rev()
                        .filter_map(|env| match &env.payload {
                            CoreEvent::Chat(chat) => Some((
                                chat.viewer.username.clone(),
                                chat.text.clone(),
                                chat.viewer.is_tiktok_mod || chat.viewer.is_local_mod_whitelisted,
                                chat.crm_tags.iter().any(|t| t.eq_ignore_ascii_case("VIP")),
                            )),
                            CoreEvent::Follow(f) => Some((
                                f.viewer.username.clone(),
                                i18n.t("vr_hud.followed_room").to_owned(),
                                false,
                                true,
                            )),
                            _ => None,
                        })
                        .take(40)
                        .collect()
                })
                .unwrap_or_default();

            ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if chat_lines.is_empty() {
                        ui.label(
                            RichText::new(i18n.t("chat.empty"))
                                .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                                .color(theme::TEXT_MUTED),
                        );
                        return;
                    }
                    for (username, text, is_mod, is_vip) in chat_lines.into_iter().rev() {
                        ui.horizontal_wrapped(|ui| {
                            if is_mod {
                                ui.label(
                                    RichText::new("[MOD]")
                                        .font(FontId::monospace(theme::VR_HUD_BODY_PT))
                                        .strong()
                                        .color(theme::ACCENT_SUCCESS),
                                );
                            }
                            if is_vip {
                                ui.label(
                                    RichText::new("[VIP]")
                                        .font(FontId::monospace(theme::VR_HUD_BODY_PT))
                                        .strong()
                                        .color(theme::ACCENT_GIFT),
                                );
                            }
                            ui.label(
                                RichText::new(format!("@{username}:"))
                                    .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                                    .strong()
                                    .color(if is_vip {
                                        theme::ACCENT_GIFT
                                    } else {
                                        theme::ACCENT_INFO
                                    }),
                            );
                            ui.label(
                                RichText::new(text)
                                    .font(FontId::proportional(theme::VR_HUD_BODY_PT))
                                    .color(theme::VR_HUD_TEXT),
                            );
                        });
                    }
                });
        });
}

/// Renders the `core.addon_manager` panel (SRS Sections 5.2, 5.4, 5.5).
pub fn render_addon_manager_panel(
    ui: &mut Ui,
    core: &CoreHandle,
    i18n: &I18n,
    actions: &mut Vec<M5UiAction>,
) {
    let overlay_health = core.overlay_health();
    let addons = core.addon_snapshots();

    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Section 1: External Overlay Host (OBS Browser Source)
            ui.label(
                RichText::new(i18n.t("addons.section.overlay_host"))
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.horizontal_wrapped(|ui| {
                let (src_label, src_color) = match overlay_health.session_source {
                    OverlaySessionSource::Live => (i18n.t("obs.badge.live"), theme::ACCENT_SUCCESS),
                    OverlaySessionSource::Replay => {
                        (i18n.t("toolbar.status.replaying"), theme::ACCENT_INFO)
                    }
                    OverlaySessionSource::Idle => (i18n.t("toolbar.status.idle"), theme::TEXT_MUTED),
                };
                ui.label(
                    RichText::new(format!("[{src_label}]"))
                        .monospace()
                        .strong()
                        .color(src_color),
                );
                ui.label(
                    RichText::new(format!("127.0.0.1:{}", overlay_health.port))
                        .monospace()
                        .color(theme::TEXT_PRIMARY),
                );
                if ui.button(i18n.t("addons.copy_core_overlay")).clicked() {
                    actions.push(M5UiAction::CopyUrl(overlay_health.core_overlay_url.clone()));
                }
            });
            ui.label(
                RichText::new(&overlay_health.core_overlay_url)
                    .monospace()
                    .small()
                    .color(theme::TEXT_MUTED),
            );

            ui.separator();

            // Section 2: Discovered Addons
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} ({})",
                        i18n.t("addons.section.installed"),
                        addons.len()
                    ))
                    .strong()
                    .color(theme::TEXT_PRIMARY),
                );
                if ui.button(i18n.t("addons.refresh")).clicked() {
                    let _ = core.try_send_command(CoreCommand::RefreshAddons);
                }
            });

            if addons.is_empty() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(i18n.t("addons.empty"))
                        .color(theme::TEXT_MUTED),
                );
                return;
            }

            ui.add_space(6.0);
            for addon in addons {
                egui::Frame::new()
                    .fill(theme::PANEL_BG)
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(&addon.name)
                                    .strong()
                                    .color(theme::TEXT_PRIMARY),
                            );
                            ui.label(
                                RichText::new(format!("{} v{}", addon.id, addon.version))
                                    .monospace()
                                    .small()
                                    .color(theme::TEXT_MUTED),
                            );
                            let (state_key, state_color) = addon_state_meta(addon.state);
                            ui.label(
                                RichText::new(format!("[{}]", i18n.t(state_key)))
                                    .monospace()
                                    .small()
                                    .strong()
                                    .color(state_color),
                            );
                        });

                        if !addon.description.is_empty() {
                            ui.label(
                                RichText::new(&addon.description)
                                    .small()
                                    .color(theme::TEXT_MUTED),
                            );
                        }

                        // Capability badges
                        if !addon.granted_capabilities.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("{}:", i18n.t("addons.capabilities")))
                                        .small()
                                        .color(theme::TEXT_MUTED),
                                );
                                for cap in &addon.granted_capabilities {
                                    ui.label(
                                        RichText::new(format!("[{}]", cap.as_str()))
                                            .monospace()
                                            .small()
                                            .color(theme::ACCENT_INFO),
                                    );
                                }
                            });
                        }

                        if let Some(err) = &addon.last_error {
                            ui.label(
                                RichText::new(format!(
                                    "{} ({}): {err}",
                                    i18n.t("addons.last_error"),
                                    addon.crash_count_in_window
                                ))
                                .small()
                                .color(theme::ACCENT_ALERT),
                            );
                        }

                        // Action controls
                        ui.horizontal_wrapped(|ui| {
                            let mut enabled = addon.enabled;
                            let toggle_label = if enabled {
                                i18n.t("addons.disable")
                            } else {
                                i18n.t("addons.enable")
                            };
                            if ui.toggle_value(&mut enabled, toggle_label).changed() {
                                if enabled {
                                    let _ = core.try_send_command(CoreCommand::EnableAddon {
                                        addon_id: addon.id.clone(),
                                    });
                                } else {
                                    let _ = core.try_send_command(CoreCommand::DisableAddon {
                                        addon_id: addon.id.clone(),
                                    });
                                }
                                actions.push(M5UiAction::AddonToggled {
                                    addon_id: addon.id.clone(),
                                    enabled,
                                });
                            }

                            if ui.button(i18n.t("addons.restart")).clicked() {
                                let _ = core.try_send_command(CoreCommand::RestartAddon {
                                    addon_id: addon.id.clone(),
                                });
                            }

                            if !addon.settings_schema.is_empty()
                                && ui.button(i18n.t("addons.open_settings")).clicked()
                            {
                                actions.push(M5UiAction::OpenPanel(PanelId::addon(
                                    addon.id.clone(),
                                    "settings",
                                )));
                            }

                            for url in &addon.overlay_urls {
                                if ui.button(i18n.t("addons.copy_overlay_url")).clicked() {
                                    actions.push(M5UiAction::CopyUrl(url.clone()));
                                }
                            }
                        });
                    });
                ui.add_space(6.0);
            }
        });
}

/// Renders a declarative `addon.<id>.settings` panel from `manifest.json` `settings_schema`
/// (SRS Section 5.5). Preserves a clean tombstone when the addon is disabled or absent.
pub fn render_addon_settings_panel(
    ui: &mut Ui,
    addon_id: &str,
    core: &CoreHandle,
    i18n: &I18n,
    m5: &mut M5UiState,
    actions: &mut Vec<M5UiAction>,
) {
    let addons = core.addon_snapshots();
    let Some(addon) = addons.into_iter().find(|a| a.id == addon_id) else {
        ui.label(
            RichText::new(format!(
                "{} ({addon_id})",
                i18n.t("panel.addon.tombstone")
            ))
            .color(theme::TEXT_MUTED),
        );
        return;
    };

    if !addon.enabled {
        ui.label(
            RichText::new(format!(
                "{} — {} ({})",
                addon.name,
                i18n.t("panel.addon.tombstone"),
                i18n.t("addons.state.stopped")
            ))
            .color(theme::TEXT_MUTED),
        );
        return;
    }

    let audio_aliases: Vec<String> = core.audio_snapshot().aliases.keys().cloned().collect();
    let draft_map = m5
        .setting_drafts
        .entry(addon.id.clone())
        .or_insert_with(|| addon.current_settings.clone());

    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.label(
                RichText::new(format!("{} — {}", addon.name, i18n.t("addons.settings_title")))
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.separator();

            for field in &addon.settings_schema {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&field.label).color(theme::TEXT_PRIMARY));
                    match field.field_type {
                        AddonSettingType::String => {
                            let mut val = draft_map
                                .get(&field.key)
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned();
                            if ui.text_edit_singleline(&mut val).changed() {
                                draft_map.insert(field.key.clone(), serde_json::Value::String(val));
                            }
                        }
                        AddonSettingType::Int => {
                            let mut val = draft_map
                                .get(&field.key)
                                .and_then(|v| v.as_i64())
                                .unwrap_or(0);
                            let mut drag = egui::DragValue::new(&mut val);
                            if let (Some(min), Some(max)) = (field.min, field.max) {
                                drag = drag.range((min as i64)..=(max as i64));
                            }
                            if ui.add(drag).changed() {
                                draft_map.insert(field.key.clone(), serde_json::json!(val));
                            }
                        }
                        AddonSettingType::Float => {
                            let mut val = draft_map
                                .get(&field.key)
                                .and_then(|v| v.as_f64())
                                .unwrap_or(0.0);
                            let mut drag = egui::DragValue::new(&mut val).speed(0.1);
                            if let (Some(min), Some(max)) = (field.min, field.max) {
                                drag = drag.range(min..=max);
                            }
                            if ui.add(drag).changed() {
                                draft_map.insert(field.key.clone(), serde_json::json!(val));
                            }
                        }
                        AddonSettingType::Slider => {
                            let min = field.min.unwrap_or(0.0);
                            let max = field.max.unwrap_or(100.0);
                            let mut val = draft_map
                                .get(&field.key)
                                .and_then(|v| v.as_f64())
                                .unwrap_or(min)
                                .clamp(min, max);
                            let mut slider = egui::Slider::new(&mut val, min..=max);
                            if let Some(step) = field.step
                                && step > 0.0
                            {
                                slider = slider.step_by(step);
                            }
                            if ui.add(slider).changed() {
                                draft_map.insert(field.key.clone(), serde_json::json!(val));
                            }
                        }
                        AddonSettingType::Toggle => {
                            let mut val = draft_map
                                .get(&field.key)
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            if ui.checkbox(&mut val, "").changed() {
                                draft_map.insert(field.key.clone(), serde_json::Value::Bool(val));
                            }
                        }
                        AddonSettingType::Select => {
                            let mut selected = draft_map
                                .get(&field.key)
                                .and_then(|v| v.as_str())
                                .unwrap_or_else(|| {
                                    field.options.first().map_or("", String::as_str)
                                })
                                .to_owned();
                            let prev = selected.clone();
                            egui::ComboBox::from_id_salt((&addon.id, &field.key))
                                .selected_text(&selected)
                                .show_ui(ui, |ui| {
                                    for opt in &field.options {
                                        ui.selectable_value(&mut selected, opt.clone(), opt);
                                    }
                                });
                            if selected != prev {
                                draft_map
                                    .insert(field.key.clone(), serde_json::Value::String(selected));
                            }
                        }
                        AddonSettingType::AudioAlias => {
                            let mut selected = draft_map
                                .get(&field.key)
                                .and_then(|v| v.as_str())
                                .unwrap_or_else(|| {
                                    audio_aliases.first().map_or("", String::as_str)
                                })
                                .to_owned();
                            let prev = selected.clone();
                            egui::ComboBox::from_id_salt((&addon.id, "alias", &field.key))
                                .selected_text(&selected)
                                .show_ui(ui, |ui| {
                                    for alias in &audio_aliases {
                                        ui.selectable_value(&mut selected, alias.clone(), alias);
                                    }
                                });
                            if selected != prev {
                                draft_map
                                    .insert(field.key.clone(), serde_json::Value::String(selected));
                            }
                        }
                        AddonSettingType::Secret => {
                            let secret_draft = m5
                                .secret_drafts
                                .entry((addon.id.clone(), field.key.clone()))
                                .or_default();
                            ui.add(
                                egui::TextEdit::singleline(secret_draft)
                                    .password(true)
                                    .desired_width(160.0),
                            );
                            if ui.button(i18n.t("addons.save_secret")).clicked() {
                                let res = OsKeyringStore::default().save_addon_secret(
                                    &addon.id,
                                    &field.key,
                                    secret_draft,
                                );
                                secret_draft.zeroize();
                                match res {
                                    Ok(()) => actions.push(M5UiAction::Toast(
                                        i18n.t("addons.secret_saved").to_owned(),
                                    )),
                                    Err(err) => actions.push(M5UiAction::Toast(err.to_string())),
                                }
                            }
                        }
                    }
                });
                if let Some(desc) = &field.description {
                    ui.label(RichText::new(desc).small().color(theme::TEXT_MUTED));
                }
            }

            ui.add_space(10.0);
            if ui.button(i18n.t("addons.save_settings")).clicked() {
                let payload =
                    serde_json::to_value(draft_map).unwrap_or_else(|_| serde_json::json!({}));
                let _ = core.try_send_command(CoreCommand::UpdateAddonSettings {
                    addon_id: addon.id.clone(),
                    settings: payload,
                });
                actions.push(M5UiAction::Toast(
                    i18n.t("addons.settings_pushed").to_owned(),
                ));
            }
        });
}

fn addon_state_meta(state: AddonState) -> (&'static str, Color32) {
    match state {
        AddonState::Stopped => ("addons.state.stopped", theme::TEXT_MUTED),
        AddonState::Starting => ("addons.state.starting", theme::ACCENT_INFO),
        AddonState::Handshaking => ("addons.state.handshaking", theme::ACCENT_INFO),
        AddonState::Running => ("addons.state.running", theme::ACCENT_SUCCESS),
        AddonState::Restarting => ("addons.state.restarting", theme::ACCENT_WARN),
        AddonState::Faulted => ("addons.state.faulted", theme::ACCENT_ALERT),
    }
}
