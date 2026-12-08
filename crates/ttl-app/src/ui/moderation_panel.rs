//! Moderation & Audit Trail, Session Replay, and System Health panels.

use egui::{Color32, FontId, RichText, ScrollArea, Ui};
use ttl_core::{MAX_REPLAY_SPEED, MIN_REPLAY_SPEED, list_session_files};
use ttl_protocol::{
    AutoModMode, CircuitBreakerState, CoreCommand, CustomCommandConfig, HealthSeverity,
    ModerationActionKind, ModerationStatus, StorageMode, SyntheticEventKind, TikTokMuteDuration,
};

use crate::app::{TtlTabViewer, UiAction};
use crate::theme;
use crate::ui::kv_row;

impl TtlTabViewer<'_> {
    pub(crate) fn render_mod_audit(&mut self, ui: &mut Ui) {
        let status = self.core.status_snapshot();
        let (audits, whitelisted_mods) = match self.shared.lock() {
            Ok(guard) => (
                guard.mod_audit_entries.clone(),
                guard.whitelisted_mods.clone(),
            ),
            Err(_) => (Vec::new(), Vec::new()),
        };

        ScrollArea::vertical()
            .id_salt("mod_audit_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 1. AutoMod Mode & Circuit Breaker Controls
                ui.label(
                    RichText::new(self.i18n.t("mod.section.controls"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let mut enforce_live = self.config.automod.mode == AutoModMode::Enforce;
                    let enforce_color = if enforce_live {
                        theme::ACCENT_WARN
                    } else {
                        theme::TEXT_PRIMARY
                    };
                    if ui
                        .checkbox(
                            &mut enforce_live,
                            RichText::new(self.i18n.t("mod.enforce_live_center"))
                                .strong()
                                .color(enforce_color),
                        )
                        .changed()
                    {
                        let mut updated = self.config.automod.clone();
                        updated.mode = if enforce_live {
                            AutoModMode::Enforce
                        } else {
                            AutoModMode::DryRun
                        };
                        self.actions
                            .push(UiAction::ApplyAutoModConfig(Box::new(updated)));
                    }

                    ui.separator();

                    // Default AutoMod Mute Duration (TikTok 4 official intervals)
                    let mut selected_dur =
                        TikTokMuteDuration::from_seconds(self.config.automod.default_mute_duration_sec);
                    let prev_dur = selected_dur;
                    ui.label(
                        RichText::new(format!("{}:", self.i18n.t("mod.default_mute_duration")))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                    egui::ComboBox::from_id_salt("automod_default_mute_dur")
                        .width(110.0)
                        .selected_text(selected_dur.human_label())
                        .show_ui(ui, |ui| {
                            for dur in TikTokMuteDuration::ALL {
                                ui.selectable_value(&mut selected_dur, dur, dur.human_label());
                            }
                        });
                    if selected_dur != prev_dur {
                        let mut updated = self.config.automod.clone();
                        updated.default_mute_duration_sec = selected_dur.as_seconds();
                        self.actions
                            .push(UiAction::ApplyAutoModConfig(Box::new(updated)));
                    }

                    ui.separator();

                    let (cb_key, cb_color, cb_detail) = match &status.circuit_breaker_state {
                        CircuitBreakerState::Closed => {
                            ("mod.breaker.closed", theme::ACCENT_SUCCESS, None)
                        }
                        CircuitBreakerState::Open { reason, .. } => (
                            "mod.breaker.open",
                            theme::ACCENT_ALERT,
                            Some(reason.as_str()),
                        ),
                        CircuitBreakerState::HalfOpen => {
                            ("mod.breaker.half_open", theme::ACCENT_WARN, None)
                        }
                    };
                    ui.label(
                        RichText::new(format!("{}:", self.i18n.t("mod.breaker.label")))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                    let cb_lbl = ui.label(
                        RichText::new(format!("[{}]", self.i18n.t(cb_key)))
                            .monospace()
                            .strong()
                            .small()
                            .color(cb_color),
                    );
                    if let Some(detail) = cb_detail {
                        cb_lbl.on_hover_text(detail);
                    }

                    if status.circuit_breaker_state != CircuitBreakerState::Closed
                        && ui
                            .button(
                                RichText::new(self.i18n.t("mod.breaker.reset"))
                                    .color(theme::ACCENT_INFO),
                            )
                            .clicked()
                    {
                        self.actions.push(UiAction::ResetCircuitBreaker);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(self.i18n.t("mod.refresh")).clicked() {
                            self.actions.push(UiAction::RefreshModAudit);
                        }
                    });
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                // 2. Live Moderation Audit Log
                ui.label(
                    RichText::new(self.i18n.t("mod.section.audit"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                if audits.is_empty() {
                    ui.label(
                        RichText::new(self.i18n.t("mod.audit.empty"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for entry in audits.iter().take(40) {
                        let status_color = match entry.status {
                            ModerationStatus::Applied => theme::ACCENT_SUCCESS,
                            ModerationStatus::DryRun => theme::ACCENT_INFO,
                            ModerationStatus::Undone => theme::TEXT_MUTED,
                            ModerationStatus::Failed => theme::ACCENT_ALERT,
                        };
                        let status_str = match entry.status {
                            ModerationStatus::Applied => "applied",
                            ModerationStatus::DryRun => "dry_run",
                            ModerationStatus::Undone => "undone",
                            ModerationStatus::Failed => "failed",
                        };
                        let action_str = match entry.action {
                            ModerationActionKind::Mute => "MUTE",
                            ModerationActionKind::Unmute => "UNMUTE",
                            ModerationActionKind::Ban => "BAN",
                            ModerationActionKind::Unban => "UNBAN",
                            ModerationActionKind::Pin => "PIN",
                            ModerationActionKind::Clear => "CLEAR",
                            ModerationActionKind::Flag => "FLAG",
                            ModerationActionKind::DryRun => "DRY_RUN",
                        };
                        let dur_text = entry
                            .duration_sec
                            .map(|s| format!(" {}", TikTokMuteDuration::from_seconds(s).human_label()))
                            .unwrap_or_default();

                        egui::Frame::group(ui.style())
                            .fill(theme::PANEL_BG)
                            .stroke(egui::Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(
                                            entry.timestamp_utc.format("%H:%M:%S").to_string(),
                                        )
                                        .monospace()
                                        .small()
                                        .color(theme::TEXT_MUTED),
                                    );
                                    ui.label(
                                        RichText::new(format!("[{status_str}]"))
                                            .monospace()
                                            .small()
                                            .strong()
                                            .color(status_color),
                                    );
                                    ui.label(
                                        RichText::new(format!("{action_str}{dur_text}"))
                                            .monospace()
                                            .small()
                                            .strong()
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} -> {}",
                                            entry.actor_user_id, entry.target_user_id
                                        ))
                                        .monospace()
                                        .small()
                                        .color(theme::ACCENT_INFO),
                                    );
                                    if entry.status == ModerationStatus::Applied
                                        && ui
                                            .small_button(self.i18n.t("mod.audit.undo"))
                                            .clicked()
                                    {
                                        self.actions
                                            .push(UiAction::UndoModerationAction(entry.audit_id));
                                    }
                                });
                                ui.label(
                                    RichText::new(&entry.reason)
                                        .small()
                                        .color(theme::TEXT_MUTED),
                                );
                            });
                    }
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 3. Quick Editors: Word & Regex Blacklists
                egui::CollapsingHeader::new(
                    RichText::new(self.i18n.t("mod.section.filters"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                )
                .default_open(false)
                .show(ui, |ui| {
                    let mut cfg = self.config.automod.clone();
                    let mut changed = false;

                    if ui
                        .checkbox(&mut cfg.block_links, self.i18n.t("mod.filter.block_links"))
                        .changed()
                    {
                        changed = true;
                    }

                    // Word blacklist
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(self.mod_word_draft)
                                .desired_width(180.0)
                                .hint_text(self.i18n.t("mod.filter.word_placeholder")),
                        );
                        if ui.button(self.i18n.t("mod.filter.add")).clicked() {
                            let w = self.mod_word_draft.trim().to_owned();
                            if !w.is_empty() && !cfg.word_blacklist.contains(&w) {
                                cfg.word_blacklist.push(w);
                                self.mod_word_draft.clear();
                                changed = true;
                            }
                        }
                    });
                    let mut remove_word_idx = None;
                    ui.horizontal_wrapped(|ui| {
                        for (idx, w) in cfg.word_blacklist.iter().enumerate() {
                            ui.label(RichText::new(w).monospace().small().color(theme::ACCENT_WARN));
                            if ui.small_button("x").clicked() {
                                remove_word_idx = Some(idx);
                            }
                        }
                    });
                    if let Some(idx) = remove_word_idx {
                        cfg.word_blacklist.remove(idx);
                        changed = true;
                    }

                    // Regex blacklist
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(self.mod_regex_draft)
                                .desired_width(180.0)
                                .hint_text(self.i18n.t("mod.filter.regex_placeholder")),
                        );
                        if ui.button(self.i18n.t("mod.filter.add")).clicked() {
                            let r = self.mod_regex_draft.trim().to_owned();
                            if !r.is_empty() && !cfg.regex_blacklist.contains(&r) {
                                cfg.regex_blacklist.push(r);
                                self.mod_regex_draft.clear();
                                changed = true;
                            }
                        }
                    });
                    let mut remove_re_idx = None;
                    ui.horizontal_wrapped(|ui| {
                        for (idx, r) in cfg.regex_blacklist.iter().enumerate() {
                            ui.label(
                                RichText::new(format!("/{r}/"))
                                    .monospace()
                                    .small()
                                    .color(theme::ACCENT_SYNTHETIC),
                            );
                            if ui.small_button("x").clicked() {
                                remove_re_idx = Some(idx);
                            }
                        }
                    });
                    if let Some(idx) = remove_re_idx {
                        cfg.regex_blacklist.remove(idx);
                        changed = true;
                    }

                    if changed || ui.button(self.i18n.t("mod.filter.apply")).clicked() {
                        self.actions
                            .push(UiAction::ApplyAutoModConfig(Box::new(cfg)));
                    }
                });

                ui.add_space(6.0);

                // 4. Quick Editor: Custom Commands
                egui::CollapsingHeader::new(
                    RichText::new(self.i18n.t("mod.section.commands"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                )
                .default_open(false)
                .show(ui, |ui| {
                    let mut cmds = self.config.custom_commands.clone();
                    let mut changed = false;

                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(self.mod_cmd_trigger_draft)
                                .desired_width(90.0)
                                .hint_text(self.i18n.t("mod.cmd.trigger_placeholder")),
                        );
                        ui.add(
                            egui::TextEdit::singleline(self.mod_cmd_response_draft)
                                .desired_width(170.0)
                                .hint_text(self.i18n.t("mod.cmd.response_placeholder")),
                        );
                        if ui.button(self.i18n.t("mod.cmd.add")).clicked() {
                            let trig = self.mod_cmd_trigger_draft.trim().to_owned();
                            let resp = self.mod_cmd_response_draft.trim().to_owned();
                            if !trig.is_empty() && !resp.is_empty() {
                                cmds.push(CustomCommandConfig {
                                    trigger: trig,
                                    response: resp,
                                    ..CustomCommandConfig::default()
                                });
                                self.mod_cmd_trigger_draft.clear();
                                self.mod_cmd_response_draft.clear();
                                changed = true;
                            }
                        }
                    });

                    let mut remove_cmd_idx = None;
                    for (idx, cmd) in cmds.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&cmd.trigger)
                                    .monospace()
                                    .strong()
                                    .small()
                                    .color(theme::ACCENT_INFO),
                            );
                            ui.label(RichText::new(&cmd.response).small().color(theme::TEXT_MUTED));
                            if ui.small_button("x").clicked() {
                                remove_cmd_idx = Some(idx);
                            }
                        });
                    }
                    if let Some(idx) = remove_cmd_idx {
                        cmds.remove(idx);
                        changed = true;
                    }
                    if changed {
                        self.actions.push(UiAction::ApplyCustomCommands(cmds));
                    }
                });

                ui.add_space(6.0);

                // 5. Quick Editor: Moderator Whitelist (@usuario in config.toml + SQLite IDs)
                egui::CollapsingHeader::new(
                    RichText::new(self.i18n.t("mod.section.whitelist"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                )
                .default_open(true)
                .show(ui, |ui| {
                    let mut mod_cfg = self.config.moderation.clone();
                    let mut mod_changed = false;

                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .checkbox(
                                &mut mod_cfg.allow_tiktok_mods,
                                self.i18n.t("mod.whitelist.allow_tiktok_mods"),
                            )
                            .changed()
                        {
                            mod_changed = true;
                        }
                        if ui
                            .checkbox(
                                &mut mod_cfg.announce_actions_in_chat,
                                self.i18n.t("mod.whitelist.announce_in_chat"),
                            )
                            .changed()
                        {
                            mod_changed = true;
                        }
                    });

                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(self.mod_whitelist_handle_draft)
                                .desired_width(160.0)
                                .hint_text(self.i18n.t("mod.whitelist.handle_placeholder")),
                        );
                        if ui.button(self.i18n.t("mod.whitelist.add")).clicked() {
                            let clean = self
                                .mod_whitelist_handle_draft
                                .trim()
                                .trim_start_matches('@')
                                .to_ascii_lowercase();
                            if !clean.is_empty() {
                                let formatted = format!("@{clean}");
                                if !mod_cfg
                                    .mod_whitelist
                                    .iter()
                                    .any(|h| h.trim_start_matches('@').eq_ignore_ascii_case(&clean))
                                {
                                    mod_cfg.mod_whitelist.push(formatted);
                                    mod_changed = true;
                                }
                                self.mod_whitelist_handle_draft.clear();
                            }
                        }
                    });

                    if mod_cfg.mod_whitelist.is_empty() {
                        ui.label(
                            RichText::new(self.i18n.t("mod.whitelist.empty"))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                    } else {
                        let mut remove_idx = None;
                        ui.horizontal_wrapped(|ui| {
                            for (idx, handle) in mod_cfg.mod_whitelist.iter().enumerate() {
                                ui.label(
                                    RichText::new(handle)
                                        .monospace()
                                        .small()
                                        .color(theme::ACCENT_SUCCESS),
                                );
                                if ui.small_button("x").clicked() {
                                    remove_idx = Some(idx);
                                }
                            }
                        });
                        if let Some(idx) = remove_idx {
                            mod_cfg.mod_whitelist.remove(idx);
                            mod_changed = true;
                        }
                    }

                    if mod_changed {
                        self.actions
                            .push(UiAction::ApplyModerationConfig(mod_cfg));
                    }

                    if !whitelisted_mods.is_empty() {
                        ui.add_space(4.0);
                        ui.separator();
                        for m in &whitelisted_mods {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{} (@{})", m.user_id, m.username))
                                        .monospace()
                                        .small()
                                        .color(theme::TEXT_MUTED),
                                );
                                if ui.small_button("x").clicked() {
                                    self.actions.push(UiAction::SetLocalModWhitelist {
                                        user_id: m.user_id.clone(),
                                        whitelisted: false,
                                    });
                                }
                            });
                        }
                    }
                });
            });
    }

    pub(crate) fn render_session_replay(&mut self, ui: &mut Ui) {
        let status = self.core.status_snapshot();

        ScrollArea::vertical()
            .id_salt("session_replay_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 1. Synthetic Event Emitter
                ui.label(
                    RichText::new(self.i18n.t("replay.section.synthetic"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (key, kind) in [
                        ("replay.emit.chat", SyntheticEventKind::Chat),
                        ("replay.emit.gift", SyntheticEventKind::Gift),
                        ("replay.emit.follow", SyntheticEventKind::Follow),
                        ("replay.emit.viewers", SyntheticEventKind::ViewerCount),
                        ("replay.emit.poll", SyntheticEventKind::Poll),
                        ("replay.emit.goal", SyntheticEventKind::Goal),
                        ("replay.emit.battle", SyntheticEventKind::Battle),
                        ("replay.emit.health", SyntheticEventKind::SystemHealth),
                        ("replay.emit.burst", SyntheticEventKind::Burst),
                    ] {
                        if ui.button(self.i18n.t(key)).clicked() {
                            let _ = self
                                .core
                                .try_send_command(CoreCommand::EmitSynthetic { kind });
                            self.actions.push(UiAction::RefreshCrmList);
                        }
                    }
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 2. Session Recording (.jsonl)
                ui.label(
                    RichText::new(self.i18n.t("replay.section.recording"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("replay.room_handle"));
                    ui.text_edit_singleline(self.room_handle_input);
                });
                ui.add_space(4.0);

                let is_recording = status.recording_path.is_some();
                ui.horizontal(|ui| {
                    if !is_recording {
                        if ui.button(self.i18n.t("replay.start_recording")).clicked() {
                            let _ = self.core.try_send_command(CoreCommand::StartRecording {
                                room_handle: self.room_handle_input.clone(),
                            });
                        }
                    } else if ui
                        .button(
                            RichText::new(self.i18n.t("replay.stop_recording"))
                                .color(theme::ACCENT_ALERT),
                        )
                        .clicked()
                    {
                        let _ = self.core.try_send_command(CoreCommand::StopRecording);
                        self.refresh_session_files();
                    }

                    ui.label(
                        RichText::new(format!(
                            "{}: {:>4}",
                            self.i18n.t("replay.recorded_count"),
                            status.recorded_events
                        ))
                        .monospace()
                        .small()
                        .color(theme::TEXT_MUTED),
                    );
                });

                if let Some(rec_path) = &status.recording_path {
                    ui.label(
                        RichText::new(format!(
                            "{}: {}",
                            self.i18n.t("replay.recording_active"),
                            rec_path.display()
                        ))
                        .monospace()
                        .small()
                        .color(theme::ACCENT_ALERT),
                    );
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 3. Offline Replay (1.0x - 5.0x)
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.i18n.t("replay.section.playback"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    if ui
                        .small_button(self.i18n.t("replay.refresh_files"))
                        .clicked()
                    {
                        self.refresh_session_files();
                    }
                });
                ui.add_space(4.0);

                if self.session_files.is_empty() {
                    ui.label(
                        RichText::new(self.i18n.t("replay.no_files"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for (idx, path) in self.session_files.iter().enumerate() {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("session.jsonl");
                        let selected = *self.selected_session_idx == Some(idx);
                        if ui
                            .selectable_label(selected, RichText::new(name).monospace().small())
                            .clicked()
                        {
                            *self.selected_session_idx = Some(idx);
                        }
                    }
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("replay.speed"));
                    ui.add(
                        egui::Slider::new(self.replay_speed, MIN_REPLAY_SPEED..=MAX_REPLAY_SPEED)
                            .step_by(0.5)
                            .suffix("x"),
                    );
                    ui.label(
                        RichText::new(format!("{:.1}x", *self.replay_speed))
                            .monospace()
                            .color(theme::ACCENT_INFO),
                    );
                });

                ui.add_space(6.0);
                let is_replaying = status.replaying_path.is_some();
                ui.horizontal(|ui| {
                    let selected_path = self
                        .selected_session_idx
                        .and_then(|idx| self.session_files.get(idx))
                        .cloned();

                    let can_start = !is_replaying && selected_path.is_some();
                    if ui
                        .add_enabled(
                            can_start,
                            egui::Button::new(self.i18n.t("replay.start_replay")),
                        )
                        .clicked()
                        && let Some(path) = selected_path
                    {
                        let _ = self.core.try_send_command(CoreCommand::StartReplay {
                            file_path: path.to_string_lossy().into_owned(),
                            speed_multiplier: *self.replay_speed,
                        });
                    }

                    if ui
                        .add_enabled(
                            is_replaying,
                            egui::Button::new(self.i18n.t("replay.stop_replay")),
                        )
                        .clicked()
                    {
                        let _ = self.core.try_send_command(CoreCommand::StopReplay);
                    }
                });
            });
    }

    pub(crate) fn render_system_health(&mut self, ui: &mut Ui) {
        let diag = self.core.diagnostics();
        let alerts = match self.shared.lock() {
            Ok(guard) => guard.health_alerts.iter().cloned().collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        };

        ScrollArea::vertical()
            .id_salt("system_health_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if diag.mode == StorageMode::ReadOnlyDegraded {
                    egui::Frame::group(ui.style())
                        .fill(Color32::from_rgb(0x3A, 0x24, 0x0B))
                        .stroke(egui::Stroke::new(1.0_f32, theme::ACCENT_WARN))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(self.i18n.t("health.degraded_banner"))
                                    .color(theme::ACCENT_WARN)
                                    .strong(),
                            );
                        });
                    ui.add_space(8.0);
                }

                ui.label(
                    RichText::new(self.i18n.t("health.section.storage"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);

                egui::Grid::new("storage_diagnostics_grid")
                    .num_columns(2)
                    .spacing([12.0, 4.0])
                    .show(ui, |ui| {
                        kv_row(
                            ui,
                            self.i18n.t("health.data_dir"),
                            &diag.data_dir.display().to_string(),
                            theme::TEXT_PRIMARY,
                        );
                        kv_row(
                            ui,
                            self.i18n.t("health.db_path"),
                            &diag.db_path.display().to_string(),
                            theme::TEXT_MUTED,
                        );
                        let (mode_str, mode_color) = match diag.mode {
                            StorageMode::ReadWrite => {
                                (self.i18n.t("health.mode.read_write"), theme::ACCENT_SUCCESS)
                            }
                            StorageMode::ReadOnlyDegraded => {
                                (self.i18n.t("health.mode.read_only"), theme::ACCENT_WARN)
                            }
                        };
                        kv_row(ui, self.i18n.t("health.storage_mode"), mode_str, mode_color);
                        kv_row(
                            ui,
                            self.i18n.t("health.journal_mode"),
                            &diag.journal_mode.to_uppercase(),
                            theme::ACCENT_INFO,
                        );
                        kv_row(
                            ui,
                            self.i18n.t("health.synchronous"),
                            &format!("{}", diag.synchronous),
                            theme::TEXT_PRIMARY,
                        );
                        kv_row(
                            ui,
                            self.i18n.t("health.foreign_keys"),
                            if diag.foreign_keys { "ON" } else { "OFF" },
                            if diag.foreign_keys {
                                theme::ACCENT_SUCCESS
                            } else {
                                theme::ACCENT_WARN
                            },
                        );
                        kv_row(
                            ui,
                            self.i18n.t("health.schema_version"),
                            &format!("v{}", diag.schema_version),
                            theme::TEXT_PRIMARY,
                        );
                    });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                ui.label(
                    RichText::new(self.i18n.t("health.section.alerts"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);

                if alerts.is_empty() {
                    ui.label(
                        RichText::new(self.i18n.t("health.alerts_empty"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for entry in alerts.iter().rev() {
                        let sev_color = match entry.event.severity {
                            HealthSeverity::Info => theme::ACCENT_INFO,
                            HealthSeverity::Warn | HealthSeverity::Degraded => theme::ACCENT_WARN,
                            HealthSeverity::Critical => theme::ACCENT_ALERT,
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(entry.timestamp_utc.format("%H:%M:%S").to_string())
                                    .font(FontId::monospace(12.0))
                                    .color(theme::TEXT_MUTED),
                            );
                            ui.label(
                                RichText::new(format!("[{}]", entry.event.code))
                                    .font(FontId::monospace(12.0))
                                    .strong()
                                    .color(sev_color),
                            );
                            ui.label(
                                RichText::new(&entry.event.message)
                                    .small()
                                    .color(theme::TEXT_PRIMARY),
                            );
                        });
                    }
                }
            });
    }

    fn refresh_session_files(&mut self) {
        *self.session_files = list_session_files(&self.core.paths().sessions_dir());
        *self.selected_session_idx = if self.session_files.is_empty() {
            None
        } else {
            Some(0)
        };
    }
}
