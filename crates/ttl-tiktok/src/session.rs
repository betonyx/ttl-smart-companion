//! Type-state [`IngestSession<ReadOnly>`] driving supervised `PythonBridge`
//! (`TikTokLive >= 7.0.0`) ingestion.

use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use ttl_protocol::{ConnectionState, CoreEvent};

use crate::backoff::{DEFAULT_HEALTHY_RESET, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF};
use crate::python_bridge::{
    MAX_RECONNECT_ATTEMPTS, PythonBridgeConfig, run_python_bridge_loop_with_limit,
};

/// Type-state marker enforcing read-only TikTok Live ingestion (zero outbound writes).
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadOnly;

/// Runtime configuration for [`IngestSession<ReadOnly>`].
#[derive(Debug, Clone)]
pub struct IngestConfig {
    /// Maximum consecutive reconnect attempts before transitioning to `FatalError`.
    pub max_retries: u32,
    /// Initial reconnect backoff delay (default `1s`).
    pub initial_backoff: Duration,
    /// Maximum reconnect backoff cap (default `60s`).
    pub max_backoff: Duration,
    /// Healthy `Connected` duration after which backoff resets to initial (default `60s`).
    pub healthy_reset: Duration,
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            max_retries: MAX_RECONNECT_ATTEMPTS,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            healthy_reset: DEFAULT_HEALTHY_RESET,
        }
    }
}

/// Read-only TikTok Live ingestion session backed solely by `PythonBridge` (`TikTokLive v7`).
pub struct IngestSession<Mode = ReadOnly> {
    config: IngestConfig,
    _mode: Mode,
}

impl Default for IngestSession<ReadOnly> {
    fn default() -> Self {
        Self::new_read_only(IngestConfig::default())
    }
}

impl IngestSession<ReadOnly> {
    /// Constructs a new read-only ingestion session (zero outbound write capabilities).
    #[must_use]
    pub fn new_read_only(config: IngestConfig) -> Self {
        Self {
            config,
            _mode: ReadOnly,
        }
    }

    /// Returns the active [`IngestConfig`].
    #[must_use]
    pub const fn config(&self) -> &IngestConfig {
        &self.config
    }

    /// Runs live ingestion using the supervised local Python bridge
    /// (`TikTokLive >= 7.0.0`) until `cancel` is triggered, max retries are exhausted,
    /// or a fatal dependency error occurs.
    pub async fn run_python_bridge(
        self,
        room_handle: String,
        bridge_config: PythonBridgeConfig,
        event_tx: mpsc::Sender<CoreEvent>,
        state_tx: watch::Sender<ConnectionState>,
        cancel: CancellationToken,
    ) {
        run_python_bridge_loop_with_limit(
            room_handle,
            bridge_config,
            self.config.max_retries,
            self.config.initial_backoff,
            event_tx,
            state_tx,
            cancel,
        )
        .await;
    }
}
