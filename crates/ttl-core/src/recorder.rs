//! Streaming `.jsonl` Session Recorder writing to `./data/sessions/`.

use std::path::{Path, PathBuf};

use chrono::Utc;
use tokio::fs::{self, File};
use tokio::io::{AsyncWriteExt, BufWriter};
use ttl_protocol::{EventEnvelope, REPLAY_SCHEMA_VERSION, ReplayRecord, SessionHeaderRecord};
use uuid::Uuid;

use crate::error::{CoreError, CoreResult};

/// Constant-memory streaming `.jsonl` writer for recorded sessions.
#[derive(Debug)]
pub struct SessionRecorder {
    file_path: PathBuf,
    writer: BufWriter<File>,
    recorded_events: u64,
}

impl SessionRecorder {
    /// Creates `./data/sessions/<YYYY-MM-DD>_<session_id>.jsonl` and writes
    /// Line 1 (`session_header`).
    pub async fn start(
        sessions_dir: &Path,
        session_id: Uuid,
        room_handle: impl Into<String>,
    ) -> CoreResult<Self> {
        fs::create_dir_all(sessions_dir)
            .await
            .map_err(|source| CoreError::Io {
                path: sessions_dir.to_path_buf(),
                source,
            })?;

        let now = Utc::now();
        let filename = format!("{}_{}.jsonl", now.format("%Y-%m-%d"), session_id);
        let file_path = sessions_dir.join(filename);

        let file = File::create(&file_path)
            .await
            .map_err(|source| CoreError::Io {
                path: file_path.clone(),
                source,
            })?;
        let mut writer = BufWriter::new(file);

        let header = ReplayRecord::SessionHeader(SessionHeaderRecord {
            schema_version: REPLAY_SCHEMA_VERSION,
            session_id,
            started_at_utc: now,
            room_handle: room_handle.into(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
        });
        let mut line = serde_json::to_string(&header)?;
        line.push('\n');

        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|source| CoreError::Io {
                path: file_path.clone(),
                source,
            })?;
        writer.flush().await.map_err(|source| CoreError::Io {
            path: file_path.clone(),
            source,
        })?;

        Ok(Self {
            file_path,
            writer,
            recorded_events: 0,
        })
    }

    /// Appends one `EventEnvelope` line to the `.jsonl` stream and flushes.
    pub async fn record_event(&mut self, envelope: &EventEnvelope) -> CoreResult<()> {
        let record = ReplayRecord::Event(Box::new(envelope.clone()));
        let mut line = serde_json::to_string(&record)?;
        line.push('\n');

        self.writer
            .write_all(line.as_bytes())
            .await
            .map_err(|source| CoreError::Io {
                path: self.file_path.clone(),
                source,
            })?;
        self.writer.flush().await.map_err(|source| CoreError::Io {
            path: self.file_path.clone(),
            source,
        })?;
        self.recorded_events += 1;
        Ok(())
    }

    /// Flushes remaining buffered bytes and returns the finalized file path and count.
    pub async fn finish(mut self) -> CoreResult<(PathBuf, u64)> {
        self.writer.flush().await.map_err(|source| CoreError::Io {
            path: self.file_path.clone(),
            source,
        })?;
        Ok((self.file_path, self.recorded_events))
    }

    /// Returns the path to the `.jsonl` file being written.
    #[must_use]
    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// Returns the number of events written so far.
    #[must_use]
    pub const fn recorded_events(&self) -> u64 {
        self.recorded_events
    }
}

/// Lists `.jsonl` session files in `sessions_dir`, sorted newest-first by filename.
pub fn list_session_files(sessions_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(sessions_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    files
}
