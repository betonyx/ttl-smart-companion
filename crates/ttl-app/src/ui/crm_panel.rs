//! Viewer CRM list, search/tag filters, notes, and quick moderation controls.

use egui::{RichText, ScrollArea, Ui};
use ttl_protocol::{ModerationActionKind, TagSource, ViewerSortBy};

use crate::app::{TtlTabViewer, UiAction};
use crate::theme;
use crate::ui::{kv_row, short_timestamp, tag_color};

impl TtlTabViewer<'_> {
    pub(crate) fn render_viewer_crm(&mut self, ui: &mut Ui) {
        let (viewers, selected_profile, is_loading) = match self.shared.lock() {
            Ok(guard) => (
                guard.crm_viewers.clone(),
                guard.selected_viewer_profile.clone(),
                guard.crm_loading,
            ),
            Err(_) => (Vec::new(), None, false),
        };

        // Top search, tag filter, sort & refresh bar
        let mut trigger_refresh = false;
        ui.horizontal_wrapped(|ui| {
            let search_resp = ui.add(
                egui::TextEdit::singleline(self.crm_search_input)
                    .desired_width(150.0)
                    .hint_text(self.i18n.t("crm.search_placeholder")),
            );
            let tag_resp = ui.add(
                egui::TextEdit::singleline(self.crm_tag_filter_input)
                    .desired_width(100.0)
                    .hint_text(self.i18n.t("crm.tag_placeholder")),
            );
            if search_resp.changed() || tag_resp.changed() {
                trigger_refresh = true;
            }

            let prev_sort = *self.crm_sort_by;
            ui.selectable_value(
                self.crm_sort_by,
                ViewerSortBy::LastSeen,
                self.i18n.t("crm.sort.last_seen"),
            );
            ui.selectable_value(
                self.crm_sort_by,
                ViewerSortBy::TotalCoins,
                self.i18n.t("crm.sort.total_coins"),
            );
            if *self.crm_sort_by != prev_sort {
                trigger_refresh = true;
            }

            if ui
                .add_enabled(!is_loading, egui::Button::new(self.i18n.t("crm.refresh")))
                .clicked()
            {
                trigger_refresh = true;
            }
        });

        if trigger_refresh {
            self.actions.push(UiAction::RefreshCrmList);
        }

        ui.separator();

        ui.columns(2, |cols| {
            // Left column: Searchable viewer list
            ScrollArea::vertical()
                .id_salt("crm_list_scroll")
                .auto_shrink([false, false])
                .show(&mut cols[0], |ui| {
                    if viewers.is_empty() {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new(self.i18n.t("crm.empty_list"))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                        return;
                    }

                    for v in &viewers {
                        let is_selected = self.crm_selected_user_id.as_ref() == Some(&v.user_id);
                        let row_resp = ui.selectable_label(
                            is_selected,
                            RichText::new(format!(
                                "@{}  ({:>4} msg | {:>6} {})",
                                v.username,
                                v.message_count,
                                v.total_coins_gifted,
                                self.i18n.t("gifts.coins_unit")
                            ))
                            .monospace()
                            .small(),
                        );
                        if row_resp.clicked() {
                            *self.crm_selected_user_id = Some(v.user_id.clone());
                            self.actions
                                .push(UiAction::LoadViewerProfile(v.user_id.clone()));
                        }
                        if v.is_tiktok_mod || !v.tags.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                ui.add_space(8.0);
                                if v.is_tiktok_mod {
                                    ui.label(
                                        RichText::new("[MOD]")
                                            .monospace()
                                            .small()
                                            .strong()
                                            .color(theme::ACCENT_SUCCESS),
                                    );
                                }
                                for t in &v.tags {
                                    let color = tag_color(&t.tag, t.source);
                                    ui.label(
                                        RichText::new(format!("[{}]", t.tag))
                                            .monospace()
                                            .small()
                                            .color(color),
                                    );
                                }
                            });
                        }
                    }
                });

            // Right column: Viewer Detail Inspector
            ScrollArea::vertical()
                .id_salt("crm_detail_scroll")
                .auto_shrink([false, false])
                .show(&mut cols[1], |ui| {
                    let Some(profile) = &selected_profile else {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new(self.i18n.t("crm.select_prompt"))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                        return;
                    };

                    let s = &profile.summary;
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(&s.display_name)
                                .strong()
                                .size(16.0)
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!("@{}", s.username))
                                .monospace()
                                .color(theme::ACCENT_INFO),
                        );
                        if s.is_tiktok_mod {
                            ui.label(
                                RichText::new("[MOD]")
                                    .monospace()
                                    .strong()
                                    .color(theme::ACCENT_SUCCESS),
                            );
                        }
                    });
                    ui.add_space(6.0);

                    egui::Grid::new("crm_profile_stats_grid")
                        .num_columns(2)
                        .spacing([12.0, 4.0])
                        .show(ui, |ui| {
                            kv_row(
                                ui,
                                self.i18n.t("crm.field.user_id"),
                                s.user_id.as_str(),
                                theme::TEXT_MUTED,
                            );
                            kv_row(
                                ui,
                                self.i18n.t("crm.field.first_seen"),
                                short_timestamp(&s.first_seen_at_utc),
                                theme::TEXT_PRIMARY,
                            );
                            kv_row(
                                ui,
                                self.i18n.t("crm.field.last_seen"),
                                short_timestamp(&s.last_seen_at_utc),
                                theme::TEXT_PRIMARY,
                            );
                            kv_row(
                                ui,
                                self.i18n.t("crm.field.messages"),
                                &format!("{:>6}", s.message_count),
                                theme::TEXT_PRIMARY,
                            );
                            kv_row(
                                ui,
                                self.i18n.t("crm.field.coins"),
                                &format!("{:>6}", s.total_coins_gifted),
                                theme::ACCENT_GIFT,
                            );
                        });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(4.0);

                    // Quick Moderation Controls (SRS 5.2: destructive Ban visually separated)
                    ui.label(
                        RichText::new(self.i18n.t("crm.section.moderation"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    let mut whitelisted = s.is_local_mod_whitelisted;
                    if ui
                        .checkbox(&mut whitelisted, self.i18n.t("crm.mod.whitelist"))
                        .changed()
                    {
                        self.actions.push(UiAction::SetLocalModWhitelist {
                            user_id: s.user_id.clone(),
                            whitelisted,
                        });
                    }
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(self.i18n.t("crm.mod.mute_5m")).clicked() {
                            self.actions.push(UiAction::ManualModAction {
                                target_user_id: s.user_id.clone(),
                                action: ModerationActionKind::Mute,
                                duration_sec: Some(300),
                                reason: "CRM quick mute (5m)".to_owned(),
                            });
                        }
                        if ui.button(self.i18n.t("crm.mod.mute_15m")).clicked() {
                            self.actions.push(UiAction::ManualModAction {
                                target_user_id: s.user_id.clone(),
                                action: ModerationActionKind::Mute,
                                duration_sec: Some(900),
                                reason: "CRM quick mute (15m)".to_owned(),
                            });
                        }
                        if ui.button(self.i18n.t("crm.mod.unmute")).clicked() {
                            self.actions.push(UiAction::ManualModAction {
                                target_user_id: s.user_id.clone(),
                                action: ModerationActionKind::Unmute,
                                duration_sec: None,
                                reason: "CRM quick unmute".to_owned(),
                            });
                        }
                        ui.separator();
                        if ui
                            .button(
                                RichText::new(self.i18n.t("crm.mod.ban"))
                                    .strong()
                                    .color(theme::ACCENT_ALERT),
                            )
                            .clicked()
                        {
                            self.actions.push(UiAction::ManualModAction {
                                target_user_id: s.user_id.clone(),
                                action: ModerationActionKind::Ban,
                                duration_sec: None,
                                reason: "CRM quick ban".to_owned(),
                            });
                        }
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(4.0);

                    // Auto & Manual Tags
                    ui.label(
                        RichText::new(self.i18n.t("crm.section.tags"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        for t in &s.tags {
                            let src_label = match t.source {
                                TagSource::Auto => self.i18n.t("crm.tag.auto"),
                                TagSource::Manual => self.i18n.t("crm.tag.manual"),
                            };
                            let color = tag_color(&t.tag, t.source);
                            ui.label(
                                RichText::new(format!("{} ({src_label})", t.tag))
                                    .monospace()
                                    .small()
                                    .color(color),
                            );
                            if ui.small_button("x").clicked() {
                                self.actions.push(UiAction::RemoveViewerTag {
                                    user_id: s.user_id.clone(),
                                    tag: t.tag.clone(),
                                });
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(self.crm_new_tag_draft)
                                .desired_width(140.0)
                                .hint_text(self.i18n.t("crm.add_tag_placeholder")),
                        );
                        if ui.button(self.i18n.t("crm.add_tag")).clicked() {
                            let clean = self.crm_new_tag_draft.trim().to_owned();
                            if !clean.is_empty() {
                                self.actions.push(UiAction::AddViewerTag {
                                    user_id: s.user_id.clone(),
                                    tag: clean,
                                });
                                self.crm_new_tag_draft.clear();
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(4.0);

                    // Editable Custom Notes
                    ui.label(
                        RichText::new(self.i18n.t("crm.section.notes"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::multiline(self.crm_notes_draft)
                            .desired_rows(4)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(4.0);
                    if ui.button(self.i18n.t("crm.save_notes")).clicked() {
                        self.actions.push(UiAction::SaveViewerNotes {
                            user_id: s.user_id.clone(),
                            notes: self.crm_notes_draft.clone(),
                        });
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(4.0);

                    // Session History
                    ui.label(
                        RichText::new(self.i18n.t("crm.section.sessions"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    if profile.sessions.is_empty() {
                        ui.label(
                            RichText::new(self.i18n.t("crm.sessions_empty"))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                    } else {
                        for sess in &profile.sessions {
                            ui.label(
                                RichText::new(format!(
                                    "{} {} | {:>3} msg | {:>4} likes | {:>5} {}",
                                    short_timestamp(&sess.joined_at_utc),
                                    sess.room_handle,
                                    sess.messages,
                                    sess.likes,
                                    sess.coins_gifted,
                                    self.i18n.t("gifts.coins_unit")
                                ))
                                .monospace()
                                .small()
                                .color(theme::TEXT_MUTED),
                            );
                        }
                    }
                });
        });
    }

}
