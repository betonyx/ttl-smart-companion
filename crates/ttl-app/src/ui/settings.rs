//! Settings modal window, Live / Moderation browser auto-launcher, and extension auto-sync.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use egui::RichText;
use ttl_protocol::CoreCommand;
use ttl_storage::DataPaths;

use crate::app::TtlApp;
use crate::theme;

const LIVE_CENTER_BASE_URL: &str = "https://livecenter.tiktok.com/live_monitor?apply_mode=11";
const TIKTOK_LIVE_BASE_PREFIX: &str = "https://www.tiktok.com/@";
const EXTENSION_FILES: &[&str] = &[
    "manifest.json",
    "background.js",
    "content.js",
    "popup.html",
    "popup.js",
    "rules.json",
];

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

fn find_in_path(candidates: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for bin in candidates {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Auto-detects an installed Chromium browser (`brave.exe`, `msedge.exe`, `chrome.exe` on Windows;
/// `brave-browser`, `microsoft-edge`, `google-chrome`, `chromium` on Linux/macOS).
#[must_use]
pub(crate) fn detect_chromium_browser_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
            .into_iter()
            .filter_map(std::env::var_os)
            .filter(|val| !val.is_empty())
            .map(PathBuf::from)
            .collect();
        if let Some(found) = detect_windows_browser_in_roots(&roots) {
            return Some(found);
        }
        find_in_path(&["brave.exe", "msedge.exe", "chrome.exe"])
    }

    #[cfg(not(windows))]
    {
        find_in_path(&[
            "brave-browser",
            "brave",
            "microsoft-edge",
            "google-chrome",
            "chromium",
            "chromium-browser",
        ])
    }
}

fn format_browser_command_token(path: &Path) -> String {
    let raw = path.display().to_string();
    if raw.contains(' ') {
        format!("\"{raw}\"")
    } else {
        raw
    }
}

/// Normalizes an optional TikTok handle (strips whitespace and leading `@`).
fn clean_room_handle(room_handle: Option<&str>) -> Option<String> {
    let raw = room_handle?.trim().trim_start_matches('@').trim();
    if raw.is_empty()
        || raw.len() > 64
        || !raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        return None;
    }
    Some(raw.to_owned())
}

/// Builds the auto-pairing browser URL containing `#ttl_port=<PORT>&ttl_token=<TOKEN>`.
///
/// Targets `https://www.tiktok.com/@<handle>/live#...` when a valid handle is available
/// (real per-user moderation UI), falling back to Live Center only when no handle is entered.
#[must_use]
pub(crate) fn build_live_center_pairing_url(
    port: u16,
    token: &str,
    room_handle: Option<&str>,
) -> String {
    if let Some(handle) = clean_room_handle(room_handle) {
        format!("{TIKTOK_LIVE_BASE_PREFIX}{handle}/live#ttl_port={port}&ttl_token={token}")
    } else {
        format!("{LIVE_CENTER_BASE_URL}#ttl_port={port}&ttl_token={token}")
    }
}

fn build_bridge_launch_command(
    browser_bin: &str,
    port: u16,
    token: &str,
    room_handle: Option<&str>,
) -> String {
    let url = build_live_center_pairing_url(port, token, room_handle);
    format!(
        "{browser_bin} --app=\"{url}\" --user-data-dir=\"./data/browser_bot\" --load-extension=\"./data/addons/browser-bridge-ext\""
    )
}

/// Locates the source `addons/browser-bridge-ext` directory in a dev checkout or next to the exe.
fn find_source_extension_dir() -> Option<PathBuf> {
    let dev_path = PathBuf::from("addons").join("browser-bridge-ext");
    if dev_path.join("manifest.json").is_file() {
        return Some(dev_path);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let sibling = exe_dir.join("addons").join("browser-bridge-ext");
        if sibling.join("manifest.json").is_file() {
            return Some(sibling);
        }
    }
    None
}

/// Auto-syncs `addons/browser-bridge-ext` into `./data/addons/browser-bridge-ext` whenever
/// missing or outdated so dev builds and packaged releases always load v2.0.0 cleanly.
pub(crate) fn sync_browser_bridge_extension(paths: &DataPaths) {
    let Some(src_dir) = find_source_extension_dir() else {
        return;
    };
    let dst_dir = paths.browser_bridge_ext_dir();
    if src_dir == dst_dir {
        return;
    }

    let _ = fs::create_dir_all(&dst_dir);
    for file_name in EXTENSION_FILES {
        let src_file = src_dir.join(file_name);
        if !src_file.is_file() {
            continue;
        }
        let dst_file = dst_dir.join(file_name);
        let needs_copy = match (fs::read(&src_file), fs::read(&dst_file)) {
            (Ok(src_bytes), Ok(dst_bytes)) => src_bytes != dst_bytes,
            (Ok(_), Err(_)) => true,
            (Err(_), _) => false,
        };
        if needs_copy {
            let _ = fs::copy(&src_file, &dst_file);
        }
    }
}

