//! Session recording & offline replay `.jsonl` record schema.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::events::EventEnvelope;

/// Current schema version written to Line 1 of `.jsonl` session recordings.
pub const REPLAY_SCHEMA_VERSION: u32 = 1;

/// Header record written as Line 1 of every `.jsonl` session recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHeaderRecord {
    /// Format schema version (currently `1`).
    pub schema_version: u32,
    /// Unique identifier for the recorded session.
    pub session_id: Uuid,
    /// UTC timestamp when recording began.
    pub started_at_utc: DateTime<Utc>,
    /// Creator room handle (e.g. `@creator`).
    pub room_handle: String,
    /// Application semantic version that produced this file.
    pub app_version: String,
}

/// Tagged line record stored in `./data/sessions/<date>_<session_id>.jsonl`.
///
/// Uses internally tagged JSON (`"record_type": "session_header"` or `"event"`)
/// matching SRS Section 4.2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "record_type", rename_all = "snake_case")]
pub enum ReplayRecord {
    /// Line 1 metadata header for a session file.
    SessionHeader(SessionHeaderRecord),
    /// Recorded `EventEnvelope` line.
    Event(Box<EventEnvelope>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{CoreEvent, EventSource, HealthSeverity, HealthSubsystem, SystemHealthEvent};

    #[test]
    fn replay_record_serializes_with_record_type_tag() {
        let header = ReplayRecord::SessionHeader(SessionHeaderRecord {
            schema_version: REPLAY_SCHEMA_VERSION,
            session_id: Uuid::new_v4(),
            started_at_utc: Utc::now(),
            room_handle: "@creator".to_owned(),
            app_version: "2.0.0".to_owned(),
        });
        let header_json = serde_json::to_string(&header).unwrap();
        assert!(header_json.contains("\"record_type\":\"session_header\""));

        let envelope = EventEnvelope::new(
            1,
            Uuid::new_v4(),
            100,
            EventSource::Synthetic,
            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                subsystem: HealthSubsystem::EventBus,
                severity: HealthSeverity::Info,
                code: "TEST".to_owned(),
                message: "hello".to_owned(),
            })),
        );
        let event_rec = ReplayRecord::Event(Box::new(envelope));
        let event_json = serde_json::to_string(&event_rec).unwrap();
        assert!(event_json.contains("\"record_type\":\"event\""));

        let decoded: ReplayRecord = serde_json::from_str(&event_json).unwrap();
        assert_eq!(decoded, event_rec);
    }
}
