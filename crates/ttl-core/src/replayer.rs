//! Constant-memory streaming `.jsonl` Session Replayer (`1.0x..=5.0x`).

use std::path::Path;
use std::time::Duration;

use tokio::fs::File;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};
use ttl_protocol::{EventEnvelope, EventSource, REPLAY_SCHEMA_VERSION, ReplayRecord};
use uuid::Uuid;

use crate::bus::EventBus;
use crate::error::{CoreError, CoreResult};

/// Minimum supported replay speed multiplier (SRS 4.2).
pub const MIN_REPLAY_SPEED: f32 = 1.0;
/// Maximum supported replay speed multiplier (SRS 4.2).
pub const MAX_REPLAY_SPEED: f32 = 5.0;

/// Clamps any user-supplied speed multiplier to the valid `1.0..=5.0` range.
#[must_use]
pub fn clamp_replay_speed(speed_multiplier: f32) -> f32 {
    if !speed_multiplier.is_finite() {
        return MIN_REPLAY_SPEED;
    }
    speed_multiplier.clamp(MIN_REPLAY_SPEED, MAX_REPLAY_SPEED)
}

/// Summary returned after a replay stream completes or is cancelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaySummary {
    /// Fresh session UUID assigned to all replayed envelopes.
    pub replay_session_id: Uuid,
    /// Number of events emitted onto the Event Bus.
    pub emitted_events: u64,
    /// Whether the replay was cancelled before reaching EOF.
    pub cancelled: bool,
}

/// Streaming offline `.jsonl` session replayer.
#[derive(Debug, Default)]
pub struct SessionReplayer;

impl SessionReplayer {
    /// Streams a recorded `.jsonl` session file line-by-line (constant memory),
    /// sleeping cooperatively between `offset_ms` deltas scaled by `speed_multiplier`
    /// (`1.0..=5.0`), rewriting `source` to [`EventSource::Replay`] and assigning a
    /// fresh `session_id` so replays never pollute live CRM totals.
    pub async fn replay_file(
        file_path: &Path,
        speed_multiplier: f32,
        bus: &EventBus,
        cancel: CancellationToken,
    ) -> CoreResult<ReplaySummary> {
        let speed = clamp_replay_speed(speed_multiplier);
        let file = File::open(file_path)
            .await
            .map_err(|source| CoreError::Io {
                path: file_path.to_path_buf(),
                source,
            })?;
        let mut lines = BufReader::new(file).lines();

        // Line 1 MUST be the session_header record.
        let header_line = lines
            .next_line()
            .await
            .map_err(|source| CoreError::Io {
                path: file_path.to_path_buf(),
                source,
            })?
            .ok_or_else(|| CoreError::InvalidReplayFile {
                path: file_path.to_path_buf(),
                reason: "file is empty; missing session_header on line 1".to_owned(),
            })?;

        let header = match serde_json::from_str::<ReplayRecord>(&header_line)? {
            ReplayRecord::SessionHeader(hdr) => hdr,
            ReplayRecord::Event(_) => {
                return Err(CoreError::InvalidReplayFile {
                    path: file_path.to_path_buf(),
                    reason: "line 1 must be a 'session_header' record".to_owned(),
                });
            }
        };

        if header.schema_version != REPLAY_SCHEMA_VERSION {
            return Err(CoreError::InvalidReplayFile {
                path: file_path.to_path_buf(),
                reason: format!(
                    "unsupported schema_version {} (expected {})",
                    header.schema_version, REPLAY_SCHEMA_VERSION
                ),
            });
        }

        let replay_session_id = Uuid::new_v4();
        let mut prev_offset_ms: Option<u64> = None;
        let mut emitted_events: u64 = 0;

        info!(
            file = %file_path.display(),
            speed,
            replay_session_id = %replay_session_id,
            "Starting offline session replay"
        );

        while let Some(line) = lines.next_line().await.map_err(|source| CoreError::Io {
            path: file_path.to_path_buf(),
            source,
        })? {
            if cancel.is_cancelled() {
                return Ok(ReplaySummary {
                    replay_session_id,
                    emitted_events,
                    cancelled: true,
                });
            }

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            let ReplayRecord::Event(mut envelope) = serde_json::from_str::<ReplayRecord>(trimmed)?
            else {
                debug!("Skipping duplicate session_header line during replay");
                continue;
            };

            if let Some(prev) = prev_offset_ms {
                let raw_delta = envelope.offset_ms.saturating_sub(prev);
                let scaled_ms = (raw_delta as f64 / f64::from(speed)).round() as u64;
                if scaled_ms > 0 {
                    tokio::select! {
                        () = cancel.cancelled() => {
                            return Ok(ReplaySummary {
                                replay_session_id,
                                emitted_events,
                                cancelled: true,
                            });
                        }
                        () = tokio::time::sleep(Duration::from_millis(scaled_ms)) => {}
                    }
                }
            }
            prev_offset_ms = Some(envelope.offset_ms);

            emitted_events += 1;
            rewrite_for_replay(&mut envelope, replay_session_id, emitted_events);
            bus.publish_envelope(*envelope);
        }

        info!(
            emitted_events,
            replay_session_id = %replay_session_id,
            "Offline session replay completed"
        );

        Ok(ReplaySummary {
            replay_session_id,
            emitted_events,
            cancelled: false,
        })
    }
}

