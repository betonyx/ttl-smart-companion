//! Native `eframe::App` shell, `egui_dock` tab viewer, and M2 social monitoring
//! & Viewer CRM panels.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use egui_dock::{DockArea, DockState, Style, TabViewer};
use tokio::runtime::Handle as TokioHandle;
use ttl_core::{CoreHandle, list_session_files};
use ttl_protocol::{
    AuthBackend, AutoModConfig, CoreCommand, CustomCommandConfig, ModerationActionKind, PanelId,
    StorageMode, TikTokSignerMode, ViewerId, ViewerQuery, ViewerSortBy,
};
use ttl_storage::{AppConfig, write_toml_atomic};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::bridge::{
    UiSharedState, spawn_crm_query, spawn_mod_audit_refresh, spawn_viewer_profile_load,
};
use crate::i18n::I18n;
use crate::layout::{PanelRegistry, WorkspacePreset, load_layout_or_default, save_layout};
use crate::panels_m4::{
    M4UiState, render_audio_tts_panel, render_obs_control_panel, render_rule_engine_panel,
};
use crate::panels_m5::{
    M5UiAction, M5UiState, render_addon_manager_panel, render_addon_settings_panel,
    render_vr_hud_mode,
};
use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeedFilter {
    All,
    Gifts,
    QuestionsMentions,
    SubsVips,
}

/// Action emitted from a tab panel back to the top-level `TtlApp` after `DockArea::show`.
#[derive(Debug, Clone)]
pub(crate) enum UiAction {
    InspectViewer(ViewerId),
    RefreshCrmList,
    LoadViewerProfile(ViewerId),
    SaveViewerNotes { user_id: ViewerId, notes: String },
    AddViewerTag { user_id: ViewerId, tag: String },
    RemoveViewerTag { user_id: ViewerId, tag: String },
    RefreshModAudit,
    UndoModerationAction(Uuid),
    ResetCircuitBreaker,
    ApplyAutoModConfig(Box<AutoModConfig>),
    ApplyCustomCommands(Vec<CustomCommandConfig>),
    SetLocalModWhitelist { user_id: ViewerId, whitelisted: bool },
    ManualModAction {
        target_user_id: ViewerId,
        action: ModerationActionKind,
        duration_sec: Option<u32>,
        reason: String,
    },
    SendChatMessage(String),
}

/// Top-level native `egui` application state.
pub struct TtlApp {
    pub(crate) core: CoreHandle,
    pub(crate) rt: TokioHandle,
    pub(crate) shared: Arc<Mutex<UiSharedState>>,
    pub(crate) config: AppConfig,
    pub(crate) i18n: I18n,
    pub(crate) registry: PanelRegistry,
    pub(crate) dock_state: DockState<PanelId>,
    pub(crate) feed_filter: FeedFilter,
    pub(crate) room_handle_input: String,
    pub(crate) signer_mode_draft: TikTokSignerMode,
    pub(crate) signer_url_input: String,
    pub(crate) signer_api_key_draft: String,
    pub(crate) replay_speed: f32,
    pub(crate) session_files: Vec<PathBuf>,
    pub(crate) selected_session_idx: Option<usize>,
    pub(crate) status_toast: Option<String>,
    // Viewer CRM UI state
    pub(crate) crm_search_input: String,
    pub(crate) crm_tag_filter_input: String,
    pub(crate) crm_sort_by: ViewerSortBy,
    pub(crate) crm_selected_user_id: Option<ViewerId>,
    pub(crate) crm_notes_loaded_for: Option<ViewerId>,
    pub(crate) crm_notes_draft: String,
    pub(crate) crm_new_tag_draft: String,
    pub(crate) last_crm_auto_refresh: Instant,
    // M3 Settings & Auth UI state (sensitive drafts zeroized after save/close)
    pub(crate) show_settings_window: bool,
    pub(crate) auth_backend_draft: AuthBackend,
    pub(crate) auth_session_id_draft: String,
    pub(crate) auth_target_idc_draft: String,
    pub(crate) auth_vault_passphrase_draft: String,
    // M3 Chat reply & Mod Audit editor drafts
    pub(crate) chat_reply_draft: String,
    pub(crate) mod_word_draft: String,
    pub(crate) mod_regex_draft: String,
    pub(crate) mod_cmd_trigger_draft: String,
    pub(crate) mod_cmd_response_draft: String,
    pub(crate) mod_whitelist_id_draft: String,
    // M4 OBS, Audio/TTS, Rule Engine & Profile UI state
    pub(crate) m4: M4UiState,
    pub(crate) last_synced_profile_id: String,
    // M5 VR-HUD Mode, Addon Manager & Declarative Settings UI state
    pub(crate) m5: M5UiState,
    pub(crate) last_synced_locale_count: usize,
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

