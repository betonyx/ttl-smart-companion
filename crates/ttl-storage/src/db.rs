//! Dual-boot safe SQLite single-writer actor thread.
//!
//! All synchronous `rusqlite` calls execute exclusively on a dedicated OS thread
//! behind a bounded `tokio::sync::mpsc` channel so Tokio worker threads and the
//! UI thread never block on disk I/O.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use chrono::Utc;
use rusqlite::{Connection, OpenFlags, params};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};
use ttl_protocol::{
    EventSource, HealthSeverity, HealthSubsystem, ModerationAuditEntry, StorageMode,
    SystemHealthEvent, TagSource, ViewerId, ViewerProfile, ViewerQuery, ViewerSnapshot,
    ViewerSummary,
};
use uuid::Uuid;

use crate::crm::{self, ViewerEventUpdate};
use crate::error::{StorageError, StorageResult};
use crate::migrations::{LATEST_SCHEMA_VERSION, MIGRATION_V1_SQL};
use crate::moderation;
use crate::paths::DataPaths;

const ACTOR_CHANNEL_CAPACITY: usize = 128;
const MAX_RETAINED_BACKUPS: usize = 5;

/// Startup configuration options for opening the SQLite actor.
#[derive(Debug, Clone, Default)]
pub struct StorageOpenOptions {
    /// Forces the startup `.write_probe` to behave as if the filesystem were
    /// mounted read-only (useful for deterministic testing on platforms where
    /// directory permission bits behave differently).
    pub simulate_dirty_mount: bool,
}

/// Snapshot of SQLite runtime pragmas and storage health.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageDiagnostics {
    /// Active storage operating mode (`ReadWrite` or `ReadOnlyDegraded`).
    pub mode: StorageMode,
    /// Active SQLite `journal_mode` (`truncate` or `delete`, never `wal`).
    pub journal_mode: String,
    /// Active SQLite `synchronous` level (`2` = FULL).
    pub synchronous: i64,
    /// Whether `PRAGMA foreign_keys` is enabled.
    pub foreign_keys: bool,
    /// Applied migration version from `schema_migrations`.
    pub schema_version: u32,
    /// Resolved root `./data/` path.
    pub data_dir: PathBuf,
    /// Path to `ttl.db`.
    pub db_path: PathBuf,
}

/// Summary row for a recorded or live session stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    /// Session UUID.
    pub session_id: Uuid,
    /// Room handle (e.g. `@creator`).
    pub room_handle: String,
    /// RFC 3339 UTC start time.
    pub started_at_utc: String,
    /// Optional RFC 3339 UTC end time.
    pub ended_at_utc: Option<String>,
    /// Event source (`live`, `replay`, or `synthetic`).
    pub source: EventSource,
    /// Total chat messages recorded.
    pub total_messages: u64,
    /// Total coins recorded.
    pub total_coins: u64,
}

/// Result returned when initializing the SQLite storage actor.
#[derive(Debug)]
pub struct StorageStartup {
    /// Async handle for communicating with the dedicated SQLite actor thread.
    pub handle: StorageHandle,
    /// Initial diagnostics snapshot.
    pub diagnostics: StorageDiagnostics,
    /// Startup health alerts (e.g. `DIRTY_MOUNT_READ_ONLY`, `DB_INTEGRITY_FAILED`).
    pub startup_alerts: Vec<SystemHealthEvent>,
}

