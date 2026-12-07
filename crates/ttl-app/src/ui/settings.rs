//! Settings modal window (TikTok connection mode, Browser Bridge, and optional auth).

use std::path::PathBuf;

use egui::RichText;
use ttl_protocol::{AuthBackend, CoreCommand, TikTokSignerMode};
use ttl_storage::{
    DEFAULT_SIGNER_URL, EncryptedVault, OsKeyringStore, SignerApiKey, TikTokCredentials,
};
use zeroize::Zeroize;

use crate::app::TtlApp;
use crate::theme;

const DEFAULT_BRIDGE_LAUNCH_URL: &str =
    "https://livecenter.tiktok.com/live_monitor?apply_mode=11";

#[cfg(any(windows, test))]
const WINDOWS_BROWSER_RELATIVE_PATHS: &[&str] = &[
    r"BraveSoftware\Brave-Browser\Application\brave.exe",
    r"Microsoft\Edge\Application\msedge.exe",
    r"Google\Chrome\Application\chrome.exe",
];

#[cfg(any(windows, test))]
fn detect_windows_browser_in_roots(roots: &[PathBuf]) -> Option<PathBuf> {
    for rel in WINDOWS_BROWSER_RELATIVE_PATHS {
        for root in roots {
            let candidate = root.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn format_browser_command_token(path: &std::path::Path) -> String {
    let raw = path.display().to_string();
    if raw.contains(' ') {
        format!("\"{raw}\"")
    } else {
        raw
    }
}

fn detect_chromium_browser() -> String {
    #[cfg(windows)]
    {
        let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
            .into_iter()
            .filter_map(std::env::var_os)
            .filter(|val| !val.is_empty())
            .map(PathBuf::from)
            .collect();
        if let Some(found) = detect_windows_browser_in_roots(&roots) {
            return format_browser_command_token(&found);
        }
        "msedge".to_owned()
    }

    #[cfg(not(windows))]
    {
        let candidates = [
            "brave-browser",
            "brave",
            "microsoft-edge",
            "google-chrome",
            "chromium",
            "chromium-browser",
        ];
        if let Some(path_var) = std::env::var_os("PATH") {
            for bin in candidates {
                for dir in std::env::split_paths(&path_var) {
                    let candidate = dir.join(bin);
                    if candidate.is_file() {
                        return bin.to_owned();
                    }
                }
            }
        }
        "chromium".to_owned()
    }
}

fn build_bridge_launch_command(browser_bin: &str) -> String {
    format!(
        "{browser_bin} --app={DEFAULT_BRIDGE_LAUNCH_URL} --user-data-dir=./data/browser_bot --load-extension=./data/addons/browser-bridge-ext"
    )
}

impl TtlApp {
    pub(crate) fn render_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings_window {
            return;
        }
        let status = self.core.status_snapshot();
        let mut open = self.show_settings_window;
        let title = self.i18n.t("settings.title").to_owned();

        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .show(ctx, |ui| {
                // TikTok Connection Provider Section
                ui.label(
                    RichText::new(self.i18n.t("settings.signer.section"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);

                let prev_mode = self.signer_mode_draft;
                ui.vertical(|ui| {
                    ui.radio_value(
                        &mut self.signer_mode_draft,
                        TikTokSignerMode::DirectLocal,
                        self.i18n.t("settings.signer.mode_direct"),
                    );
                    ui.radio_value(
                        &mut self.signer_mode_draft,
                        TikTokSignerMode::EulerStream,
                        self.i18n.t("settings.signer.mode_eulerstream"),
                    );
                    ui.radio_value(
                        &mut self.signer_mode_draft,
                        TikTokSignerMode::CustomSigner,
                        self.i18n.t("settings.signer.mode_custom"),
                    );
                    ui.radio_value(
                        &mut self.signer_mode_draft,
                        TikTokSignerMode::PythonBridge,
                        self.i18n.t("settings.signer.mode_python_bridge"),
                    );
                });

                if self.signer_mode_draft != prev_mode {
                    if self.signer_mode_draft == TikTokSignerMode::EulerStream
                        && (self.signer_url_input.trim().is_empty()
                            || self
                                .signer_url_input
                                .contains("tiktok.eulerstream.com/webcast/fetch"))
                    {
                        self.signer_url_input = DEFAULT_SIGNER_URL.to_owned();
                    }
                    self.sync_signer_settings();
                }

                ui.add_space(6.0);
                if self.signer_mode_draft == TikTokSignerMode::DirectLocal {
                    ui.label(
                        RichText::new(self.i18n.t("settings.signer.direct_note"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                } else {
                    if self.signer_mode_draft == TikTokSignerMode::PythonBridge {
                        ui.label(
                            RichText::new(self.i18n.t("settings.signer.python_bridge_note"))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add_space(6.0);
                    } else {
                        // Signer Endpoint URL
                        ui.label(
                            RichText::new(self.i18n.t("toolbar.signer_url"))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.signer_url_input)
                                .desired_width(f32::INFINITY),
                        );
                        ui.add_space(6.0);
                    }

                    // Secure Signer API Key (stored strictly in OS Keyring / Encrypted Vault)
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(self.i18n.t("settings.signer.api_key"))
                                .small()
                                .color(theme::TEXT_MUTED),
                        );
                        let (badge_key, badge_color) = if status.has_signer_api_key {
                            ("settings.signer.key_stored", theme::ACCENT_SUCCESS)
                        } else {
                            ("settings.signer.key_not_set", theme::TEXT_MUTED)
                        };
                        ui.label(
                            RichText::new(format!("[{}]", self.i18n.t(badge_key)))
                                .monospace()
                                .small()
                                .strong()
                                .color(badge_color),
                        );
                    });
                    ui.add(
                        egui::TextEdit::singleline(&mut self.signer_api_key_draft)
                            .password(true)
                            .hint_text(self.i18n.t("settings.signer.api_key_placeholder"))
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui.button(self.i18n.t("settings.signer.save_key")).clicked() {
                            let api_key = SignerApiKey::new(self.signer_api_key_draft.clone());
                            if api_key.is_empty() {
                                self.status_toast = Some(
                                    self.i18n.t("settings.signer.key_empty_error").to_owned(),
                                );
                            } else {
                                let save_res = match self.auth_backend_draft {
                                    AuthBackend::OsKeyring => {
                                        OsKeyringStore::default().save_signer_api_key(&api_key)
                                    }
                                    AuthBackend::EncryptedVault => {
                                        let vault =
                                            EncryptedVault::new(self.core.paths().vault_file());
                                        vault.save_signer_api_key(
                                            &api_key,
                                            &self.auth_vault_passphrase_draft,
                                        )
                                    }
                                };
                                match save_res {
                                    Ok(()) => {
                                        let _ = self.core.try_set_signer_api_key(Some(api_key));
                                        self.sync_signer_settings();
                                        self.signer_api_key_draft.zeroize();
                                        self.status_toast = Some(
                                            self.i18n.t("settings.signer.key_saved").to_owned(),
                                        );
                                    }
                                    Err(err) => {
                                        self.status_toast = Some(err.to_string());
                                    }
                                }
                            }
                        }

                        if status.has_signer_api_key
                            && ui.button(self.i18n.t("settings.signer.clear_key")).clicked()
                        {
                            let clear_res = match self.auth_backend_draft {
                                AuthBackend::OsKeyring => {
                                    OsKeyringStore::default().clear_signer_api_key()
                                }
                                AuthBackend::EncryptedVault => {
                                    let vault = EncryptedVault::new(self.core.paths().vault_file());
                                    vault.clear_signer_api_key(&self.auth_vault_passphrase_draft)
                                }
                            };
                            match clear_res {
                                Ok(()) => {
                                    let _ = self.core.try_set_signer_api_key(None);
                                    self.signer_api_key_draft.zeroize();
                                    self.status_toast = Some(
                                        self.i18n.t("settings.signer.key_cleared").to_owned(),
                                    );
                                }
                                Err(err) => {
                                    self.status_toast = Some(err.to_string());
                                }
                            }
                        }
                    });
                }

                ui.add_space(6.0);
                if ui.button(self.i18n.t("toolbar.save_settings")).clicked() {
                    self.sync_signer_settings();
                    self.status_toast = Some(self.i18n.t("toolbar.settings_saved").to_owned());
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                // Browser Bridge Section (Low-RAM MV3 Extension)
                let bridge = &status.browser_bridge;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.i18n.t("settings.bridge.section"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    let (st_key, st_color) = if bridge.is_ready() {
                        ("settings.bridge.status_connected", theme::ACCENT_SUCCESS)
                    } else {
                        ("settings.bridge.status_waiting", theme::ACCENT_WARN)
                    };
                    ui.label(
                        RichText::new(format!("[{}]", self.i18n.t(st_key)))
                            .monospace()
                            .small()
                            .strong()
                            .color(st_color),
                    );
                });
                ui.label(
                    RichText::new(self.i18n.t("settings.bridge.hint"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}: 127.0.0.1:{}",
                            self.i18n.t("settings.bridge.port"),
                            bridge.port
                        ))
                        .monospace()
                        .small()
                        .color(theme::TEXT_PRIMARY),
                    );
                    ui.separator();
                    ui.label(
                        RichText::new(format!(
                            "{}: ••••••••••••",
                            self.i18n.t("settings.bridge.token_masked")
                        ))
                        .monospace()
                        .small()
                        .color(theme::TEXT_MUTED),
                    );
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(
                            RichText::new(self.i18n.t("settings.bridge.copy_token"))
                                .strong()
                                .color(theme::ACCENT_INFO),
                        )
                        .clicked()
                    {
                        let tok = self.core.browser_bridge_token();
                        ctx.copy_text(tok.as_str().to_owned());
                        self.status_toast =
                            Some(self.i18n.t("settings.bridge.token_copied").to_owned());
                    }
                    if ui
                        .button(self.i18n.t("settings.bridge.regenerate_token"))
                        .clicked()
                    {
                        let _ = self
                            .core
                            .try_send_command(CoreCommand::RegenerateBridgeToken);
                        self.status_toast =
                            Some(self.i18n.t("settings.bridge.token_regenerated").to_owned());
                    }
                    if ui
                        .button(self.i18n.t("settings.bridge.copy_launch"))
                        .clicked()
                    {
                        let browser_bin = detect_chromium_browser();
                        let cmd = build_bridge_launch_command(&browser_bin);
                        ctx.copy_text(cmd);
                        self.status_toast =
                            Some(self.i18n.t("settings.bridge.launch_copied").to_owned());
                    }
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                // Authenticated Actions Section (R.01 / R.02)
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.i18n.t("settings.auth.section"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    let (mode_key, mode_color) = if status.auth_mode.is_authenticated() {
                        ("toolbar.auth.authenticated", theme::ACCENT_SUCCESS)
                    } else {
                        ("toolbar.auth.read_only", theme::TEXT_MUTED)
                    };
                    ui.label(
                        RichText::new(format!("[{}]", self.i18n.t(mode_key)))
                            .monospace()
                            .small()
                            .strong()
                            .color(mode_color),
                    );
                });
                ui.label(
                    RichText::new(self.i18n.t("settings.auth.security_note"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(6.0);

                // Backend Selector
                ui.label(
                    RichText::new(self.i18n.t("settings.auth.backend"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.horizontal(|ui| {
                    ui.radio_value(
                        &mut self.auth_backend_draft,
                        AuthBackend::OsKeyring,
                        self.i18n.t("settings.auth.backend_keyring"),
                    );
                    ui.radio_value(
                        &mut self.auth_backend_draft,
                        AuthBackend::EncryptedVault,
                        self.i18n.t("settings.auth.backend_vault"),
                    );
                });
                ui.add_space(6.0);

                // Masked Credential Inputs
                ui.label(
                    RichText::new(self.i18n.t("settings.auth.session_id"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.auth_session_id_draft)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );

                ui.label(
                    RichText::new(self.i18n.t("settings.auth.target_idc"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.auth_target_idc_draft)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );

                if self.auth_backend_draft == AuthBackend::EncryptedVault {
                    ui.label(
                        RichText::new(self.i18n.t("settings.auth.passphrase"))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.auth_vault_passphrase_draft)
                            .password(true)
                            .desired_width(f32::INFINITY),
                    );
                }

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(
                            RichText::new(self.i18n.t("settings.auth.save_enable"))
                                .strong()
                                .color(theme::ACCENT_SUCCESS),
                        )
                        .clicked()
                    {
                        let raw_sid = self.auth_session_id_draft.trim();
                        let raw_idc = self.auth_target_idc_draft.trim();
                        let (parsed_sid, parsed_idc) =
                            if raw_idc.is_empty() && raw_sid.contains('|') {
                                let mut parts = raw_sid.splitn(2, '|');
                                let s = parts.next().unwrap_or_default().trim().to_owned();
                                let i = parts.next().unwrap_or_default().trim().to_owned();
                                (s, i)
                            } else {
                                (raw_sid.to_owned(), raw_idc.to_owned())
                            };
                        let creds = TikTokCredentials::new(parsed_sid, parsed_idc);
                        let save_res = match self.auth_backend_draft {
                            AuthBackend::OsKeyring => OsKeyringStore::default().save(&creds),
                            AuthBackend::EncryptedVault => {
                                let vault = EncryptedVault::new(self.core.paths().vault_file());
                                vault.save(&creds, &self.auth_vault_passphrase_draft)
                            }
                        };
                        match save_res {
                            Ok(()) => {
                                self.config.auth_enabled = true;
                                self.config.auth_backend = self.auth_backend_draft;
                                self.persist_config_if_writable();
                                let _ = self
                                    .core
                                    .try_activate_authenticated_session(self.auth_backend_draft, creds);
                                self.zeroize_auth_drafts();
                                self.status_toast =
                                    Some(self.i18n.t("toolbar.auth.authenticated").to_owned());
                            }
                            Err(err) => {
                                self.status_toast = Some(err.to_string());
                            }
                        }
                    }

                    let vault = EncryptedVault::new(self.core.paths().vault_file());
                    if self.auth_backend_draft == AuthBackend::EncryptedVault && vault.exists()
                        && ui.button(self.i18n.t("settings.auth.unlock_vault")).clicked()
                    {
                        match vault.load(&self.auth_vault_passphrase_draft) {
                            Ok(creds) => {
                                self.config.auth_enabled = true;
                                self.config.auth_backend = AuthBackend::EncryptedVault;
                                self.persist_config_if_writable();
                                let _ = self.core.try_activate_authenticated_session(
                                    AuthBackend::EncryptedVault,
                                    creds,
                                );
                                if let Ok(Some(api_key)) =
                                    vault.load_signer_api_key(&self.auth_vault_passphrase_draft)
                                {
                                    let _ = self.core.try_set_signer_api_key(Some(api_key));
                                }
                                self.zeroize_auth_drafts();
                                self.status_toast =
                                    Some(self.i18n.t("toolbar.auth.authenticated").to_owned());
                            }
                            Err(err) => {
                                self.status_toast = Some(err.to_string());
                            }
                        }
                    }

                    if status.auth_mode.is_authenticated()
                        && ui
                            .button(
                                RichText::new(self.i18n.t("settings.auth.disable"))
                                    .color(theme::ACCENT_WARN),
                            )
                            .clicked()
                    {
                        self.config.auth_enabled = false;
                        self.persist_config_if_writable();
                        let _ = self
                            .core
                            .try_send_command(CoreCommand::DisableAuthenticatedSession);
                        self.zeroize_auth_drafts();
                        self.status_toast =
                            Some(self.i18n.t("toolbar.auth.read_only").to_owned());
                    }
                });

                if let Some(toast) = &self.status_toast {
                    ui.add_space(6.0);
                    ui.label(RichText::new(toast).small().color(theme::ACCENT_INFO));
                }
            });

        if !open {
            self.zeroize_auth_drafts();
        }
        self.show_settings_window = open;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_brave_edge_and_chrome_across_roots_in_priority_order() {
        let dir = tempfile::tempdir().ok();
        let Some(dir) = dir else {
            panic!("failed to create tempdir");
        };
        let pf = dir.path().join("ProgramFiles");
        let pf86 = dir.path().join("ProgramFilesX86");
        let local = dir.path().join("LocalAppData");

        let chrome = local.join(r"Google\Chrome\Application\chrome.exe");
        if let Some(parent) = chrome.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&chrome, b"");
        let roots = vec![pf.clone(), pf86.clone(), local];
        assert_eq!(detect_windows_browser_in_roots(&roots), Some(chrome));

        let edge = pf86.join(r"Microsoft\Edge\Application\msedge.exe");
        if let Some(parent) = edge.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&edge, b"");
        assert_eq!(detect_windows_browser_in_roots(&roots), Some(edge));

        let brave = pf.join(r"BraveSoftware\Brave-Browser\Application\brave.exe");
        if let Some(parent) = brave.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&brave, b"");
        assert_eq!(detect_windows_browser_in_roots(&roots), Some(brave));
    }

    #[test]
    fn launch_command_defaults_to_live_center_monitor() {
        let cmd = build_bridge_launch_command(
            "\"C:\\Program Files\\BraveSoftware\\Brave-Browser\\Application\\brave.exe\"",
        );
        assert!(cmd.contains("--app=https://livecenter.tiktok.com/live_monitor?apply_mode=11"));
        assert!(cmd.contains("--load-extension=./data/addons/browser-bridge-ext"));
    }
}
