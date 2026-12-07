//! Native `eframe::App` shell, `egui_dock` tab viewer, and M2 social monitoring
//! & Viewer CRM panels.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::{Color32, FontId, RichText, ScrollArea, Ui};
use egui_dock::{DockArea, DockState, Style, TabViewer};
use tokio::runtime::Handle as TokioHandle;
use ttl_core::{CoreHandle, MAX_REPLAY_SPEED, MIN_REPLAY_SPEED, list_session_files};
use ttl_protocol::{
    BattleStatus, ConnectionState, CoreCommand, CoreEvent, EventEnvelope, EventSource, GoalType,
    HealthSeverity, PanelId, PollStatus, StorageMode, SyntheticEventKind, TagSource, ViewerId,
    ViewerQuery, ViewerSortBy,
};
use ttl_storage::{AppConfig, write_toml_atomic};

use crate::bridge::{
    UiSharedState, spawn_crm_query, spawn_viewer_profile_load,
};
use crate::i18n::I18n;
use crate::layout::{
    PanelRegistry, WorkspacePreset, default_dock_state, load_layout_or_default, save_layout,
};
use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeedFilter {
    All,
    Gifts,
    QuestionsMentions,
    SubsVips,
}

/// Action emitted from a tab panel back to the top-level `TtlApp` after `DockArea::show`.
#[derive(Debug, Clone)]
enum UiAction {
    InspectViewer(ViewerId),
    RefreshCrmList,
    LoadViewerProfile(ViewerId),
    SaveViewerNotes { user_id: ViewerId, notes: String },
    AddViewerTag { user_id: ViewerId, tag: String },
    RemoveViewerTag { user_id: ViewerId, tag: String },
}

/// Top-level native `egui` application state.
pub struct TtlApp {
    core: CoreHandle,
    rt: TokioHandle,
    shared: Arc<Mutex<UiSharedState>>,
    config: AppConfig,
    i18n: I18n,
    registry: PanelRegistry,
    dock_state: DockState<PanelId>,
    feed_filter: FeedFilter,
    room_handle_input: String,
    signer_url_input: String,
    replay_speed: f32,
    session_files: Vec<PathBuf>,
    selected_session_idx: Option<usize>,
    status_toast: Option<String>,
    // Viewer CRM UI state
    crm_search_input: String,
    crm_tag_filter_input: String,
    crm_sort_by: ViewerSortBy,
    crm_selected_user_id: Option<ViewerId>,
    crm_notes_loaded_for: Option<ViewerId>,
    crm_notes_draft: String,
    crm_new_tag_draft: String,
}

