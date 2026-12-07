//! Dynamic `PanelId` registry, Starter Workspace Presets (`R.05`), and portable
//! `./data/layouts/<name>.json` persistence with tombstone preservation for
//! disabled addon panels.
//!
//! Per SRS Section 5.2, layout files persist strictly the OS-agnostic dock tree
//! topology (splits, relative ratios, tab order, `PanelId`s) and never OS-specific
//! screen coordinates or `egui::Rect` bounds.

use std::path::Path;

use egui_dock::{DockState, Node, NodeIndex, TabIndex};
use serde::{Deserialize, Serialize};
use ttl_protocol::PanelId;
use ttl_storage::{StorageError, StorageResult, write_bytes_atomic};

/// Current schema version for portable `./data/layouts/<name>.json` files.
pub const LAYOUT_SCHEMA_VERSION: u32 = 1;

/// Curated Starter Workspace Presets (SRS `R.05`, Section 5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspacePreset {
    /// Moderation-focused 3-column workstation (Chat + Gifts/Goals + Viewer CRM + Replay/Health).
    DesktopModeration,
    /// Low-clutter layout for work & music streams (Chat/Gifts primary + CRM/Replay side).
    WorkMusic,
    /// High-visibility layout tailored for VRChat creators (Chat + prominent Gifts/Goals).
    VrchatCreator,
}

impl WorkspacePreset {
    /// All built-in Starter Workspace Presets in display order.
    pub const ALL: [Self; 3] = [Self::DesktopModeration, Self::WorkMusic, Self::VrchatCreator];

    /// Canonical portable layout filename stem stored under `./data/layouts/<name>.json`.
    #[must_use]
    pub const fn layout_name(self) -> &'static str {
        match self {
            Self::DesktopModeration => "desktop_moderation",
            Self::WorkMusic => "work_music",
            Self::VrchatCreator => "vrchat_creator",
        }
    }

    /// Localization key for the preset display label.
    #[must_use]
    pub const fn title_i18n_key(self) -> &'static str {
        match self {
            Self::DesktopModeration => "preset.desktop_moderation",
            Self::WorkMusic => "preset.work_music",
            Self::VrchatCreator => "preset.vrchat_creator",
        }
    }

    /// Parses a preset from its canonical layout name, if it matches a built-in preset.
    #[must_use]
    pub fn from_layout_name(name: &str) -> Option<Self> {
        match name {
            "desktop_moderation" => Some(Self::DesktopModeration),
            "work_music" => Some(Self::WorkMusic),
            "vrchat_creator" => Some(Self::VrchatCreator),
            _ => None,
        }
    }

    /// Builds the curated `DockState<PanelId>` for this preset.
    #[must_use]
    pub fn build_dock_state(self) -> DockState<PanelId> {
        match self {
            Self::DesktopModeration => {
                let mut dock = DockState::new(vec![PanelId::core("chat_feed")]);
                let surface = dock.main_surface_mut();
                let [_, right] = surface.split_right(
                    NodeIndex::root(),
                    0.46,
                    vec![PanelId::core("gifts_goals"), PanelId::core("mod_audit")],
                );
                let [middle, far_right] = surface.split_right(
                    right,
                    0.56,
                    vec![
                        PanelId::core("obs_control"),
                        PanelId::core("audio_tts"),
                        PanelId::core("rule_engine"),
                        PanelId::core("session_replay"),
                    ],
                );
                let _ = surface.split_below(middle, 0.50, vec![PanelId::core("viewer_crm")]);
                let _ = surface.split_below(
                    far_right,
                    0.55,
                    vec![
                        PanelId::core("addon_manager"),
                        PanelId::core("system_health"),
                    ],
                );
                dock
            }
            Self::WorkMusic => {
                let mut dock = DockState::new(vec![
                    PanelId::core("chat_feed"),
                    PanelId::core("gifts_goals"),
                ]);
                let surface = dock.main_surface_mut();
                let [_, right] = surface.split_right(
                    NodeIndex::root(),
                    0.64,
                    vec![
                        PanelId::core("viewer_crm"),
                        PanelId::core("mod_audit"),
                        PanelId::core("obs_control"),
                    ],
                );
                let _ = surface.split_below(
                    right,
                    0.56,
                    vec![
                        PanelId::core("audio_tts"),
                        PanelId::core("rule_engine"),
                        PanelId::core("session_replay"),
                        PanelId::core("addon_manager"),
                        PanelId::core("system_health"),
                    ],
                );
                dock
            }
            Self::VrchatCreator => {
                let mut dock = DockState::new(vec![PanelId::core("chat_feed")]);
                let surface = dock.main_surface_mut();
                let [_, right] = surface.split_right(
                    NodeIndex::root(),
                    0.56,
                    vec![
                        PanelId::core("gifts_goals"),
                        PanelId::core("audio_tts"),
                        PanelId::core("obs_control"),
                        PanelId::core("mod_audit"),
                    ],
                );
                let _ = surface.split_below(
                    right,
                    0.58,
                    vec![
                        PanelId::core("rule_engine"),
                        PanelId::core("viewer_crm"),
                        PanelId::core("session_replay"),
                        PanelId::core("addon_manager"),
                        PanelId::core("system_health"),
                    ],
                );
                dock
            }
        }
    }
}

