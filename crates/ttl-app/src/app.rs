//! Native `eframe::App` shell, `egui_dock` tab viewer, and M1 verification panels.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::{Color32, FontId, RichText, ScrollArea, Ui};
use egui_dock::{DockArea, DockState, Style, TabViewer};
use ttl_core::{CoreHandle, MAX_REPLAY_SPEED, MIN_REPLAY_SPEED, list_session_files};
use ttl_protocol::{
    CoreCommand, CoreEvent, EventEnvelope, EventSource, HealthSeverity, PanelId, StorageMode,
    SyntheticEventKind,
};
use ttl_storage::{AppConfig, write_toml_atomic};

use crate::bridge::UiSharedState;
use crate::i18n::I18n;
use crate::layout::{PanelRegistry, default_dock_state, load_layout_or_default, save_layout};
use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeedFilter {
    All,
    Chat,
    Gifts,
    Health,
}

/// Top-level native `egui` application state.
pub struct TtlApp {
    core: CoreHandle,
    shared: Arc<Mutex<UiSharedState>>,
    config: AppConfig,
    i18n: I18n,
    registry: PanelRegistry,
    dock_state: DockState<PanelId>,
    feed_filter: FeedFilter,
    room_handle_input: String,
    replay_speed: f32,
    session_files: Vec<PathBuf>,
    selected_session_idx: Option<usize>,
    status_toast: Option<String>,
}

impl TtlApp {
    /// Initializes the `eframe` application from a booted `CoreHandle`.
    #[must_use]
    pub fn new(
        core: CoreHandle,
        shared: Arc<Mutex<UiSharedState>>,
        config: AppConfig,
        cc: &eframe::CreationContext<'_>,
    ) -> Self {
        theme::apply_operate_theme(&cc.egui_ctx);

        let i18n = I18n::new(&config.locale);
        let registry = PanelRegistry::m1_default();
        let layout_path = core.paths().layout_file(&config.active_layout);
        let dock_state = load_layout_or_default(&layout_path);
        let session_files = list_session_files(&core.paths().sessions_dir());
        let selected_session_idx = if session_files.is_empty() {
            None
        } else {
            Some(0)
        };

        Self {
            core,
            shared,
            config,
            i18n,
            registry,
            dock_state,
            feed_filter: FeedFilter::All,
            room_handle_input: "@creator".to_owned(),
            replay_speed: 1.0,
            session_files,
            selected_session_idx,
            status_toast: None,
        }
    }

    fn persist_config_if_writable(&self) {
        if self.core.diagnostics().mode == StorageMode::ReadWrite {
            let _ = write_toml_atomic(&self.core.paths().config_path(), &self.config);
        }
    }

    fn persist_layout(&mut self) {
        if self.core.diagnostics().mode != StorageMode::ReadWrite {
            self.status_toast = Some(self.i18n.t("health.mode.read_only").to_owned());
            return;
        }
        let path = self.core.paths().layout_file(&self.config.active_layout);
        match save_layout(&path, &self.dock_state) {
            Ok(()) => {
                self.status_toast = Some(self.i18n.t("toolbar.layout_saved").to_owned());
            }
            Err(err) => {
                self.status_toast = Some(err.to_string());
            }
        }
    }

    fn ensure_panel_open(&mut self, panel_id: PanelId) {
        if self.dock_state.find_tab(&panel_id).is_none() {
            self.dock_state.push_to_first_leaf(panel_id);
        }
    }

