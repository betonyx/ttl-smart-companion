//! Out-of-process Addon Supervisor state machine (SRS Section 5.5):
//! `Stopped -> Starting -> Handshaking -> Running -> Restarting -> Faulted`
//!
//! Enforces:
//! - `10s` handshake timeout
//! - Exponential backoff (`1s, 2s, 4s, 8s, 16s`)
//! - `5` crashes within `5 min` -> `Faulted` (requires manual restart)
//! - Bounded child `stdout`/`stderr` capture routed to `tracing` without blocking Core
//! - Environment-variable-only secret injection (`TTL_IPC_URL`, `TTL_IPC_TOKEN`,
//!   `TTL_ADDON_ID`, `TTL_ADDON_DATA_DIR`)

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use ttl_protocol::{
    AddonCapability, AddonManifest, AddonState, AddonStatusSnapshot, CoreToAddonMessage,
    EventEnvelope, HealthSeverity, HealthSubsystem, IPC_PROTOCOL_VERSION, RegisteredLocaleCatalog,
    SystemHealthEvent,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::AddonResult;
use crate::ipc::{
    AddonActionCall, AddonIpcGrant, BoundIpcServer, ENV_TTL_ADDON_DATA_DIR, ENV_TTL_ADDON_ID,
    ENV_TTL_IPC_TOKEN, ENV_TTL_IPC_URL, GrantRegistry, IpcLifecycleEvent, IpcTimingConfig,
};
use crate::manifest::{
    discover_addons, load_addon_locale_catalog, load_addon_settings, save_addon_settings_atomic,
};

const SUPERVISOR_CMD_CAPACITY: usize = 64;
const LIFECYCLE_CHANNEL_CAPACITY: usize = 64;
const MAX_LOG_LINE_BYTES: usize = 1024;
const MAX_LOG_LINES_PER_RUN: usize = 10_000;

/// Timing & fault-isolation policy for the Addon Supervisor (SRS Section 5.5).
#[derive(Debug, Clone)]
pub struct SupervisorTimingConfig {
    /// IPC handshake & heartbeat timing (`10s` / `5s` / `15s`).
    pub ipc: IpcTimingConfig,
    /// Exponential backoff schedule (`1s, 2s, 4s, 8s, 16s`).
    pub backoff_schedule: Vec<Duration>,
    /// Rolling window for crash fault detection (`5 min` = `300s`).
    pub fault_window: Duration,
    /// Number of crashes within `fault_window` that transitions to `Faulted` (`5`).
    pub max_crashes_in_window: usize,
}

impl Default for SupervisorTimingConfig {
    fn default() -> Self {
        Self {
            ipc: IpcTimingConfig::default(),
            backoff_schedule: vec![
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
                Duration::from_secs(16),
            ],
            fault_window: Duration::from_secs(300),
            max_crashes_in_window: 5,
        }
    }
}

/// Side-effect events emitted by the Supervisor for Core to wire into
/// `ttl-overlay-host`, `ttl-app` (`i18n`), and `SystemHealth`.
#[derive(Debug, Clone)]
pub enum SupervisorSideEffect {
    /// Addon holding `overlay:register` became enabled with static overlays to serve.
    RegisterOverlays {
        /// Addon identifier.
        addon_id: String,
        /// Path to `./data/addons/<addon-id>/overlays/`.
        overlays_dir: PathBuf,
        /// `(display_name, relative_entry_path)` tuples.
        entries: Vec<(String, String)>,
    },
    /// Addon stopped/disabled; remove its static overlays from `ttl-overlay-host`.
    UnregisterOverlays {
        /// Addon identifier.
        addon_id: String,
    },
    /// Addon holding `locale:register` registered a runtime translation catalog.
    RegisterLocale(RegisteredLocaleCatalog),
    /// Addon Supervisor health notification for `SystemHealth`.
    Health(SystemHealthEvent),
}

enum SupervisorCommand {
    Enable {
        addon_id: String,
    },
    Disable {
        addon_id: String,
    },
    Restart {
        addon_id: String,
    },
    Refresh,
    UpdateSettings {
        addon_id: String,
        settings: serde_json::Value,
    },
    DispatchRule {
        addon_id: String,
        rule_id: String,
        action: String,
        params: serde_json::Value,
    },
    SetOverlayUrls {
        addon_id: String,
        urls: Vec<String>,
    },
    SyncProfileAddons {
        desired_addons: Vec<String>,
    },
}

enum ProcessEvent {
    Exited {
        addon_id: String,
        run_id: u64,
        exit_detail: String,
    },
    HandshakeTimeout {
        addon_id: String,
        run_id: u64,
    },
    BackoffElapsed {
        addon_id: String,
        run_id: u64,
    },
}

struct ManagedAddon {
    manifest: AddonManifest,
    data_dir: PathBuf,
    enabled: bool,
    state: AddonState,
    run_id: u64,
    crash_timestamps: VecDeque<Instant>,
    backoff_index: usize,
    last_error: Option<String>,
    overlay_urls: Vec<String>,
    registered_locales: Vec<String>,
    settings: BTreeMap<String, serde_json::Value>,
    outbound_tx: Option<mpsc::Sender<CoreToAddonMessage>>,
    process_cancel: Option<CancellationToken>,
}

impl ManagedAddon {
    fn new(manifest: AddonManifest, data_dir: PathBuf) -> Self {
        let settings = load_addon_settings(&data_dir, &manifest);
        Self {
            manifest,
            data_dir,
            enabled: false,
            state: AddonState::Stopped,
            run_id: 0,
            crash_timestamps: VecDeque::new(),
            backoff_index: 0,
            last_error: None,
            overlay_urls: Vec::new(),
            registered_locales: Vec::new(),
            settings,
            outbound_tx: None,
            process_cancel: None,
        }
    }

    fn prune_crashes(&mut self, now: Instant, window: Duration) {
        while let Some(&front) = self.crash_timestamps.front() {
            if now.duration_since(front) > window {
                self.crash_timestamps.pop_front();
            } else {
                break;
            }
        }
    }

    fn settings_json_value(&self) -> serde_json::Value {
        serde_json::to_value(&self.settings).unwrap_or_else(|_| serde_json::json!({}))
    }

    fn to_snapshot(&self) -> AddonStatusSnapshot {
        AddonStatusSnapshot {
            id: self.manifest.id.clone(),
            name: self.manifest.name.clone(),
            version: self.manifest.version.clone(),
            description: self.manifest.description.clone(),
            enabled: self.enabled,
            state: self.state,
            granted_capabilities: self.manifest.capabilities.clone(),
            crash_count_in_window: u32::try_from(self.crash_timestamps.len()).unwrap_or(u32::MAX),
            last_error: self.last_error.clone(),
            overlay_urls: self.overlay_urls.clone(),
            registered_locales: self.registered_locales.clone(),
            settings_schema: self.manifest.settings_schema.clone(),
            current_settings: self.settings.clone(),
        }
    }
}

/// Cheaply cloneable control handle for the running [`AddonSupervisor`].
#[derive(Clone)]
pub struct AddonSupervisorHandle {
    cmd_tx: mpsc::Sender<SupervisorCommand>,
    snapshots: Arc<RwLock<Vec<AddonStatusSnapshot>>>,
    ipc_url: String,
    #[cfg(test)]
    ipc_token: Arc<Zeroizing<String>>,
}

impl std::fmt::Debug for AddonSupervisorHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddonSupervisorHandle")
            .field("ipc_url", &self.ipc_url)
            .finish_non_exhaustive()
    }
}