enum StorageRequest {
    GetDiagnostics {
        reply: oneshot::Sender<StorageResult<StorageDiagnostics>>,
    },
    RecordSession {
        session: SessionRecord,
        reply: oneshot::Sender<StorageResult<()>>,
    },
    UpsertViewer {
        viewer: ViewerSnapshot,
        reply: oneshot::Sender<StorageResult<()>>,
    },
    EnrichViewerEvent {
        update: Box<ViewerEventUpdate>,
        reply: oneshot::Sender<StorageResult<ViewerSnapshot>>,
    },
    UpdateViewerNotes {
        user_id: ViewerId,
        notes: String,
        reply: oneshot::Sender<StorageResult<()>>,
    },
    AddViewerTag {
        user_id: ViewerId,
        tag: String,
        source: TagSource,
        reply: oneshot::Sender<StorageResult<()>>,
    },
    RemoveViewerTag {
        user_id: ViewerId,
        tag: String,
        reply: oneshot::Sender<StorageResult<()>>,
    },
    QueryViewers {
        query: ViewerQuery,
        reply: oneshot::Sender<StorageResult<Vec<ViewerSummary>>>,
    },
    GetViewerProfile {
        user_id: ViewerId,
        reply: oneshot::Sender<StorageResult<Option<ViewerProfile>>>,
    },
    ListSessions {
        limit: u32,
        reply: oneshot::Sender<StorageResult<Vec<SessionRecord>>>,
    },
    InsertModerationAudit {
        entry: Box<ModerationAuditEntry>,
        troll_strike_threshold: u64,
        reply: oneshot::Sender<StorageResult<bool>>,
    },
    QueryModerationAudit {
        limit: u32,
        reply: oneshot::Sender<StorageResult<Vec<ModerationAuditEntry>>>,
    },
    GetModerationAuditEntry {
        audit_id: Uuid,
        reply: oneshot::Sender<StorageResult<Option<ModerationAuditEntry>>>,
    },
    MarkModerationUndone {
        audit_id: Uuid,
        reply: oneshot::Sender<StorageResult<bool>>,
    },
    SetLocalModWhitelist {
        user_id: ViewerId,
        whitelisted: bool,
        reply: oneshot::Sender<StorageResult<()>>,
    },
    ListWhitelistedMods {
        reply: oneshot::Sender<StorageResult<Vec<ViewerSummary>>>,
    },
    SetViewerAddonMeta {
        user_id: ViewerId,
        addon_id: String,
        meta_key: String,
        meta_value_json: String,
        reply: oneshot::Sender<StorageResult<()>>,
    },
    GetViewerAddonMeta {
        user_id: ViewerId,
        addon_id: String,
        meta_key: String,
        reply: oneshot::Sender<StorageResult<Option<String>>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Cheaply cloneable async handle to the single-writer SQLite actor.
#[derive(Debug, Clone)]
pub struct StorageHandle {
    tx: mpsc::Sender<StorageRequest>,
    mode: StorageMode,
    paths: DataPaths,
}

impl StorageHandle {
    /// Opens the portable SQLite database with startup dirty-mount probe,
    /// non-WAL pragma enforcement, `PRAGMA quick_check`, pre-migration backups,
    /// and forward-only migration v1, spawning the dedicated OS writer thread.
    pub fn open(paths: DataPaths, options: StorageOpenOptions) -> StorageResult<StorageStartup> {
        let mut startup_alerts = Vec::new();
        let writable = if options.simulate_dirty_mount {
            false
        } else {
            run_write_probe(&paths)
        };

        let (conn_opt, mode, diagnostics) = if writable {
            paths.ensure_directories()?;
            let db_path = paths.db_path();
            let conn = Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;

            let journal_mode = enforce_dual_boot_pragmas(&conn)?;
            run_integrity_check(&conn, &paths, &mut startup_alerts)?;
            apply_migrations(&conn, &paths)?;
            let diagnostics = read_diagnostics(&conn, StorageMode::ReadWrite, &journal_mode, &paths)?;

            startup_alerts.push(SystemHealthEvent {
                subsystem: HealthSubsystem::Storage,
                severity: HealthSeverity::Info,
                code: "STORAGE_READY".to_owned(),
                message: format!(
                    "SQLite initialized (journal_mode={}, schema=v{})",
                    diagnostics.journal_mode, diagnostics.schema_version
                ),
            });

            (Some(conn), StorageMode::ReadWrite, diagnostics)
        } else {
            warn!(
                data_dir = %paths.root().display(),
                "Write probe failed; entering StorageMode::ReadOnlyDegraded"
            );
            startup_alerts.push(SystemHealthEvent {
                subsystem: HealthSubsystem::Storage,
                severity: HealthSeverity::Degraded,
                code: "DIRTY_MOUNT_READ_ONLY".to_owned(),
                message: format!(
                    "Portable data directory '{}' is not writable; running in read-only degraded mode.",
                    paths.root().display()
                ),
            });

            let db_path = paths.db_path();
            let conn_opt = if db_path.exists() {
                match Connection::open_with_flags(
                    &db_path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                ) {
                    Ok(conn) => Some(conn),
                    Err(err) => {
                        warn!(error = %err, "Could not open existing ttl.db read-only");
                        None
                    }
                }
            } else {
                None
            };

            let diagnostics = match &conn_opt {
                Some(conn) => {
                    let jm = query_string_pragma(conn, "journal_mode")
                        .unwrap_or_else(|_| "read_only".to_owned());
                    read_diagnostics(conn, StorageMode::ReadOnlyDegraded, &jm, &paths)
                        .unwrap_or_else(|_| StorageDiagnostics {
                            mode: StorageMode::ReadOnlyDegraded,
                            journal_mode: jm,
                            synchronous: 2,
                            foreign_keys: true,
                            schema_version: 0,
                            data_dir: paths.root().to_path_buf(),
                            db_path: paths.db_path(),
                        })
                }
                None => StorageDiagnostics {
                    mode: StorageMode::ReadOnlyDegraded,
                    journal_mode: "unavailable".to_owned(),
                    synchronous: 0,
                    foreign_keys: false,
                    schema_version: 0,
                    data_dir: paths.root().to_path_buf(),
                    db_path: paths.db_path(),
                },
            };

            (conn_opt, StorageMode::ReadOnlyDegraded, diagnostics)
        };

        let (tx, rx) = mpsc::channel(ACTOR_CHANNEL_CAPACITY);
        let actor_paths = paths.clone();
        let _thread: JoinHandle<()> = std::thread::Builder::new()
            .name("ttl-sqlite-writer".to_owned())
            .spawn(move || run_actor_loop(conn_opt, mode, actor_paths, rx))
            .map_err(|source| StorageError::Io {
                path: paths.db_path(),
                source,
            })?;

        Ok(StorageStartup {
            handle: Self { tx, mode, paths },
            diagnostics,
            startup_alerts,
        })
    }

    /// Returns the operating mode detected at startup.
    #[must_use]
    pub const fn mode(&self) -> StorageMode {
        self.mode
    }

    /// Returns the resolved portable data paths.
    #[must_use]
    pub fn paths(&self) -> &DataPaths {
        &self.paths
    }

    /// Queries live SQLite diagnostics from the actor thread.
    pub async fn diagnostics(&self) -> StorageResult<StorageDiagnostics> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::GetDiagnostics { reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Inserts or updates a session record in `sessions`.
    pub async fn record_session(&self, session: SessionRecord) -> StorageResult<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::RecordSession { session, reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Upserts a viewer record in `viewers` keyed strictly by immutable `user_id`.
    pub async fn upsert_viewer(&self, viewer: ViewerSnapshot) -> StorageResult<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::UpsertViewer { viewer, reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Upserts/enriches a viewer interaction in the CRM, accounting coins strictly on
    /// `EventSource::Live` settled gifts and never mutating DB state on `EventSource::Replay`.
    pub async fn enrich_viewer_event(
        &self,
        update: ViewerEventUpdate,
    ) -> StorageResult<ViewerSnapshot> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::EnrichViewerEvent {
                update: Box::new(update),
                reply,
            })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Updates the editable `custom_notes` field for a viewer in SQLite.
    pub async fn update_viewer_notes(
        &self,
        user_id: ViewerId,
        notes: String,
    ) -> StorageResult<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::UpdateViewerNotes {
                user_id,
                notes,
                reply,
            })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Adds a manual or automatic tag to a viewer in `viewer_tags`.
    pub async fn add_viewer_tag(
        &self,
        user_id: ViewerId,
        tag: String,
        source: TagSource,
    ) -> StorageResult<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::AddViewerTag {
                user_id,
                tag,
                source,
                reply,
            })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Removes a tag from a viewer in `viewer_tags`.
    pub async fn remove_viewer_tag(&self, user_id: ViewerId, tag: String) -> StorageResult<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::RemoveViewerTag {
                user_id,
                tag,
                reply,
            })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Searches, filters, and sorts viewers from the CRM.
    pub async fn query_viewers(&self, query: ViewerQuery) -> StorageResult<Vec<ViewerSummary>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::QueryViewers { query, reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Fetches a full viewer profile including notes, tags, and session history.
    pub async fn get_viewer_profile(
        &self,
        user_id: ViewerId,
    ) -> StorageResult<Option<ViewerProfile>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::GetViewerProfile { user_id, reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Lists recent session records ordered by start time descending.
    pub async fn list_sessions(&self, limit: u32) -> StorageResult<Vec<SessionRecord>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::ListSessions { limit, reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Inserts a moderation audit record into `moderation_audit_log` and applies the
    /// automatic `Troll` CRM tag if applied strikes reach `troll_strike_threshold`.
    /// Returns `Ok(true)` if the `Troll` tag was newly applied.
    pub async fn insert_moderation_audit(
        &self,
        entry: ModerationAuditEntry,
        troll_strike_threshold: u64,
    ) -> StorageResult<bool> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::InsertModerationAudit {
                entry: Box::new(entry),
                troll_strike_threshold,
                reply,
            })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Queries recent moderation audit entries ordered newest first.
    pub async fn query_moderation_audit(
        &self,
        limit: u32,
    ) -> StorageResult<Vec<ModerationAuditEntry>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::QueryModerationAudit { limit, reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Fetches a single moderation audit entry by UUID.
    pub async fn get_moderation_audit_entry(
        &self,
        audit_id: Uuid,
    ) -> StorageResult<Option<ModerationAuditEntry>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::GetModerationAuditEntry { audit_id, reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Marks an existing moderation audit entry as `undone`.
    pub async fn mark_moderation_undone(&self, audit_id: Uuid) -> StorageResult<bool> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::MarkModerationUndone { audit_id, reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Toggles `viewers.is_local_mod_whitelisted` strictly by immutable `user_id`.
    pub async fn set_local_mod_whitelisted(
        &self,
        user_id: ViewerId,
        whitelisted: bool,
    ) -> StorageResult<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::SetLocalModWhitelist {
                user_id,
                whitelisted,
                reply,
            })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Lists all locally whitelisted moderators.
    pub async fn list_whitelisted_mods(&self) -> StorageResult<Vec<ViewerSummary>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::ListWhitelistedMods { reply })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Upserts a namespaced JSON metadata value in `viewer_addon_metadata`.
    pub async fn set_viewer_addon_meta(
        &self,
        user_id: ViewerId,
        addon_id: String,
        meta_key: String,
        meta_value_json: String,
    ) -> StorageResult<()> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::SetViewerAddonMeta {
                user_id,
                addon_id,
                meta_key,
                meta_value_json,
                reply,
            })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Reads a namespaced JSON metadata value from `viewer_addon_metadata`.
    pub async fn get_viewer_addon_meta(
        &self,
        user_id: ViewerId,
        addon_id: String,
        meta_key: String,
    ) -> StorageResult<Option<String>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::GetViewerAddonMeta {
                user_id,
                addon_id,
                meta_key,
                reply,
            })
            .await
            .map_err(|_| StorageError::ActorClosed)?;
        rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Gracefully shuts down the dedicated SQLite actor thread and closes the connection.
    pub async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(StorageRequest::Shutdown { reply })
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
    }
}

fn run_actor_loop(
    conn_opt: Option<Connection>,
    mode: StorageMode,
    paths: DataPaths,
    mut rx: mpsc::Receiver<StorageRequest>,
) {
    while let Some(request) = rx.blocking_recv() {
        match request {
            StorageRequest::GetDiagnostics { reply } => {
                let res = match &conn_opt {
                    Some(conn) => {
                        let jm = query_string_pragma(conn, "journal_mode")
                            .unwrap_or_else(|_| "unknown".to_owned());
                        read_diagnostics(conn, mode, &jm, &paths)
                    }
                    None => Ok(StorageDiagnostics {
                        mode,
                        journal_mode: "unavailable".to_owned(),
                        synchronous: 0,
                        foreign_keys: false,
                        schema_version: 0,
                        data_dir: paths.root().to_path_buf(),
                        db_path: paths.db_path(),
                    }),
                };
                let _ = reply.send(res);
            }
            StorageRequest::RecordSession { session, reply } => {
                let res = if mode == StorageMode::ReadOnlyDegraded {
                    Err(StorageError::ReadOnlyDegraded)
                } else if let Some(conn) = &conn_opt {
                    insert_or_update_session(conn, &session)
                } else {
                    Err(StorageError::ReadOnlyDegraded)
                };
                let _ = reply.send(res);
            }
            StorageRequest::UpsertViewer { viewer, reply } => {
                let res = if mode == StorageMode::ReadOnlyDegraded {
                    Err(StorageError::ReadOnlyDegraded)
                } else if let Some(conn) = &conn_opt {
                    upsert_viewer_row(conn, &viewer)
                } else {
                    Err(StorageError::ReadOnlyDegraded)
                };
                let _ = reply.send(res);
            }
            StorageRequest::EnrichViewerEvent { update, reply } => {
                let writable = mode == StorageMode::ReadWrite;
                let res = match &conn_opt {
                    Some(conn) => crm::enrich_viewer_event(conn, &update, writable),
                    None => Ok(update.viewer),
                };
                let _ = reply.send(res);
            }
            StorageRequest::UpdateViewerNotes {
                user_id,
                notes,
                reply,
            } => {
                let res = if mode == StorageMode::ReadOnlyDegraded {
                    Err(StorageError::ReadOnlyDegraded)
                } else if let Some(conn) = &conn_opt {
                    crm::update_viewer_notes(conn, &user_id, &notes)
                } else {
                    Err(StorageError::ReadOnlyDegraded)
                };
                let _ = reply.send(res);
            }
            StorageRequest::AddViewerTag {
                user_id,
                tag,
                source,
                reply,
            } => {
                let res = if mode == StorageMode::ReadOnlyDegraded {
                    Err(StorageError::ReadOnlyDegraded)
                } else if let Some(conn) = &conn_opt {
                    crm::add_viewer_tag(conn, &user_id, &tag, source)
                } else {
                    Err(StorageError::ReadOnlyDegraded)
                };
                let _ = reply.send(res);
            }
            StorageRequest::RemoveViewerTag {
                user_id,
                tag,
                reply,
            } => {
                let res = if mode == StorageMode::ReadOnlyDegraded {
                    Err(StorageError::ReadOnlyDegraded)
                } else if let Some(conn) = &conn_opt {
                    crm::remove_viewer_tag(conn, &user_id, &tag)
                } else {
                    Err(StorageError::ReadOnlyDegraded)
                };
                let _ = reply.send(res);
            }
            StorageRequest::QueryViewers { query, reply } => {
                let res = match &conn_opt {
                    Some(conn) => crm::query_viewers(conn, &query),
                    None => Ok(Vec::new()),
                };
                let _ = reply.send(res);
            }
            StorageRequest::GetViewerProfile { user_id, reply } => {
                let res = match &conn_opt {
                    Some(conn) => crm::get_viewer_profile(conn, &user_id),
                    None => Ok(None),
                };
                let _ = reply.send(res);
            }
            StorageRequest::ListSessions { limit, reply } => {
                let res = match &conn_opt {
                    Some(conn) => query_sessions(conn, limit),
                    None => Ok(Vec::new()),
                };
                let _ = reply.send(res);
            }
            StorageRequest::InsertModerationAudit {
                entry,
                troll_strike_threshold,
                reply,
            } => {
                let res = if mode == StorageMode::ReadOnlyDegraded {
                    Err(StorageError::ReadOnlyDegraded)
                } else if let Some(conn) = &conn_opt {
                    moderation::insert_moderation_audit(conn, &entry, troll_strike_threshold)
                } else {
                    Err(StorageError::ReadOnlyDegraded)
                };
                let _ = reply.send(res);
            }
            StorageRequest::QueryModerationAudit { limit, reply } => {
                let res = match &conn_opt {
                    Some(conn) => moderation::query_moderation_audit(conn, limit),
                    None => Ok(Vec::new()),
                };
                let _ = reply.send(res);
            }
            StorageRequest::GetModerationAuditEntry { audit_id, reply } => {
                let res = match &conn_opt {
                    Some(conn) => moderation::get_moderation_audit_entry(conn, audit_id),
                    None => Ok(None),
                };
                let _ = reply.send(res);
            }
            StorageRequest::MarkModerationUndone { audit_id, reply } => {
                let res = if mode == StorageMode::ReadOnlyDegraded {
                    Err(StorageError::ReadOnlyDegraded)
                } else if let Some(conn) = &conn_opt {
                    moderation::mark_moderation_undone(conn, audit_id)
                } else {
                    Err(StorageError::ReadOnlyDegraded)
                };
                let _ = reply.send(res);
            }
            StorageRequest::SetLocalModWhitelist {
                user_id,
                whitelisted,
                reply,
            } => {
                let res = if mode == StorageMode::ReadOnlyDegraded {
                    Err(StorageError::ReadOnlyDegraded)
                } else if let Some(conn) = &conn_opt {
                    moderation::set_local_mod_whitelisted(conn, &user_id, whitelisted)
                } else {
                    Err(StorageError::ReadOnlyDegraded)
                };
                let _ = reply.send(res);
            }
            StorageRequest::ListWhitelistedMods { reply } => {
                let res = match &conn_opt {
                    Some(conn) => moderation::list_whitelisted_mods(conn),
                    None => Ok(Vec::new()),
                };
                let _ = reply.send(res);
            }
            StorageRequest::SetViewerAddonMeta {
                user_id,
                addon_id,
                meta_key,
                meta_value_json,
                reply,
            } => {
                let res = if mode == StorageMode::ReadOnlyDegraded {
                    Err(StorageError::ReadOnlyDegraded)
                } else if let Some(conn) = &conn_opt {
                    crm::set_viewer_addon_meta(
                        conn,
                        &user_id,
                        &addon_id,
                        &meta_key,
                        &meta_value_json,
                    )
                } else {
                    Err(StorageError::ReadOnlyDegraded)
                };
                let _ = reply.send(res);
            }
            StorageRequest::GetViewerAddonMeta {
                user_id,
                addon_id,
                meta_key,
                reply,
            } => {
                let res = match &conn_opt {
                    Some(conn) => crm::get_viewer_addon_meta(conn, &user_id, &addon_id, &meta_key),
                    None => Ok(None),
                };
                let _ = reply.send(res);
            }
            StorageRequest::Shutdown { reply } => {
                drop(conn_opt);
                let _ = reply.send(());
                return;
            }
        }
    }
}

/// Runs the SRS Section 4.3 startup dirty-mount probe:
/// `create` -> `write` -> `sync_all` -> `remove` of `./data/.write_probe`.
fn run_write_probe(paths: &DataPaths) -> bool {
    if !paths.root().exists() && fs::create_dir_all(paths.root()).is_err() {
        return false;
    }

    let probe_path = paths.write_probe_path();
    let write_ok = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&probe_path)?;
        file.write_all(b"ttl-write-probe")?;
        file.sync_all()?;
        Ok(())
    })();

    if write_ok.is_err() {
        return false;
    }

    fs::remove_file(&probe_path).is_ok()
}

