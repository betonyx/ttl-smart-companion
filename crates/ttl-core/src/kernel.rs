//! Headless microkernel orchestrator with cooperative shutdown via
//! `CancellationToken` + `JoinSet`, Stages 1–5 event pipeline, and gated
//! authenticated outbound actions (`R.01`, `R.02`, `R.08`).

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use ttl_addons::{
    AddonActionCall, AddonSupervisorHandle, BoundAddonSupervisor, SupervisorSideEffect,
    SupervisorTimingConfig,
};
use ttl_audio::{AudioTtsEngine, AudioTtsHandle};
use ttl_automod::AutoModEngine;
use ttl_obs::{ObsClient, ObsClientConfig, ObsClientEvent};
use ttl_overlay_host::{BoundOverlayHost, OverlayHostConfig, OverlayHostHandle};
use ttl_protocol::{
    AddonStatusSnapshot, AudioTtsSnapshot, AuthBackend, AuthSessionMode, AutoModConfig,
    AutoModMode, AutomationRule, CircuitBreakerState, ConnectionState, CoreCommand, CoreEvent,
    CrmAutoTagConfig, CustomCommandConfig, DEFAULT_OVERLAY_PORT, EventEnvelope, EventSource,
    HealthSeverity, HealthSubsystem, ModerationActionEvent, ModerationActionKind,
    ModerationActorType, ModerationAuditEntry, ModerationStatus, ObsCommand, ObsConnectionState,
    ObsStateSnapshot, OutboundAction, OverlayHealthResponse, OverlaySessionSource,
    ProfileStateSnapshot, RegisteredLocaleCatalog, RuleAction, RuleExecutionRecord, RulesFile,
    StorageMode, SystemHealthEvent, TagSource, TikTokSignerMode, ViewerId, ViewerProfile,
    ViewerQuery, ViewerSummary,
};
use ttl_storage::{
    AppConfig, DataPaths, ObsPassword, OsBindings, OsKeyringStore, SignerApiKey,
    StorageDiagnostics, StorageHandle, StorageOpenOptions, TikTokCredentials, default_app_aliases,
    default_audio_aliases, load_or_default_toml, write_toml_atomic,
};
use ttl_tiktok::{
    ActionDispatcher, AuthSessionCookies, BridgeOutboundRequest, CustomSignerProvider,
    DirectLocalProvider, EulerStreamProvider, HybridActionTransport, IngestConfig, IngestSession,
    PythonBridgeConfig, SignatureProvider,
};
use zeroize::Zeroizing;

use crate::addon_bridge::{
    AddonActionRouterContext, handle_addon_action_call, upsert_registered_locale,
};
use crate::bus::EventBus;
use crate::error::{CoreError, CoreResult};
use crate::pipeline::{
    ModerationRecordInput, PipelineModContext, enrich_event_with_crm, execute_outbound_or_block,
    record_and_emit_moderation, run_automod_pipeline,
};
use crate::profiles::{ProfileEngine, SafeProcessScanner};
use crate::recorder::SessionRecorder;
use crate::replayer::SessionReplayer;
use crate::rules::{DispatchedRuleAction, RuleEngine, schedule_obs_source_auto_revert};
use crate::synthetic::SyntheticEmitter;

/// Bounded inbound command channel capacity (SRS 4.2).
pub const COMMAND_CHANNEL_CAPACITY: usize = 256;
const INGEST_EVENT_CHANNEL_CAPACITY: usize = 512;
const AUTH_CHANNEL_CAPACITY: usize = 8;
const OBS_CMD_CHANNEL_CAPACITY: usize = 64;
const OBS_EVENT_CHANNEL_CAPACITY: usize = 64;

/// Live snapshot of microkernel ingestion, recording, replay, auth, and AutoMod
/// status for non-blocking UI polling.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CoreStatusSnapshot {
    /// Active TikTok Live connection lifecycle state.
    pub connection_state: ConnectionState,
    /// Room handle of the active or most recent TikTok Live session.
    pub active_room_handle: Option<String>,
    /// Platform room ID of the connected session when available.
    pub active_room_id: Option<String>,
    /// Currently configured TikTok signature/connection provider mode.
    pub signer_mode: TikTokSignerMode,
    /// Currently configured HTTP signer endpoint URL.
    pub signer_url: String,
    /// Whether an external signer API key is currently loaded in memory (raw key never exposed).
    pub has_signer_api_key: bool,
    /// Active `.jsonl` recording path if recording is currently running.
    pub recording_path: Option<PathBuf>,
    /// Number of events written to the active recording.
    pub recorded_events: u64,
    /// Active `.jsonl` replay file path if replay is currently running.
    pub replaying_path: Option<PathBuf>,
    /// Active TikTok session capability mode (`ReadOnly` default vs `Authenticated`).
    pub auth_mode: AuthSessionMode,
    /// Active local AutoMod enforcement mode (`DryRun` vs `Enforce`).
    pub automod_mode: AutoModMode,
    /// Current state of the outbound Circuit Breaker (`Closed` / `Open` / `HalfOpen`).
    pub circuit_breaker_state: CircuitBreakerState,
}

/// Private channel message for activating authenticated mode without exposing
/// sensitive cookies in [`CoreCommand`] serialization or logs.
enum AuthActivationRequest {
    WithCredentials {
        backend: AuthBackend,
        creds: TikTokCredentials,
    },
    WithCustomDispatcher {
        backend: AuthBackend,
        dispatcher: Arc<ActionDispatcher>,
    },
    ConnectObs {
        host: String,
        port: u16,
        password: Option<ObsPassword>,
    },
    SetSignerApiKey(Option<SignerApiKey>),
}

/// Cheaply cloneable handle used by `ttl-app` or CLI tools to interact with `ttl-core`.
#[derive(Clone)]
pub struct CoreHandle {
    bus: EventBus,
    command_tx: mpsc::Sender<CoreCommand>,
    auth_tx: mpsc::Sender<AuthActivationRequest>,
    storage: StorageHandle,
    diagnostics: StorageDiagnostics,
    startup_alerts: Arc<Vec<SystemHealthEvent>>,
    status: Arc<RwLock<CoreStatusSnapshot>>,
    crm_cache: Arc<RwLock<Vec<ViewerSummary>>>,
    obs_snapshot: Arc<RwLock<ObsStateSnapshot>>,
    audio: AudioTtsHandle,
    rules_cache: Arc<RwLock<Vec<AutomationRule>>>,
    rule_executions_cache: Arc<RwLock<Vec<RuleExecutionRecord>>>,
    profile_snapshot: Arc<RwLock<ProfileStateSnapshot>>,
    overlay_host: Arc<RwLock<Option<OverlayHostHandle>>>,
    addons_handle: Arc<RwLock<Option<AddonSupervisorHandle>>>,
    registered_locales: Arc<RwLock<Vec<RegisteredLocaleCatalog>>>,
    cancel: CancellationToken,
}

impl std::fmt::Debug for CoreHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreHandle")
            .field("diagnostics", &self.diagnostics)
            .finish_non_exhaustive()
    }
}