/// Launches the isolated TikTok Live / Moderation Chromium app window with auto-pairing hash and MV3 extension.
pub(crate) fn launch_live_center_browser(
    paths: &DataPaths,
    port: u16,
    token: &str,
    room_handle: Option<&str>,
) -> Result<String, String> {
    sync_browser_bridge_extension(paths);

    let browser_path = detect_chromium_browser_path().ok_or_else(|| {
        "No Chromium browser (Brave, Edge, or Chrome) was found on this system.".to_owned()
    })?;

    let profile_dir = paths.root().join("browser_bot");
    let _ = fs::create_dir_all(&profile_dir);
    let ext_dir = paths.browser_bridge_ext_dir();

    let url = build_live_center_pairing_url(port, token, room_handle);
    let mut cmd = Command::new(&browser_path);
    cmd.arg(format!("--app={url}"))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg(format!("--load-extension={}", ext_dir.display()));

    cmd.spawn()
        .map_err(|err| format!("Failed launching {}: {err}", browser_path.display()))?;

    let browser_name = browser_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Chromium");
    if let Some(handle) = clean_room_handle(room_handle) {
        Ok(format!(
            "Live / Moderación (@{handle}) abierto en {browser_name} (auto-pairing activo)"
        ))
    } else {
        Ok(format!(
            "Live Center abierto en {browser_name} (auto-pairing activo)"
        ))
    }
}

impl TtlApp {
    fn preferred_bridge_room_handle(&self, status: &ttl_core::CoreStatusSnapshot) -> Option<String> {
        clean_room_handle(status.active_room_handle.as_deref())
            .or_else(|| clean_room_handle(Some(self.room_handle_input.as_str())))
    }

    pub(crate) fn trigger_launch_live_center(&mut self) {
        let status = self.core.status_snapshot();
        let token = self.core.browser_bridge_token();
        let handle = self.preferred_bridge_room_handle(&status);
        match launch_live_center_browser(
            self.core.paths(),
            status.browser_bridge.port,
            token.as_str(),
            handle.as_deref(),
        ) {
            Ok(msg) => self.status_toast = Some(msg),
            Err(err) => self.status_toast = Some(err),
        }
    }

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
                // 1. Primary Ingest Engine (PythonBridge TikTokLive v7 + DOM Failover)
                ui.label(
                    RichText::new(self.i18n.t("settings.ingest.section"))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(self.i18n.t("settings.ingest.note"))
                        .small()
                        .color(theme::TEXT_MUTED),
                );

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                // 2. Zero-Config Live Center Browser Bridge Section
                let bridge = &status.browser_bridge;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.i18n.t("settings.bridge.section"))
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    let (st_key, st_color) = if bridge.connected && bridge.ready {
                        ("toolbar.live_center.ready", theme::ACCENT_SUCCESS)
                    } else if bridge.connected {
                        ("toolbar.live_center.no_live", theme::ACCENT_WARN)
                    } else {
                        ("toolbar.live_center.disconnected", theme::TEXT_MUTED)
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
                ui.add_space(6.0);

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

                ui.add_space(6.0);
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
                        let browser_bin = detect_chromium_browser_path()
                            .map(|p| format_browser_command_token(&p))
                            .unwrap_or_else(|| "msedge".to_owned());
                        let tok = self.core.browser_bridge_token();
                        let handle = self.preferred_bridge_room_handle(&status);
                        let cmd = build_bridge_launch_command(
                            &browser_bin,
                            bridge.port,
                            tok.as_str(),
                            handle.as_deref(),
                        );
                        ctx.copy_text(cmd);
                        self.status_toast =
                            Some(self.i18n.t("settings.bridge.launch_copied").to_owned());
                    }
                });

                if let Some(toast) = &self.status_toast {
                    ui.add_space(6.0);
                    ui.label(RichText::new(toast).small().color(theme::ACCENT_INFO));
                }
            });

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
    fn launch_command_prefers_tiktok_live_url_and_falls_back_to_live_center() {
        let cmd_with_handle = build_bridge_launch_command(
            "\"C:\\Program Files\\BraveSoftware\\Brave-Browser\\Application\\brave.exe\"",
            17846,
            "deadbeef",
            Some("@creator_live"),
        );
        assert!(cmd_with_handle.contains(
            "--app=\"https://www.tiktok.com/@creator_live/live#ttl_port=17846&ttl_token=deadbeef\""
        ));
        assert!(cmd_with_handle.contains("--user-data-dir=\"./data/browser_bot\""));
        assert!(cmd_with_handle.contains("--load-extension=\"./data/addons/browser-bridge-ext\""));

        let cmd_fallback = build_bridge_launch_command(
            "msedge",
            17846,
            "deadbeef",
            Some("   "),
        );
        assert!(cmd_fallback.contains(
            "--app=\"https://livecenter.tiktok.com/live_monitor?apply_mode=11#ttl_port=17846&ttl_token=deadbeef\""
        ));
    }
}
