//! Headless microkernel orchestrator with cooperative shutdown via
//! `CancellationToken` + `JoinSet`.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use ttl_protocol::{
    CoreCommand, CoreEvent, EventEnvelope, EventSource, HealthSeverity, HealthSubsystem,
    StorageMode, SystemHealthEvent,
};
use ttl_storage::{
    AppConfig, DataPaths, OsBindings, StorageDiagnostics, StorageHandle, StorageOpenOptions,
    load_or_default_toml, write_toml_atomic,
};

use crate::bus::EventBus;
use crate::error::{CoreError, CoreResult};
use crate::recorder::SessionRecorder;
use crate::replayer::SessionReplayer;
use crate::synthetic::SyntheticEmitter;

/// Bounded inbound command channel capacity (SRS 4.2).
pub const COMMAND_CHANNEL_CAPACITY: usize = 256;

/// Live snapshot of microkernel recording/replay status for UI polling without blocking.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CoreStatusSnapshot {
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

    /// Returns the current recording/replay status snapshot without blocking async tasks.
    #[must_use]
    pub fn status_snapshot(&self) -> CoreStatusSnapshot {
        self.status
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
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
    /// Boots the headless microkernel: resolves `./data/`, loads portable config
    /// and OS bindings, opens the dual-boot safe SQLite actor, and spawns the
    /// Event Bus command router inside a `JoinSet`.
    pub fn start(paths: DataPaths, storage_options: StorageOpenOptions) -> CoreResult<Self> {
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
        let status = Arc::new(RwLock::new(CoreStatusSnapshot::default()));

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
            cancel: cancel.clone(),
        };

        let mut tasks = JoinSet::new();
        let router_cancel = cancel;
        let router_paths = paths;
        let router_mode = storage_startup.handle.mode();
        tasks.spawn(async move {
            run_command_router(
                bus,
                command_rx,
                router_paths,
                router_mode,
                status,
                router_cancel,
            )
            .await;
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

async fn run_command_router(
    bus: EventBus,
    mut command_rx: mpsc::Receiver<CoreCommand>,
    paths: DataPaths,
    storage_mode: StorageMode,
    status: Arc<RwLock<CoreStatusSnapshot>>,
    cancel: CancellationToken,
) {
    let mut emitter = SyntheticEmitter::new();
    let mut recorder: Option<SessionRecorder> = None;
    let mut active_replay_cancel: Option<CancellationToken> = None;
    let mut replay_tasks: JoinSet<()> = JoinSet::new();
    let mut bus_rx = bus.subscribe();

    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                break;
            }
            recv_res = bus_rx.recv() => {
                match recv_res {
                    Ok(envelope) => {
                        if let Some(rec) = recorder.as_mut() {
                            if let Err(err) = rec.record_event(&envelope).await {
                                error!(error = %err, "Failed writing event to session recorder");
                            } else if let Ok(mut guard) = status.write() {
                                guard.recorded_events = rec.recorded_events();
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "Recorder subscriber lagged behind EventBus");
                        bus.emit(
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
                    CoreCommand::EmitSynthetic { kind } => {
                        for payload in emitter.generate(kind) {
                            bus.emit(EventSource::Synthetic, payload);
                        }
                    }
                    CoreCommand::StartRecording { room_handle } => {
                        if storage_mode == StorageMode::ReadOnlyDegraded {
                            bus.emit(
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
                        match SessionRecorder::start(&paths.sessions_dir(), bus.session_id(), room_handle).await {
                            Ok(new_rec) => {
                                let file_path = new_rec.file_path().to_path_buf();
                                info!(path = %file_path.display(), "Session recording started");
                                if let Ok(mut guard) = status.write() {
                                    guard.recording_path = Some(file_path.clone());
                                    guard.recorded_events = 0;
                                }
                                recorder = Some(new_rec);
                                bus.emit(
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
                                bus.emit(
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
                                    if let Ok(mut guard) = status.write() {
                                        guard.recording_path = None;
                                        guard.recorded_events = count;
                                    }
                                    bus.emit(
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
                        let replay_cancel = cancel.child_token();
                        active_replay_cancel = Some(replay_cancel.clone());

                        let path = PathBuf::from(file_path);
                        if let Ok(mut guard) = status.write() {
                            guard.replaying_path = Some(path.clone());
                        }

                        let bus_clone = bus.clone();
                        let status_clone = Arc::clone(&status);
                        replay_tasks.spawn(async move {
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
                        if let Ok(mut guard) = status.write() {
                            guard.replaying_path = None;
                        }
                    }
                    CoreCommand::Shutdown => {
                        cancel.cancel();
                        break;
                    }
                }
            }
            _ = replay_tasks.join_next(), if !replay_tasks.is_empty() => {}
        }
    }

    if let Some(active) = recorder.take() {
        let _ = active.finish().await;
    }
    if let Some(prev_cancel) = active_replay_cancel.take() {
        prev_cancel.cancel();
    }
    while replay_tasks.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use ttl_protocol::SyntheticEventKind;

    use super::*;

    #[tokio::test]
    async fn kernel_emits_synthetic_events_and_shuts_down_cleanly() {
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

        kernel.shutdown().await;
    }
}