impl TtlApp {
    /// Initializes the `eframe` application from a booted `CoreHandle`.
    #[must_use]
    pub fn new(
        core: CoreHandle,
        rt: TokioHandle,
        shared: Arc<Mutex<UiSharedState>>,
        config: AppConfig,
        cc: &eframe::CreationContext<'_>,
    ) -> Self {
        theme::apply_operate_theme(&cc.egui_ctx);

        let i18n = I18n::new(&config.locale);
        let registry = PanelRegistry::m2_default();
        let fallback_preset = WorkspacePreset::from_layout_name(&config.active_layout);
        let layout_path = core.paths().layout_file(&config.active_layout);
        let dock_state = load_layout_or_default(&layout_path, fallback_preset);
        let session_files = list_session_files(&core.paths().sessions_dir());
        let selected_session_idx = if session_files.is_empty() {
            None
        } else {
            Some(0)
        };

        // Kick off an initial non-blocking Viewer CRM load.
        spawn_crm_query(
            &rt,
            &core,
            Arc::clone(&shared),
            cc.egui_ctx.clone(),
            ViewerQuery::default(),
        );

        let room_handle_input = if config.last_room_handle.trim().is_empty() {
            "@creator".to_owned()
        } else {
            config.last_room_handle.clone()
        };
        let signer_url_input = config.signer_url.clone();

        Self {
            core,
            rt,
            shared,
            config,
            i18n,
            registry,
            dock_state,
            feed_filter: FeedFilter::All,
            room_handle_input,
            signer_url_input,
            replay_speed: 1.0,
            session_files,
            selected_session_idx,
            status_toast: None,
            crm_search_input: String::new(),
            crm_tag_filter_input: String::new(),
            crm_sort_by: ViewerSortBy::LastSeen,
            crm_selected_user_id: None,
            crm_notes_loaded_for: None,
            crm_notes_draft: String::new(),
            crm_new_tag_draft: String::new(),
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

    fn apply_workspace_preset(&mut self, preset: WorkspacePreset) {
        self.dock_state = preset.build_dock_state();
        self.config.active_layout = preset.layout_name().to_owned();
        self.persist_config_if_writable();
        if self.core.diagnostics().mode == StorageMode::ReadWrite {
            let path = self.core.paths().layout_file(preset.layout_name());
            let _ = save_layout(&path, &self.dock_state);
        }
        self.status_toast = Some(format!(
            "{}: {}",
            self.i18n.t("toolbar.preset_applied"),
            self.i18n.t(preset.title_i18n_key())
        ));
    }

    fn focus_or_open_panel(&mut self, panel_id: PanelId) {
        if let Some(loc) = self.dock_state.find_tab(&panel_id) {
            self.dock_state.set_active_tab(loc);
        } else {
            self.dock_state.push_to_first_leaf(panel_id);
        }
    }

    fn current_crm_query(&self) -> ViewerQuery {
        ViewerQuery {
            search: (!self.crm_search_input.trim().is_empty())
                .then(|| self.crm_search_input.trim().to_owned()),
            tag: (!self.crm_tag_filter_input.trim().is_empty())
                .then(|| self.crm_tag_filter_input.trim().to_owned()),
            sort_by: self.crm_sort_by,
            limit: 200,
        }
    }

    fn trigger_crm_refresh(&self, ctx: &egui::Context) {
        spawn_crm_query(
            &self.rt,
            &self.core,
            Arc::clone(&self.shared),
            ctx.clone(),
            self.current_crm_query(),
        );
    }

    fn handle_ui_actions(&mut self, ctx: &egui::Context, actions: Vec<UiAction>) {
        for action in actions {
            match action {
                UiAction::InspectViewer(user_id) => {
                    self.crm_selected_user_id = Some(user_id.clone());
                    self.crm_notes_loaded_for = None;
                    self.focus_or_open_panel(PanelId::core("viewer_crm"));
                    spawn_viewer_profile_load(
                        &self.rt,
                        &self.core,
                        Arc::clone(&self.shared),
                        ctx.clone(),
                        user_id,
                    );
                    self.trigger_crm_refresh(ctx);
                }
                UiAction::RefreshCrmList => {
                    self.trigger_crm_refresh(ctx);
                }
                UiAction::LoadViewerProfile(user_id) => {
                    self.crm_selected_user_id = Some(user_id.clone());
                    self.crm_notes_loaded_for = None;
                    spawn_viewer_profile_load(
                        &self.rt,
                        &self.core,
                        Arc::clone(&self.shared),
                        ctx.clone(),
                        user_id,
                    );
                }
                UiAction::SaveViewerNotes { user_id, notes } => {
                    let _ = self.core.try_send_command(CoreCommand::UpdateViewerNotes {
                        user_id: user_id.clone(),
                        notes,
                    });
                    self.status_toast = Some(self.i18n.t("crm.notes_saved").to_owned());
                    spawn_viewer_profile_load(
                        &self.rt,
                        &self.core,
                        Arc::clone(&self.shared),
                        ctx.clone(),
                        user_id,
                    );
                }
                UiAction::AddViewerTag { user_id, tag } => {
                    let _ = self.core.try_send_command(CoreCommand::AddViewerTag {
                        user_id: user_id.clone(),
                        tag,
                    });
                    spawn_viewer_profile_load(
                        &self.rt,
                        &self.core,
                        Arc::clone(&self.shared),
                        ctx.clone(),
                        user_id,
                    );
                    self.trigger_crm_refresh(ctx);
                }
                UiAction::RemoveViewerTag { user_id, tag } => {
                    let _ = self.core.try_send_command(CoreCommand::RemoveViewerTag {
                        user_id: user_id.clone(),
                        tag,
                    });
                    spawn_viewer_profile_load(
                        &self.rt,
                        &self.core,
                        Arc::clone(&self.shared),
                        ctx.clone(),
                        user_id,
                    );
                    self.trigger_crm_refresh(ctx);
                }
            }
        }
    }

    fn render_top_toolbar(&mut self, ctx: &egui::Context) {
        let status = self.core.status_snapshot();
        let storage_mode = self.core.diagnostics().mode;

        egui::TopBottomPanel::top("ttl_top_toolbar")
            .exact_height(40.0)
            .show(ctx, |ui| {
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
                            .desired_width(126.0)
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

                    // StorageMode pill (only highlight if degraded, subtle when healthy)
                    if storage_mode == StorageMode::ReadOnlyDegraded {
                        ui.label(
                            RichText::new(self.i18n.t("health.mode.read_only"))
                                .small()
                                .strong()
                                .color(theme::ACCENT_WARN),
                        );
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

                    // Settings Popover (Signer URL)
                    let settings_label = self.i18n.t("toolbar.settings").to_owned();
                    ui.menu_button(settings_label, |ui| {
                        ui.set_min_width(340.0);
                        ui.label(
                            RichText::new(self.i18n.t("toolbar.signer_url"))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.signer_url_input)
                                .desired_width(330.0),
                        );
                        ui.add_space(4.0);
                        if ui.button(self.i18n.t("toolbar.save_settings")).clicked() {
                            self.config.signer_url = self.signer_url_input.trim().to_owned();
                            self.persist_config_if_writable();
                            let _ = self.core.try_send_command(CoreCommand::UpdateSignerUrl {
                                signer_url: self.config.signer_url.clone(),
                            });
                            self.status_toast =
                                Some(self.i18n.t("toolbar.settings_saved").to_owned());
                            ui.close_menu();
                        }
                    });

                    if let Some(toast) = &self.status_toast {
                        ui.label(RichText::new(toast).small().color(theme::ACCENT_INFO));
                    }

                    // Right-aligned live language switcher
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let locales = self.i18n.available_locales();
                        let mut selected = self.i18n.active_locale().to_owned();
                        let prev = selected.clone();

                        egui::ComboBox::from_id_salt("locale_selector")
                            .width(84.0)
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
        // Sync notes draft whenever an async ViewerProfile finishes loading for the selected viewer.
        if let Ok(guard) = self.shared.lock()
            && let Some(profile) = &guard.selected_viewer_profile
            && self.crm_notes_loaded_for.as_ref() != Some(&profile.summary.user_id)
        {
            self.crm_notes_draft = profile.custom_notes.clone();
            self.crm_notes_loaded_for = Some(profile.summary.user_id.clone());
        }

        self.render_top_toolbar(ctx);

        let mut dock_style = Style::from_egui(ctx.style().as_ref());
        dock_style.tab_bar.bg_fill = theme::PANEL_BG;
        dock_style.separator.color_idle = theme::BORDER_SUBTLE;
        dock_style.separator.color_hovered = theme::ACCENT_INFO;
        dock_style.separator.color_dragged = theme::ACCENT_INFO;

        let mut pending_actions = Vec::new();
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
            crm_search_input: &mut self.crm_search_input,
            crm_tag_filter_input: &mut self.crm_tag_filter_input,
            crm_sort_by: &mut self.crm_sort_by,
            crm_selected_user_id: &mut self.crm_selected_user_id,
            crm_notes_draft: &mut self.crm_notes_draft,
            crm_new_tag_draft: &mut self.crm_new_tag_draft,
            actions: &mut pending_actions,
        };

        DockArea::new(&mut self.dock_state)
            .style(dock_style)
            .show(ctx, &mut viewer);

        if !pending_actions.is_empty() {
            self.handle_ui_actions(ctx, pending_actions);
        }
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
    crm_search_input: &'a mut String,
    crm_tag_filter_input: &'a mut String,
    crm_sort_by: &'a mut ViewerSortBy,
    crm_selected_user_id: &'a mut Option<ViewerId>,
    crm_notes_draft: &'a mut String,
    crm_new_tag_draft: &'a mut String,
    actions: &'a mut Vec<UiAction>,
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
            PanelId::CORE_GIFTS_GOALS => self.render_gifts_goals(ui),
            PanelId::CORE_VIEWER_CRM => self.render_viewer_crm(ui),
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

        if events.is_empty() {
            ui.add_space(16.0);
            ui.label(RichText::new(self.i18n.t("chat.empty")).color(theme::TEXT_MUTED));
            return;
        }

        let crm_hint = self.i18n.t("chat.open_crm_hint").to_owned();
        ScrollArea::vertical()
            .id_salt("chat_feed_scroll")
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

    fn render_gifts_goals(&mut self, ui: &mut Ui) {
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

    fn render_viewer_crm(&mut self, ui: &mut Ui) {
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

    fn render_session_replay(&mut self, ui: &mut Ui) {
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

    fn render_system_health(&mut self, ui: &mut Ui) {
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

fn connection_badge_meta(state: &ConnectionState) -> (&'static str, Color32, Option<String>) {
    match state {
        ConnectionState::Disconnected => ("toolbar.conn.disconnected", theme::TEXT_MUTED, None),
        ConnectionState::Signing { room_handle } => (
            "toolbar.conn.signing",
            theme::ACCENT_INFO,
            Some(format!("Signing URL for {room_handle}")),
        ),
        ConnectionState::Connecting { room_handle } => (
            "toolbar.conn.connecting",
            theme::ACCENT_INFO,
            Some(format!("Connecting to {room_handle}")),
        ),
        ConnectionState::Connected {
            room_handle,
            room_id,
        } => (
            "toolbar.conn.connected",
            theme::ACCENT_SUCCESS,
            Some(match room_id {
                Some(id) => format!("{room_handle} (room_id={id})"),
                None => room_handle.clone(),
            }),
        ),
        ConnectionState::Reconnecting {
            room_handle,
            attempt,
            next_retry_ms,
            reason,
        } => (
            "toolbar.conn.reconnecting",
            theme::ACCENT_WARN,
            Some(format!(
                "{room_handle} attempt #{attempt} in {next_retry_ms}ms: {reason}"
            )),
        ),
        ConnectionState::FatalError {
            room_handle,
            code,
            message,
        } => (
            "toolbar.conn.error",
            theme::ACCENT_ALERT,
            Some(format!("{room_handle} [{code}]: {message}")),
        ),
    }
}

fn tag_color(tag: &str, source: TagSource) -> Color32 {
    if tag.eq_ignore_ascii_case("VIP") {
        theme::ACCENT_GIFT
    } else if tag.eq_ignore_ascii_case("Regular") {
        theme::ACCENT_INFO
    } else if tag.eq_ignore_ascii_case("Troll") {
        theme::ACCENT_ALERT
    } else {
        match source {
            TagSource::Auto => theme::ACCENT_SUCCESS,
            TagSource::Manual => theme::ACCENT_SYNTHETIC,
        }
    }
}

fn short_timestamp(ts: &str) -> &str {
    ts.get(..19).unwrap_or(ts)
}

fn kv_row(ui: &mut Ui, label: &str, value: &str, value_color: Color32) {
    ui.label(RichText::new(label).small().color(theme::TEXT_MUTED));
    ui.label(RichText::new(value).monospace().small().color(value_color));
    ui.end_row();
}

fn matches_filter(filter: FeedFilter, payload: &CoreEvent) -> bool {
    match filter {
        FeedFilter::All => true,
        FeedFilter::Gifts => matches!(payload, CoreEvent::Gift(_)),
        FeedFilter::QuestionsMentions => match payload {
            CoreEvent::Chat(chat) => {
                chat.text.contains('?')
                    || chat.text.contains('¿')
                    || chat.text.contains('@')
                    || chat.reply_to_user_id.is_some()
                    || !chat.mentioned_user_ids.is_empty()
            }
            _ => false,
        },
        FeedFilter::SubsVips => match payload {
            CoreEvent::Chat(chat) => {
                chat.viewer.is_tiktok_mod
                    || chat.crm_tags.iter().any(|t| t.eq_ignore_ascii_case("VIP"))
                    || chat.badges.iter().any(|b| {
                        let lower = b.to_ascii_lowercase();
                        lower.contains("sub") || lower.contains("vip") || lower.contains("mod")
                    })
            }
            CoreEvent::Gift(gift) => {
                gift.viewer.is_tiktok_mod
                    || gift
                        .viewer
                        .tags
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case("VIP"))
            }
            _ => false,
        },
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