impl CoreHandle {
    /// Subscribes to the zero-copy broadcast Event Bus.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<EventEnvelope>> {
        self.bus.subscribe()
    }

    /// Sends a [`CoreCommand`] asynchronously to the microkernel router.
    pub async fn send_command(&self, command: CoreCommand) -> CoreResult<()> {
        self.command_tx
            .send(command)
            .await
            .map_err(|_| CoreError::CommandChannelClosed)
    }

    /// Non-blocking command submission for the `egui` UI thread.
    pub fn try_send_command(&self, command: CoreCommand) -> CoreResult<()> {
        self.command_tx
            .try_send(command)
            .map_err(|_| CoreError::CommandChannelClosed)
    }

    /// Explicitly activates Authenticated Mode using `ZeroizeOnDrop` credentials
    /// loaded from the OS Keyring or Encrypted Vault (`R.01`, `R.02`).
    pub fn try_activate_authenticated_session(
        &self,
        backend: AuthBackend,
        creds: TikTokCredentials,
    ) -> CoreResult<()> {
        self.auth_tx
            .try_send(AuthActivationRequest::WithCredentials { backend, creds })
            .map_err(|_| CoreError::CommandChannelClosed)
    }

    /// Activates Authenticated Mode with an explicit [`ActionDispatcher`]
    /// (useful for deterministic offline integration tests with `MockActionTransport`).
    pub async fn activate_authenticated_with_dispatcher(
        &self,
        backend: AuthBackend,
        dispatcher: Arc<ActionDispatcher>,
    ) -> CoreResult<()> {
        self.auth_tx
            .send(AuthActivationRequest::WithCustomDispatcher {
                backend,
                dispatcher,
            })
            .await
            .map_err(|_| CoreError::CommandChannelClosed)
    }

    /// Connects to OBS Studio WebSocket v5 using a zeroized password loaded from
    /// keyring/vault (never passed through serialized `CoreCommand` logs).
    pub fn try_connect_obs_with_password(
        &self,
        host: String,
        port: u16,
        password: Option<ObsPassword>,
    ) -> CoreResult<()> {
        self.auth_tx
            .try_send(AuthActivationRequest::ConnectObs {
                host,
                port,
                password,
            })
            .map_err(|_| CoreError::CommandChannelClosed)
    }

    /// Updates or clears the in-memory external TikTok signer API key over the private
    /// non-logged credential channel (`R.02`, never serialized into `CoreCommand` or `.jsonl`).
    pub fn try_set_signer_api_key(&self, api_key: Option<SignerApiKey>) -> CoreResult<()> {
        self.auth_tx
            .try_send(AuthActivationRequest::SetSignerApiKey(api_key))
            .map_err(|_| CoreError::CommandChannelClosed)
    }

    /// Returns the latest non-blocking OBS Studio state & 1 Hz telemetry snapshot.
    #[must_use]
    pub fn obs_snapshot(&self) -> ObsStateSnapshot {
        self.obs_snapshot
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Returns the latest non-blocking Audio routing & offline Piper TTS snapshot.
    #[must_use]
    pub fn audio_snapshot(&self) -> AudioTtsSnapshot {
        self.audio.snapshot()
    }

    /// Returns the currently loaded Stage 6 automation rules without blocking.
    #[must_use]
    pub fn rules_snapshot(&self) -> Vec<AutomationRule> {
        self.rules_cache
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Returns recent Stage 6 rule execution records (newest first) without blocking.
    #[must_use]
    pub fn rule_executions_snapshot(&self) -> Vec<RuleExecutionRecord> {
        self.rule_executions_cache
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Returns the latest non-blocking Context-Aware Profile Engine snapshot.
    #[must_use]
    pub fn profile_snapshot(&self) -> ProfileStateSnapshot {
        self.profile_snapshot
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Returns the latest External Overlay Host `/health` snapshot without blocking.
    #[must_use]
    pub fn overlay_health(&self) -> OverlayHealthResponse {
        if let Ok(guard) = self.overlay_host.read()
            && let Some(host) = guard.as_ref()
        {
            return host.health_snapshot();
        }
        OverlayHealthResponse {
            status: "starting".to_owned(),
            port: DEFAULT_OVERLAY_PORT,
            session_source: OverlaySessionSource::Idle,
            core_overlay_url: format!(
                "http://127.0.0.1:{DEFAULT_OVERLAY_PORT}/overlays/core/index.html"
            ),
            overlays: Vec::new(),
        }
    }

    /// Returns a non-blocking snapshot of all discovered out-of-process addons.
    #[must_use]
    pub fn addon_snapshots(&self) -> Vec<AddonStatusSnapshot> {
        if let Ok(guard) = self.addons_handle.read()
            && let Some(sup) = guard.as_ref()
        {
            return sup.snapshots();
        }
        Vec::new()
    }

    /// Returns all runtime translation catalogs registered by `locale:register` addons.
    #[must_use]
    pub fn registered_locales(&self) -> Vec<RegisteredLocaleCatalog> {
        self.registered_locales
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Returns the resolved portable `./data/` paths.
    #[must_use]
    pub fn paths(&self) -> &DataPaths {
        self.storage.paths()
    }

    /// Returns the startup SQLite diagnostics snapshot.
    #[must_use]
    pub fn diagnostics(&self) -> &StorageDiagnostics {
        &self.diagnostics
    }

    /// Returns the startup health alerts emitted during boot.
    #[must_use]
    pub fn startup_alerts(&self) -> &[SystemHealthEvent] {
        &self.startup_alerts
    }

    /// Returns the current ingestion/recording/replay/auth status snapshot without blocking.
    #[must_use]
    pub fn status_snapshot(&self) -> CoreStatusSnapshot {
        self.status
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Returns the latest cached Viewer CRM query results without blocking.
    #[must_use]
    pub fn crm_cached_viewers(&self) -> Vec<ViewerSummary> {
        self.crm_cache
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Queries the Viewer CRM asynchronously via the SQLite actor.
    pub async fn query_viewers(&self, query: ViewerQuery) -> CoreResult<Vec<ViewerSummary>> {
        Ok(self.storage.query_viewers(query).await?)
    }

    /// Fetches a full Viewer CRM profile asynchronously via the SQLite actor.
    pub async fn get_viewer_profile(&self, user_id: ViewerId) -> CoreResult<Option<ViewerProfile>> {
        Ok(self.storage.get_viewer_profile(user_id).await?)
    }

    /// Queries recent moderation audit log entries asynchronously via the SQLite actor.
    pub async fn query_moderation_audit(&self, limit: u32) -> CoreResult<Vec<ModerationAuditEntry>> {
        Ok(self.storage.query_moderation_audit(limit).await?)
    }

    /// Lists all locally whitelisted moderators asynchronously via the SQLite actor.
    pub async fn list_whitelisted_mods(&self) -> CoreResult<Vec<ViewerSummary>> {
        Ok(self.storage.list_whitelisted_mods().await?)
    }

    /// Returns the underlying [`StorageHandle`].
    #[must_use]
    pub fn storage(&self) -> &StorageHandle {
        &self.storage
    }

    /// Triggers cooperative cancellation of all microkernel background tasks.
    pub fn request_shutdown(&self) {
        self.cancel.cancel();
    }
}

/// Running headless microkernel owning the `JoinSet` of background tasks.
pub struct CoreKernel {
    handle: CoreHandle,
    config: AppConfig,
    os_bindings: OsBindings,
    audio_engine: Option<AudioTtsEngine>,
    tasks: JoinSet<()>,
}

impl CoreKernel {
    /// Boots the headless microkernel with the default HTTP [`SignatureProvider`]
    /// configured from `./data/config.toml`. Starts in `ReadOnly` mode by default (`R.01`).
    pub fn start(paths: DataPaths, storage_options: StorageOpenOptions) -> CoreResult<Self> {
        Self::start_with_signer(paths, storage_options, None, IngestConfig::default())
    }

    /// Boots the headless microkernel with an optional custom [`SignatureProvider`]
    /// (e.g. `MockSignatureProvider` for offline integration tests) and [`IngestConfig`].
    pub fn start_with_signer(
        paths: DataPaths,
        storage_options: StorageOpenOptions,
        custom_signer: Option<Arc<dyn SignatureProvider>>,
        ingest_config: IngestConfig,
    ) -> CoreResult<Self> {
        let storage_startup = StorageHandle::open(paths.clone(), storage_options)?;
        let config: AppConfig = load_or_default_toml(&paths.config_path())?;
        let mut os_bindings: OsBindings = load_or_default_toml(&paths.os_bindings_path())?;
        if os_bindings.audio_aliases.is_empty() {
            os_bindings.audio_aliases = default_audio_aliases();
        }
        if os_bindings.app_aliases.is_empty() {
            os_bindings.app_aliases = default_app_aliases();
        }
        let rules_file: RulesFile = load_or_default_toml(&paths.rules_path())?;

        // Persist default files on first writable run so ./data/ is immediately inspectable.
        if storage_startup.handle.mode() == StorageMode::ReadWrite {
            if !paths.config_path().exists() {
                let _ = write_toml_atomic(&paths.config_path(), &config);
            }
            if !paths.os_bindings_path().exists() {
                let _ = write_toml_atomic(&paths.os_bindings_path(), &os_bindings);
            }
            if !paths.rules_path().exists() {
                let _ = write_toml_atomic(&paths.rules_path(), &rules_file);
            }
        }

        let initial_signer_api_key = if config.auth_backend == AuthBackend::OsKeyring {
            OsKeyringStore::default()
                .load_signer_api_key()
                .ok()
                .flatten()
                .filter(|k| !k.is_empty())
        } else {
            None
        };
        let has_initial_signer_key = initial_signer_api_key.is_some();

        let initial_tiktok_creds =
            if config.auth_enabled && config.auth_backend == AuthBackend::OsKeyring {
                OsKeyringStore::default()
                    .load()
                    .ok()
                    .flatten()
                    .filter(|c| !c.is_empty())
            } else {
                None
            };
        let initial_auth_mode = if initial_tiktok_creds.is_some() {
            AuthSessionMode::Authenticated {
                backend: config.auth_backend,
            }
        } else {
            AuthSessionMode::ReadOnly
        };

        let bus = EventBus::new();
        let (command_tx, command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (auth_tx, auth_rx) = mpsc::channel(AUTH_CHANNEL_CAPACITY);
        let cancel = CancellationToken::new();
        let status = Arc::new(RwLock::new(CoreStatusSnapshot {
            signer_mode: config.signer_mode,
            signer_url: config.signer_url.clone(),
            has_signer_api_key: has_initial_signer_key,
            auth_mode: initial_auth_mode,
            automod_mode: config.automod.mode,
            ..CoreStatusSnapshot::default()
        }));
        let crm_cache = Arc::new(RwLock::new(Vec::new()));
        let obs_snapshot = Arc::new(RwLock::new(ObsStateSnapshot {
            host: config.obs_host.clone(),
            port: config.obs_port,
            ..ObsStateSnapshot::default()
        }));
        let rules_cache = Arc::new(RwLock::new(rules_file.rules.clone()));
        let rule_executions_cache = Arc::new(RwLock::new(Vec::new()));

        let initial_profiles = if config.profiles.is_empty() {
            ttl_protocol::default_context_profiles()
        } else {
            config.profiles.clone()
        };
        let profile_engine_init = ProfileEngine::new(
            config.active_profile.clone(),
            initial_profiles.clone(),
            os_bindings.app_aliases.clone(),
        );
        let profile_snapshot = Arc::new(RwLock::new(profile_engine_init.snapshot()));
        let overlay_host = Arc::new(RwLock::new(None));
        let addons_handle = Arc::new(RwLock::new(None));
        let registered_locales = Arc::new(RwLock::new(Vec::new()));

        // Start dedicated CPU worker thread for cross-platform audio routing & offline Piper TTS.
        let health_bus = bus.clone();
        let audio_engine = AudioTtsEngine::start(
            paths.root().to_path_buf(),
            paths.tts_models_dir(),
            os_bindings.audio_aliases.clone(),
            config.tts_default_voice.clone(),
            Arc::new(move |health| {
                health_bus.emit(EventSource::Synthetic, CoreEvent::SystemHealth(Box::new(health)));
            }),
        );
        let audio_handle = audio_engine.handle();

        // Broadcast startup health alerts so any already-attached subscribers observe them.
        for alert in &storage_startup.startup_alerts {
            bus.emit(
                EventSource::Synthetic,
                CoreEvent::SystemHealth(Box::new(alert.clone())),
            );
        }

        let handle = CoreHandle {
            bus: bus.clone(),
            command_tx,
            auth_tx,
            storage: storage_startup.handle.clone(),
            diagnostics: storage_startup.diagnostics,
            startup_alerts: Arc::new(storage_startup.startup_alerts),
            status: Arc::clone(&status),
            crm_cache: Arc::clone(&crm_cache),
            obs_snapshot: Arc::clone(&obs_snapshot),
            audio: audio_handle.clone(),
            rules_cache: Arc::clone(&rules_cache),
            rule_executions_cache: Arc::clone(&rule_executions_cache),
            profile_snapshot: Arc::clone(&profile_snapshot),
            overlay_host: Arc::clone(&overlay_host),
            addons_handle: Arc::clone(&addons_handle),
            registered_locales: Arc::clone(&registered_locales),
            cancel: cancel.clone(),
        };

        let mut tasks = JoinSet::new();
        let router_ctx = RouterContext {
            bus,
            storage: storage_startup.handle,
            paths,
            auto_tags: config.crm_auto_tags.clone(),
            automod_config: config.automod.clone(),
            custom_commands: config.custom_commands.clone(),
            signer_mode: config.signer_mode,
            signer_url: config.signer_url.clone(),
            signer_api_key: initial_signer_api_key,
            initial_tiktok_creds,
            initial_auth_backend: config.auth_backend,
            custom_signer,
            ingest_config,
            status,
            crm_cache,
            obs_snapshot,
            audio: audio_handle,
            os_bindings: os_bindings.clone(),
            initial_rules: rules_file.rules,
            rules_cache,
            rule_executions_cache,
            initial_profile_id: config.active_profile.clone(),
            initial_profiles,
            profile_snapshot,
            overlay_port: config.overlay_port,
            overlay_host,
            initial_enabled_addons: config.enabled_addons.clone(),
            addons_handle,
            registered_locales,
            cancel,
        };
        tasks.spawn(async move {
            run_command_router(router_ctx, command_rx, auth_rx).await;
        });

        Ok(Self {
            handle,
            config,
            os_bindings,
            audio_engine: Some(audio_engine),
            tasks,
        })
    }

    /// Returns a cloneable [`CoreHandle`] for UI or test interaction.
    #[must_use]
    pub fn handle(&self) -> CoreHandle {
        self.handle.clone()
    }

    /// Returns the loaded portable [`AppConfig`].
    #[must_use]
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// Returns the loaded OS-scoped [`OsBindings`].
    #[must_use]
    pub fn os_bindings(&self) -> &OsBindings {
        &self.os_bindings
    }

    /// Cooperatively cancels all tasks, awaits `JoinSet` drainage, stops the audio
    /// worker thread, and closes SQLite.
    pub async fn shutdown(mut self) {
        info!("Shutting down CoreKernel");
        self.handle.cancel.cancel();
        while let Some(joined) = self.tasks.join_next().await {
            if let Err(err) = joined {
                warn!(error = %err, "Background task exited abnormally during shutdown");
            }
        }
        if let Some(audio) = self.audio_engine.take() {
            let _ = tokio::task::spawn_blocking(move || audio.shutdown()).await;
        }
        self.handle.storage.shutdown().await;
    }
}

struct RouterContext {
    bus: EventBus,
    storage: StorageHandle,
    paths: DataPaths,
    auto_tags: CrmAutoTagConfig,
    automod_config: AutoModConfig,
    custom_commands: Vec<CustomCommandConfig>,
    signer_mode: TikTokSignerMode,
    signer_url: String,
    signer_api_key: Option<SignerApiKey>,
    initial_tiktok_creds: Option<TikTokCredentials>,
    initial_auth_backend: AuthBackend,
    custom_signer: Option<Arc<dyn SignatureProvider>>,
    ingest_config: IngestConfig,
    status: Arc<RwLock<CoreStatusSnapshot>>,
    crm_cache: Arc<RwLock<Vec<ViewerSummary>>>,
    obs_snapshot: Arc<RwLock<ObsStateSnapshot>>,
    audio: AudioTtsHandle,
    os_bindings: OsBindings,
    initial_rules: Vec<AutomationRule>,
    rules_cache: Arc<RwLock<Vec<AutomationRule>>>,
    rule_executions_cache: Arc<RwLock<Vec<RuleExecutionRecord>>>,
    initial_profile_id: String,
    initial_profiles: Vec<ttl_protocol::ContextProfileConfig>,
    profile_snapshot: Arc<RwLock<ProfileStateSnapshot>>,
    overlay_port: u16,
    overlay_host: Arc<RwLock<Option<OverlayHostHandle>>>,
    initial_enabled_addons: Vec<String>,
    addons_handle: Arc<RwLock<Option<AddonSupervisorHandle>>>,
    registered_locales: Arc<RwLock<Vec<RegisteredLocaleCatalog>>>,
    cancel: CancellationToken,
}

async fn run_command_router(
    mut ctx: RouterContext,
    mut command_rx: mpsc::Receiver<CoreCommand>,
    mut auth_rx: mpsc::Receiver<AuthActivationRequest>,
) {
    let mut emitter = SyntheticEmitter::new();
    let mut automod = AutoModEngine::new(ctx.automod_config.clone(), ctx.custom_commands.clone());
    let mut rule_engine = RuleEngine::new(ctx.initial_rules.clone());
    let mut profile_engine = ProfileEngine::new(
        ctx.initial_profile_id.clone(),
        ctx.initial_profiles.clone(),
        ctx.os_bindings.app_aliases.clone(),
    );
    let mut recorder: Option<SessionRecorder> = None;
    let mut active_replay_cancel: Option<CancellationToken> = None;
    let mut active_ingest_cancel: Option<CancellationToken> = None;
    let bridge_action_tx: Arc<RwLock<Option<mpsc::Sender<BridgeOutboundRequest>>>> =
        Arc::new(RwLock::new(None));
    let mut active_tiktok_creds: Option<TikTokCredentials> = ctx.initial_tiktok_creds.take();
    let mut active_obs_cancel: Option<CancellationToken> = None;
    let mut active_obs_cmd_tx: Option<mpsc::Sender<ObsCommand>> = None;
    let mut child_tasks: JoinSet<()> = JoinSet::new();
    let mut bus_rx = ctx.bus.subscribe();

    let (ingest_tx, mut ingest_rx) = mpsc::channel::<CoreEvent>(INGEST_EVENT_CHANNEL_CAPACITY);
    let mut active_dispatcher: Option<Arc<ActionDispatcher>> =
        active_tiktok_creds.as_ref().map(|creds| {
            let cookies = AuthSessionCookies::new(
                creds.session_id.clone(),
                creds.tt_target_idc.clone(),
            );
            let transport = Arc::new(HybridActionTransport::new(
                cookies,
                Arc::clone(&bridge_action_tx),
            ));
            let dispatcher = Arc::new(ActionDispatcher::new(transport, Some(ingest_tx.clone())));
            if let Ok(mut guard) = ctx.status.write() {
                guard.auth_mode = AuthSessionMode::Authenticated {
                    backend: ctx.initial_auth_backend,
                };
                guard.circuit_breaker_state = dispatcher.circuit_breaker_state();
            }
            dispatcher
        });
    let (obs_event_tx, mut obs_event_rx) = mpsc::channel::<ObsClientEvent>(OBS_EVENT_CHANNEL_CAPACITY);
    let (proc_tx, mut proc_rx) = mpsc::channel::<Vec<String>>(4);
    let (state_tx, mut state_rx) = watch::channel(ConnectionState::Disconnected);
    let (addon_action_tx, mut addon_action_rx) = mpsc::channel::<AddonActionCall>(64);
    let (side_effect_tx, mut side_effect_rx) = mpsc::channel::<SupervisorSideEffect>(64);
    let mut active_room_handle = "@creator".to_owned();
    let mut active_room_id: Option<String> = None;
    let mut last_crm_query = ViewerQuery::default();
    let mut crm_cache_dirty = false;
    let mut last_crm_cache_sync = Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap_or_else(Instant::now);
    let mut crm_sync_interval = tokio::time::interval(Duration::from_millis(500));
    crm_sync_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let session_started_at = Utc::now();

    // Start External Overlay Host (loopback-only axum HTTP + WS server, SRS 5.4).
    let overlay_handle: Option<OverlayHostHandle> = match BoundOverlayHost::bind(
        OverlayHostConfig {
            bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: ctx.overlay_port,
        },
        ctx.bus.sender(),
        ctx.cancel.child_token(),
    )
    .await
    {
        Ok(bound) => {
            let h = bound.handle();
            child_tasks.spawn(async move {
                bound.serve().await;
            });
            Some(h)
        }
        Err(first_err) => {
            warn!(
                port = ctx.overlay_port,
                error = %first_err,
                "Configured overlay port unavailable; falling back to ephemeral loopback port"
            );
            match BoundOverlayHost::bind(
                OverlayHostConfig {
                    bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    port: 0,
                },
                ctx.bus.sender(),
                ctx.cancel.child_token(),
            )
            .await
            {
                Ok(bound) => {
                    let h = bound.handle();
                    child_tasks.spawn(async move {
                        bound.serve().await;
                    });
                    Some(h)
                }
                Err(err) => {
                    error!(error = %err, "Failed starting External Overlay Host");
                    None
                }
            }
        }
    };
    if let Ok(mut guard) = ctx.overlay_host.write() {
        *guard = overlay_handle.clone();
    }

    // Start Out-of-Process Addon Supervisor & local WS IPC server (SRS 5.5).
    let addons_handle: Option<AddonSupervisorHandle> = match BoundAddonSupervisor::bind(
        ctx.paths.addons_dir(),
        ctx.bus.session_id(),
        ctx.initial_enabled_addons.clone(),
        ctx.bus.sender(),
        addon_action_tx,
        side_effect_tx,
        SupervisorTimingConfig::default(),
        ctx.cancel.child_token(),
    )
    .await
    {
        Ok(bound) => {
            let h = bound.handle();
            child_tasks.spawn(async move {
                bound.run().await;
            });
            Some(h)
        }
        Err(err) => {
            error!(error = %err, "Failed starting Addon Supervisor");
            None
        }
    };
    if let Ok(mut guard) = ctx.addons_handle.write() {
        *guard = addons_handle.clone();
    }

    // 1 Hz cross-platform OS process detector running on blocking pool (zero blocking on Tokio workers).
    let proc_cancel = ctx.cancel.child_token();
    child_tasks.spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let scanner = Arc::new(std::sync::Mutex::new(SafeProcessScanner::new()));
        loop {
            tokio::select! {
                () = proc_cancel.cancelled() => break,
                _ = interval.tick() => {
                    let scanner_clone = Arc::clone(&scanner);
                    if let Ok(names) = tokio::task::spawn_blocking(move || {
                        scanner_clone
                            .lock()
                            .map(|mut s| s.scan_process_names())
                            .unwrap_or_default()
                    })
                    .await
                    {
                        let _ = proc_tx.try_send(names);
                    }
                }
            }
        }
    });

    // Seed initial CRM cache on startup so the UI immediately shows persisted viewers.
    if let Ok(initial_viewers) = ctx.storage.query_viewers(last_crm_query.clone()).await
        && let Ok(mut guard) = ctx.crm_cache.write()
    {
        *guard = initial_viewers;
    }

    loop {
        tokio::select! {
            () = ctx.cancel.cancelled() => {
                break;
            }
            _ = crm_sync_interval.tick(), if crm_cache_dirty => {
                if let Ok(rows) = ctx.storage.query_viewers(last_crm_query.clone()).await
                    && let Ok(mut guard) = ctx.crm_cache.write()
                {
                    *guard = rows;
                }
                crm_cache_dirty = false;
                last_crm_cache_sync = Instant::now();
            }
            Some(process_names) = proc_rx.recv() => {
                let now = Instant::now();
                let switched = profile_engine
                    .observe_running_processes(&process_names, now)
                    .or_else(|| profile_engine.tick(now));
                sync_profile_snapshot(&profile_engine, &ctx.profile_snapshot);
                if let Some(ev) = switched {
                    emit_profile_switch(&ctx.bus, &ev);
                    if let Some(sup) = &addons_handle {
                        sup.sync_profile_addons(ev.desired_addons);
                    }
                }
            }
            Some(obs_ev) = obs_event_rx.recv() => {
                match obs_ev {
                    ObsClientEvent::SceneChanged(scene) => {
                        let switched = profile_engine.observe_obs_scene(&scene, Instant::now());
                        sync_profile_snapshot(&profile_engine, &ctx.profile_snapshot);
                        if let Some(ev) = switched {
                            emit_profile_switch(&ctx.bus, &ev);
                            if let Some(sup) = &addons_handle {
                                sup.sync_profile_addons(ev.desired_addons);
                            }
                        }
                    }
                    ObsClientEvent::Health(health) => {
                        ctx.bus.emit(EventSource::Synthetic, CoreEvent::SystemHealth(Box::new(health)));
                    }
                    ObsClientEvent::TelemetryUpdated(_) | ObsClientEvent::StateChanged(_) => {}
                }
            }
            Some(call) = addon_action_rx.recv() => {
                let action_ctx = AddonActionRouterContext {
                    storage: &ctx.storage,
                    audio: &ctx.audio,
                    obs_cmd_tx: active_obs_cmd_tx.as_ref(),
                    dispatcher: active_dispatcher.as_ref(),
                    active_room_id: active_room_id.as_deref(),
                    overlay_host: overlay_handle.as_ref(),
                    addons_root: &ctx.paths.addons_dir(),
                    registered_locales: &ctx.registered_locales,
                    bus: &ctx.bus,
                };
                handle_addon_action_call(&action_ctx, call).await;
                sync_breaker_snapshot(&active_dispatcher, &ctx.status);
            }
            Some(side_effect) = side_effect_rx.recv() => {
                match side_effect {
                    SupervisorSideEffect::RegisterOverlays {
                        addon_id,
                        overlays_dir,
                        entries,
                    } => {
                        if let Some(host) = &overlay_handle {
                            match host.register_addon_overlays(&addon_id, overlays_dir, entries) {
                                Ok(urls) => {
                                    if let Some(sup) = &addons_handle {
                                        sup.set_overlay_urls(addon_id, urls);
                                    }
                                }
                                Err(err) => {
                                    warn!(addon_id = %addon_id, error = %err, "Failed registering addon overlay");
                                }
                            }
                        }
                    }
                    SupervisorSideEffect::UnregisterOverlays { addon_id } => {
                        if let Some(host) = &overlay_handle {
                            host.unregister_addon_overlays(&addon_id);
                        }
                    }
                    SupervisorSideEffect::RegisterLocale(catalog) => {
                        let addon_id = catalog.addon_id.clone();
                        let locale = catalog.locale.clone();
                        upsert_registered_locale(&ctx.registered_locales, catalog);
                        ctx.bus.emit(
                            EventSource::Synthetic,
                            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                subsystem: HealthSubsystem::AddonSupervisor,
                                severity: HealthSeverity::Info,
                                code: "LOCALE_REGISTERED".to_owned(),
                                message: format!("Addon '{addon_id}' registered locale '{locale}'"),
                            })),
                        );
                    }
                    SupervisorSideEffect::Health(health) => {
                        ctx.bus.emit(
                            EventSource::Synthetic,
                            CoreEvent::SystemHealth(Box::new(health)),
                        );
                    }
                }
            }
            Ok(()) = state_rx.changed() => {
                let latest = state_rx.borrow().clone();
                if let ConnectionState::Connected { ref room_id, .. } = latest {
                    active_room_id = room_id.clone();
                    if let Some(host) = &overlay_handle {
                        host.set_session_source(OverlaySessionSource::Live);
                    }
                } else if matches!(latest, ConnectionState::Disconnected) {
                    active_room_id = None;
                    if let Some(host) = &overlay_handle {
                        let is_replaying = ctx
                            .status
                            .read()
                            .is_ok_and(|g| g.replaying_path.is_some());
                        host.set_session_source(if is_replaying {
                            OverlaySessionSource::Replay
                        } else {
                            OverlaySessionSource::Idle
                        });
                    }
                }
                if let Ok(mut guard) = ctx.status.write() {
                    guard.connection_state = latest;
                    guard.active_room_id = active_room_id.clone();
                }
            }
            Some(auth_req) = auth_rx.recv() => {
                match auth_req {
                    AuthActivationRequest::ConnectObs { host, port, password } => {
                        if let Some(prev) = active_obs_cancel.take() {
                            prev.cancel();
                        }
                        let obs_cancel = ctx.cancel.child_token();
                        active_obs_cancel = Some(obs_cancel.clone());
                        let (cmd_tx, cmd_rx) = mpsc::channel(OBS_CMD_CHANNEL_CAPACITY);
                        active_obs_cmd_tx = Some(cmd_tx);
                        let cfg = ObsClientConfig {
                            host,
                            port,
                            password: password.map(|p| Zeroizing::new(p.as_str().to_owned())),
                            telemetry_interval: Duration::from_secs(1),
                        };
                        let snap = Arc::clone(&ctx.obs_snapshot);
                        let ev_tx = obs_event_tx.clone();
                        child_tasks.spawn(async move {
                            ObsClient::run(cfg, cmd_rx, snap, ev_tx, obs_cancel).await;
                        });
                    }
                    AuthActivationRequest::SetSignerApiKey(api_key) => {
                        let cleaned = api_key.filter(|k| !k.is_empty());
                        let has_key = cleaned.is_some();
                        ctx.signer_api_key = cleaned;
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.has_signer_api_key = has_key;
                        }
                    }
                    AuthActivationRequest::WithCredentials { backend, creds } => {
                        let cookies = AuthSessionCookies::new(
                            creds.session_id.clone(),
                            creds.tt_target_idc.clone(),
                        );
                        active_tiktok_creds = Some(creds);
                        let transport = Arc::new(HybridActionTransport::new(
                            cookies,
                            Arc::clone(&bridge_action_tx),
                        ));
                        let dispatcher = Arc::new(ActionDispatcher::new(
                            transport,
                            Some(ingest_tx.clone()),
                        ));
                        let cb_state = dispatcher.circuit_breaker_state();
                        active_dispatcher = Some(dispatcher);
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.auth_mode = AuthSessionMode::Authenticated { backend };
                            guard.circuit_breaker_state = cb_state;
                        }
                        ctx.bus.emit(
                            EventSource::Synthetic,
                            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                subsystem: HealthSubsystem::TikTokIngest,
                                severity: HealthSeverity::Info,
                                code: "AUTH_MODE_ENABLED".to_owned(),
                                message: format!(
                                    "Authenticated outbound actions enabled (backend={}).",
                                    backend.as_str()
                                ),
                            })),
                        );
                    }
                    AuthActivationRequest::WithCustomDispatcher { backend, dispatcher } => {
                        let cb_state = dispatcher.circuit_breaker_state();
                        active_dispatcher = Some(dispatcher);
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.auth_mode = AuthSessionMode::Authenticated { backend };
                            guard.circuit_breaker_state = cb_state;
                        }
                        ctx.bus.emit(
                            EventSource::Synthetic,
                            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                subsystem: HealthSubsystem::TikTokIngest,
                                severity: HealthSeverity::Info,
                                code: "AUTH_MODE_ENABLED".to_owned(),
                                message: format!(
                                    "Authenticated outbound actions enabled (backend={}).",
                                    backend.as_str()
                                ),
                            })),
                        );
                    }
                }
            }
            Some(raw_live_event) = ingest_rx.recv() => {
                // Keep CircuitBreaker status snapshot synced whenever health events arrive.
                sync_breaker_snapshot(&active_dispatcher, &ctx.status);

                // Stage 2: CRM Enrichment
                let is_crm_event = is_crm_mutating_event(&raw_live_event);
                let enriched = enrich_event_with_crm(
                    &ctx.storage,
                    ctx.bus.session_id(),
                    &active_room_handle,
                    EventSource::Live,
                    &ctx.auto_tags,
                    raw_live_event,
                )
                .await;
                if is_crm_event {
                    if last_crm_cache_sync.elapsed() >= Duration::from_millis(250) {
                        if let Ok(rows) = ctx.storage.query_viewers(last_crm_query.clone()).await
                            && let Ok(mut guard) = ctx.crm_cache.write()
                        {
                            *guard = rows;
                        }
                        crm_cache_dirty = false;
                        last_crm_cache_sync = Instant::now();
                    } else {
                        crm_cache_dirty = true;
                    }
                }

                // Stages 3-5: AutoMod Anti-Spam, Mod Reply Commands, Custom Commands
                let processed = {
                    let mut mod_ctx = PipelineModContext {
                        automod: &mut automod,
                        storage: &ctx.storage,
                        dispatcher: active_dispatcher.as_ref(),
                        bus: &ctx.bus,
                        session_id: ctx.bus.session_id(),
                        session_started_at,
                        room_id: active_room_id.as_deref(),
                        source: EventSource::Live,
                        troll_strike_threshold: ctx.auto_tags.troll_strike_threshold,
                    };
                    run_automod_pipeline(&mut mod_ctx, enriched).await
                };
                sync_breaker_snapshot(&active_dispatcher, &ctx.status);

                // Stage 6: Automation Rule Engine
                let actions = rule_engine.evaluate(
                    &processed,
                    profile_engine.active_profile_id(),
                    Utc::now(),
                );
                sync_rule_executions(&rule_engine, &ctx.rule_executions_cache);
                dispatch_rule_actions(
                    actions,
                    active_obs_cmd_tx.as_ref(),
                    &ctx.audio,
                    addons_handle.as_ref(),
                    &ctx.bus,
                    &ctx.cancel,
                )
                .await;

                // Stage 7: Event Bus broadcast & recording
                ctx.bus.emit(EventSource::Live, processed);
            }
            recv_res = bus_rx.recv() => {
                match recv_res {
                    Ok(envelope) => {
                        if let Some(rec) = recorder.as_mut() {
                            if let Err(err) = rec.record_event(&envelope).await {
                                error!(error = %err, "Failed writing event to session recorder");
                            } else if let Ok(mut guard) = ctx.status.write() {
                                guard.recorded_events = rec.recorded_events();
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "Recorder subscriber lagged behind EventBus");
                        ctx.bus.emit(
                            EventSource::Synthetic,
                            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                subsystem: HealthSubsystem::EventBus,
                                severity: HealthSeverity::Warn,
                                code: "SUBSCRIBER_LAGGED".to_owned(),
                                message: format!("Recorder lagged by {skipped} events."),
                            })),
                        );
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            cmd_opt = command_rx.recv() => {
                let Some(cmd) = cmd_opt else {
                    break;
                };
                match cmd {
                    CoreCommand::ConnectTikTok { room_handle } => {
                        if let Some(prev) = active_ingest_cancel.take() {
                            prev.cancel();
                        }
                        let ingest_cancel = ctx.cancel.child_token();
                        active_ingest_cancel = Some(ingest_cancel.clone());
                        active_room_handle = room_handle.clone();
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.active_room_handle = Some(room_handle.clone());
                        }

                        let ev_tx = ingest_tx.clone();
                        let st_tx = state_tx.clone();
                        let api_key = ctx
                            .signer_api_key
                            .as_ref()
                            .filter(|k| !k.is_empty())
                            .map(|k| Zeroizing::new(k.as_str().to_owned()));

                        if ctx.custom_signer.is_none()
                            && ctx.signer_mode == TikTokSignerMode::PythonBridge
                        {
                            let script_path = resolve_python_bridge_script(&ctx.paths);
                            let bridge_config = PythonBridgeConfig {
                                script_path,
                                python_executable: None,
                                session_id: active_tiktok_creds
                                    .as_ref()
                                    .filter(|c| !c.is_empty())
                                    .map(TikTokCredentials::to_combined_zeroizing),
                                api_key,
                            };
                            let (b_tx, b_rx) = mpsc::channel::<BridgeOutboundRequest>(32);
                            if let Ok(mut guard) = bridge_action_tx.write() {
                                *guard = Some(b_tx);
                            }
                            let bridge_slot = Arc::clone(&bridge_action_tx);
                            if let Some(dispatcher) = &active_dispatcher {
                                let session = IngestSession::new_authenticated(
                                    ctx.ingest_config.clone(),
                                    Arc::clone(dispatcher),
                                );
                                child_tasks.spawn(async move {
                                    session
                                        .run_python_bridge_with_actions(
                                            room_handle,
                                            bridge_config,
                                            ev_tx,
                                            st_tx,
                                            b_rx,
                                            ingest_cancel,
                                        )
                                        .await;
                                    if let Ok(mut guard) = bridge_slot.write() {
                                        *guard = None;
                                    }
                                });
                            } else {
                                if let Ok(mut guard) = bridge_action_tx.write() {
                                    *guard = None;
                                }
                                let session = IngestSession::new_read_only(ctx.ingest_config.clone());
                                child_tasks.spawn(async move {
                                    session
                                        .run_python_bridge(
                                            room_handle,
                                            bridge_config,
                                            ev_tx,
                                            st_tx,
                                            ingest_cancel,
                                        )
                                        .await;
                                });
                            }
                        } else {
                            if let Ok(mut guard) = bridge_action_tx.write() {
                                *guard = None;
                            }
                            let signer: Arc<dyn SignatureProvider> = ctx
                                .custom_signer
                                .clone()
                                .unwrap_or_else(|| {
                                    let cookies = active_tiktok_creds.as_ref().map(|c| {
                                        AuthSessionCookies::new(
                                            c.session_id.clone(),
                                            c.tt_target_idc.clone(),
                                        )
                                    });
                                    match ctx.signer_mode {
                                        TikTokSignerMode::DirectLocal => {
                                            Arc::new(DirectLocalProvider::new(cookies))
                                        }
                                        TikTokSignerMode::EulerStream => Arc::new(
                                            EulerStreamProvider::new(
                                                ctx.signer_url.clone(),
                                                api_key,
                                            )
                                            .with_session_cookies(cookies),
                                        ),
                                        TikTokSignerMode::CustomSigner => {
                                            Arc::new(CustomSignerProvider::new(
                                                ctx.signer_url.clone(),
                                                api_key,
                                            ))
                                        }
                                        TikTokSignerMode::PythonBridge => {
                                            unreachable!("handled by PythonBridge branch above")
                                        }
                                    }
                                });
                            if let Some(dispatcher) = &active_dispatcher {
                                let session = IngestSession::new_authenticated(
                                    ctx.ingest_config.clone(),
                                    Arc::clone(dispatcher),
                                );
                                child_tasks.spawn(async move {
                                    session.run(room_handle, signer, ev_tx, st_tx, ingest_cancel).await;
                                });
                            } else {
                                let session = IngestSession::new_read_only(ctx.ingest_config.clone());
                                child_tasks.spawn(async move {
                                    session.run(room_handle, signer, ev_tx, st_tx, ingest_cancel).await;
                                });
                            }
                        }
                    }
                    CoreCommand::DisconnectTikTok => {
                        if let Some(prev) = active_ingest_cancel.take() {
                            prev.cancel();
                        }
                        if let Ok(mut guard) = bridge_action_tx.write() {
                            *guard = None;
                        }
                        active_room_id = None;
                        let _ = state_tx.send(ConnectionState::Disconnected);
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.connection_state = ConnectionState::Disconnected;
                            guard.active_room_id = None;
                        }
                    }
                    CoreCommand::UpdateSignerUrl { signer_url } => {
                        ctx.signer_url = signer_url.clone();
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.signer_url = signer_url;
                        }
                    }
                    CoreCommand::UpdateSignerSettings { mode, signer_url } => {
                        ctx.signer_mode = mode;
                        ctx.signer_url = signer_url.clone();
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.signer_mode = mode;
                            guard.signer_url = signer_url.clone();
                        }
                        if ctx.storage.mode() == StorageMode::ReadWrite {
                            let config_path = ctx.paths.config_path();
                            let mut persisted: AppConfig =
                                load_or_default_toml(&config_path).unwrap_or_default();
                            persisted.signer_mode = mode;
                            persisted.signer_url = signer_url;
                            if let Err(err) = write_toml_atomic(&config_path, &persisted) {
                                warn!(
                                    error = %err,
                                    "Failed persisting updated signer settings to config.toml"
                                );
                            }
                        }
                    }
                    CoreCommand::UpdateViewerNotes { user_id, notes } => {
                        if let Err(err) = ctx.storage.update_viewer_notes(user_id, notes).await {
                            warn!(error = %err, "Failed updating viewer notes");
                        }
                    }
                    CoreCommand::AddViewerTag { user_id, tag } => {
                        if let Err(err) = ctx.storage.add_viewer_tag(user_id, tag, TagSource::Manual).await {
                            warn!(error = %err, "Failed adding manual viewer tag");
                        } else if let Ok(rows) = ctx.storage.query_viewers(last_crm_query.clone()).await
                            && let Ok(mut guard) = ctx.crm_cache.write()
                        {
                            *guard = rows;
                        }
                    }
                    CoreCommand::RemoveViewerTag { user_id, tag } => {
                        if let Err(err) = ctx.storage.remove_viewer_tag(user_id, tag).await {
                            warn!(error = %err, "Failed removing viewer tag");
                        } else if let Ok(rows) = ctx.storage.query_viewers(last_crm_query.clone()).await
                            && let Ok(mut guard) = ctx.crm_cache.write()
                        {
                            *guard = rows;
                        }
                    }
                    CoreCommand::QueryViewers { query } => {
                        last_crm_query = query.clone();
                        match ctx.storage.query_viewers(query).await {
                            Ok(rows) => {
                                if let Ok(mut guard) = ctx.crm_cache.write() {
                                    *guard = rows;
                                }
                            }
                            Err(err) => {
                                warn!(error = %err, "Viewer CRM query failed");
                            }
                        }
                    }
                    CoreCommand::EmitSynthetic { kind } => {
                        for payload in emitter.generate(kind) {
                            let is_crm_event = is_crm_mutating_event(&payload);
                            let enriched = enrich_event_with_crm(
                                &ctx.storage,
                                ctx.bus.session_id(),
                                &active_room_handle,
                                EventSource::Synthetic,
                                &ctx.auto_tags,
                                payload,
                            )
                            .await;
                            if is_crm_event {
                                crm_cache_dirty = true;
                            }
                            let processed = {
                                let mut mod_ctx = PipelineModContext {
                                    automod: &mut automod,
                                    storage: &ctx.storage,
                                    dispatcher: active_dispatcher.as_ref(),
                                    bus: &ctx.bus,
                                    session_id: ctx.bus.session_id(),
                                    session_started_at,
                                    room_id: active_room_id.as_deref(),
                                    source: EventSource::Synthetic,
                                    troll_strike_threshold: ctx.auto_tags.troll_strike_threshold,
                                };
                                run_automod_pipeline(&mut mod_ctx, enriched).await
                            };
                            sync_breaker_snapshot(&active_dispatcher, &ctx.status);
                            // Stage 6: Automation Rule Engine on synthetic events
                            let actions = rule_engine.evaluate(
                                &processed,
                                profile_engine.active_profile_id(),
                                Utc::now(),
                            );
                            sync_rule_executions(&rule_engine, &ctx.rule_executions_cache);
                            dispatch_rule_actions(
                                actions,
                                active_obs_cmd_tx.as_ref(),
                                &ctx.audio,
                                addons_handle.as_ref(),
                                &ctx.bus,
                                &ctx.cancel,
                            )
                            .await;
                            ctx.bus.emit(EventSource::Synthetic, processed);
                        }
                    }
                    CoreCommand::StartRecording { room_handle } => {
                        if ctx.storage.mode() == StorageMode::ReadOnlyDegraded {
                            ctx.bus.emit(
                                EventSource::Synthetic,
                                CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                    subsystem: HealthSubsystem::Storage,
                                    severity: HealthSeverity::Warn,
                                    code: "RECORDING_BLOCKED_READ_ONLY".to_owned(),
                                    message: "Cannot start session recording while storage is read-only.".to_owned(),
                                })),
                            );
                            continue;
                        }
                        if let Some(existing) = recorder.take() {
                            let _ = existing.finish().await;
                        }
                        match SessionRecorder::start(&ctx.paths.sessions_dir(), ctx.bus.session_id(), room_handle).await {
                            Ok(new_rec) => {
                                let file_path = new_rec.file_path().to_path_buf();
                                info!(path = %file_path.display(), "Session recording started");
                                if let Ok(mut guard) = ctx.status.write() {
                                    guard.recording_path = Some(file_path.clone());
                                    guard.recorded_events = 0;
                                }
                                recorder = Some(new_rec);
                                ctx.bus.emit(
                                    EventSource::Synthetic,
                                    CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                        subsystem: HealthSubsystem::Storage,
                                        severity: HealthSeverity::Info,
                                        code: "RECORDING_STARTED".to_owned(),
                                        message: format!("Recording session to '{}'", file_path.display()),
                                    })),
                                );
                            }
                            Err(err) => {
                                error!(error = %err, "Failed to start session recording");
                                ctx.bus.emit(
                                    EventSource::Synthetic,
                                    CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                        subsystem: HealthSubsystem::Storage,
                                        severity: HealthSeverity::Warn,
                                        code: "RECORDING_START_FAILED".to_owned(),
                                        message: err.to_string(),
                                    })),
                                );
                            }
                        }
                    }
                    CoreCommand::StopRecording => {
                        if let Some(active) = recorder.take() {
                            match active.finish().await {
                                Ok((path, count)) => {
                                    info!(path = %path.display(), count, "Session recording finished");
                                    if let Ok(mut guard) = ctx.status.write() {
                                        guard.recording_path = None;
                                        guard.recorded_events = count;
                                    }
                                    ctx.bus.emit(
                                        EventSource::Synthetic,
                                        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                            subsystem: HealthSubsystem::Storage,
                                            severity: HealthSeverity::Info,
                                            code: "RECORDING_STOPPED".to_owned(),
                                            message: format!("Saved {count} events to '{}'", path.display()),
                                        })),
                                    );
                                }
                                Err(err) => {
                                    warn!(error = %err, "Failed flushing session recording");
                                }
                            }
                        }
                    }
                    CoreCommand::StartReplay { file_path, speed_multiplier } => {
                        if let Some(prev_cancel) = active_replay_cancel.take() {
                            prev_cancel.cancel();
                        }
                        let replay_cancel = ctx.cancel.child_token();
                        active_replay_cancel = Some(replay_cancel.clone());

                        let path = PathBuf::from(file_path);
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.replaying_path = Some(path.clone());
                        }
                        if let Some(host) = &overlay_handle {
                            host.set_session_source(OverlaySessionSource::Replay);
                        }

                        let bus_clone = ctx.bus.clone();
                        let status_clone = Arc::clone(&ctx.status);
                        let overlay_clone = overlay_handle.clone();
                        child_tasks.spawn(async move {
                            match SessionReplayer::replay_file(&path, speed_multiplier, &bus_clone, replay_cancel).await {
                                Ok(summary) => {
                                    bus_clone.emit(
                                        EventSource::Synthetic,
                                        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                            subsystem: HealthSubsystem::EventBus,
                                            severity: HealthSeverity::Info,
                                            code: if summary.cancelled { "REPLAY_CANCELLED" } else { "REPLAY_COMPLETED" }.to_owned(),
                                            message: format!("Replayed {} events from '{}'", summary.emitted_events, path.display()),
                                        })),
                                    );
                                }
                                Err(err) => {
                                    warn!(error = %err, "Session replay failed");
                                    bus_clone.emit(
                                        EventSource::Synthetic,
                                        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                            subsystem: HealthSubsystem::EventBus,
                                            severity: HealthSeverity::Warn,
                                            code: "REPLAY_FAILED".to_owned(),
                                            message: err.to_string(),
                                        })),
                                    );
                                }
                            }
                            if let Ok(mut guard) = status_clone.write() {
                                guard.replaying_path = None;
                            }
                            if let Some(host) = &overlay_clone {
                                let is_live = status_clone.read().is_ok_and(|g| {
                                    matches!(g.connection_state, ConnectionState::Connected { .. })
                                });
                                host.set_session_source(if is_live {
                                    OverlaySessionSource::Live
                                } else {
                                    OverlaySessionSource::Idle
                                });
                            }
                        });
                    }
                    CoreCommand::StopReplay => {
                        if let Some(prev_cancel) = active_replay_cancel.take() {
                            prev_cancel.cancel();
                        }
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.replaying_path = None;
                        }
                        if let Some(host) = &overlay_handle {
                            let is_live = ctx.status.read().is_ok_and(|g| {
                                matches!(g.connection_state, ConnectionState::Connected { .. })
                            });
                            host.set_session_source(if is_live {
                                OverlaySessionSource::Live
                            } else {
                                OverlaySessionSource::Idle
                            });
                        }
                    }
                    CoreCommand::UndoModerationAction { audit_id } => {
                        match ctx.storage.get_moderation_audit_entry(audit_id).await {
                            Ok(Some(entry)) => {
                                if let Err(err) = ctx.storage.mark_moderation_undone(audit_id).await {
                                    warn!(error = %err, %audit_id, "Failed marking moderation audit undone");
                                    continue;
                                }
                                // If undoing a mute while authenticated, also send remote UnmuteUser.
                                if entry.action == ModerationActionKind::Mute
                                    && let Some(dispatcher) = &active_dispatcher
                                    && let Err(err) = dispatcher
                                        .dispatch(
                                            active_room_id.as_deref(),
                                            OutboundAction::UnmuteUser {
                                                target_user_id: entry.target_user_id.clone(),
                                            },
                                        )
                                        .await
                                {
                                    warn!(error = %err, "Remote unmute failed during UndoModerationAction");
                                }
                                sync_breaker_snapshot(&active_dispatcher, &ctx.status);
                                ctx.bus.emit(
                                    EventSource::Synthetic,
                                    CoreEvent::ModerationAction(Box::new(ModerationActionEvent {
                                        audit_id,
                                        actor_user_id: "streamer:local".to_owned(),
                                        actor_type: ModerationActorType::StreamerUi,
                                        target_user_id: entry.target_user_id,
                                        action: ModerationActionKind::Unmute,
                                        duration_sec: None,
                                        reason: format!("Undid audit {audit_id}"),
                                        status: ModerationStatus::Undone,
                                    })),
                                );
                            }
                            Ok(None) => {
                                warn!(%audit_id, "UndoModerationAction: audit entry not found");
                            }
                            Err(err) => {
                                warn!(error = %err, %audit_id, "UndoModerationAction lookup failed");
                            }
                        }
                    }
                    CoreCommand::ResetCircuitBreaker => {
                        if let Some(dispatcher) = &active_dispatcher {
                            dispatcher.manual_reset_circuit_breaker().await;
                            sync_breaker_snapshot(&active_dispatcher, &ctx.status);
                        } else if let Ok(mut guard) = ctx.status.write() {
                            guard.circuit_breaker_state = CircuitBreakerState::Closed;
                        }
                    }
                    CoreCommand::UpdateAutoModConfig { config } => {
                        let new_mode = config.mode;
                        automod.update_config(*config);
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.automod_mode = new_mode;
                        }
                    }
                    CoreCommand::UpdateCustomCommands { commands } => {
                        automod.update_custom_commands(commands);
                    }
                    CoreCommand::SetLocalModWhitelist { user_id, whitelisted } => {
                        if let Err(err) = ctx
                            .storage
                            .set_local_mod_whitelisted(user_id, whitelisted)
                            .await
                        {
                            warn!(error = %err, "Failed toggling local mod whitelist");
                        } else if let Ok(rows) = ctx.storage.query_viewers(last_crm_query.clone()).await
                            && let Ok(mut guard) = ctx.crm_cache.write()
                        {
                            *guard = rows;
                        }
                    }
                    CoreCommand::SendChatMessage { text } => {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let (status, err_detail) = execute_outbound_or_block(
                            active_dispatcher.as_ref(),
                            active_room_id.as_deref(),
                            EventSource::Live,
                            OutboundAction::SendChat {
                                text: trimmed.to_owned(),
                                is_mod_priority: true,
                            },
                        )
                        .await;
                        sync_breaker_snapshot(&active_dispatcher, &ctx.status);
                        if status == ModerationStatus::Failed {
                            ctx.bus.emit(
                                EventSource::Synthetic,
                                CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                    subsystem: HealthSubsystem::RateLimiter,
                                    severity: HealthSeverity::Warn,
                                    code: "SEND_CHAT_BLOCKED".to_owned(),
                                    message: err_detail
                                        .unwrap_or_else(|| "Outbound chat send failed".to_owned()),
                                })),
                            );
                        }
                    }
                    CoreCommand::ManualModerationAction {
                        target_user_id,
                        action,
                        duration_sec,
                        reason,
                    } => {
                        let outbound = match action {
                            ModerationActionKind::Mute => Some(OutboundAction::MuteUser {
                                target_user_id: target_user_id.clone(),
                                duration_sec: duration_sec.unwrap_or(300),
                            }),
                            ModerationActionKind::Unmute => Some(OutboundAction::UnmuteUser {
                                target_user_id: target_user_id.clone(),
                            }),
                            ModerationActionKind::Ban => Some(OutboundAction::BanUser {
                                target_user_id: target_user_id.clone(),
                            }),
                            ModerationActionKind::Clear
                            | ModerationActionKind::Flag
                            | ModerationActionKind::DryRun => None,
                        };
                        let (status, error_detail) = match outbound {
                            Some(act) => {
                                execute_outbound_or_block(
                                    active_dispatcher.as_ref(),
                                    active_room_id.as_deref(),
                                    EventSource::Live,
                                    act,
                                )
                                .await
                            }
                            None => (ModerationStatus::Applied, None),
                        };
                        sync_breaker_snapshot(&active_dispatcher, &ctx.status);
                        record_and_emit_moderation(
                            &ctx.storage,
                            &ctx.bus,
                            ctx.bus.session_id(),
                            EventSource::Live,
                            ctx.auto_tags.troll_strike_threshold,
                            ModerationRecordInput {
                                actor_user_id: "streamer:local".to_owned(),
                                actor_type: ModerationActorType::StreamerUi,
                                target_user_id,
                                action,
                                duration_sec,
                                reason,
                                trigger_message_id: None,
                                status,
                                error_detail,
                            },
                        )
                        .await;
                    }
                    CoreCommand::DisableAuthenticatedSession => {
                        active_dispatcher = None;
                        active_tiktok_creds = None;
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.auth_mode = AuthSessionMode::ReadOnly;
                            guard.circuit_breaker_state = CircuitBreakerState::Closed;
                        }
                        ctx.bus.emit(
                            EventSource::Synthetic,
                            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                subsystem: HealthSubsystem::TikTokIngest,
                                severity: HealthSeverity::Info,
                                code: "AUTH_MODE_DISABLED".to_owned(),
                                message: "Reverted to Read-Only ingestion mode.".to_owned(),
                            })),
                        );
                    }
                    CoreCommand::ConnectObs { host, port } => {
                        if let Some(prev) = active_obs_cancel.take() {
                            prev.cancel();
                        }
                        let obs_cancel = ctx.cancel.child_token();
                        active_obs_cancel = Some(obs_cancel.clone());
                        let (cmd_tx, cmd_rx) = mpsc::channel(OBS_CMD_CHANNEL_CAPACITY);
                        active_obs_cmd_tx = Some(cmd_tx);
                        // Load password from OS keyring if available (never from config.toml).
                        let password = OsKeyringStore::default()
                            .load_obs_password()
                            .ok()
                            .flatten()
                            .map(|p| Zeroizing::new(p.as_str().to_owned()));
                        let cfg = ObsClientConfig {
                            host,
                            port,
                            password,
                            telemetry_interval: Duration::from_secs(1),
                        };
                        let snap = Arc::clone(&ctx.obs_snapshot);
                        let ev_tx = obs_event_tx.clone();
                        child_tasks.spawn(async move {
                            ObsClient::run(cfg, cmd_rx, snap, ev_tx, obs_cancel).await;
                        });
                    }
                    CoreCommand::DisconnectObs => {
                        if let Some(prev) = active_obs_cancel.take() {
                            prev.cancel();
                        }
                        active_obs_cmd_tx = None;
                        if let Ok(mut guard) = ctx.obs_snapshot.write() {
                            guard.connection_state = ObsConnectionState::Disconnected;
                        }
                    }
                    CoreCommand::ObsControl { command } => {
                        if let Some(tx) = &active_obs_cmd_tx {
                            if tx.send(command).await.is_err() {
                                warn!("OBS command channel closed");
                            }
                        } else {
                            warn!("Ignored ObsControl command while OBS is disconnected");
                        }
                    }
                    CoreCommand::UpdateAudioAlias { alias, binding } => {
                        ctx.audio.update_alias(alias.clone(), binding.clone());
                        ctx.os_bindings.audio_aliases.insert(alias, binding);
                        if ctx.storage.mode() == StorageMode::ReadWrite {
                            let _ = write_toml_atomic(&ctx.paths.os_bindings_path(), &ctx.os_bindings);
                        }
                    }
                    CoreCommand::RefreshAudioDevices => {
                        ctx.audio.refresh_devices_and_voices();
                    }
                    CoreCommand::TtsSpeak {
                        alias,
                        voice,
                        text,
                        priority,
                    } => {
                        let _ = ctx.audio.enqueue_tts(alias, voice, &text, priority);
                    }
                    CoreCommand::TtsSkipCurrent => {
                        ctx.audio.skip_current();
                    }
                    CoreCommand::TtsFlushQueue => {
                        let _ = ctx.audio.flush_queue();
                    }
                    CoreCommand::TtsToggleMute => {
                        let _ = ctx.audio.toggle_mute();
                    }
                    CoreCommand::TtsSetDefaultVoice { voice } => {
                        ctx.audio.set_default_voice(voice);
                    }
                    CoreCommand::PlaySfx {
                        alias,
                        file,
                        volume,
                    } => {
                        let _ = ctx.audio.play_sfx(alias, &file, volume);
                    }
                    CoreCommand::SaveRules { rules } => {
                        rule_engine.replace_rules(rules.clone());
                        if let Ok(mut guard) = ctx.rules_cache.write() {
                            *guard = rules.clone();
                        }
                        if ctx.storage.mode() == StorageMode::ReadWrite {
                            let file = RulesFile { rules };
                            if let Err(err) = write_toml_atomic(&ctx.paths.rules_path(), &file) {
                                warn!(error = %err, "Failed persisting ./data/rules.toml");
                            }
                        }
                    }
                    CoreCommand::ToggleRule { rule_id, enabled } => {
                        if rule_engine.set_rule_enabled(&rule_id, enabled) {
                            let rules = rule_engine.rules().to_vec();
                            if let Ok(mut guard) = ctx.rules_cache.write() {
                                *guard = rules.clone();
                            }
                            if ctx.storage.mode() == StorageMode::ReadWrite {
                                let _ = write_toml_atomic(
                                    &ctx.paths.rules_path(),
                                    &RulesFile { rules },
                                );
                            }
                        }
                    }
                    CoreCommand::TestRule { rule_id } => {
                        let actions = rule_engine.test_rule(&rule_id, Utc::now());
                        sync_rule_executions(&rule_engine, &ctx.rule_executions_cache);
                        dispatch_rule_actions(
                            actions,
                            active_obs_cmd_tx.as_ref(),
                            &ctx.audio,
                            addons_handle.as_ref(),
                            &ctx.bus,
                            &ctx.cancel,
                        )
                        .await;
                    }
                    CoreCommand::SetActiveProfile { profile_id } => {
                        if let Some(ev) = profile_engine.set_active_profile_manual(&profile_id) {
                            sync_profile_snapshot(&profile_engine, &ctx.profile_snapshot);
                            emit_profile_switch(&ctx.bus, &ev);
                            if let Some(sup) = &addons_handle {
                                sup.sync_profile_addons(ev.desired_addons);
                            }
                        }
                    }
                    CoreCommand::SetProfileManualLock { locked } => {
                        profile_engine.set_manual_lock(locked);
                        sync_profile_snapshot(&profile_engine, &ctx.profile_snapshot);
                    }
                    CoreCommand::UpdateContextProfiles { profiles } => {
                        profile_engine.update_profiles(profiles);
                        sync_profile_snapshot(&profile_engine, &ctx.profile_snapshot);
                    }
                    CoreCommand::EnableAddon { addon_id } => {
                        if let Some(sup) = &addons_handle {
                            sup.enable_addon(addon_id);
                        }
                    }
                    CoreCommand::DisableAddon { addon_id } => {
                        if let Some(sup) = &addons_handle {
                            sup.disable_addon(addon_id);
                        }
                    }
                    CoreCommand::RestartAddon { addon_id } => {
                        if let Some(sup) = &addons_handle {
                            sup.restart_addon(addon_id);
                        }
                    }
                    CoreCommand::RefreshAddons => {
                        if let Some(sup) = &addons_handle {
                            sup.refresh_addons();
                        }
                    }
                    CoreCommand::UpdateAddonSettings { addon_id, settings } => {
                        if let Some(sup) = &addons_handle {
                            sup.update_settings(addon_id, settings);
                        }
                    }
                    CoreCommand::Shutdown => {
                        ctx.cancel.cancel();
                        break;
                    }
                }
            }
            _ = child_tasks.join_next(), if !child_tasks.is_empty() => {}
        }
    }

    if let Some(active) = recorder.take() {
        let _ = active.finish().await;
    }
    if let Some(prev_cancel) = active_replay_cancel.take() {
        prev_cancel.cancel();
    }
    if let Some(prev_ingest) = active_ingest_cancel.take() {
        prev_ingest.cancel();
    }
    if let Some(prev_obs) = active_obs_cancel.take() {
        prev_obs.cancel();
    }
    while child_tasks.join_next().await.is_some() {}
}

