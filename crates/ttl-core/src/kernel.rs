//! Headless microkernel orchestrator with cooperative shutdown via
//! `CancellationToken` + `JoinSet`, Stages 1–5 event pipeline, and gated
//! authenticated outbound actions (`R.01`, `R.02`, `R.08`).

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use chrono::Utc;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use ttl_automod::AutoModEngine;
use ttl_protocol::{
    AuthBackend, AuthSessionMode, AutoModConfig, AutoModMode, CircuitBreakerState, ConnectionState,
    CoreCommand, CoreEvent, CrmAutoTagConfig, CustomCommandConfig, EventEnvelope, EventSource,
    HealthSeverity, HealthSubsystem, ModerationActionEvent, ModerationActionKind,
    ModerationActorType, ModerationAuditEntry, ModerationStatus, OutboundAction, StorageMode,
    SystemHealthEvent, TagSource, ViewerId, ViewerProfile, ViewerQuery, ViewerSummary,
};
use ttl_storage::{
    AppConfig, DataPaths, OsBindings, StorageDiagnostics, StorageHandle, StorageOpenOptions,
    TikTokCredentials, load_or_default_toml, write_toml_atomic,
};
use ttl_tiktok::{
    ActionDispatcher, AuthSessionCookies, HttpActionTransport, HttpSignatureProvider, IngestConfig,
    IngestSession, SignatureProvider,
};

use crate::bus::EventBus;
use crate::error::{CoreError, CoreResult};
use crate::pipeline::{
    ModerationRecordInput, PipelineModContext, enrich_event_with_crm, execute_outbound_or_block,
    record_and_emit_moderation, run_automod_pipeline,
};
use crate::recorder::SessionRecorder;
use crate::replayer::SessionReplayer;
use crate::synthetic::SyntheticEmitter;

/// Bounded inbound command channel capacity (SRS 4.2).
pub const COMMAND_CHANNEL_CAPACITY: usize = 256;
const INGEST_EVENT_CHANNEL_CAPACITY: usize = 512;
const AUTH_CHANNEL_CAPACITY: usize = 8;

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
    /// Currently configured HTTP signer endpoint URL.
    pub signer_url: String,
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
}

/// Cheaply cloneable handle used by `ttl-app` or CLI tools to interact with `ttl-core`.
#[derive(Debug, Clone)]
pub struct CoreHandle {
    bus: EventBus,
    command_tx: mpsc::Sender<CoreCommand>,
    auth_tx: mpsc::Sender<AuthActivationRequest>,
    storage: StorageHandle,
    diagnostics: StorageDiagnostics,
    startup_alerts: Arc<Vec<SystemHealthEvent>>,
    status: Arc<RwLock<CoreStatusSnapshot>>,
    crm_cache: Arc<RwLock<Vec<ViewerSummary>>>,
    cancel: CancellationToken,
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
        let os_bindings: OsBindings = load_or_default_toml(&paths.os_bindings_path())?;

        // Persist default files on first writable run so ./data/ is immediately inspectable.
        if storage_startup.handle.mode() == StorageMode::ReadWrite {
            if !paths.config_path().exists() {
                let _ = write_toml_atomic(&paths.config_path(), &config);
            }
            if !paths.os_bindings_path().exists() {
                let _ = write_toml_atomic(&paths.os_bindings_path(), &os_bindings);
            }
        }

        let bus = EventBus::new();
        let (command_tx, command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (auth_tx, auth_rx) = mpsc::channel(AUTH_CHANNEL_CAPACITY);
        let cancel = CancellationToken::new();
        let status = Arc::new(RwLock::new(CoreStatusSnapshot {
            signer_url: config.signer_url.clone(),
            automod_mode: config.automod.mode,
            ..CoreStatusSnapshot::default()
        }));
        let crm_cache = Arc::new(RwLock::new(Vec::new()));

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
            signer_url: config.signer_url.clone(),
            custom_signer,
            ingest_config,
            status,
            crm_cache,
            cancel,
        };
        tasks.spawn(async move {
            run_command_router(router_ctx, command_rx, auth_rx).await;
        });

