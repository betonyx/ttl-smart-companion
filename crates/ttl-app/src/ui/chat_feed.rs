//! Live Chat Feed and Gifts/Goals/Polls/Battle panels.

use egui::{FontId, RichText, ScrollArea, Ui};
use ttl_protocol::{
    BattleStatus, ConnectionState, CoreEvent, EventEnvelope, EventSource, GoalType, HealthSeverity,
    PollStatus, TagSource, ViewerId,
};

use crate::app::{FeedFilter, TtlTabViewer, UiAction};
use crate::theme;
use crate::ui::{matches_filter, tag_color};

impl TtlTabViewer<'_> {
    pub(crate) fn render_chat_feed(&mut self, ui: &mut Ui) {
        let (events, total_count, viewer_count) = match self.shared.lock() {
            Ok(guard) => (
                guard.feed_events.iter().cloned().collect::<Vec<_>>(),
                guard.total_events_received,
                guard.latest_viewer_count,
            ),
            Err(_) => (Vec::new(), 0, None),
        };

        // Top filter pills & tabular telemetry bar
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(
                self.feed_filter,
                FeedFilter::All,
                self.i18n.t("chat.filter.all"),
            );
            ui.selectable_value(
                self.feed_filter,
                FeedFilter::Gifts,
                self.i18n.t("chat.filter.gifts"),
            );
            ui.selectable_value(
                self.feed_filter,
                FeedFilter::QuestionsMentions,
                self.i18n.t("chat.filter.questions_mentions"),
            );
            ui.selectable_value(
                self.feed_filter,
                FeedFilter::SubsVips,
                self.i18n.t("chat.filter.subs_vips"),
            );

            ui.separator();
            ui.label(
                RichText::new(format!(
                    "{}: {:>5}",
                    self.i18n.t("chat.events_count"),
                    total_count
                ))
                .monospace()
                .small()
                .color(theme::TEXT_MUTED),
            );
            if let Some(vc) = viewer_count {
                ui.label(
                    RichText::new(format!("{}: {:>5}", self.i18n.t("chat.viewers_label"), vc))
                        .monospace()
                        .small()
                        .color(theme::ACCENT_INFO),
                );
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(self.i18n.t("chat.clear")).clicked()
                    && let Ok(mut guard) = self.shared.lock()
                {
                    guard.clear_feed();
                }
            });
        });

        ui.separator();

        // Outbound Chat Reply Box (enabled when connected + authenticated + breaker closed)
        let status = self.core.status_snapshot();
        let is_connected = matches!(status.connection_state, ConnectionState::Connected { .. });
        let can_send_chat = is_connected
            && status.auth_mode.is_authenticated()
            && !status.circuit_breaker_state.is_open();
        let disabled_tooltip = if !status.auth_mode.is_authenticated() {
            Some(self.i18n.t("chat.send_disabled_readonly").to_owned())
        } else if !is_connected {
            Some(self.i18n.t("chat.send_disabled_disconnected").to_owned())
        } else if status.circuit_breaker_state.is_open() {
            Some(self.i18n.t("chat.send_disabled_breaker").to_owned())
        } else {
            None
        };

        let feed_height = (ui.available_height() - 38.0).max(80.0);
        if events.is_empty() {
            ui.allocate_ui(egui::vec2(ui.available_width(), feed_height), |ui| {
                ui.add_space(16.0);
                ui.label(RichText::new(self.i18n.t("chat.empty")).color(theme::TEXT_MUTED));
            });
        } else {
            let crm_hint = self.i18n.t("chat.open_crm_hint").to_owned();
            ScrollArea::vertical()
                .id_salt("chat_feed_scroll")
                .max_height(feed_height)
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for envelope in &events {
                        if !matches_filter(*self.feed_filter, &envelope.payload) {
                            continue;
                        }
                        if let Some(clicked_uid) = render_event_row(ui, envelope, &crm_hint) {
                            self.actions.push(UiAction::InspectViewer(clicked_uid));
                        }
                    }
                });
        }

        ui.separator();
        ui.horizontal(|ui| {
            let placeholder = self.i18n.t("chat.reply_placeholder").to_owned();
            let send_label = self.i18n.t("chat.send").to_owned();
            ui.add_enabled_ui(can_send_chat, |ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(self.chat_reply_draft)
                        .desired_width((ui.available_width() - 68.0).max(120.0))
                        .hint_text(placeholder),
                );
                let enter_send =
                    edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let btn = ui.button(send_label);
                if (btn.clicked() || enter_send) && !self.chat_reply_draft.trim().is_empty() {
                    let msg = self.chat_reply_draft.trim().to_owned();
                    self.actions.push(UiAction::SendChatMessage(msg));
                    self.chat_reply_draft.clear();
                }
                if let Some(tip) = &disabled_tooltip {
                    edit.on_disabled_hover_text(tip);
                    btn.on_disabled_hover_text(tip);
                }
            });
        });
    }

    pub(crate) fn render_gifts_goals(&mut self, ui: &mut Ui) {
        let (gifts, leaderboard, polls, goals, battle) = match self.shared.lock() {
            Ok(guard) => (
                guard.gift_events.iter().cloned().collect::<Vec<_>>(),
                guard.top_gifters(10),
                guard.polls.values().cloned().collect::<Vec<_>>(),
                guard.goals.values().cloned().collect::<Vec<_>>(),
                guard.battle.clone(),
            ),
            Err(_) => (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None),
        };

        ScrollArea::vertical()
            .id_salt("gifts_goals_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 1. PK / Battle Score Tracker
                ui.label(
                    RichText::new(self.i18n.t("gifts.section.battle"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                if let Some(b) = &battle {
                    let total = (b.host_score + b.opponent_score).max(1) as f32;
                    let host_ratio = (b.host_score as f32 / total).clamp(0.0, 1.0);
                    let status_label = match b.status {
                        BattleStatus::Started => "LIVE",
                        BattleStatus::ScoreTick => "LIVE",
                        BattleStatus::Ended => "ENDED",
                    };
                    egui::Frame::group(ui.style())
                        .fill(theme::PANEL_BG)
                        .stroke(egui::Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("[{status_label}]"))
                                        .monospace()
                                        .small()
                                        .strong()
                                        .color(theme::ACCENT_ALERT),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{}: {:02}:{:02}",
                                        self.i18n.t("gifts.battle.remaining"),
                                        b.remaining_sec / 60,
                                        b.remaining_sec % 60
                                    ))
                                    .monospace()
                                    .small()
                                    .color(theme::TEXT_MUTED),
                                );
                            });
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{} {:>7}",
                                        self.i18n.t("gifts.battle.host"),
                                        b.host_score
                                    ))
                                    .monospace()
                                    .strong()
                                    .color(theme::ACCENT_INFO),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{:>7} {}",
                                                b.opponent_score, b.opponent_name
                                            ))
                                            .monospace()
                                            .strong()
                                            .color(theme::ACCENT_WARN),
                                        );
                                    },
                                );
                            });
                            ui.add(
                                egui::ProgressBar::new(host_ratio)
                                    .fill(theme::ACCENT_INFO)
                                    .desired_height(8.0),
                            );
                        });
                } else {
                    ui.label(
                        RichText::new(self.i18n.t("gifts.empty_battle"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 2. Active Polls
                ui.label(
                    RichText::new(self.i18n.t("gifts.section.polls"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                if polls.is_empty() {
                    ui.label(
                        RichText::new(self.i18n.t("gifts.empty_polls"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for poll in &polls {
                        let total_votes: u64 = poll.options.iter().map(|o| o.votes).sum();
                        let (st_text, st_color) = match poll.status {
                            PollStatus::Active => {
                                (self.i18n.t("gifts.poll.active"), theme::ACCENT_SUCCESS)
                            }
                            PollStatus::Ended => {
                                (self.i18n.t("gifts.poll.ended"), theme::TEXT_MUTED)
                            }
                        };
                        egui::Frame::group(ui.style())
                            .fill(theme::PANEL_BG)
                            .stroke(egui::Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!("[{st_text}]"))
                                            .monospace()
                                            .small()
                                            .color(st_color),
                                    );
                                    ui.label(
                                        RichText::new(&poll.question)
                                            .strong()
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                });
                                for opt in &poll.options {
                                    let frac = if total_votes == 0 {
                                        0.0
                                    } else {
                                        (opt.votes as f32 / total_votes as f32).clamp(0.0, 1.0)
                                    };
                                    ui.add(
                                        egui::ProgressBar::new(frac)
                                            .text(format!(
                                                "{} — {:>4} {} ({:>3.0}%)",
                                                opt.label,
                                                opt.votes,
                                                self.i18n.t("gifts.poll.votes"),
                                                frac * 100.0
                                            ))
                                            .fill(theme::ACCENT_INFO),
                                    );
                                }
                            });
                    }
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 3. Live Goals
                ui.label(
                    RichText::new(self.i18n.t("gifts.section.goals"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                if goals.is_empty() {
                    ui.label(
                        RichText::new(self.i18n.t("gifts.empty_goals"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for goal in &goals {
                        let frac = if goal.target_value == 0 {
                            0.0
                        } else {
                            (goal.current_value as f32 / goal.target_value as f32).clamp(0.0, 1.0)
                        };
                        let type_badge = match goal.goal_type {
                            GoalType::Gift => "GIFT",
                            GoalType::Like => "LIKE",
                            GoalType::Sub => "SUB",
                        };
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("[{type_badge}]"))
                                    .monospace()
                                    .small()
                                    .color(theme::ACCENT_GIFT),
                            );
                            ui.label(&goal.description);
                            if goal.completed {
                                ui.label(
                                    RichText::new(self.i18n.t("gifts.goal.completed"))
                                        .monospace()
                                        .small()
                                        .strong()
                                        .color(theme::ACCENT_SUCCESS),
                                );
                            }
                        });
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(format!("{:>5} / {:<5}", goal.current_value, goal.target_value))
                                .fill(if goal.completed {
                                    theme::ACCENT_SUCCESS
                                } else {
                                    theme::ACCENT_GIFT
                                }),
                        );
                    }
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 4. Session Top Gifters Leaderboard
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.i18n.t("gifts.section.leaderboard"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(self.i18n.t("gifts.clear")).clicked()
                            && let Ok(mut guard) = self.shared.lock()
                        {
                            guard.clear_gifts();
                        }
                    });
                });
                ui.add_space(4.0);
                if leaderboard.is_empty() {
                    ui.label(
                        RichText::new(self.i18n.t("gifts.empty_leaderboard"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for (idx, gifter) in leaderboard.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("#{:>2}", idx + 1))
                                    .monospace()
                                    .strong()
                                    .color(if idx == 0 {
                                        theme::ACCENT_GIFT
                                    } else {
                                        theme::TEXT_MUTED
                                    }),
                            );
                            if ui
                                .link(
                                    RichText::new(format!("@{}", gifter.username))
                                        .strong()
                                        .color(theme::TEXT_PRIMARY),
                                )
                                .clicked()
                            {
                                self.actions
                                    .push(UiAction::InspectViewer(gifter.user_id.clone()));
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{:>7} {}",
                                            gifter.total_coins,
                                            self.i18n.t("gifts.coins_unit")
                                        ))
                                        .monospace()
                                        .strong()
                                        .color(theme::ACCENT_GIFT),
                                    );
                                },
                            );
                        });
                    }
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 5. Live Gift Stream
                ui.label(
                    RichText::new(self.i18n.t("gifts.section.stream"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                if gifts.is_empty() {
                    ui.label(
                        RichText::new(self.i18n.t("gifts.empty_stream"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    for entry in gifts.iter().rev().take(40) {
                        let total_coins = entry
                            .event
                            .diamond_cost
                            .saturating_mul(u64::from(entry.event.repeat_count));
                        let (streak_label, streak_color) = if entry.event.repeat_end {
                            (self.i18n.t("gifts.streak_settled"), theme::ACCENT_SUCCESS)
                        } else {
                            (self.i18n.t("gifts.streak_live"), theme::ACCENT_WARN)
                        };
                        let (src_label, src_color) = match entry.source {
                            EventSource::Live => ("LIVE ", theme::ACCENT_SUCCESS),
                            EventSource::Replay => ("RPLAY", theme::ACCENT_INFO),
                            EventSource::Synthetic => ("SYNTH", theme::ACCENT_SYNTHETIC),
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(entry.timestamp_utc.format("%H:%M:%S").to_string())
                                    .font(FontId::monospace(11.5))
                                    .color(theme::TEXT_MUTED),
                            );
                            ui.label(
                                RichText::new(format!("[{src_label}]"))
                                    .font(FontId::monospace(11.0))
                                    .color(src_color),
                            );
                            ui.label(
                                RichText::new(format!("[{streak_label}]"))
                                    .font(FontId::monospace(11.0))
                                    .color(streak_color),
                            );
                            if ui
                                .link(
                                    RichText::new(format!("@{}", entry.event.viewer.username))
                                        .strong()
                                        .color(theme::TEXT_PRIMARY),
                                )
                                .clicked()
                            {
                                self.actions.push(UiAction::InspectViewer(
                                    entry.event.viewer.user_id.clone(),
                                ));
                            }
                            ui.label(
                                RichText::new(format!(
                                    "{}x {} ({:>5} {})",
                                    entry.event.repeat_count,
                                    entry.event.gift_name,
                                    total_coins,
                                    self.i18n.t("gifts.coins_unit")
                                ))
                                .monospace()
                                .color(theme::ACCENT_GIFT),
                            );
                        });
                    }
                }
            });
    }

}

fn render_event_row(ui: &mut Ui, envelope: &EventEnvelope, crm_hint: &str) -> Option<ViewerId> {
    let (src_label, src_color) = match envelope.source {
        EventSource::Live => ("LIVE ", theme::ACCENT_SUCCESS),
        EventSource::Replay => ("RPLAY", theme::ACCENT_INFO),
        EventSource::Synthetic => ("SYNTH", theme::ACCENT_SYNTHETIC),
    };

    let mut clicked_viewer: Option<ViewerId> = None;

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!(
                "#{:04} {}",
                envelope.seq,
                envelope.timestamp_utc.format("%H:%M:%S")
            ))
            .font(FontId::monospace(11.5))
            .color(theme::TEXT_MUTED),
        );
        ui.label(
            RichText::new(format!("[{src_label}]"))
                .font(FontId::monospace(11.0))
                .strong()
                .color(src_color),
        );

        match &envelope.payload {
            CoreEvent::Chat(chat) => {
                if chat.viewer.is_tiktok_mod {
                    ui.label(
                        RichText::new("[MOD]")
                            .font(FontId::monospace(11.0))
                            .strong()
                            .color(theme::ACCENT_SUCCESS),
                    );
                }
                for tag in &chat.crm_tags {
                    ui.label(
                        RichText::new(format!("[{tag}]"))
                            .font(FontId::monospace(11.0))
                            .color(tag_color(tag, TagSource::Auto)),
                    );
                }
                if ui
                    .link(
                        RichText::new(format!("@{}", chat.viewer.username))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    )
                    .on_hover_text(crm_hint)
                    .clicked()
                {
                    clicked_viewer = Some(chat.viewer.user_id.clone());
                }
                ui.label(&chat.text);
            }
            CoreEvent::Gift(gift) => {
                if ui
                    .link(
                        RichText::new(format!("@{}", gift.viewer.username))
                            .strong()
                            .color(theme::ACCENT_GIFT),
                    )
                    .on_hover_text(crm_hint)
                    .clicked()
                {
                    clicked_viewer = Some(gift.viewer.user_id.clone());
                }
                ui.label(
                    RichText::new(format!(
                        "sent {}x {} ({} coins)",
                        gift.repeat_count,
                        gift.gift_name,
                        gift.diamond_cost * u64::from(gift.repeat_count)
                    ))
                    .strong()
                    .color(theme::ACCENT_GIFT),
                );
            }
            CoreEvent::Follow(follow) => {
                if ui
                    .link(
                        RichText::new(format!("@{}", follow.viewer.username))
                            .strong()
                            .color(theme::ACCENT_SUCCESS),
                    )
                    .on_hover_text(crm_hint)
                    .clicked()
                {
                    clicked_viewer = Some(follow.viewer.user_id.clone());
                }
                ui.label(RichText::new("followed the room").color(theme::ACCENT_SUCCESS));
            }
            CoreEvent::LikeBatch(like) => {
                if ui
                    .link(
                        RichText::new(format!("@{}", like.viewer.username))
                            .color(theme::TEXT_PRIMARY),
                    )
                    .on_hover_text(crm_hint)
                    .clicked()
                {
                    clicked_viewer = Some(like.viewer.user_id.clone());
                }
                ui.label(
                    RichText::new(format!(
                        "sent {} likes (total {:>6})",
                        like.like_count, like.total_room_likes
                    ))
                    .small()
                    .color(theme::TEXT_MUTED),
                );
            }
            CoreEvent::Join(join) => {
                if ui
                    .link(
                        RichText::new(format!("@{}", join.viewer.username))
                            .color(theme::TEXT_MUTED),
                    )
                    .on_hover_text(crm_hint)
                    .clicked()
                {
                    clicked_viewer = Some(join.viewer.user_id.clone());
                }
                ui.label(RichText::new("joined").small().color(theme::TEXT_MUTED));
            }
            CoreEvent::Share(share) => {
                if ui
                    .link(
                        RichText::new(format!("@{}", share.viewer.username))
                            .color(theme::ACCENT_INFO),
                    )
                    .on_hover_text(crm_hint)
                    .clicked()
                {
                    clicked_viewer = Some(share.viewer.user_id.clone());
                }
                ui.label(RichText::new("shared the live").color(theme::ACCENT_INFO));
            }
            CoreEvent::ViewerCount(vc) => {
                ui.label(
                    RichText::new(format!("Concurrent viewers: {:>5}", vc.concurrent_viewers))
                        .monospace()
                        .color(theme::ACCENT_INFO),
                );
            }
            CoreEvent::PollUpdate(poll) => {
                ui.label(
                    RichText::new(format!("Poll: {}", poll.question))
                        .color(theme::ACCENT_INFO),
                );
            }
            CoreEvent::GoalUpdate(goal) => {
                ui.label(
                    RichText::new(format!(
                        "Goal: {} ({}/{})",
                        goal.description, goal.current_value, goal.target_value
                    ))
                    .color(theme::ACCENT_GIFT),
                );
            }
            CoreEvent::BattleUpdate(battle) => {
                ui.label(
                    RichText::new(format!(
                        "PK Battle: {} vs {} ({})",
                        battle.host_score, battle.opponent_score, battle.opponent_name
                    ))
                    .color(theme::ACCENT_WARN),
                );
            }
            CoreEvent::SystemHealth(health) => {
                let color = match health.severity {
                    HealthSeverity::Info => theme::ACCENT_INFO,
                    HealthSeverity::Warn | HealthSeverity::Degraded => theme::ACCENT_WARN,
                    HealthSeverity::Critical => theme::ACCENT_ALERT,
                };
                ui.label(
                    RichText::new(format!("[{}] {}", health.code, health.message)).color(color),
                );
            }
            other => {
                ui.label(
                    RichText::new(format!("Event: {}", other.variant_name()))
                        .color(theme::TEXT_MUTED),
                );
            }
        }
    });

    clicked_viewer
}