fn is_crm_mutating_event(event: &CoreEvent) -> bool {
    matches!(
        event,
        CoreEvent::Chat(_)
            | CoreEvent::Gift(_)
            | CoreEvent::Follow(_)
            | CoreEvent::LikeBatch(_)
            | CoreEvent::Join(_)
            | CoreEvent::Share(_)
    )
}

fn sync_breaker_snapshot(
    dispatcher: &Option<Arc<ActionDispatcher>>,
    status: &Arc<RwLock<CoreStatusSnapshot>>,
) {
    let cb_state = dispatcher
        .as_ref()
        .map_or(CircuitBreakerState::Closed, |d| d.circuit_breaker_state());
    if let Ok(mut guard) = status.write() {
        guard.circuit_breaker_state = cb_state;
    }
}

fn sync_profile_snapshot(
    profile_engine: &ProfileEngine,
    snapshot: &Arc<RwLock<ProfileStateSnapshot>>,
) {
    if let Ok(mut guard) = snapshot.write() {
        *guard = profile_engine.snapshot();
    }
}

fn sync_rule_executions(
    rule_engine: &RuleEngine,
    cache: &Arc<RwLock<Vec<RuleExecutionRecord>>>,
) {
    if let Ok(mut guard) = cache.write() {
        *guard = rule_engine.recent_executions();
    }
}

