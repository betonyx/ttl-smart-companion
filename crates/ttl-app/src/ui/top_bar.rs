//! Top navigation toolbar (connection controls, auth/bridge badge, profiles, presets).

use egui::RichText;
use ttl_protocol::{CoreCommand, StorageMode};

use crate::app::TtlApp;
use crate::layout::{WorkspacePreset, default_dock_state};
use crate::theme;
use crate::ui::connection_badge_meta;

impl TtlApp {
    pub(crate) fn render_top_toolbar(&mut self, ctx: &egui::Context) {
        let status = self.core.status_snapshot();
        let storage_mode = self.core.diagnostics().mode;

        egui::TopBottomPanel::top("ttl_top_toolbar")
            .exact_height(40.0)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new(self.i18n.t("app.title"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );

                    ui.separator();

                    // Live TikTok Room Handle + Connect/Disconnect
                    let placeholder = self.i18n.t("toolbar.room_placeholder").to_owned();
                    let handle_edit = ui.add(
                        egui::TextEdit::singleline(&mut self.room_handle_input)
                            .desired_width(112.0)
                            .hint_text(placeholder),
                    );
                    let enter_connect =
                        handle_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                    if status.connection_state.is_active() {
                        if ui
                            .button(
                                RichText::new(self.i18n.t("toolbar.disconnect"))
                                    .color(theme::ACCENT_ALERT),
                            )
                            .clicked()
                        {
                            let _ = self.core.try_send_command(CoreCommand::DisconnectTikTok);
                        }
                    } else if ui
                        .button(
                            RichText::new(self.i18n.t("toolbar.connect"))
                                .strong()
                                .color(theme::ACCENT_INFO),
                        )
                        .clicked()
                        || enter_connect
                    {
                        self.config.last_room_handle = self.room_handle_input.clone();
                        self.persist_config_if_writable();
                        let _ = self.core.try_send_command(CoreCommand::ConnectTikTok {
                            room_handle: self.room_handle_input.clone(),
                        });
                    }

                    // Connection Lifecycle Badge
                    let (conn_key, conn_color, conn_tooltip) =
                        connection_badge_meta(&status.connection_state);
                    let badge_resp = ui.label(
                        RichText::new(format!("[{}]", self.i18n.t(conn_key)))
                            .monospace()
                            .strong()
                            .small()
                            .color(conn_color),
                    );
                    if let Some(tip) = conn_tooltip {
                        badge_resp.on_hover_text(tip);
                    }

                    ui.separator();

                    // Recording / Replay status badge
                    let (badge_text, badge_color) = if status.recording_path.is_some() {
                        (self.i18n.t("toolbar.status.recording"), theme::ACCENT_ALERT)
                    } else if status.replaying_path.is_some() {
                        (self.i18n.t("toolbar.status.replaying"), theme::ACCENT_INFO)
                    } else {
                        (self.i18n.t("toolbar.status.idle"), theme::TEXT_MUTED)
                    };
                    ui.label(
                        RichText::new(format!("[{badge_text}]"))
                            .monospace()
                            .small()
                            .color(badge_color),
                    );

                    // Direct 1-click Live Center Browser Bridge launcher + 3-state status pill
                    if ui
                        .button(
                            RichText::new(self.i18n.t("toolbar.open_live_center"))
                                .strong()
                                .color(theme::ACCENT_SUCCESS),
                        )
                        .clicked()
                    {
                        self.trigger_launch_live_center();
                    }

                    let bridge = &status.browser_bridge;
                    let (lc_key, lc_color, lc_tip_key) = if bridge.connected && bridge.ready {
                        (
                            "toolbar.live_center.ready",
                            theme::ACCENT_SUCCESS,
                            "toolbar.live_center.tooltip_ready",
                        )
                    } else if bridge.connected {
                        (
                            "toolbar.live_center.no_live",
                            theme::ACCENT_WARN,
                            "toolbar.live_center.tooltip_no_live",
                        )
                    } else {
                        (
                            "toolbar.live_center.disconnected",
                            theme::TEXT_MUTED,
                            "toolbar.live_center.tooltip_disconnected",
                        )
                    };
                    ui.label(
                        RichText::new(format!("[{}]", self.i18n.t(lc_key)))
                            .monospace()
                            .small()
                            .strong()
                            .color(lc_color),
                    )
                    .on_hover_text(self.i18n.t(lc_tip_key));

                    // Circuit Breaker Alert Pill when Open
                    if status.circuit_breaker_state.is_open() {
                        ui.label(
                            RichText::new(format!("[{}]", self.i18n.t("toolbar.breaker.open")))
                                .monospace()
                                .small()
                                .strong()
                                .color(theme::ACCENT_ALERT),
                        );
                    }

                    // Compact StorageMode pill when degraded (full text in hover tooltip)
                    if storage_mode == StorageMode::ReadOnlyDegraded {
                        ui.label(
                            RichText::new(format!("[{}]", self.i18n.t("toolbar.storage.ro_badge")))
                                .monospace()
                                .small()
                                .strong()
                                .color(theme::ACCENT_WARN),
                        )
                        .on_hover_text(self.i18n.t("health.degraded_banner"));
                    }

                    ui.separator();

                    // Context-Aware Profile Controls: active profile badge, manual selector & Manual Profile Lock
                    let profile_snap = self.core.profile_snapshot();
                    let active_profile_name = profile_snap
                        .available_profiles
                        .iter()
                        .find(|p| p.id == profile_snap.active_profile_id)
                        .map_or(profile_snap.active_profile_id.as_str(), |p| p.name.as_str());

                    let (lock_badge, lock_color) = if profile_snap.manual_lock {
                        (self.i18n.t("toolbar.profile.locked"), theme::ACCENT_WARN)
                    } else {
                        (self.i18n.t("toolbar.profile.auto"), theme::ACCENT_SUCCESS)
                    };
                    ui.label(
                        RichText::new(format!("[{lock_badge}]"))
                            .monospace()
                            .small()
                            .strong()
                            .color(lock_color),
                    );

                    let mut selected_profile = profile_snap.active_profile_id.clone();
                    let prev_profile = selected_profile.clone();
                    egui::ComboBox::from_id_salt("toolbar_profile_selector")
                        .width(122.0)
                        .selected_text(active_profile_name)
                        .show_ui(ui, |ui| {
                            for prof in &profile_snap.available_profiles {
                                ui.selectable_value(
                                    &mut selected_profile,
                                    prof.id.clone(),
                                    &prof.name,
                                );
                            }
                        });
                    if selected_profile != prev_profile {
                        let _ = self.core.try_send_command(CoreCommand::SetActiveProfile {
                            profile_id: selected_profile,
                        });
                    }

                    let mut locked = profile_snap.manual_lock;
                    if ui
                        .toggle_value(&mut locked, self.i18n.t("toolbar.profile.lock"))
                        .changed()
                    {
                        let _ = self
                            .core
                            .try_send_command(CoreCommand::SetProfileManualLock { locked });
                    }

                    ui.separator();

                    // Workspace Presets Menu (R.05)
                    let presets_label = self.i18n.t("toolbar.presets").to_owned();
                    ui.menu_button(presets_label, |ui| {
                        for preset in WorkspacePreset::ALL {
                            let label = self.i18n.t(preset.title_i18n_key()).to_owned();
                            let active = self.config.active_layout == preset.layout_name();
                            if ui.selectable_label(active, label).clicked() {
                                self.apply_workspace_preset(preset);
                                ui.close_menu();
                            }
                        }
                    });

                    // Panels menu
                    let panels_label = self.i18n.t("toolbar.panels").to_owned();
                    let panels = self.registry.panels().to_vec();
                    ui.menu_button(panels_label, |ui| {
                        for panel in &panels {
                            let title = self.i18n.t(panel.title_i18n_key).to_owned();
                            if ui.button(title).clicked() {
                                self.focus_or_open_panel(panel.id.clone());
                                ui.close_menu();
                            }
                        }
                        ui.separator();
                        if ui.button(self.i18n.t("toolbar.save_layout")).clicked() {
                            self.persist_layout();
                            ui.close_menu();
                        }
                        if ui.button(self.i18n.t("toolbar.reset_layout")).clicked() {
                            self.dock_state = default_dock_state();
                            ui.close_menu();
                        }
                    });

                    // 1-Click VR-HUD Mode Toggle (SRS Section 5.2)
                    let vr_label = self.i18n.t("toolbar.vr_hud").to_owned();
                    if ui
                        .toggle_value(&mut self.m5.vr_hud_mode, vr_label)
                        .changed()
                    {
                        self.config.vr_hud_mode = self.m5.vr_hud_mode;
                        self.persist_config_if_writable();
                    }

                    // Settings Window Toggle (Signer URL + Authenticated Actions)
                    let settings_label = self.i18n.t("toolbar.settings").to_owned();
                    if ui.button(settings_label).clicked() {
                        self.show_settings_window = !self.show_settings_window;
                    }

                    // Right-aligned live language switcher & compact status notice badge
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let locales = self.i18n.available_locales();
                        let mut selected = self.i18n.active_locale().to_owned();
                        let prev = selected.clone();
                        let lang_tip = self.i18n.t("toolbar.language").to_owned();

                        egui::ComboBox::from_id_salt("locale_selector")
                            .width(78.0)
                            .selected_text(&selected)
                            .show_ui(ui, |ui| {
                                for locale in &locales {
                                    ui.selectable_value(&mut selected, locale.clone(), locale);
                                }
                            })
                            .response
                            .on_hover_text(lang_tip);

                        if selected != prev {
                            self.i18n.set_locale(selected.clone());
                            self.config.locale = selected;
                            self.persist_config_if_writable();
                        }

                        if let Some(toast) = self.status_toast.clone()
                            && ui
                                .small_button(RichText::new("[i]").monospace().color(theme::ACCENT_INFO))
                                .on_hover_text(toast)
                                .clicked()
                        {
                            self.status_toast = None;
                        }
                    });
                });
            });
    }
}
