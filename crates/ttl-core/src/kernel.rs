//! Headless microkernel orchestrator with cooperative shutdown via
//! `CancellationToken` + `JoinSet`.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use ttl_protocol::{
    ConnectionState, CoreCommand, CoreEvent, CrmAutoTagConfig, EventEnvelope, EventSource,
    HealthSeverity, HealthSubsystem, StorageMode, SystemHealthEvent, TagSource, ViewerId,
    ViewerProfile, ViewerQuery, ViewerSummary,
};
use ttl_storage::{
    AppConfig, DataPaths, OsBindings, StorageDiagnostics, StorageHandle, StorageOpenOptions,
    load_or_default_toml, write_toml_atomic,
};
use ttl_tiktok::{HttpSignatureProvider, IngestConfig, IngestSession, SignatureProvider};

use crate::bus::EventBus;
use crate::error::{CoreError, CoreResult};
use crate::pipeline::enrich_event_with_crm;
use crate::recorder::SessionRecorder;
use crate::replayer::SessionReplayer;
use crate::synthetic::SyntheticEmitter;

/// Bounded inbound command channel capacity (SRS 4.2).
pub const COMMAND_CHANNEL_CAPACITY: usize = 256;
const INGEST_EVENT_CHANNEL_CAPACITY: usize = 512;

/// Live snapshot of microkernel ingestion, recording, and replay status for
/// non-blocking UI polling.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CoreStatusSnapshot {
    /// Active TikTok Live connection lifecycle state.
    pub connection_state: ConnectionState,
    /// Room handle of the active or most recent TikTok Live session.
    pub active_room_handle: Option<String>,
    /// Currently configured HTTP signer endpoint URL.
    pub signer_url: String,
    /// Active `.jsonl` recording path if recording is currently running.
    pub recording_path: Option<PathBuf>,
    /// Number of events written to the active recording.
    pub recorded_events: u64,
    /// Active `.jsonl` replay file path if replay is currently running.
    pub replaying_path: Option<PathBuf>,
}

/// Cheaply cloneable handle used by `ttl-app` or CLI tools to interact with `ttl-core`.
#[derive(Debug, Clone)]
pub struct CoreHandle {
    bus: EventBus,
    command_tx: mpsc::Sender<CoreCommand>,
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

    /// Returns the current ingestion/recording/replay status snapshot without blocking.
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
    /// configured from `./data/config.toml`.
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
        let cancel = CancellationToken::new();
        let status = Arc::new(RwLock::new(CoreStatusSnapshot {
            signer_url: config.signer_url.clone(),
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
            signer_url: config.signer_url.clone(),
            custom_signer,
            ingest_config,
            status,
            crm_cache,
            cancel,
        };
        tasks.spawn(async move {
            run_command_router(router_ctx, command_rx).await;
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
    signer_url: String,
    custom_signer: Option<Arc<dyn SignatureProvider>>,
    ingest_config: IngestConfig,
    status: Arc<RwLock<CoreStatusSnapshot>>,
    crm_cache: Arc<RwLock<Vec<ViewerSummary>>>,
    cancel: CancellationToken,
}

async fn run_command_router(mut ctx: RouterContext, mut command_rx: mpsc::Receiver<CoreCommand>) {
    let mut emitter = SyntheticEmitter::new();
    let mut recorder: Option<SessionRecorder> = None;
    let mut active_replay_cancel: Option<CancellationToken> = None;
    let mut active_ingest_cancel: Option<CancellationToken> = None;
    let mut child_tasks: JoinSet<()> = JoinSet::new();
    let mut bus_rx = ctx.bus.subscribe();

    let (ingest_tx, mut ingest_rx) = mpsc::channel::<CoreEvent>(INGEST_EVENT_CHANNEL_CAPACITY);
    let (state_tx, mut state_rx) = watch::channel(ConnectionState::Disconnected);
    let mut active_room_handle = "@creator".to_owned();
    let mut last_crm_query = ViewerQuery::default();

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
                if let Ok(mut guard) = ctx.status.write() {
                    guard.connection_state = latest;
                }
            }
            Some(raw_live_event) = ingest_rx.recv() => {
                // Stage 2: CRM Enrichment before Event Bus broadcast & .jsonl recording.
                let enriched = enrich_event_with_crm(
                    &ctx.storage,
                    ctx.bus.session_id(),
                    &active_room_handle,
                    EventSource::Live,
                    &ctx.auto_tags,
                    raw_live_event,
                )
                .await;
                ctx.bus.emit(EventSource::Live, enriched);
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
                        let session = IngestSession::new_read_only(ctx.ingest_config.clone());
                        let ev_tx = ingest_tx.clone();
                        let st_tx = state_tx.clone();
                        child_tasks.spawn(async move {
                            session.run(room_handle, signer, ev_tx, st_tx, ingest_cancel).await;
                        });
                    }
                    CoreCommand::DisconnectTikTok => {
                        if let Some(prev) = active_ingest_cancel.take() {
                            prev.cancel();
                        }
                        let _ = state_tx.send(ConnectionState::Disconnected);
                        if let Ok(mut guard) = ctx.status.write() {
                            guard.connection_state = ConnectionState::Disconnected;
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
                            ctx.bus.emit(EventSource::Synthetic, enriched);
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

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use ttl_protocol::SyntheticEventKind;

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

        // Wait briefly for command router to process CRM commands.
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
}