    fn render_top_toolbar(&mut self, ctx: &egui::Context) {
        let status = self.core.status_snapshot();
        let storage_mode = self.core.diagnostics().mode;

        egui::TopBottomPanel::top("ttl_top_toolbar")
            .exact_height(38.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new(self.i18n.t("app.title"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );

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
                            .strong()
                            .color(badge_color),
                    );

                    // StorageMode pill
                    let (mode_label, mode_color) = match storage_mode {
                        StorageMode::ReadWrite => {
                            (self.i18n.t("health.mode.read_write"), theme::ACCENT_SUCCESS)
                        }
                        StorageMode::ReadOnlyDegraded => {
                            (self.i18n.t("health.mode.read_only"), theme::ACCENT_WARN)
                        }
                    };
                    ui.label(RichText::new(mode_label).small().color(mode_color));

                    ui.separator();

                    // Panels menu
                    let panels_label = self.i18n.t("toolbar.panels").to_owned();
                    let panels = self.registry.panels().to_vec();
                    ui.menu_button(panels_label, |ui| {
                        for panel in &panels {
                            let title = self.i18n.t(panel.title_i18n_key).to_owned();
                            if ui.button(title).clicked() {
                                self.ensure_panel_open(panel.id.clone());
                                ui.close_menu();
                            }
                        }
                    });

                    // Save & Reset layout controls
                    let save_label = self.i18n.t("toolbar.save_layout").to_owned();
                    if ui.button(save_label).clicked() {
                        self.persist_layout();
                    }

                    let reset_label = self.i18n.t("toolbar.reset_layout").to_owned();
                    if ui.button(reset_label).clicked() {
                        self.dock_state = default_dock_state();
                    }

                    if let Some(toast) = &self.status_toast {
                        ui.label(RichText::new(toast).small().color(theme::ACCENT_INFO));
                    }

                    // Right-aligned live language switcher
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let locales = self.i18n.available_locales();
                        let mut selected = self.i18n.active_locale().to_owned();
                        let prev = selected.clone();

                        egui::ComboBox::from_id_salt("locale_selector")
                            .width(88.0)
                            .selected_text(&selected)
                            .show_ui(ui, |ui| {
                                for locale in &locales {
                                    ui.selectable_value(&mut selected, locale.clone(), locale);
                                }
                            });

                        if selected != prev {
                            self.i18n.set_locale(selected.clone());
                            self.config.locale = selected;
                            self.persist_config_if_writable();
                        }

                        ui.label(
                            RichText::new(self.i18n.t("toolbar.language"))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                    });
                });
            });
    }
}

impl eframe::App for TtlApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.render_top_toolbar(ctx);

        let mut dock_style = Style::from_egui(ctx.style().as_ref());
        dock_style.tab_bar.bg_fill = theme::PANEL_BG;
        dock_style.separator.color_idle = theme::BORDER_SUBTLE;
        dock_style.separator.color_hovered = theme::ACCENT_INFO;
        dock_style.separator.color_dragged = theme::ACCENT_INFO;

        let mut viewer = TtlTabViewer {
            core: &self.core,
            shared: &self.shared,
            i18n: &self.i18n,
            registry: &self.registry,
            feed_filter: &mut self.feed_filter,
            room_handle_input: &mut self.room_handle_input,
            replay_speed: &mut self.replay_speed,
            session_files: &mut self.session_files,
            selected_session_idx: &mut self.selected_session_idx,
        };

        DockArea::new(&mut self.dock_state)
            .style(dock_style)
            .show(ctx, &mut viewer);
    }

    fn on_exit(&mut self) {
        if self.core.diagnostics().mode == StorageMode::ReadWrite {
            let path = self.core.paths().layout_file(&self.config.active_layout);
            let _ = save_layout(&path, &self.dock_state);
        }
        self.core.request_shutdown();
    }
}

struct TtlTabViewer<'a> {
    core: &'a CoreHandle,
    shared: &'a Arc<Mutex<UiSharedState>>,
    i18n: &'a I18n,
    registry: &'a PanelRegistry,
    feed_filter: &'a mut FeedFilter,
    room_handle_input: &'a mut String,
    replay_speed: &'a mut f32,
    session_files: &'a mut Vec<PathBuf>,
    selected_session_idx: &'a mut Option<usize>,
}