fn enforce_dual_boot_pragmas(conn: &Connection) -> StorageResult<String> {
    let mut journal_mode = query_set_pragma(conn, "PRAGMA journal_mode = TRUNCATE;")?;
    if !journal_mode.eq_ignore_ascii_case("truncate") {
        warn!(
            observed = %journal_mode,
            "Filesystem rejected TRUNCATE journal mode; falling back to DELETE"
        );
        journal_mode = query_set_pragma(conn, "PRAGMA journal_mode = DELETE;")?;
    }

    let normalized = journal_mode.to_ascii_lowercase();
    if normalized != "truncate" && normalized != "delete" {
        return Err(StorageError::UnsupportedJournalMode(journal_mode));
    }

    conn.execute_batch(
        "PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;

    Ok(normalized)
}

fn query_set_pragma(conn: &Connection, sql: &str) -> StorageResult<String> {
    let value: String = conn.query_row(sql, [], |row| row.get(0))?;
    Ok(value)
}

fn query_string_pragma(conn: &Connection, pragma: &str) -> StorageResult<String> {
    let sql = format!("PRAGMA {pragma};");
    let value: String = conn.query_row(&sql, [], |row| row.get(0))?;
    Ok(value)
}

fn run_integrity_check(
    conn: &Connection,
    paths: &DataPaths,
    alerts: &mut Vec<SystemHealthEvent>,
) -> StorageResult<()> {
    let quick_result: String = conn.query_row("PRAGMA quick_check;", [], |row| row.get(0))?;
    if quick_result.eq_ignore_ascii_case("ok") {
        return Ok(());
    }

    warn!(result = %quick_result, "SQLite quick_check failed; running full integrity_check");
    let full_result: String = conn
        .query_row("PRAGMA integrity_check;", [], |row| row.get(0))
        .unwrap_or_else(|_| quick_result.clone());

    let timestamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let quarantine_path = paths
        .db_backups_dir()
        .join(format!("corrupt_{timestamp}.db"));
    if paths.db_path().exists() {
        let _ = fs::copy(paths.db_path(), &quarantine_path);
    }

    alerts.push(SystemHealthEvent {
        subsystem: HealthSubsystem::Storage,
        severity: HealthSeverity::Critical,
        code: "DB_INTEGRITY_FAILED".to_owned(),
        message: format!(
            "SQLite integrity check failed ({full_result}); quarantined copy to '{}'.",
            quarantine_path.display()
        ),
    });

    Ok(())
}

fn apply_migrations(conn: &Connection, paths: &DataPaths) -> StorageResult<()> {
    let current_version = query_schema_version(conn)?;
    if current_version >= LATEST_SCHEMA_VERSION {
        return Ok(());
    }

    // Create a pre-migration atomic backup whenever a non-empty database already exists.
    let db_path = paths.db_path();
    if let Ok(meta) = fs::metadata(&db_path)
        && meta.len() > 0
    {
        create_pre_migration_backup(&db_path, &paths.db_backups_dir(), LATEST_SCHEMA_VERSION)?;
        prune_old_backups(&paths.db_backups_dir(), MAX_RETAINED_BACKUPS)?;
    }

    if current_version < 1 {
        let applied_at = Utc::now().to_rfc3339();
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let migration_result = (|| -> StorageResult<()> {
            conn.execute_batch(MIGRATION_V1_SQL)?;
            conn.execute(
                "INSERT OR REPLACE INTO schema_migrations (version, applied_at_utc) VALUES (?1, ?2)",
                params![1_u32, applied_at],
            )?;
            Ok(())
        })();

        match migration_result {
            Ok(()) => {
                conn.execute_batch("COMMIT;")?;
                info!("Applied SQLite migration v1");
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK;");
                return Err(err);
            }
        }
    }

    Ok(())
}

fn query_schema_version(conn: &Connection) -> StorageResult<u32> {
    let table_exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations'",
        [],
        |row| row.get(0),
    )?;
    if table_exists == 0 {
        return Ok(0);
    }
    let version: Option<u32> =
        conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })?;
    Ok(version.unwrap_or(0))
}