impl AddonSupervisorHandle {
    /// Returns the local loopback WebSocket IPC URL (`ws://127.0.0.1:<port>/ipc`).
    #[must_use]
    pub fn ipc_url(&self) -> &str {
        &self.ipc_url
    }

    /// Returns the ephemeral IPC token for integration test harnesses only.
    #[cfg(test)]
    #[must_use]
    pub fn ipc_token_for_test(&self) -> String {
        self.ipc_token.as_str().to_owned()
    }

    /// Returns a non-blocking snapshot of all discovered addons for UI rendering.
    #[must_use]
    pub fn snapshots(&self) -> Vec<AddonStatusSnapshot> {
        self.snapshots
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Enables and starts an addon by ID.
    pub fn enable_addon(&self, addon_id: impl Into<String>) {
        let _ = self.cmd_tx.try_send(SupervisorCommand::Enable {
            addon_id: addon_id.into(),
        });
    }

    /// Disables and stops an addon by ID.
    pub fn disable_addon(&self, addon_id: impl Into<String>) {
        let _ = self.cmd_tx.try_send(SupervisorCommand::Disable {
            addon_id: addon_id.into(),
        });
    }

    /// Manually restarts an addon (resetting any `Faulted` crash counter).
    pub fn restart_addon(&self, addon_id: impl Into<String>) {
        let _ = self.cmd_tx.try_send(SupervisorCommand::Restart {
            addon_id: addon_id.into(),
        });
    }

    /// Rescans `./data/addons/` for newly added or modified manifests.
    pub fn refresh_addons(&self) {
        let _ = self.cmd_tx.try_send(SupervisorCommand::Refresh);
    }

    /// Persists non-secret declarative settings and pushes `settings_updated` over IPC.
    pub fn update_settings(&self, addon_id: impl Into<String>, settings: serde_json::Value) {
        let _ = self.cmd_tx.try_send(SupervisorCommand::UpdateSettings {
            addon_id: addon_id.into(),
            settings,
        });
    }

    /// Pushes a Stage 6 Automation Rule `addon_dispatch` action over IPC to a running addon.
    pub fn dispatch_rule_action(
        &self,
        addon_id: impl Into<String>,
        rule_id: impl Into<String>,
        action: impl Into<String>,
        params: serde_json::Value,
    ) {
        let _ = self.cmd_tx.try_send(SupervisorCommand::DispatchRule {
            addon_id: addon_id.into(),
            rule_id: rule_id.into(),
            action: action.into(),
            params,
        });
    }

    /// Updates the registered OBS Browser Source overlay URLs displayed for an addon.
    pub fn set_overlay_urls(&self, addon_id: impl Into<String>, urls: Vec<String>) {
        let _ = self.cmd_tx.try_send(SupervisorCommand::SetOverlayUrls {
            addon_id: addon_id.into(),
            urls,
        });
    }

    /// Synchronizes profile-scoped addons when a Context-Aware Profile switches.
    pub fn sync_profile_addons(&self, desired_addons: Vec<String>) {
        let _ = self
            .cmd_tx
            .try_send(SupervisorCommand::SyncProfileAddons { desired_addons });
    }
}

/// Prepared Addon Supervisor ready to run on a Core `JoinSet` task.
pub struct BoundAddonSupervisor {
    handle: AddonSupervisorHandle,
    ipc_server: BoundIpcServer,
    addons_dir: PathBuf,
    initial_enabled: Vec<String>,
    grants: GrantRegistry,
    snapshots: Arc<RwLock<Vec<AddonStatusSnapshot>>>,
    cmd_rx: mpsc::Receiver<SupervisorCommand>,
    lifecycle_rx: mpsc::Receiver<IpcLifecycleEvent>,
    side_effect_tx: mpsc::Sender<SupervisorSideEffect>,
    timing: SupervisorTimingConfig,
    cancel: CancellationToken,
}

impl BoundAddonSupervisor {
    /// Binds the local IPC server, discovers manifests under `addons_dir`, and prepares
    /// the Supervisor task.
    #[allow(clippy::too_many_arguments)]
    pub async fn bind(
        addons_dir: PathBuf,
        session_id: Uuid,
        initial_enabled: Vec<String>,
        event_tx: broadcast::Sender<Arc<EventEnvelope>>,
        action_tx: mpsc::Sender<AddonActionCall>,
        side_effect_tx: mpsc::Sender<SupervisorSideEffect>,
        timing: SupervisorTimingConfig,
        cancel: CancellationToken,
    ) -> AddonResult<Self> {
        let grants: GrantRegistry = Arc::new(RwLock::new(HashMap::new()));
        let (cmd_tx, cmd_rx) = mpsc::channel(SUPERVISOR_CMD_CAPACITY);
        let (lifecycle_tx, lifecycle_rx) = mpsc::channel(LIFECYCLE_CHANNEL_CAPACITY);

        let ipc_server = BoundIpcServer::bind(
            session_id,
            Arc::clone(&grants),
            event_tx,
            action_tx,
            lifecycle_tx,
            timing.ipc,
            cancel.child_token(),
        )
        .await?;

        let snapshots = Arc::new(RwLock::new(Vec::new()));
        let handle = AddonSupervisorHandle {
            cmd_tx,
            snapshots: Arc::clone(&snapshots),
            ipc_url: ipc_server.url().to_owned(),
            #[cfg(test)]
            ipc_token: ipc_server.token(),
        };

        Ok(Self {
            handle,
            ipc_server,
            addons_dir,
            initial_enabled,
            grants,
            snapshots,
            cmd_rx,
            lifecycle_rx,
            side_effect_tx,
            timing,
            cancel,
        })
    }