        // Kick off initial non-blocking Viewer CRM and Moderation Audit loads.
        spawn_crm_query(
            &rt,
            &core,
            Arc::clone(&shared),
            cc.egui_ctx.clone(),
            ViewerQuery::default(),
        );
        spawn_mod_audit_refresh(&rt, &core, Arc::clone(&shared), cc.egui_ctx.clone());

        let room_handle_input = if config.last_room_handle.trim().is_empty() {
            "@creator".to_owned()
        } else {
            config.last_room_handle.clone()
        };
        let signer_mode_draft = config.signer_mode;
        let signer_url_input = config.signer_url.clone();
        let auth_backend_draft = config.auth_backend;
        let m4 = M4UiState::from_config(&config);
        let m5 = M5UiState::from_config(config.vr_hud_mode);
        let last_synced_profile_id = core.profile_snapshot().active_profile_id;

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
            signer_mode_draft,
            signer_url_input,
            signer_api_key_draft: String::new(),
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
            last_crm_auto_refresh: Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(Instant::now),
            show_settings_window: false,
            auth_backend_draft,
            auth_session_id_draft: String::new(),
            auth_target_idc_draft: String::new(),
            auth_vault_passphrase_draft: String::new(),
            chat_reply_draft: String::new(),
            mod_word_draft: String::new(),
            mod_regex_draft: String::new(),
            mod_cmd_trigger_draft: String::new(),
            mod_cmd_response_draft: String::new(),
            mod_whitelist_id_draft: String::new(),
            m4,
            last_synced_profile_id,
            m5,
            last_synced_locale_count: 0,
        }
    }

    pub(crate) fn persist_config_if_writable(&self) {
        if self.core.diagnostics().mode == StorageMode::ReadWrite {
            let _ = write_toml_atomic(&self.core.paths().config_path(), &self.config);
        }
    }

    pub(crate) fn sync_signer_settings(&mut self) {
        self.config.signer_mode = self.signer_mode_draft;
        self.config.signer_url = self.signer_url_input.trim().to_owned();
        self.persist_config_if_writable();
        let _ = self.core.try_send_command(CoreCommand::UpdateSignerSettings {
            mode: self.config.signer_mode,
            signer_url: self.config.signer_url.clone(),
        });
    }

    pub(crate) fn persist_layout(&mut self) {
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

    pub(crate) fn apply_workspace_preset(&mut self, preset: WorkspacePreset) {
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

    pub(crate) fn focus_or_open_panel(&mut self, panel_id: PanelId) {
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
                UiAction::RefreshModAudit => {
                    spawn_mod_audit_refresh(&self.rt, &self.core, Arc::clone(&self.shared), ctx.clone());
                }
                UiAction::UndoModerationAction(audit_id) => {
                    let _ = self
                        .core
                        .try_send_command(CoreCommand::UndoModerationAction { audit_id });
                    spawn_mod_audit_refresh(&self.rt, &self.core, Arc::clone(&self.shared), ctx.clone());
                }
                UiAction::ResetCircuitBreaker => {
                    let _ = self.core.try_send_command(CoreCommand::ResetCircuitBreaker);
                }
                UiAction::ApplyAutoModConfig(cfg) => {
                    self.config.automod = (*cfg).clone();
                    self.persist_config_if_writable();
                    let _ = self
                        .core
                        .try_send_command(CoreCommand::UpdateAutoModConfig { config: cfg });
                    self.status_toast = Some(self.i18n.t("toolbar.settings_saved").to_owned());
                }
                UiAction::ApplyCustomCommands(cmds) => {
                    self.config.custom_commands = cmds.clone();
                    self.persist_config_if_writable();
                    let _ = self
                        .core
                        .try_send_command(CoreCommand::UpdateCustomCommands { commands: cmds });
                    self.status_toast = Some(self.i18n.t("toolbar.settings_saved").to_owned());
                }
                UiAction::SetLocalModWhitelist {
                    user_id,
                    whitelisted,
                } => {
                    let _ = self.core.try_send_command(CoreCommand::SetLocalModWhitelist {
                        user_id: user_id.clone(),
                        whitelisted,
                    });
                    spawn_viewer_profile_load(
                        &self.rt,
                        &self.core,
                        Arc::clone(&self.shared),
                        ctx.clone(),
                        user_id,
                    );
                    self.trigger_crm_refresh(ctx);
                    spawn_mod_audit_refresh(&self.rt, &self.core, Arc::clone(&self.shared), ctx.clone());
                }
                UiAction::ManualModAction {
                    target_user_id,
                    action,
                    duration_sec,
                    reason,
                } => {
                    let _ = self
                        .core
                        .try_send_command(CoreCommand::ManualModerationAction {
                            target_user_id,
                            action,
                            duration_sec,
                            reason,
                        });
                    spawn_mod_audit_refresh(&self.rt, &self.core, Arc::clone(&self.shared), ctx.clone());
                }
                UiAction::SendChatMessage(text) => {
                    let _ = self
                        .core
                        .try_send_command(CoreCommand::SendChatMessage { text });
                }
            }
        }
    }

    pub(crate) fn zeroize_auth_drafts(&mut self) {
        self.auth_session_id_draft.zeroize();
        self.auth_target_idc_draft.zeroize();
        self.auth_vault_passphrase_draft.zeroize();
        self.signer_api_key_draft.zeroize();
    }

}