fn create_pre_migration_backup(
    db_path: &Path,
    backups_dir: &Path,
    target_version: u32,
) -> StorageResult<PathBuf> {
    fs::create_dir_all(backups_dir).map_err(|source| StorageError::Io {
        path: backups_dir.to_path_buf(),
        source,
    })?;
    let timestamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
    let final_path = backups_dir.join(format!("pre_v{target_version}_{timestamp}.db"));
    let tmp_path = backups_dir.join(format!("pre_v{target_version}_{timestamp}.db.tmp"));

    fs::copy(db_path, &tmp_path).map_err(|source| StorageError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    if let Ok(file) = OpenOptions::new().write(true).open(&tmp_path) {
        let _ = file.sync_all();
    }
    fs::rename(&tmp_path, &final_path).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        StorageError::Io {
            path: final_path.clone(),
            source,
        }
    })?;

    Ok(final_path)
}

fn prune_old_backups(backups_dir: &Path, keep: usize) -> StorageResult<()> {
    let entries = fs::read_dir(backups_dir).map_err(|source| StorageError::Io {
        path: backups_dir.to_path_buf(),
        source,
    })?;

    let mut backups: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("db") {
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            backups.push((modified, path));
        }
    }

    if backups.len() <= keep {
        return Ok(());
    }

    // Sort newest first, then remove everything past `keep`.
    backups.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, stale_path) in backups.into_iter().skip(keep) {
        let _ = fs::remove_file(stale_path);
    }
    Ok(())
}