        Ok(Self {
            handle,
            config,
            os_bindings,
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

    /// Cooperatively cancels all tasks, awaits `JoinSet` drainage, and closes SQLite.
    pub async fn shutdown(mut self) {
        info!("Shutting down CoreKernel");
        self.handle.cancel.cancel();
        while let Some(joined) = self.tasks.join_next().await {
            if let Err(err) = joined {
                warn!(error = %err, "Background task exited abnormally during shutdown");
            }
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
    signer_url: String,
    custom_signer: Option<Arc<dyn SignatureProvider>>,
    ingest_config: IngestConfig,
    status: Arc<RwLock<CoreStatusSnapshot>>,
    crm_cache: Arc<RwLock<Vec<ViewerSummary>>>,
    cancel: CancellationToken,
}

async fn run_command_router(
    mut ctx: RouterContext,
    mut command_rx: mpsc::Receiver<CoreCommand>,
    mut auth_rx: mpsc::Receiver<AuthActivationRequest>,
) {
    let mut emitter = SyntheticEmitter::new();
    let mut automod = AutoModEngine::new(ctx.automod_config.clone(), ctx.custom_commands.clone());
    let mut recorder: Option<SessionRecorder> = None;
    let mut active_replay_cancel: Option<CancellationToken> = None;
    let mut active_ingest_cancel: Option<CancellationToken> = None;
    let mut active_dispatcher: Option<Arc<ActionDispatcher>> = None;
    let mut child_tasks: JoinSet<()> = JoinSet::new();
    let mut bus_rx = ctx.bus.subscribe();

    let (ingest_tx, mut ingest_rx) = mpsc::channel::<CoreEvent>(INGEST_EVENT_CHANNEL_CAPACITY);
    let (state_tx, mut state_rx) = watch::channel(ConnectionState::Disconnected);
    let mut active_room_handle = "@creator".to_owned();
    let mut active_room_id: Option<String> = None;
    let mut last_crm_query = ViewerQuery::default();
    let session_started_at = Utc::now();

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
            Ok(()) = state_rx.changed() => {
                let latest = state_rx.borrow().clone();
                if let ConnectionState::Connected { ref room_id, .. } = latest {
                    active_room_id = room_id.clone();
                } else if matches!(latest, ConnectionState::Disconnected) {
                    active_room_id = None;
                }
                if let Ok(mut guard) = ctx.status.write() {
                    guard.connection_state = latest;
                    guard.active_room_id = active_room_id.clone();
                }
            }
            Some(auth_req) = auth_rx.recv() => {
                let (backend, dispatcher) = match auth_req {
                    AuthActivationRequest::WithCredentials { backend, creds } => {
                        let cookies = AuthSessionCookies::new(
                            creds.session_id.clone(),
                            creds.tt_target_idc.clone(),
                        );
                        let transport = Arc::new(HttpActionTransport::new(cookies));
                        let dispatcher = Arc::new(ActionDispatcher::new(
                            transport,
                            Some(ingest_tx.clone()),
                        ));
                        (backend, dispatcher)
                    }
                    AuthActivationRequest::WithCustomDispatcher { backend, dispatcher } => {
                        (backend, dispatcher)
                    }
                };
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
            Some(raw_live_event) = ingest_rx.recv() => {
                // Keep CircuitBreaker status snapshot synced whenever health events arrive.
                sync_breaker_snapshot(&active_dispatcher, &ctx.status);

                // Stage 2: CRM Enrichment
                let enriched = enrich_event_with_crm(
                    &ctx.storage,
                    ctx.bus.session_id(),
                    &active_room_handle,
                    EventSource::Live,
                    &ctx.auto_tags,
                    raw_live_event,
                )
                .await;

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

                        let signer: Arc<dyn SignatureProvider> = ctx
                            .custom_signer
                            .clone()
                            .unwrap_or_else(|| Arc::new(HttpSignatureProvider::new(ctx.signer_url.clone(), None)));
                        let ev_tx = ingest_tx.clone();
                        let st_tx = state_tx.clone();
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
                    CoreCommand::DisconnectTikTok => {
                        if let Some(prev) = active_ingest_cancel.take() {
                            prev.cancel();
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
                            let enriched = enrich_event_with_crm(
                                &ctx.storage,
                                ctx.bus.session_id(),
                                &active_room_handle,
                                EventSource::Synthetic,
                                &ctx.auto_tags,
                                payload,
                            )
                            .await;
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

                        let bus_clone = ctx.bus.clone();
                        let status_clone = Arc::clone(&ctx.status);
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
                        });
                    }
                    CoreCommand::StopReplay => {
                        if let Some(prev_cancel) = active_replay_cancel.take() {
                            prev_cancel.cancel();
                        }
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.replaying_path = None;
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
    while child_tasks.join_next().await.is_some() {}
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

        // 2. Activate Authenticated Mode with MockActionTransport.
        let transport = Arc::new(MockActionTransport::always_ok());
        let dispatcher = Arc::new(ActionDispatcher::new(transport.clone(), None));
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
}