fn emit_profile_switch(bus: &EventBus, ev: &crate::profiles::ProfileSwitchEvent) {
    info!(
        profile = %ev.profile_id,
        layout = %ev.layout_name,
        reason = %ev.reason,
        "Context-Aware Profile switched atomically"
    );
    bus.emit(
        EventSource::Synthetic,
        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
            subsystem: HealthSubsystem::ProfileEngine,
            severity: HealthSeverity::Info,
            code: "PROFILE_SWITCHED".to_owned(),
            message: format!(
                "Switched profile to '{}' (layout '{}'): {}",
                ev.profile_id, ev.layout_name, ev.reason
            ),
        })),
    );
}

async fn dispatch_rule_actions(
    actions: Vec<DispatchedRuleAction>,
    obs_cmd_tx: Option<&mpsc::Sender<ObsCommand>>,
    audio: &AudioTtsHandle,
    addons: Option<&AddonSupervisorHandle>,
    bus: &EventBus,
    cancel: &CancellationToken,
) {
    for item in actions {
        match item.action {
            RuleAction::TtsSpeak {
                alias,
                voice,
                template,
                priority,
            } => {
                let _ = audio.enqueue_tts(alias, voice, &template, priority);
            }
            RuleAction::AudioPlaySfx {
                alias,
                file,
                volume,
            } => {
                let _ = audio.play_sfx(alias, &file, volume);
            }
            RuleAction::ObsSwitchScene { scene } => {
                if let Some(tx) = obs_cmd_tx {
                    let _ = tx
                        .send(ObsCommand::SetCurrentProgramScene { scene_name: scene })
                        .await;
                }
            }
            RuleAction::ObsToggleSource {
                scene,
                source,
                visible,
                auto_revert_sec,
            } => {
                if let Some(tx) = obs_cmd_tx {
                    let _ = tx
                        .send(ObsCommand::SetSceneItemEnabled {
                            scene_name: scene.clone(),
                            source_name: source.clone(),
                            enabled: visible,
                        })
                        .await;
                    if let Some(secs) = auto_revert_sec
                        && secs > 0
                    {
                        drop(schedule_obs_source_auto_revert(
                            Duration::from_secs(secs),
                            tx.clone(),
                            scene,
                            source,
                            visible,
                            cancel.child_token(),
                        ));
                    }
                }
            }
            RuleAction::ObsSetMute { input, muted } => {
                if let Some(tx) = obs_cmd_tx {
                    let _ = tx
                        .send(ObsCommand::SetInputMute {
                            input_name: input,
                            muted,
                        })
                        .await;
                }
            }
            RuleAction::AddonDispatch {
                addon_id,
                action,
                params,
            } => {
                if let Some(sup) = addons {
                    sup.dispatch_rule_action(
                        addon_id.clone(),
                        item.rule_id.clone(),
                        action.clone(),
                        params,
                    );
                    bus.emit(
                        EventSource::Synthetic,
                        CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                            subsystem: HealthSubsystem::RuleEngine,
                            severity: HealthSeverity::Info,
                            code: "ADDON_DISPATCH_SENT".to_owned(),
                            message: format!(
                                "Rule '{}' dispatched '{addon_id}.{action}' over IPC.",
                                item.rule_id
                            ),
                        })),
                    );
                } else {
                    warn!(
                        rule_id = %item.rule_id,
                        addon_id = %addon_id,
                        action = %action,
                        "Addon Supervisor unavailable for rule addon_dispatch"
                    );
                }
            }
        }
    }
}