fn read_diagnostics(
    conn: &Connection,
    mode: StorageMode,
    journal_mode: &str,
    paths: &DataPaths,
) -> StorageResult<StorageDiagnostics> {
    let synchronous: i64 = conn.query_row("PRAGMA synchronous;", [], |row| row.get(0))?;
    let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys;", [], |row| row.get(0))?;
    let schema_version = query_schema_version(conn).unwrap_or(0);
    Ok(StorageDiagnostics {
        mode,
        journal_mode: journal_mode.to_ascii_lowercase(),
        synchronous,
        foreign_keys: foreign_keys != 0,
        schema_version,
        data_dir: paths.root().to_path_buf(),
        db_path: paths.db_path(),
    })
}

fn insert_or_update_session(conn: &Connection, session: &SessionRecord) -> StorageResult<()> {
    conn.execute(
        "INSERT INTO sessions (session_id, room_handle, started_at_utc, ended_at_utc, source, total_messages, total_coins)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(session_id) DO UPDATE SET
            ended_at_utc = excluded.ended_at_utc,
            total_messages = excluded.total_messages,
            total_coins = excluded.total_coins",
        params![
            session.session_id.to_string(),
            session.room_handle,
            session.started_at_utc,
            session.ended_at_utc,
            session.source.as_str(),
            session.total_messages as i64,
            session.total_coins as i64,
        ],
    )?;
    Ok(())
}