/// Metadata describing a registered UI panel.
#[derive(Debug, Clone)]
pub struct RegisteredPanel {
    /// Typed panel identifier.
    pub id: PanelId,
    /// Localization key for the panel tab title.
    pub title_i18n_key: &'static str,
}

/// Dynamic registry of active panels available in the current session.
#[derive(Debug, Clone)]
pub struct PanelRegistry {
    panels: Vec<RegisteredPanel>,
}

impl PanelRegistry {
    /// Creates the M2 Core panel registry (`core.chat_feed`, `core.gifts_goals`,
    /// `core.viewer_crm`, `core.session_replay`, `core.system_health`).
    #[must_use]
    pub fn m2_default() -> Self {
        Self {
            panels: vec![
                RegisteredPanel {
                    id: PanelId::core("chat_feed"),
                    title_i18n_key: "panel.core.chat_feed",
                },
                RegisteredPanel {
                    id: PanelId::core("gifts_goals"),
                    title_i18n_key: "panel.core.gifts_goals",
                },
                RegisteredPanel {
                    id: PanelId::core("viewer_crm"),
                    title_i18n_key: "panel.core.viewer_crm",
                },
                RegisteredPanel {
                    id: PanelId::core("mod_audit"),
                    title_i18n_key: "panel.core.mod_audit",
                },
                RegisteredPanel {
                    id: PanelId::core("obs_control"),
                    title_i18n_key: "panel.core.obs_control",
                },
                RegisteredPanel {
                    id: PanelId::core("audio_tts"),
                    title_i18n_key: "panel.core.audio_tts",
                },
                RegisteredPanel {
                    id: PanelId::core("rule_engine"),
                    title_i18n_key: "panel.core.rule_engine",
                },
                RegisteredPanel {
                    id: PanelId::core("session_replay"),
                    title_i18n_key: "panel.core.session_replay",
                },
                RegisteredPanel {
                    id: PanelId::core("addon_manager"),
                    title_i18n_key: "panel.core.addon_manager",
                },
                RegisteredPanel {
                    id: PanelId::core("system_health"),
                    title_i18n_key: "panel.core.system_health",
                },
            ],
        }
    }

    /// Returns all currently registered panels.
    #[must_use]
    pub fn panels(&self) -> &[RegisteredPanel] {
        &self.panels
    }

    /// Returns the localization key for a registered panel, if present.
    #[must_use]
    pub fn title_key(&self, id: &PanelId) -> Option<&'static str> {
        self.panels
            .iter()
            .find(|p| &p.id == id)
            .map(|p| p.title_i18n_key)
    }
}

/// Portable, OS-agnostic representation of a dock tree persisted in JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortableLayout {
    /// Layout file schema version.
    pub schema_version: u32,
    /// Root node of the main dock surface.
    pub root: PortableDockNode,
}