impl TabViewer for TtlTabViewer<'_> {
    type Tab = PanelId;

    fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
        if let Some(key) = self.registry.title_key(tab) {
            self.i18n.t(key).into()
        } else {
            tab.as_canonical().into()
        }
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Self::Tab) {
        match tab.as_canonical().as_str() {
            PanelId::CORE_CHAT_FEED => self.render_chat_feed(ui),
            PanelId::CORE_SESSION_REPLAY => self.render_session_replay(ui),
            PanelId::CORE_SYSTEM_HEALTH => self.render_system_health(ui),
            _ => {
                ui.vertical_centered(|ui| {
                    ui.add_space(24.0);
                    ui.label(
                        RichText::new(self.i18n.t("panel.addon.tombstone"))
                            .color(theme::TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(tab.as_canonical())
                            .monospace()
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                });
            }
        }
    }
}

impl TtlTabViewer<'_> {
    fn render_chat_feed(&mut self, ui: &mut Ui) {
        let (events, total_count, viewer_count) = match self.shared.lock() {
            Ok(guard) => (
                guard.feed_events.iter().cloned().collect::<Vec<_>>(),
                guard.total_events_received,
                guard.latest_viewer_count,
            ),
            Err(_) => (Vec::new(), 0, None),
        };

        // Top filter & tabular telemetry bar
        ui.horizontal(|ui| {
            ui.selectable_value(
                self.feed_filter,
                FeedFilter::All,
                self.i18n.t("chat.filter.all"),
            );
            ui.selectable_value(
                self.feed_filter,
                FeedFilter::Chat,
                self.i18n.t("chat.filter.chat"),
            );
            ui.selectable_value(
                self.feed_filter,
                FeedFilter::Gifts,
                self.i18n.t("chat.filter.gifts"),
            );
            ui.selectable_value(
                self.feed_filter,
                FeedFilter::Health,
                self.i18n.t("chat.filter.health"),
            );

            ui.separator();
            ui.label(
                RichText::new(format!("{}: {:>5}", self.i18n.t("chat.events_count"), total_count))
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

        if events.is_empty() {
            ui.add_space(16.0);
            ui.label(RichText::new(self.i18n.t("chat.empty")).color(theme::TEXT_MUTED));
            return;
        }

        ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for envelope in &events {
                    if !matches_filter(*self.feed_filter, &envelope.payload) {
                        continue;
                    }
                    render_event_row(ui, envelope);
                }
            });
    }

    fn render_session_replay(&mut self, ui: &mut Ui) {
        let status = self.core.status_snapshot();

        ScrollArea::vertical()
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
                        ("replay.emit.health", SyntheticEventKind::SystemHealth),
                        ("replay.emit.burst", SyntheticEventKind::Burst),
                    ] {
                        if ui.button(self.i18n.t(key)).clicked() {
                            let _ = self
                                .core
                                .try_send_command(CoreCommand::EmitSynthetic { kind });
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
                    if ui.small_button(self.i18n.t("replay.refresh_files")).clicked() {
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
                        .add_enabled(can_start, egui::Button::new(self.i18n.t("replay.start_replay")))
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

    fn render_system_health(&mut self, ui: &mut Ui) {
        let diag = self.core.diagnostics();
        let alerts = match self.shared.lock() {
            Ok(guard) => guard.health_alerts.iter().cloned().collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        };

        ScrollArea::vertical()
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
                            HealthSeverity::Warn => theme::ACCENT_WARN,
                            HealthSeverity::Degraded => theme::ACCENT_WARN,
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

fn kv_row(ui: &mut Ui, label: &str, value: &str, value_color: Color32) {
    ui.label(RichText::new(label).small().color(theme::TEXT_MUTED));
    ui.label(RichText::new(value).monospace().small().color(value_color));
    ui.end_row();
}

fn matches_filter(filter: FeedFilter, payload: &CoreEvent) -> bool {
    match filter {
        FeedFilter::All => true,
        FeedFilter::Chat => matches!(payload, CoreEvent::Chat(_)),
        FeedFilter::Gifts => matches!(payload, CoreEvent::Gift(_)),
        FeedFilter::Health => matches!(payload, CoreEvent::SystemHealth(_)),
    }
}

fn render_event_row(ui: &mut Ui, envelope: &EventEnvelope) {
    let (src_label, src_color) = match envelope.source {
        EventSource::Live => ("LIVE ", theme::ACCENT_SUCCESS),
        EventSource::Replay => ("RPLAY", theme::ACCENT_INFO),
        EventSource::Synthetic => ("SYNTH", theme::ACCENT_SYNTHETIC),
    };

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!(
                "#{:04} {}",
                envelope.seq,
                envelope.timestamp_utc.format("%H:%M:%S%.3f")
            ))
            .font(FontId::monospace(12.0))
            .color(theme::TEXT_MUTED),
        );
        ui.label(
            RichText::new(format!("[{src_label}]"))
                .font(FontId::monospace(11.5))
                .strong()
                .color(src_color),
        );

        match &envelope.payload {
            CoreEvent::Chat(chat) => {
                ui.label(
                    RichText::new(format!("@{}", chat.viewer.username))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.label(&chat.text);
            }
            CoreEvent::Gift(gift) => {
                ui.label(
                    RichText::new(format!(
                        "@{} sent {}x {} ({} diamonds)",
                        gift.viewer.username,
                        gift.repeat_count,
                        gift.gift_name,
                        gift.diamond_cost * u64::from(gift.repeat_count)
                    ))
                    .strong()
                    .color(theme::ACCENT_GIFT),
                );
            }
            CoreEvent::Follow(follow) => {
                ui.label(
                    RichText::new(format!("@{} followed the room", follow.viewer.username))
                        .color(theme::ACCENT_SUCCESS),
                );
            }
            CoreEvent::ViewerCount(vc) => {
                ui.label(
                    RichText::new(format!("Concurrent viewers: {:>5}", vc.concurrent_viewers))
                        .monospace()
                        .color(theme::ACCENT_INFO),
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
}