impl eframe::App for TtlApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Auto-refresh Viewer CRM list on a throttled cadence whenever live/synthetic viewer events arrive.
        let should_auto_refresh_crm = if let Ok(mut guard) = self.shared.lock() {
            if guard.crm_dirty
                && !guard.crm_loading
                && self.last_crm_auto_refresh.elapsed() >= Duration::from_millis(1200)
            {
                guard.crm_dirty = false;
                true
            } else {
                false
            }
        } else {
            false
        };
        if should_auto_refresh_crm {
            self.last_crm_auto_refresh = Instant::now();
            self.trigger_crm_refresh(ctx);
        }

        // Sync notes draft whenever an async ViewerProfile finishes loading for the selected viewer.
        if let Ok(guard) = self.shared.lock()
            && let Some(profile) = &guard.selected_viewer_profile
            && self.crm_notes_loaded_for.as_ref() != Some(&profile.summary.user_id)
        {
            self.crm_notes_draft = profile.custom_notes.clone();
            self.crm_notes_loaded_for = Some(profile.summary.user_id.clone());
        }

        // Runtime i18n hot-loading: sync any catalogs registered by `locale:register` addons.
        let registered_locales = self.core.registered_locales();
        if registered_locales.len() != self.last_synced_locale_count {
            self.last_synced_locale_count = registered_locales.len();
            for cat in registered_locales {
                self.i18n
                    .register_locale(cat.locale, cat.entries.into_iter().collect());
            }
        }

        // Atomic profile switch: sync active dock layout and VR-HUD Mode when Context-Aware Profile changes.
        let profile_snap = self.core.profile_snapshot();
        if profile_snap.active_profile_id != self.last_synced_profile_id {
            self.last_synced_profile_id = profile_snap.active_profile_id.clone();
            let layout_name = profile_snap.active_layout_name.clone();
            let fallback_preset = WorkspacePreset::from_layout_name(&layout_name);
            let layout_path = self.core.paths().layout_file(&layout_name);
            self.dock_state = load_layout_or_default(&layout_path, fallback_preset);
            self.config.active_layout = layout_name;
            self.config.active_profile = profile_snap.active_profile_id.clone();
            self.m5.vr_hud_mode = profile_snap.vr_hud_mode;
            self.config.vr_hud_mode = profile_snap.vr_hud_mode;
            self.persist_config_if_writable();
            self.status_toast = Some(format!(
                "{}: {}",
                self.i18n.t("toolbar.profile.switched"),
                profile_snap.active_profile_id
            ));
        }

        // Apply viewport borderless chrome & visual theme whenever VR-HUD Mode toggles.
        if self.m5.vr_hud_mode != self.m5.applied_vr_hud_viewport {
            self.m5.applied_vr_hud_viewport = self.m5.vr_hud_mode;
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(!self.m5.vr_hud_mode));
            if self.m5.vr_hud_mode {
                theme::apply_vr_hud_theme(ctx);
            } else {
                theme::apply_operate_theme(ctx);
                if self.m5.vr_always_on_top {
                    self.m5.vr_always_on_top = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::Normal,
                    ));
                }
            }
        }

        if self.m5.vr_hud_mode {
            render_vr_hud_mode(ctx, &self.core, &self.shared, &self.i18n, &mut self.m5);
            if !self.m5.vr_hud_mode {
                self.config.vr_hud_mode = false;
                self.persist_config_if_writable();
            }
            return;
        }

        self.render_top_toolbar(ctx);
        self.render_settings_window(ctx);

        let mut dock_style = Style::from_egui(ctx.style().as_ref());
        dock_style.tab_bar.bg_fill = theme::PANEL_BG;
        dock_style.separator.color_idle = theme::BORDER_SUBTLE;
        dock_style.separator.color_hovered = theme::ACCENT_INFO;
        dock_style.separator.color_dragged = theme::ACCENT_INFO;

        let mut pending_actions = Vec::new();
        let mut pending_m5_actions = Vec::new();
        let mut persist_config_requested = false;
        let mut viewer = TtlTabViewer {
            core: &self.core,
            shared: &self.shared,
            i18n: &self.i18n,
            registry: &self.registry,
            config: &mut self.config,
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
            chat_reply_draft: &mut self.chat_reply_draft,
            mod_word_draft: &mut self.mod_word_draft,
            mod_regex_draft: &mut self.mod_regex_draft,
            mod_cmd_trigger_draft: &mut self.mod_cmd_trigger_draft,
            mod_cmd_response_draft: &mut self.mod_cmd_response_draft,
            mod_whitelist_id_draft: &mut self.mod_whitelist_id_draft,
            m4: &mut self.m4,
            m5: &mut self.m5,
            persist_config_requested: &mut persist_config_requested,
            status_toast: &mut self.status_toast,
            actions: &mut pending_actions,
            m5_actions: &mut pending_m5_actions,
        };

        DockArea::new(&mut self.dock_state)
            .style(dock_style)
            .show(ctx, &mut viewer);

        if persist_config_requested {
            self.persist_config_if_writable();
        }
        if !pending_actions.is_empty() {
            self.handle_ui_actions(ctx, pending_actions);
        }
        for m5_act in pending_m5_actions {
            match m5_act {
                M5UiAction::OpenPanel(panel_id) => {
                    self.focus_or_open_panel(panel_id);
                }
                M5UiAction::CopyUrl(url) => {
                    ctx.copy_text(url);
                    self.status_toast = Some(self.i18n.t("addons.url_copied").to_owned());
                }
                M5UiAction::Toast(msg) => {
                    self.status_toast = Some(msg);
                }
                M5UiAction::AddonToggled { addon_id, enabled } => {
                    self.config.enabled_addons.retain(|id| id != &addon_id);
                    if enabled {
                        self.config.enabled_addons.push(addon_id);
                    }
                    self.persist_config_if_writable();
                }
            }
        }
    }

    #[cfg(feature = "glow")]
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.handle_app_exit();
    }

    #[cfg(not(feature = "glow"))]
    fn on_exit(&mut self) {
        self.handle_app_exit();
    }
}