/// Recursive portable dock node storing only splits, ratios, and `PanelId` tabs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PortableDockNode {
    /// Leaf tab group containing ordered `PanelId`s.
    Leaf {
        /// Ordered panels in this tab group (including disabled addon tombstones).
        tabs: Vec<PanelId>,
        /// Active tab index.
        active: usize,
    },
    /// Left/right horizontal split.
    Horizontal {
        /// Relative split ratio (`0.0..=1.0`).
        fraction: f32,
        /// Left child subtree.
        left: Box<PortableDockNode>,
        /// Right child subtree.
        right: Box<PortableDockNode>,
    },
    /// Top/bottom vertical split.
    Vertical {
        /// Relative split ratio (`0.0..=1.0`).
        fraction: f32,
        /// Top child subtree.
        top: Box<PortableDockNode>,
        /// Bottom child subtree.
        bottom: Box<PortableDockNode>,
    },
}

/// Builds the default M2 dock topology (`WorkspacePreset::DesktopModeration`).
#[must_use]
pub fn default_dock_state() -> DockState<PanelId> {
    WorkspacePreset::DesktopModeration.build_dock_state()
}

/// Extracts the portable topology from a live `DockState<PanelId>`.
#[must_use]
pub fn export_portable_layout(dock_state: &DockState<PanelId>) -> PortableLayout {
    let tree = dock_state.main_surface();
    let root = extract_node(tree, NodeIndex::root()).unwrap_or_else(|| PortableDockNode::Leaf {
        tabs: vec![
            PanelId::core("chat_feed"),
            PanelId::core("gifts_goals"),
            PanelId::core("viewer_crm"),
            PanelId::core("session_replay"),
            PanelId::core("system_health"),
        ],
        active: 0,
    });
    PortableLayout {
        schema_version: LAYOUT_SCHEMA_VERSION,
        root,
    }
}