fn rewrite_for_replay(envelope: &mut EventEnvelope, replay_session_id: Uuid, seq: u64) {
    envelope.event_id = Uuid::now_v7();
    envelope.seq = seq;
    envelope.session_id = replay_session_id;
    envelope.source = EventSource::Replay;
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tempfile::TempDir;
    use ttl_protocol::{CoreEvent, SyntheticEventKind};

    use super::*;
    use crate::recorder::SessionRecorder;
    use crate::synthetic::SyntheticEmitter;

    #[tokio::test]
    async fn record_and_replay_at_1x_and_5x_preserves_sequence_and_tags_replay() {
        let dir = TempDir::new().unwrap();
        let original_session = Uuid::new_v4();
        let mut recorder = SessionRecorder::start(dir.path(), original_session, "@creator")
            .await
            .unwrap();

        let mut emitter = SyntheticEmitter::new();
        let payloads: Vec<CoreEvent> = vec![
            emitter.generate(SyntheticEventKind::Chat).pop().unwrap(),
            emitter.generate(SyntheticEventKind::Gift).pop().unwrap(),
            emitter.generate(SyntheticEventKind::Follow).pop().unwrap(),
            emitter
                .generate(SyntheticEventKind::ViewerCount)
                .pop()
                .unwrap(),
        ];

        // Space events 60ms apart (total 180ms at 1x, ~36ms at 5x).
        for (idx, payload) in payloads.iter().cloned().enumerate() {
            let env = EventEnvelope::new(
                (idx as u64) + 1,
                original_session,
                (idx as u64) * 60,
                EventSource::Synthetic,
                payload,
            );
            recorder.record_event(&env).await.unwrap();
        }
        let (path, count) = recorder.finish().await.unwrap();
        assert_eq!(count, 4);

        // Replay at 1.0x
        let bus_1x = EventBus::new();
        let mut rx_1x = bus_1x.subscribe();
        let t1 = Instant::now();
        let summary_1x =
            SessionReplayer::replay_file(&path, 1.0, &bus_1x, CancellationToken::new())
                .await
                .unwrap();
        let elapsed_1x = t1.elapsed();

        assert_eq!(summary_1x.emitted_events, 4);
        assert!(!summary_1x.cancelled);
        assert_ne!(summary_1x.replay_session_id, original_session);

        let mut replayed_1x = Vec::new();
        while let Ok(env) = rx_1x.try_recv() {
            assert_eq!(env.source, EventSource::Replay);
            assert_eq!(env.session_id, summary_1x.replay_session_id);
            replayed_1x.push(env.payload.clone());
        }
        assert_eq!(replayed_1x, payloads);

        // Replay at 5.0x
        let bus_5x = EventBus::new();
        let mut rx_5x = bus_5x.subscribe();
        let t5 = Instant::now();
        let summary_5x =
            SessionReplayer::replay_file(&path, 5.0, &bus_5x, CancellationToken::new())
                .await
                .unwrap();
        let elapsed_5x = t5.elapsed();

        assert_eq!(summary_5x.emitted_events, 4);
        assert!(!summary_5x.cancelled);

        let mut replayed_5x = Vec::new();
        while let Ok(env) = rx_5x.try_recv() {
            assert_eq!(env.source, EventSource::Replay);
            assert_eq!(env.session_id, summary_5x.replay_session_id);
            replayed_5x.push(env.payload.clone());
        }
        assert_eq!(replayed_5x, payloads);
        assert!(
            elapsed_5x < elapsed_1x,
            "expected 5x replay ({elapsed_5x:?}) to be faster than 1x ({elapsed_1x:?})"
        );
    }
}