impl TtlApp {
    fn handle_app_exit(&mut self) {
        self.zeroize_auth_drafts();
        if self.core.diagnostics().mode == StorageMode::ReadWrite {
            let path = self.core.paths().layout_file(&self.config.active_layout);
            let _ = save_layout(&path, &self.dock_state);
        }
        self.core.request_shutdown();
    }
}

pub(crate) struct TtlTabViewer<'a> {
    pub(crate) core: &'a CoreHandle,
    pub(crate) shared: &'a Arc<Mutex<UiSharedState>>,
    pub(crate) i18n: &'a I18n,
    pub(crate) registry: &'a PanelRegistry,
    pub(crate) config: &'a mut AppConfig,
    pub(crate) feed_filter: &'a mut FeedFilter,
    pub(crate) room_handle_input: &'a mut String,
    pub(crate) replay_speed: &'a mut f32,
    pub(crate) session_files: &'a mut Vec<PathBuf>,
    pub(crate) selected_session_idx: &'a mut Option<usize>,
    pub(crate) crm_search_input: &'a mut String,
    pub(crate) crm_tag_filter_input: &'a mut String,
    pub(crate) crm_sort_by: &'a mut ViewerSortBy,
    pub(crate) crm_selected_user_id: &'a mut Option<ViewerId>,
    pub(crate) crm_notes_draft: &'a mut String,
    pub(crate) crm_new_tag_draft: &'a mut String,
    pub(crate) chat_reply_draft: &'a mut String,
    pub(crate) mod_word_draft: &'a mut String,
    pub(crate) mod_regex_draft: &'a mut String,
    pub(crate) mod_cmd_trigger_draft: &'a mut String,
    pub(crate) mod_cmd_response_draft: &'a mut String,
    pub(crate) mod_whitelist_id_draft: &'a mut String,
    pub(crate) m4: &'a mut M4UiState,
    pub(crate) m5: &'a mut M5UiState,
    pub(crate) persist_config_requested: &'a mut bool,
    pub(crate) status_toast: &'a mut Option<String>,
    pub(crate) actions: &'a mut Vec<UiAction>,
    pub(crate) m5_actions: &'a mut Vec<M5UiAction>,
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
            PanelId::CORE_MOD_AUDIT => self.render_mod_audit(ui),
            PanelId::CORE_OBS_CONTROL => render_obs_control_panel(
                ui,
                self.core,
                self.i18n,
                self.m4,
                self.config,
                self.persist_config_requested,
                self.status_toast,
            ),
            PanelId::CORE_AUDIO_TTS => render_audio_tts_panel(
                ui,
                self.core,
                self.i18n,
                self.m4,
                self.config,
                self.persist_config_requested,
            ),
            PanelId::CORE_RULE_ENGINE => {
                render_rule_engine_panel(ui, self.core, self.i18n, self.m4)
            }
            PanelId::CORE_SESSION_REPLAY => self.render_session_replay(ui),
            PanelId::CORE_ADDON_MANAGER => {
                render_addon_manager_panel(ui, self.core, self.i18n, self.m5_actions)
            }
            PanelId::CORE_SYSTEM_HEALTH => self.render_system_health(ui),
            _ => match tab {
                PanelId::Addon { addon_id, surface } if surface == "settings" => {
                    render_addon_settings_panel(
                        ui,
                        addon_id,
                        self.core,
                        self.i18n,
                        self.m5,
                        self.m5_actions,
                    );
                }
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
            },
        }
    }
}