fn extract_node(tree: &egui_dock::Tree<PanelId>, index: NodeIndex) -> Option<PortableDockNode> {
    if index.0 >= tree.len() {
        return None;
    }
    match &tree[index] {
        Node::Empty => None,
        Node::Leaf { tabs, active, .. } => {
            if tabs.is_empty() {
                None
            } else {
                Some(PortableDockNode::Leaf {
                    tabs: tabs.clone(),
                    active: active.0.min(tabs.len().saturating_sub(1)),
                })
            }
        }
        Node::Horizontal { fraction, .. } => {
            let left = extract_node(tree, index.left());
            let right = extract_node(tree, index.right());
            match (left, right) {
                (Some(l), Some(r)) => Some(PortableDockNode::Horizontal {
                    fraction: fraction.clamp(0.1, 0.9),
                    left: Box::new(l),
                    right: Box::new(r),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            }
        }
        Node::Vertical { fraction, .. } => {
            let top = extract_node(tree, index.left());
            let bottom = extract_node(tree, index.right());
            match (top, bottom) {
                (Some(t), Some(b)) => Some(PortableDockNode::Vertical {
                    fraction: fraction.clamp(0.1, 0.9),
                    top: Box::new(t),
                    bottom: Box::new(b),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            }
        }
    }
}

/// Rebuilds a live `DockState<PanelId>` from a [`PortableLayout`].
#[must_use]
pub fn import_portable_layout(layout: &PortableLayout) -> DockState<PanelId> {
    let Some(seed) = first_panel_in_node(&layout.root) else {
        return default_dock_state();
    };
    let mut dock_state = DockState::new(vec![seed]);
    let surface = dock_state.main_surface_mut();
    apply_node(surface, NodeIndex::root(), &layout.root);
    dock_state
}

fn first_panel_in_node(node: &PortableDockNode) -> Option<PanelId> {
    match node {
        PortableDockNode::Leaf { tabs, .. } => tabs.first().cloned(),
        PortableDockNode::Horizontal { left, right, .. } => {
            first_panel_in_node(left).or_else(|| first_panel_in_node(right))
        }
        PortableDockNode::Vertical { top, bottom, .. } => {
            first_panel_in_node(top).or_else(|| first_panel_in_node(bottom))
        }
    }
}

fn apply_node(
    tree: &mut egui_dock::Tree<PanelId>,
    target: NodeIndex,
    node: &PortableDockNode,
) {
    match node {
        PortableDockNode::Leaf { tabs, active } => {
            if target.0 < tree.len() && !tabs.is_empty() {
                tree[target] = Node::leaf_with(tabs.clone());
                if let Node::Leaf { active: act, .. } = &mut tree[target] {
                    *act = TabIndex((*active).min(tabs.len().saturating_sub(1)));
                }
            }
        }
        PortableDockNode::Horizontal {
            fraction,
            left,
            right,
        } => {
            let Some(right_seed) = first_panel_in_node(right) else {
                apply_node(tree, target, left);
                return;
            };
            let [left_idx, right_idx] =
                tree.split_right(target, fraction.clamp(0.1, 0.9), vec![right_seed]);
            apply_node(tree, left_idx, left);
            apply_node(tree, right_idx, right);
        }
        PortableDockNode::Vertical {
            fraction,
            top,
            bottom,
        } => {
            let Some(bottom_seed) = first_panel_in_node(bottom) else {
                apply_node(tree, target, top);
                return;
            };
            let [top_idx, bottom_idx] =
                tree.split_below(target, fraction.clamp(0.1, 0.9), vec![bottom_seed]);
            apply_node(tree, top_idx, top);
            apply_node(tree, bottom_idx, bottom);
        }
    }
}

/// Saves the portable dock topology atomically to JSON.
pub fn save_layout(path: &Path, dock_state: &DockState<PanelId>) -> StorageResult<()> {
    let portable = export_portable_layout(dock_state);
    let json = serde_json::to_vec_pretty(&portable).map_err(|err| StorageError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::other(err),
    })?;
    write_bytes_atomic(path, &json)
}

/// Loads a portable layout from JSON, falling back to the matching preset or
/// [`default_dock_state`] if the file does not exist or cannot be parsed.
#[must_use]
pub fn load_layout_or_default(path: &Path, fallback_preset: Option<WorkspacePreset>) -> DockState<PanelId> {
    let fallback = || {
        fallback_preset
            .map(WorkspacePreset::build_dock_state)
            .unwrap_or_else(default_dock_state)
    };
    let Ok(bytes) = std::fs::read(path) else {
        return fallback();
    };
    let Ok(portable) = serde_json::from_slice::<PortableLayout>(&bytes) else {
        return fallback();
    };
    import_portable_layout(&portable)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn layout_roundtrips_and_preserves_addon_tombstones() {
        let dir = TempDir::new().unwrap();
        let layout_path = dir.path().join("default.json");

        let mut dock = default_dock_state();
        let addon_panel = PanelId::addon("vrchat-osc", "settings");
        dock.push_to_first_leaf(addon_panel.clone());

        save_layout(&layout_path, &dock).unwrap();
        let reloaded = load_layout_or_default(&layout_path, None);

        let all_tabs: Vec<PanelId> = reloaded
            .iter_all_tabs()
            .map(|(_, tab)| tab.clone())
            .collect();
        assert!(all_tabs.contains(&PanelId::core("chat_feed")));
        assert!(all_tabs.contains(&PanelId::core("gifts_goals")));
        assert!(all_tabs.contains(&PanelId::core("viewer_crm")));
        assert!(all_tabs.contains(&PanelId::core("session_replay")));
        assert!(all_tabs.contains(&PanelId::core("system_health")));
        assert!(all_tabs.contains(&addon_panel));
    }

    #[test]
    fn workspace_presets_switch_and_persist_cleanly_to_layouts_dir() {
        let dir = TempDir::new().unwrap();
        for preset in WorkspacePreset::ALL {
            let dock = preset.build_dock_state();
            let path = dir.path().join(format!("{}.json", preset.layout_name()));
            save_layout(&path, &dock).unwrap();
            assert!(path.exists());

            let reloaded = load_layout_or_default(&path, Some(preset));
            let tabs: Vec<PanelId> = reloaded
                .iter_all_tabs()
                .map(|(_, tab)| tab.clone())
                .collect();
            assert!(tabs.contains(&PanelId::core("chat_feed")));
            assert!(tabs.contains(&PanelId::core("gifts_goals")));
            assert!(tabs.contains(&PanelId::core("viewer_crm")));
            assert!(tabs.contains(&PanelId::core("session_replay")));
            assert!(tabs.contains(&PanelId::core("system_health")));
            assert_eq!(
                WorkspacePreset::from_layout_name(preset.layout_name()),
                Some(preset)
            );
        }
    }
}
