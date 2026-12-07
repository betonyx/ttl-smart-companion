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
    EventSource, HealthSeverity, HealthSubsystem, StorageMode, SystemHealthEvent, ViewerSnapshot,
};
use uuid::Uuid;

use crate::error::{StorageError, StorageResult};
use crate::migrations::{LATEST_SCHEMA_VERSION, MIGRATION_V1_SQL};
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
    ListSessions {
        limit: u32,
        reply: oneshot::Sender<StorageResult<Vec<SessionRecord>>>,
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

    /// Lists recent session records ordered by start time descending.
    pub async fn list_sessions(&self, limit: u32) -> StorageResult<Vec<SessionRecord>> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(StorageRequest::ListSessions { limit, reply })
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
            StorageRequest::ListSessions { limit, reply } => {
                let res = match &conn_opt {
                    Some(conn) => query_sessions(conn, limit),
                    None => Ok(Vec::new()),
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
}