/// Resolves the path to `tiktok_bridge.py` in portable `./data/scripts/`,
/// next to the executable, or in a development checkout's `./scripts/` directory.
fn resolve_python_bridge_script(paths: &DataPaths) -> PathBuf {
    let data_script = paths.python_bridge_script();
    if data_script.is_file() {
        return data_script;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let sibling = exe_dir.join("scripts").join("tiktok_bridge.py");
        if sibling.is_file() {
            return sibling;
        }
    }
    let dev_script = PathBuf::from("scripts").join("tiktok_bridge.py");
    if dev_script.is_file() {
        return dev_script;
    }
    data_script
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use ttl_protocol::{SyntheticEventKind, ViewerSnapshot};
    use ttl_tiktok::MockActionTransport;

    use super::*;

    #[tokio::test]
    async fn kernel_emits_synthetic_events_and_enriches_viewer_crm() {
        let dir = TempDir::new().unwrap();
        let paths = DataPaths::from_root(dir.path());
        let kernel = CoreKernel::start(paths, StorageOpenOptions::default()).unwrap();
        let handle = kernel.handle();
        let mut rx = handle.subscribe();

        handle
            .send_command(CoreCommand::EmitSynthetic {
                kind: SyntheticEventKind::Chat,
            })
            .await
            .unwrap();

        let env = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(env.source, EventSource::Synthetic);
        assert_eq!(env.payload.variant_name(), "Chat");

        let viewer_id = match &env.payload {
            CoreEvent::Chat(chat) => chat.viewer.user_id.clone(),
            _ => panic!("expected Chat"),
        };

        // Add manual tag and custom notes via CoreCommand.
        handle
            .send_command(CoreCommand::AddViewerTag {
                user_id: viewer_id.clone(),
                tag: "Helper".to_owned(),
            })
            .await
            .unwrap();
        handle
            .send_command(CoreCommand::UpdateViewerNotes {
                user_id: viewer_id.clone(),
                notes: "Reliable community member".to_owned(),
            })
            .await
            .unwrap();
        handle
            .send_command(CoreCommand::QueryViewers {
                query: ViewerQuery::default(),
            })
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let profile = handle
            .get_viewer_profile(viewer_id)
            .await
            .unwrap()
            .expect("viewer should exist in CRM after synthetic chat");
        assert_eq!(profile.custom_notes, "Reliable community member");
        assert!(profile.summary.tags.iter().any(|t| t.tag == "Helper"));
        assert!(!handle.crm_cached_viewers().is_empty());

        kernel.shutdown().await;
    }

    #[tokio::test]
    async fn read_only_mode_blocks_outbound_and_authenticated_undo_dispatches_unmute() {
        let dir = TempDir::new().unwrap();
        let paths = DataPaths::from_root(dir.path());
        let kernel = CoreKernel::start(paths, StorageOpenOptions::default()).unwrap();
        let handle = kernel.handle();

        // 1. Default mode is strictly ReadOnly.
        assert_eq!(handle.status_snapshot().auth_mode, AuthSessionMode::ReadOnly);

        // Manual mute in Read-Only mode is recorded as Failed (blocked at runtime boundary).
        let target = ViewerId::new("77701");
        handle
            .storage()
            .upsert_viewer(ViewerSnapshot {
                user_id: target.clone(),
                sec_uid: None,
                username: "spammer".to_owned(),
                display_name: "Spammer".to_owned(),
                is_tiktok_mod: false,
                is_local_mod_whitelisted: false,
                total_coins_gifted: 0,
                message_count: 1,
                tags: Vec::new(),
            })
            .await
            .unwrap();

        handle
            .send_command(CoreCommand::ManualModerationAction {
                target_user_id: target.clone(),
                action: ModerationActionKind::Mute,
                duration_sec: Some(300),
                reason: "Test read-only block".to_owned(),
            })
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let audits = handle.query_moderation_audit(10).await.unwrap();
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].status, ModerationStatus::Failed);

        // 2. Activate Authenticated Mode with MockActionTransport (using minimum 2000ms floor).
        let transport = Arc::new(MockActionTransport::always_ok());
        let dispatcher = Arc::new(ActionDispatcher::with_write_cooldown(
            transport.clone(),
            Duration::from_millis(2000),
            None,
        ));
        handle
            .activate_authenticated_with_dispatcher(AuthBackend::OsKeyring, dispatcher)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(handle.status_snapshot().auth_mode.is_authenticated());

        // 3. Execute manual mute -> Applied + reaches transport.
        handle
            .send_command(CoreCommand::ManualModerationAction {
                target_user_id: target.clone(),
                action: ModerationActionKind::Mute,
                duration_sec: Some(300),
                reason: "Authenticated mute".to_owned(),
            })
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let audits = handle.query_moderation_audit(10).await.unwrap();
        assert_eq!(audits.len(), 2);
        let applied_entry = audits
            .iter()
            .find(|a| a.status == ModerationStatus::Applied)
            .expect("authenticated mute should be Applied");
        let applied_id = applied_entry.audit_id;

        // Wait past the 2000ms outbound write safety cooldown before dispatching UnmuteUser.
        tokio::time::sleep(std::time::Duration::from_millis(2050)).await;

        // 4. Undo moderation action -> marks audit undone and dispatches UnmuteUser.
        handle
            .send_command(CoreCommand::UndoModerationAction {
                audit_id: applied_id,
            })
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let updated = handle
            .storage()
            .get_moderation_audit_entry(applied_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.status, ModerationStatus::Undone);

        let executed = transport.executed_actions();
        assert_eq!(executed.len(), 2);
        assert!(matches!(executed[0], OutboundAction::MuteUser { .. }));
        assert!(matches!(executed[1], OutboundAction::UnmuteUser { .. }));

        kernel.shutdown().await;
    }

    #[tokio::test]
    async fn dynamic_provider_switching_takes_effect_on_next_connect_without_restart() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let dir = TempDir::new().unwrap();
        let paths = DataPaths::from_root(dir.path());
        let kernel = CoreKernel::start(paths.clone(), StorageOpenOptions::default()).unwrap();
        let handle = kernel.handle();
        let mut bus_rx = handle.subscribe();

        // Kernel starts in DirectLocal mode by default.
        assert_eq!(
            handle.status_snapshot().signer_mode,
            TikTokSignerMode::DirectLocal
        );

        // Spawn a local mock CustomSigner HTTP server (loopback endpoints skip TikTok web
        // pre-resolution so this test stays 100% deterministic and offline) that responds with
        // HTTP 404 so we can verify ConnectTikTok hits the new provider immediately with the
        // stored API key and logs `[TIKTOK_SIGNING] ... via CustomSigner`.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let signer_addr = listener.local_addr().unwrap();
        let signer_url = format!("http://{signer_addr}/sign");

        let mock_signer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = br#"{"code":404,"message":"Route /sign DNE"}"#;
            let resp = format!(
                "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
            let _ = socket.shutdown().await;
            req
        });

        // Switch provider dynamically from DirectLocal -> CustomSigner without restarting kernel.
        handle
            .try_set_signer_api_key(Some(SignerApiKey::new("dynamic_signer_key_99".to_owned())))
            .unwrap();
        handle
            .send_command(CoreCommand::UpdateSignerSettings {
                mode: TikTokSignerMode::CustomSigner,
                signer_url: signer_url.clone(),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;

        let snap = handle.status_snapshot();
        assert_eq!(snap.signer_mode, TikTokSignerMode::CustomSigner);
        assert_eq!(snap.signer_url, signer_url);
        assert!(snap.has_signer_api_key);

        // Verify atomic persistence to ./data/config.toml (and zero API key leakage).
        let persisted: AppConfig = load_or_default_toml(&paths.config_path()).unwrap();
        assert_eq!(persisted.signer_mode, TikTokSignerMode::CustomSigner);
        assert_eq!(persisted.signer_url, signer_url);
        let raw_toml = std::fs::read_to_string(paths.config_path()).unwrap();
        assert!(!raw_toml.contains("dynamic_signer_key_99"));

        // Connect immediately without restarting kernel.
        handle
            .send_command(CoreCommand::ConnectTikTok {
                room_handle: "@g4p_".to_owned(),
            })
            .await
            .unwrap();

        let captured_req = tokio::time::timeout(Duration::from_secs(5), mock_signer)
            .await
            .expect("CustomSigner mock server should be hit on next Connect")
            .unwrap();
        assert!(
            captured_req.starts_with("GET /sign?") && captured_req.contains("unique_id=g4p_"),
            "unexpected request: {captured_req}"
        );
        assert!(
            captured_req
                .to_ascii_lowercase()
                .contains("x-api-key: dynamic_signer_key_99"),
            "expected API key header in request"
        );

        // Verify Event Bus emitted [TIKTOK_SIGNING] mentioning CustomSigner and [TIKTOK_SIGNER_HTTP_ERROR].
        let mut saw_signing_custom = false;
        let mut saw_http_error = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline && !(saw_signing_custom && saw_http_error) {
            if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(300), bus_rx.recv()).await
                && let CoreEvent::SystemHealth(health) = &env.payload
            {
                if health.code == "TIKTOK_SIGNING" && health.message.contains("via CustomSigner") {
                    saw_signing_custom = true;
                }
                if health.code == "TIKTOK_SIGNER_HTTP_ERROR" && health.message.contains("404") {
                    saw_http_error = true;
                }
            }
        }
        assert!(
            saw_signing_custom,
            "expected TIKTOK_SIGNING health event to include 'via CustomSigner'"
        );
        assert!(
            saw_http_error,
            "expected TIKTOK_SIGNER_HTTP_ERROR health event with HTTP 404"
        );

        kernel.shutdown().await;
    }

    #[tokio::test]
    async fn python_bridge_ndjson_comment_and_gift_populate_sqlite_crm_and_snapshot() {
        let dir = TempDir::new().unwrap();
        let paths = DataPaths::from_root(dir.path());
        let script_path = paths.python_bridge_script();
        std::fs::create_dir_all(script_path.parent().unwrap()).unwrap();
        std::fs::write(
            &script_path,
            r#"import json, sys, time
def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
emit({"type": "status", "connected": True, "room_id": "744999111222", "text": "Connected to @demo"})
emit({"type": "comment", "user_id": "bridge_alice", "numeric_id": "9001001", "nickname": "Bridge Alice", "text": "Hola desde PythonBridge!", "msg_id": "m_bridge_1"})
emit({"type": "gift", "user_id": "bridge_alice", "numeric_id": "9001001", "nickname": "Bridge Alice", "gift": "Rose", "gift_id": "5655", "coins": 5, "repeat_count": 3, "repeat_end": True, "msg_id": "m_bridge_2"})
time.sleep(10)
"#,
        )
        .unwrap();

        let kernel = CoreKernel::start(paths, StorageOpenOptions::default()).unwrap();
        let handle = kernel.handle();

        handle
            .send_command(CoreCommand::UpdateSignerSettings {
                mode: TikTokSignerMode::PythonBridge,
                signer_url: String::new(),
            })
            .await
            .unwrap();
        handle
            .send_command(CoreCommand::ConnectTikTok {
                room_handle: "@demo".to_owned(),
            })
            .await
            .unwrap();

        // Poll crm_cached_viewers() until both comment (1 msg) and gift (15 coins) are synced.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        let mut found = None;
        while tokio::time::Instant::now() < deadline {
            let cached = handle.crm_cached_viewers();
            if let Some(v) = cached
                .into_iter()
                .find(|v| v.user_id.as_str() == "9001001" && v.total_coins_gifted == 15)
            {
                found = Some(v);
                break;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }

        let viewer = found.expect("PythonBridge comment + gift should upsert viewer into CRM cache");
        assert_eq!(viewer.username, "bridge_alice");
        assert_eq!(viewer.display_name, "Bridge Alice");
        assert_eq!(viewer.message_count, 1);
        assert_eq!(viewer.total_coins_gifted, 15);

        // Verify persisted SQLite row matches the snapshot.
        let queried = handle.query_viewers(ViewerQuery::default()).await.unwrap();
        let db_viewer = queried
            .iter()
            .find(|v| v.user_id.as_str() == "9001001")
            .expect("viewer must be persisted in SQLite CRM");
        assert_eq!(db_viewer.username, "bridge_alice");
        assert_eq!(db_viewer.message_count, 1);
        assert_eq!(db_viewer.total_coins_gifted, 15);

        handle
            .send_command(CoreCommand::DisconnectTikTok)
            .await
            .unwrap();
        kernel.shutdown().await;
    }
}
