//! Headless async OBS Studio WebSocket v5 controller for TTL Smart Companion.
//!
//! Depends strictly on `ttl-protocol` (zero database or UI dependencies).

pub mod client;
pub mod error;
pub mod protocol;
pub mod state;

pub use client::{ObsClient, ObsClientConfig, ObsClientEvent};
pub use error::{ObsError, ObsResult};
pub use protocol::{BitrateCalculator, compute_auth_response};
pub use state::{JITTER_FRACTION, MAX_BACKOFF_MS, MIN_BACKOFF_MS, ObsBackoff, ObsStateMachine};