fn upsert_viewer_row(conn: &Connection, viewer: &ViewerSnapshot) -> StorageResult<()> {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO viewers (
            user_id, sec_uid, username, display_name,
            first_seen_at_utc, last_seen_at_utc,
            message_count, total_coins_gifted,
            is_tiktok_mod, is_local_mod_whitelisted
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(user_id) DO UPDATE SET
            sec_uid = COALESCE(excluded.sec_uid, viewers.sec_uid),
            username = excluded.username,
            display_name = excluded.display_name,
            last_seen_at_utc = excluded.last_seen_at_utc,
            message_count = excluded.message_count,
            total_coins_gifted = excluded.total_coins_gifted,
            is_tiktok_mod = excluded.is_tiktok_mod,
            is_local_mod_whitelisted = excluded.is_local_mod_whitelisted",
        params![
            viewer.user_id.as_str(),
            viewer.sec_uid,
            viewer.username,
            viewer.display_name,
            now,
            viewer.message_count as i64,
            viewer.total_coins_gifted as i64,
            i64::from(viewer.is_tiktok_mod),
            i64::from(viewer.is_local_mod_whitelisted),
        ],
    )?;
    Ok(())
}

fn query_sessions(conn: &Connection, limit: u32) -> StorageResult<Vec<SessionRecord>> {
    let mut stmt = conn.prepare(
        "SELECT session_id, room_handle, started_at_utc, ended_at_utc, source, total_messages, total_coins
         FROM sessions
         ORDER BY started_at_utc DESC
         LIMIT ?1",
    )?;

    let rows = stmt.query_map(params![limit], |row| {
        let id_str: String = row.get(0)?;
        let source_str: String = row.get(4)?;
        let source = match source_str.as_str() {
            "live" => EventSource::Live,
            "replay" => EventSource::Replay,
            _ => EventSource::Synthetic,
        };
        let total_messages: i64 = row.get(5)?;
        let total_coins: i64 = row.get(6)?;
        Ok(SessionRecord {
            session_id: Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::nil()),
            room_handle: row.get(1)?,
            started_at_utc: row.get(2)?,
            ended_at_utc: row.get(3)?,
            source,
            total_messages: total_messages.max(0) as u64,
            total_coins: total_coins.max(0) as u64,
        })
    })?;

    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn sqlite_migration_v1_enforces_non_wal_pragmas_and_schema() {
        let dir = TempDir::new().unwrap();
        let paths = DataPaths::from_root(dir.path());
        let startup = StorageHandle::open(paths.clone(), StorageOpenOptions::default()).unwrap();

        assert_eq!(startup.diagnostics.mode, StorageMode::ReadWrite);
        assert!(
            startup.diagnostics.journal_mode == "truncate"
                || startup.diagnostics.journal_mode == "delete",
            "expected TRUNCATE or DELETE journal_mode, got {}",
            startup.diagnostics.journal_mode
        );
        assert_ne!(startup.diagnostics.journal_mode, "wal");
        assert_eq!(startup.diagnostics.synchronous, 2);
        assert!(startup.diagnostics.foreign_keys);
        assert_eq!(startup.diagnostics.schema_version, 1);

        // Verify write and read through the single-writer actor.
        let session = SessionRecord {
            session_id: Uuid::new_v4(),
            room_handle: "@creator".to_owned(),
            started_at_utc: Utc::now().to_rfc3339(),
            ended_at_utc: None,
            source: EventSource::Synthetic,
            total_messages: 3,
            total_coins: 150,
        };
        startup.handle.record_session(session.clone()).await.unwrap();
        let listed = startup.handle.list_sessions(10).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].session_id, session.session_id);

        startup.handle.shutdown().await;

        // Verify all 7 Section 4.3 tables exist.
        let conn = Connection::open(paths.db_path()).unwrap();
        for table in [
            "schema_migrations",
            "sessions",
            "viewers",
            "viewer_tags",
            "viewer_session_stats",
            "viewer_addon_metadata",
            "moderation_audit_log",
        ] {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "missing expected table '{table}'");
        }
    }

    #[tokio::test]
    async fn dirty_mount_enters_read_only_degraded_and_emits_health_alert() {
        let dir = TempDir::new().unwrap();
        let paths = DataPaths::from_root(dir.path());

        // First open writable so ttl.db exists on disk.
        let initial = StorageHandle::open(paths.clone(), StorageOpenOptions::default()).unwrap();
        initial.handle.shutdown().await;

        // Reopen with simulated dirty mount failure.
        let degraded = StorageHandle::open(
            paths,
            StorageOpenOptions {
                simulate_dirty_mount: true,
            },
        )
        .unwrap();

        assert_eq!(degraded.handle.mode(), StorageMode::ReadOnlyDegraded);
        assert_eq!(degraded.diagnostics.mode, StorageMode::ReadOnlyDegraded);
        assert!(degraded.startup_alerts.iter().any(|a| {
            a.subsystem == HealthSubsystem::Storage
                && a.severity == HealthSeverity::Degraded
                && a.code == "DIRTY_MOUNT_READ_ONLY"
        }));

        // Writes must be rejected cleanly with ReadOnlyDegraded.
        let err = degraded
            .handle
            .record_session(SessionRecord {
                session_id: Uuid::new_v4(),
                room_handle: "@creator".to_owned(),
                started_at_utc: Utc::now().to_rfc3339(),
                ended_at_utc: None,
                source: EventSource::Synthetic,
                total_messages: 0,
                total_coins: 0,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::ReadOnlyDegraded));

        degraded.handle.shutdown().await;
    }

    #[test]
    fn backup_pruning_retains_at_most_five_files() {
        let dir = TempDir::new().unwrap();
        let backups = dir.path();
        for i in 0..8 {
            let p = backups.join(format!("pre_v1_000{i}.db"));
            fs::write(&p, b"sqlite-placeholder").unwrap();
        }
        prune_old_backups(backups, MAX_RETAINED_BACKUPS).unwrap();
        let remaining = fs::read_dir(backups).unwrap().count();
        assert_eq!(remaining, MAX_RETAINED_BACKUPS);
    }

    #[tokio::test]
    async fn viewer_crm_tracks_live_coins_without_replay_pollution_and_persists_notes_tags() {
        use ttl_protocol::{CrmAutoTagConfig, ViewerSortBy};

        let dir = TempDir::new().unwrap();
        let paths = DataPaths::from_root(dir.path());
        let startup = StorageHandle::open(paths.clone(), StorageOpenOptions::default()).unwrap();
        let handle = startup.handle;
        let session_id = Uuid::new_v4();
        let auto_tags = CrmAutoTagConfig {
            regular_message_threshold: 2,
            regular_session_threshold: 3,
            vip_coins_threshold: 500,
            troll_strike_threshold: 3,
        };

        let base_viewer = ViewerSnapshot {
            user_id: ViewerId::new("88001"),
            sec_uid: Some("sec_88001".to_owned()),
            username: "valeria_vr".to_owned(),
            display_name: "Valeria".to_owned(),
            is_tiktok_mod: true,
            is_local_mod_whitelisted: false,
            total_coins_gifted: 0,
            message_count: 0,
            tags: Vec::new(),
        };

        // 1. Two live chat messages trigger the 'Regular' auto-tag.
        for _ in 0..2 {
            let snap = handle
                .enrich_viewer_event(ViewerEventUpdate {
                    session_id,
                    room_handle: "@creator".to_owned(),
                    source: EventSource::Live,
                    viewer: base_viewer.clone(),
                    message_delta: 1,
                    likes_delta: 0,
                    settled_coins_delta: 0,
                    auto_tags: auto_tags.clone(),
                })
                .await
                .unwrap();
            assert_eq!(snap.total_coins_gifted, 0);
        }

        // 2. Unsettled gift streak frame (settled_coins_delta = 0) does NOT add coins.
        let mid_streak = handle
            .enrich_viewer_event(ViewerEventUpdate {
                session_id,
                room_handle: "@creator".to_owned(),
                source: EventSource::Live,
                viewer: base_viewer.clone(),
                message_delta: 0,
                likes_delta: 0,
                settled_coins_delta: 0,
                auto_tags: auto_tags.clone(),
            })
            .await
            .unwrap();
        assert_eq!(mid_streak.total_coins_gifted, 0);
        assert!(mid_streak.tags.contains(&"Regular".to_owned()));

        // 3. Settled live gift adds coins and triggers 'VIP' auto-tag.
        let settled = handle
            .enrich_viewer_event(ViewerEventUpdate {
                session_id,
                room_handle: "@creator".to_owned(),
                source: EventSource::Live,
                viewer: base_viewer.clone(),
                message_delta: 0,
                likes_delta: 0,
                settled_coins_delta: 600,
                auto_tags: auto_tags.clone(),
            })
            .await
            .unwrap();
        assert_eq!(settled.total_coins_gifted, 600);
        assert_eq!(settled.message_count, 2);
        assert!(settled.tags.contains(&"VIP".to_owned()));

        // 4. Replay event MUST NOT pollute message_count or total_coins_gifted!
        let replayed = handle
            .enrich_viewer_event(ViewerEventUpdate {
                session_id: Uuid::new_v4(),
                room_handle: "@creator".to_owned(),
                source: EventSource::Replay,
                viewer: base_viewer.clone(),
                message_delta: 1,
                likes_delta: 10,
                settled_coins_delta: 9999,
                auto_tags: auto_tags.clone(),
            })
            .await
            .unwrap();
        assert_eq!(replayed.total_coins_gifted, 600);
        assert_eq!(replayed.message_count, 2);

        // 5. Add manual tag + custom notes, then close and reopen DB to verify durability.
        handle
            .add_viewer_tag(
                ViewerId::new("88001"),
                "Artist".to_owned(),
                TagSource::Manual,
            )
            .await
            .unwrap();
        handle
            .update_viewer_notes(
                ViewerId::new("88001"),
                "Commissioned VRChat avatar".to_owned(),
            )
            .await
            .unwrap();

        handle.shutdown().await;

        let reopened = StorageHandle::open(paths, StorageOpenOptions::default()).unwrap();
        let profile = reopened
            .handle
            .get_viewer_profile(ViewerId::new("88001"))
            .await
            .unwrap()
            .expect("viewer profile should persist across reopen");

        assert_eq!(profile.summary.total_coins_gifted, 600);
        assert_eq!(profile.summary.message_count, 2);
        assert_eq!(profile.custom_notes, "Commissioned VRChat avatar");
        assert!(profile.summary.tags.iter().any(|t| t.tag == "Artist" && t.source == TagSource::Manual));
        assert!(profile.summary.tags.iter().any(|t| t.tag == "VIP" && t.source == TagSource::Auto));
        assert_eq!(profile.sessions.len(), 1);
        assert_eq!(profile.sessions[0].coins_gifted, 600);

        // 6. Search by username and tag filter.
        let found = reopened
            .handle
            .query_viewers(ViewerQuery {
                search: Some("@valeria".to_owned()),
                tag: Some("VIP".to_owned()),
                sort_by: ViewerSortBy::TotalCoins,
                limit: 50,
            })
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].user_id, ViewerId::new("88001"));

        // 7. Remove manual tag.
        reopened
            .handle
            .remove_viewer_tag(ViewerId::new("88001"), "Artist".to_owned())
            .await
            .unwrap();
        let after_remove = reopened
            .handle
            .get_viewer_profile(ViewerId::new("88001"))
            .await
            .unwrap()
            .unwrap();
        assert!(!after_remove.summary.tags.iter().any(|t| t.tag == "Artist"));

        reopened.handle.shutdown().await;
    }

    #[tokio::test]
    async fn moderation_audit_log_undo_whitelist_and_troll_auto_tag() {
        use ttl_protocol::{ModerationActionKind, ModerationActorType, ModerationStatus};

        let dir = TempDir::new().unwrap();
        let paths = DataPaths::from_root(dir.path());
        let startup = StorageHandle::open(paths, StorageOpenOptions::default()).unwrap();

        let target = ViewerId::new("99001");
        let mod_user = ViewerId::new("99002");

        // Toggle local mod whitelist by immutable user_id.
        startup
            .handle
            .set_local_mod_whitelisted(mod_user.clone(), true)
            .await
            .unwrap();
        let mods = startup.handle.list_whitelisted_mods().await.unwrap();
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].user_id, mod_user);
        assert!(mods[0].is_local_mod_whitelisted);

        // Insert 2 applied mute strikes with troll_strike_threshold = 2.
        let audit_1 = Uuid::now_v7();
        let applied_troll_1 = startup
            .handle
            .insert_moderation_audit(
                ModerationAuditEntry {
                    audit_id: audit_1,
                    session_id: None,
                    timestamp_utc: Utc::now(),
                    actor_user_id: "system:automod".to_owned(),
                    actor_type: ModerationActorType::Automod,
                    target_user_id: target.clone(),
                    action: ModerationActionKind::Mute,
                    duration_sec: Some(300),
                    reason: "Spam strike 1".to_owned(),
                    trigger_message_id: Some("m1".to_owned()),
                    status: ModerationStatus::Applied,
                    error_detail: None,
                },
                2,
            )
            .await
            .unwrap();
        assert!(!applied_troll_1);

        let audit_2 = Uuid::now_v7();
        let applied_troll_2 = startup
            .handle
            .insert_moderation_audit(
                ModerationAuditEntry {
                    audit_id: audit_2,
                    session_id: None,
                    timestamp_utc: Utc::now(),
                    actor_user_id: mod_user.to_string(),
                    actor_type: ModerationActorType::LocalWhitelist,
                    target_user_id: target.clone(),
                    action: ModerationActionKind::Mute,
                    duration_sec: Some(600),
                    reason: "Spam strike 2".to_owned(),
                    trigger_message_id: Some("m2".to_owned()),
                    status: ModerationStatus::Applied,
                    error_detail: None,
                },
                2,
            )
            .await
            .unwrap();
        assert!(applied_troll_2);

        // Verify Troll auto-tag applied to target viewer.
        let profile = startup
            .handle
            .get_viewer_profile(target.clone())
            .await
            .unwrap()
            .unwrap();
        assert!(
            profile
                .summary
                .tags
                .iter()
                .any(|t| t.tag == "Troll" && t.source == TagSource::Auto)
        );

        // Mark audit_2 undone and verify status update.
        assert!(startup.handle.mark_moderation_undone(audit_2).await.unwrap());
        let fetched = startup
            .handle
            .get_moderation_audit_entry(audit_2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fetched.status, ModerationStatus::Undone);

        let recent = startup.handle.query_moderation_audit(10).await.unwrap();
        assert_eq!(recent.len(), 2);

        startup.handle.shutdown().await;
    }
}