    /// Returns a cloneable control handle.
    #[must_use]
    pub fn handle(&self) -> AddonSupervisorHandle {
        self.handle.clone()
    }

    /// Runs the IPC server and process supervisor loop until `cancel` is triggered.
    pub async fn run(mut self) {
        let ipc_url = self.ipc_server.url().to_owned();
        let ipc_token = self.ipc_server.token();
        let mut child_tasks: JoinSet<()> = JoinSet::new();

        // Run local WS IPC accept loop inside our supervised JoinSet.
        let ipc_server = self.ipc_server;
        child_tasks.spawn(async move {
            ipc_server.serve().await;
        });

        let (proc_tx, mut proc_rx) = mpsc::channel::<ProcessEvent>(128);
        let mut addons: BTreeMap<String, ManagedAddon> = BTreeMap::new();

        // Initial discovery
        for disc in discover_addons(&self.addons_dir) {
            addons.insert(
                disc.manifest.id.clone(),
                ManagedAddon::new(disc.manifest, disc.data_dir),
            );
        }

        // Enable persisted enabled addons
        let initial_ids = std::mem::take(&mut self.initial_enabled);
        for id in initial_ids {
            if let Some(addon) = addons.get_mut(&id) {
                enable_and_start_addon(
                    addon,
                    &self.grants,
                    &ipc_url,
                    &ipc_token,
                    &proc_tx,
                    &self.side_effect_tx,
                    &self.timing,
                    &self.cancel,
                    &mut child_tasks,
                );
            }
        }
        sync_snapshots(&addons, &self.snapshots);

        loop {
            tokio::select! {
                () = self.cancel.cancelled() => break,
                Some(cmd) = self.cmd_rx.recv() => {
                    match cmd {
                        SupervisorCommand::Enable { addon_id } => {
                            if let Some(addon) = addons.get_mut(&addon_id) {
                                addon.crash_timestamps.clear();
                                addon.backoff_index = 0;
                                enable_and_start_addon(
                                    addon,
                                    &self.grants,
                                    &ipc_url,
                                    &ipc_token,
                                    &proc_tx,
                                    &self.side_effect_tx,
                                    &self.timing,
                                    &self.cancel,
                                    &mut child_tasks,
                                );
                                sync_snapshots(&addons, &self.snapshots);
                            }
                        }
                        SupervisorCommand::Disable { addon_id } => {
                            if let Some(addon) = addons.get_mut(&addon_id) {
                                stop_addon(addon, &self.grants, &self.side_effect_tx);
                                sync_snapshots(&addons, &self.snapshots);
                            }
                        }
                        SupervisorCommand::Restart { addon_id } => {
                            if let Some(addon) = addons.get_mut(&addon_id) {
                                stop_addon(addon, &self.grants, &self.side_effect_tx);
                                addon.crash_timestamps.clear();
                                addon.backoff_index = 0;
                                addon.last_error = None;
                                enable_and_start_addon(
                                    addon,
                                    &self.grants,
                                    &ipc_url,
                                    &ipc_token,
                                    &proc_tx,
                                    &self.side_effect_tx,
                                    &self.timing,
                                    &self.cancel,
                                    &mut child_tasks,
                                );
                                sync_snapshots(&addons, &self.snapshots);
                            }
                        }
                        SupervisorCommand::Refresh => {
                            let discovered = discover_addons(&self.addons_dir);
                            for disc in discovered {
                                let id = disc.manifest.id.clone();
                                if let Some(existing) = addons.get_mut(&id) {
                                    existing.manifest = disc.manifest;
                                    existing.data_dir = disc.data_dir;
                                } else {
                                    addons.insert(id, ManagedAddon::new(disc.manifest, disc.data_dir));
                                }
                            }
                            sync_snapshots(&addons, &self.snapshots);
                        }
                        SupervisorCommand::UpdateSettings { addon_id, settings } => {
                            if let Some(addon) = addons.get_mut(&addon_id)
                                && let Some(obj) = settings.as_object()
                            {
                                for (k, v) in obj {
                                    addon.settings.insert(k.clone(), v.clone());
                                }
                                if let Err(err) = save_addon_settings_atomic(
                                    &addon.data_dir,
                                    &addon.manifest,
                                    &addon.settings,
                                ) {
                                    warn!(addon_id = %addon_id, error = %err, "Failed persisting addon settings.json");
                                }
                                let sanitized_json = addon.settings_json_value();
                                // Update initial_settings in grant registry for reconnects.
                                if let Ok(mut g) = self.grants.write()
                                    && let Some(entry) = g.get_mut(&addon_id)
                                {
                                    entry.initial_settings = sanitized_json.clone();
                                }
                                if let Some(tx) = &addon.outbound_tx {
                                    let _ = tx.try_send(CoreToAddonMessage::SettingsUpdated {
                                        v: IPC_PROTOCOL_VERSION,
                                        settings: sanitized_json,
                                    });
                                }
                                sync_snapshots(&addons, &self.snapshots);
                            }
                        }
                        SupervisorCommand::DispatchRule { addon_id, rule_id, action, params } => {
                            if let Some(addon) = addons.get(&addon_id)
                                && addon.state == AddonState::Running
                                && let Some(tx) = &addon.outbound_tx
                            {
                                let _ = tx.try_send(CoreToAddonMessage::RuleDispatch {
                                    v: IPC_PROTOCOL_VERSION,
                                    rule_id,
                                    action,
                                    params,
                                });
                            } else {
                                warn!(addon_id = %addon_id, action = %action, "Cannot dispatch rule action: addon not running");
                            }
                        }
                        SupervisorCommand::SetOverlayUrls { addon_id, urls } => {
                            if let Some(addon) = addons.get_mut(&addon_id) {
                                addon.overlay_urls = urls;
                                sync_snapshots(&addons, &self.snapshots);
                            }
                        }
                        SupervisorCommand::SyncProfileAddons { desired_addons } => {
                            // Start any discovered addons requested by the newly active profile.
                            for id in desired_addons {
                                if let Some(addon) = addons.get_mut(&id)
                                    && !addon.enabled
                                {
                                    addon.crash_timestamps.clear();
                                    addon.backoff_index = 0;
                                    enable_and_start_addon(
                                        addon,
                                        &self.grants,
                                        &ipc_url,
                                        &ipc_token,
                                        &proc_tx,
                                        &self.side_effect_tx,
                                        &self.timing,
                                        &self.cancel,
                                        &mut child_tasks,
                                    );
                                }
                            }
                            sync_snapshots(&addons, &self.snapshots);
                        }
                    }
                }
                Some(ipc_ev) = self.lifecycle_rx.recv() => {
                    match ipc_ev {
                        IpcLifecycleEvent::Authenticated { addon_id, outbound_tx } => {
                            if let Some(addon) = addons.get_mut(&addon_id)
                                && addon.enabled
                            {
                                info!(addon_id = %addon_id, "Addon authenticated -> Running");
                                addon.state = AddonState::Running;
                                addon.outbound_tx = Some(outbound_tx);
                                addon.backoff_index = 0;
                                addon.last_error = None;
                                sync_snapshots(&addons, &self.snapshots);
                            }
                        }
                        IpcLifecycleEvent::Disconnected { addon_id, reason } => {
                            if let Some(addon) = addons.get_mut(&addon_id) {
                                addon.outbound_tx = None;
                                if addon.enabled && addon.state == AddonState::Running {
                                    handle_addon_failure(
                                        addon,
                                        reason,
                                        &proc_tx,
                                        &self.side_effect_tx,
                                        &self.timing,
                                        &self.cancel,
                                        &mut child_tasks,
                                    );
                                    sync_snapshots(&addons, &self.snapshots);
                                }
                            }
                        }
                    }
                }
                Some(proc_ev) = proc_rx.recv() => {
                    match proc_ev {
                        ProcessEvent::Exited { addon_id, run_id, exit_detail } => {
                            if let Some(addon) = addons.get_mut(&addon_id)
                                && addon.enabled
                                && addon.run_id == run_id
                                && !matches!(addon.state, AddonState::Stopped | AddonState::Faulted | AddonState::Restarting)
                            {
                                handle_addon_failure(
                                    addon,
                                    exit_detail,
                                    &proc_tx,
                                    &self.side_effect_tx,
                                    &self.timing,
                                    &self.cancel,
                                    &mut child_tasks,
                                );
                                sync_snapshots(&addons, &self.snapshots);
                            }
                        }
                        ProcessEvent::HandshakeTimeout { addon_id, run_id } => {
                            if let Some(addon) = addons.get_mut(&addon_id)
                                && addon.enabled
                                && addon.run_id == run_id
                                && addon.state == AddonState::Handshaking
                            {
                                handle_addon_failure(
                                    addon,
                                    "Handshake timeout (10s)".to_owned(),
                                    &proc_tx,
                                    &self.side_effect_tx,
                                    &self.timing,
                                    &self.cancel,
                                    &mut child_tasks,
                                );
                                sync_snapshots(&addons, &self.snapshots);
                            }
                        }
                        ProcessEvent::BackoffElapsed { addon_id, run_id } => {
                            if let Some(addon) = addons.get_mut(&addon_id)
                                && addon.enabled
                                && addon.run_id == run_id
                                && addon.state == AddonState::Restarting
                            {
                                spawn_addon_process(
                                    addon,
                                    &ipc_url,
                                    &ipc_token,
                                    &proc_tx,
                                    &self.side_effect_tx,
                                    &self.timing,
                                    &self.cancel,
                                    &mut child_tasks,
                                );
                                sync_snapshots(&addons, &self.snapshots);
                            }
                        }
                    }
                }
                _ = child_tasks.join_next(), if !child_tasks.is_empty() => {}
            }
        }

        // Stop all running child processes cleanly on shutdown.
        for addon in addons.values_mut() {
            if let Some(tok) = addon.process_cancel.take() {
                tok.cancel();
            }
            addon.state = AddonState::Stopped;
        }
        sync_snapshots(&addons, &self.snapshots);
        while child_tasks.join_next().await.is_some() {}
    }
}

#[allow(clippy::too_many_arguments)]
fn enable_and_start_addon(
    addon: &mut ManagedAddon,
    grants: &GrantRegistry,
    ipc_url: &str,
    ipc_token: &Arc<Zeroizing<String>>,
    proc_tx: &mpsc::Sender<ProcessEvent>,
    side_effect_tx: &mpsc::Sender<SupervisorSideEffect>,
    timing: &SupervisorTimingConfig,
    root_cancel: &CancellationToken,
    child_tasks: &mut JoinSet<()>,
) {
    addon.enabled = true;
    addon.last_error = None;

    // Register IPC capability grants.
    if let Ok(mut g) = grants.write() {
        g.insert(
            addon.manifest.id.clone(),
            AddonIpcGrant {
                granted_capabilities: addon.manifest.capabilities.clone(),
                default_subscriptions: addon.manifest.default_subscriptions.clone(),
                initial_settings: addon.settings_json_value(),
            },
        );
    }

    // Register declared static overlays if addon holds `overlay:register`.
    if !addon.manifest.overlays.is_empty()
        && addon
            .manifest
            .capabilities
            .contains(&AddonCapability::OverlayRegister)
    {
        let entries = addon
            .manifest
            .overlays
            .iter()
            .map(|o| {
                let label = if o.label.is_empty() {
                    o.id.clone()
                } else {
                    o.label.clone()
                };
                (label, o.path.clone())
            })
            .collect();
        let _ = side_effect_tx.try_send(SupervisorSideEffect::RegisterOverlays {
            addon_id: addon.manifest.id.clone(),
            overlays_dir: addon.data_dir.join("overlays"),
            entries,
        });
    }

    // Load and hot-register declared locale catalogs if addon holds `locale:register`.
    addon.registered_locales.clear();
    if !addon.manifest.locales.is_empty()
        && addon
            .manifest
            .capabilities
            .contains(&AddonCapability::LocaleRegister)
    {
        for spec in &addon.manifest.locales {
            match load_addon_locale_catalog(&addon.data_dir, &spec.path) {
                Ok(entries) => {
                    addon.registered_locales.push(spec.locale.clone());
                    let _ = side_effect_tx.try_send(SupervisorSideEffect::RegisterLocale(
                        RegisteredLocaleCatalog {
                            addon_id: addon.manifest.id.clone(),
                            locale: spec.locale.clone(),
                            entries,
                        },
                    ));
                }
                Err(err) => {
                    warn!(
                        addon_id = %addon.manifest.id,
                        locale = %spec.locale,
                        error = %err,
                        "Failed loading addon locale catalog"
                    );
                }
            }
        }
    }

    // If the addon has no OS entry command (e.g. declarative locale/overlay-only pack),
    // it is immediately Running once its assets/locales are registered.
    let cmd_vec = addon.manifest.entry_command.for_current_os();
    if cmd_vec.is_empty() {
        addon.state = AddonState::Running;
        return;
    }

    spawn_addon_process(
        addon,
        ipc_url,
        ipc_token,
        proc_tx,
        side_effect_tx,
        timing,
        root_cancel,
        child_tasks,
    );
}

#[allow(clippy::too_many_arguments)]
fn spawn_addon_process(
    addon: &mut ManagedAddon,
    ipc_url: &str,
    ipc_token: &Arc<Zeroizing<String>>,
    proc_tx: &mpsc::Sender<ProcessEvent>,
    side_effect_tx: &mpsc::Sender<SupervisorSideEffect>,
    timing: &SupervisorTimingConfig,
    root_cancel: &CancellationToken,
    child_tasks: &mut JoinSet<()>,
) {
    if let Some(prev) = addon.process_cancel.take() {
        prev.cancel();
    }

    addon.run_id = addon.run_id.wrapping_add(1);
    let run_id = addon.run_id;
    addon.state = AddonState::Starting;

    let cmd_vec = addon.manifest.entry_command.for_current_os();
    let Some((program, args)) = cmd_vec.split_first() else {
        addon.state = AddonState::Running;
        return;
    };

    // Resolve relative executable path against addon.data_dir if it exists there.
    let program_path = {
        let candidate = addon.data_dir.join(program);
        if candidate.is_file() {
            candidate
        } else {
            PathBuf::from(program)
        }
    };

    let mut command = Command::new(&program_path);
    command
        .args(args)
        .current_dir(&addon.data_dir)
        // Security invariant (SRS 5.5): inject IPC secrets EXCLUSIVELY via env vars, never CLI args.
        .env(ENV_TTL_IPC_URL, ipc_url)
        .env(ENV_TTL_IPC_TOKEN, ipc_token.as_str())
        .env(ENV_TTL_ADDON_ID, &addon.manifest.id)
        .env(ENV_TTL_ADDON_DATA_DIR, &addon.data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    match command.spawn() {
        Ok(mut child) => {
            addon.state = AddonState::Handshaking;
            let proc_cancel = root_cancel.child_token();
            addon.process_cancel = Some(proc_cancel.clone());
            let addon_id = addon.manifest.id.clone();

            // Capture bounded stdout into tracing without blocking Core.
            if let Some(stdout) = child.stdout.take() {
                let id_clone = addon_id.clone();
                let log_cancel = proc_cancel.child_token();
                child_tasks.spawn(async move {
                    pump_child_logs(id_clone, "stdout", stdout, log_cancel).await;
                });
            }
            // Capture bounded stderr into tracing without blocking Core.
            if let Some(stderr) = child.stderr.take() {
                let id_clone = addon_id.clone();
                let log_cancel = proc_cancel.child_token();
                child_tasks.spawn(async move {
                    pump_child_logs(id_clone, "stderr", stderr, log_cancel).await;
                });
            }

            // Handshake timeout watchdog (10s default).
            let hs_timeout = timing.ipc.handshake_timeout;
            let hs_tx = proc_tx.clone();
            let hs_id = addon_id.clone();
            let hs_cancel = proc_cancel.child_token();
            child_tasks.spawn(async move {
                tokio::select! {
                    () = hs_cancel.cancelled() => {}
                    () = tokio::time::sleep(hs_timeout) => {
                        let _ = hs_tx.send(ProcessEvent::HandshakeTimeout {
                            addon_id: hs_id,
                            run_id,
                        }).await;
                    }
                }
            });

            // Wait for child exit or cancellation.
            let exit_tx = proc_tx.clone();
            let exit_id = addon_id;
            child_tasks.spawn(async move {
                tokio::select! {
                    () = proc_cancel.cancelled() => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                    }
                    status = child.wait() => {
                        let detail = match status {
                            Ok(s) => format!("Process exited with {s}"),
                            Err(err) => format!("Process wait error: {err}"),
                        };
                        let _ = exit_tx.send(ProcessEvent::Exited {
                            addon_id: exit_id,
                            run_id,
                            exit_detail: detail,
                        }).await;
                    }
                }
            });
        }
        Err(err) => {
            // SRS 5.5: Starting -> Faulted on BinaryMissing / SpawnDenied.
            let msg = format!("Failed spawning '{}': {err}", program_path.display());
            warn!(addon_id = %addon.manifest.id, error = %err, "Addon spawn failed -> Faulted");
            addon.state = AddonState::Faulted;
            addon.last_error = Some(msg.clone());
            let _ = side_effect_tx.try_send(SupervisorSideEffect::Health(SystemHealthEvent {
                subsystem: HealthSubsystem::AddonSupervisor,
                severity: HealthSeverity::Degraded,
                code: "ADDON_SPAWN_FAILED".to_owned(),
                message: format!("Addon '{}' faulted: {msg}", addon.manifest.id),
            }));
        }
    }
}

fn handle_addon_failure(
    addon: &mut ManagedAddon,
    reason: String,
    proc_tx: &mpsc::Sender<ProcessEvent>,
    side_effect_tx: &mpsc::Sender<SupervisorSideEffect>,
    timing: &SupervisorTimingConfig,
    root_cancel: &CancellationToken,
    child_tasks: &mut JoinSet<()>,
) {
    if let Some(prev) = addon.process_cancel.take() {
        prev.cancel();
    }
    addon.outbound_tx = None;
    addon.last_error = Some(reason.clone());

    let now = Instant::now();
    addon.prune_crashes(now, timing.fault_window);
    addon.crash_timestamps.push_back(now);

    if addon.crash_timestamps.len() >= timing.max_crashes_in_window {
        addon.state = AddonState::Faulted;
        warn!(
            addon_id = %addon.manifest.id,
            crashes = addon.crash_timestamps.len(),
            reason = %reason,
            "Addon exceeded crash threshold -> Faulted (manual restart required)"
        );
        let _ = side_effect_tx.try_send(SupervisorSideEffect::Health(SystemHealthEvent {
            subsystem: HealthSubsystem::AddonSupervisor,
            severity: HealthSeverity::Degraded,
            code: "ADDON_FAULTED".to_owned(),
            message: format!(
                "Addon '{}' entered Faulted state after {} crashes: {reason}",
                addon.manifest.id,
                addon.crash_timestamps.len()
            ),
        }));
        return;
    }

    addon.state = AddonState::Restarting;
    let backoff = timing
        .backoff_schedule
        .get(addon.backoff_index)
        .copied()
        .or_else(|| timing.backoff_schedule.last().copied())
        .unwrap_or(Duration::from_secs(1));
    addon.backoff_index = addon
        .backoff_index
        .saturating_add(1)
        .min(timing.backoff_schedule.len().saturating_sub(1));

    let run_id = addon.run_id;
    let addon_id = addon.manifest.id.clone();
    let tx = proc_tx.clone();
    let cancel = root_cancel.child_token();
    child_tasks.spawn(async move {
        tokio::select! {
            () = cancel.cancelled() => {}
            () = tokio::time::sleep(backoff) => {
                let _ = tx.send(ProcessEvent::BackoffElapsed { addon_id, run_id }).await;
            }
        }
    });
}

fn stop_addon(
    addon: &mut ManagedAddon,
    grants: &GrantRegistry,
    side_effect_tx: &mpsc::Sender<SupervisorSideEffect>,
) {
    addon.enabled = false;
    addon.state = AddonState::Stopped;
    addon.outbound_tx = None;
    addon.overlay_urls.clear();
    if let Some(tok) = addon.process_cancel.take() {
        tok.cancel();
    }
    if let Ok(mut g) = grants.write() {
        g.remove(&addon.manifest.id);
    }
    if !addon.manifest.overlays.is_empty() {
        let _ = side_effect_tx.try_send(SupervisorSideEffect::UnregisterOverlays {
            addon_id: addon.manifest.id.clone(),
        });
    }
}

async fn pump_child_logs<R: tokio::io::AsyncRead + Unpin>(
    addon_id: String,
    stream_name: &'static str,
    reader: R,
    cancel: CancellationToken,
) {
    let mut lines = BufReader::new(reader).lines();
    let mut count = 0usize;
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            line_res = lines.next_line() => {
                match line_res {
                    Ok(Some(mut line)) => {
                        count += 1;
                        if count > MAX_LOG_LINES_PER_RUN {
                            continue;
                        }
                        if line.len() > MAX_LOG_LINE_BYTES {
                            let mut boundary = MAX_LOG_LINE_BYTES;
                            while boundary > 0 && !line.is_char_boundary(boundary) {
                                boundary -= 1;
                            }
                            line.truncate(boundary);
                            line.push_str("...");
                        }
                        if stream_name == "stderr" {
                            warn!(addon_id = %addon_id, stream = stream_name, "{line}");
                        } else {
                            info!(addon_id = %addon_id, stream = stream_name, "{line}");
                        }
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }
}

fn sync_snapshots(
    addons: &BTreeMap<String, ManagedAddon>,
    snapshots: &Arc<RwLock<Vec<AddonStatusSnapshot>>>,
) {
    let list: Vec<AddonStatusSnapshot> = addons.values().map(ManagedAddon::to_snapshot).collect();
    if let Ok(mut guard) = snapshots.write() {
        *guard = list;
    }
}
