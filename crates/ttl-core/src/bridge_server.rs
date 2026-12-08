//! Loopback Live Center Browser Bridge lifecycle management for `ttl-core`.

use std::sync::{Arc, RwLock};

use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use ttl_protocol::{
    AuthSessionMode, BrowserBridgeStatus, CoreEvent, EventSource, HealthSeverity, HealthSubsystem,
    StorageMode, SystemHealthEvent,
};
use ttl_storage::{
    DataPaths, StorageHandle, generate_bridge_token, load_or_create_bridge_token,
    regenerate_bridge_token,
};
use ttl_tiktok::{
    ActionDispatcher, BrowserBridgeHandle, BrowserBridgeServer, BrowserBridgeTransport,
    DomChatPayload,
};
use zeroize::Zeroizing;

use crate::bus::EventBus;
use crate::kernel::CoreStatusSnapshot;

/// Active loopback Browser Bridge runtime state owned by `CoreKernel`'s command router.
pub(crate) struct BridgeRuntime {
    pub handle: Option<BrowserBridgeHandle>,
    pub dispatcher: Option<Arc<ActionDispatcher>>,
    pub status_rx: Option<watch::Receiver<BrowserBridgeStatus>>,
}

impl BridgeRuntime {
    /// Spawns the loopback Browser Bridge WebSocket server on `port`, falling back to
    /// an ephemeral loopback port if `port` is already in use.
    pub async fn start(
        port: u16,
        token: Zeroizing<String>,
        ingest_tx: mpsc::Sender<CoreEvent>,
        dom_chat_tx: mpsc::Sender<DomChatPayload>,
        status: &Arc<RwLock<CoreStatusSnapshot>>,
        cancel: CancellationToken,
    ) -> Self {
        let handle = match BrowserBridgeServer::spawn(
            port,
            token.clone(),
            Some(ingest_tx.clone()),
            Some(dom_chat_tx.clone()),
            cancel.clone(),
        )
        .await
        {
            Ok(h) => Some(h),
            Err(first_err) => {
                warn!(
                    port,
                    error = %first_err,
                    "Configured Browser Bridge port unavailable; falling back to ephemeral loopback port"
                );
                BrowserBridgeServer::spawn(
                    0,
                    token,
                    Some(ingest_tx.clone()),
                    Some(dom_chat_tx),
                    cancel,
                )
                .await
                .ok()
            }
        };

        let Some(handle) = handle else {
            return Self {
                handle: None,
                dispatcher: None,
                status_rx: None,
            };
        };

        let initial_status = handle.status();
        if let Ok(mut guard) = status.write() {
            guard.browser_bridge = initial_status;
        }

        let transport = Arc::new(BrowserBridgeTransport::new(handle.clone()));
        let dispatcher = Arc::new(ActionDispatcher::new(transport, Some(ingest_tx)));
        let status_rx = handle.subscribe_status();

        Self {
            handle: Some(handle),
            dispatcher: Some(dispatcher),
            status_rx: Some(status_rx),
        }
    }

    /// Returns the preferred outbound [`ActionDispatcher`]: Browser Bridge when connected
    /// and ready, otherwise an optional test/override dispatcher.
    pub fn effective_dispatcher<'a>(
        &'a self,
        custom: &'a Option<Arc<ActionDispatcher>>,
    ) -> Option<&'a Arc<ActionDispatcher>> {
        if self.handle.as_ref().is_some_and(BrowserBridgeHandle::is_ready) {
            self.dispatcher.as_ref()
        } else {
            custom.as_ref()
        }
    }

    /// Synchronizes [`CoreStatusSnapshot`] with the latest [`BrowserBridgeStatus`].
    pub fn sync_status(
        &self,
        bridge_status: BrowserBridgeStatus,
        custom_dispatcher: &Option<Arc<ActionDispatcher>>,
        status: &Arc<RwLock<CoreStatusSnapshot>>,
    ) {
        if let Ok(mut guard) = status.write() {
            let ready = bridge_status.is_ready();
            guard.browser_bridge = bridge_status;
            if ready {
                guard.auth_mode = AuthSessionMode::BrowserBridge;
                if let Some(d) = &self.dispatcher {
                    guard.circuit_breaker_state = d.circuit_breaker_state();
                }
            } else if custom_dispatcher.is_some() {
                guard.auth_mode = AuthSessionMode::BrowserBridge;
            } else {
                guard.auth_mode = AuthSessionMode::ReadOnly;
            }
        }
    }

    /// Rotates the Browser Bridge token on disk (when writable) and disconnects stale clients.
    pub fn rotate_token(
        &self,
        storage: &StorageHandle,
        paths: &DataPaths,
        token_slot: &Arc<RwLock<Zeroizing<String>>>,
        bus: &EventBus,
    ) {
        let new_token = if storage.mode() == StorageMode::ReadWrite {
            regenerate_bridge_token(&paths.bridge_token_path())
                .unwrap_or_else(|_| generate_bridge_token())
        } else {
            generate_bridge_token()
        };

        if let Ok(mut guard) = token_slot.write() {
            *guard = new_token.clone();
        }
        if let Some(handle) = &self.handle {
            handle.rotate_token(new_token);
        }
        bus.emit(
            EventSource::Synthetic,
            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity: HealthSeverity::Info,
                code: "BROWSER_BRIDGE_TOKEN_ROTATED".to_owned(),
                message: "Browser Bridge token regenerated; relaunch Live Center to auto-pair."
                    .to_owned(),
            })),
        );
    }
}

/// Loads or creates the persisted 32-byte hex Browser Bridge token.
pub(crate) fn init_bridge_token(storage: &StorageHandle, paths: &DataPaths) -> Zeroizing<String> {
    if storage.mode() == StorageMode::ReadWrite {
        load_or_create_bridge_token(&paths.bridge_token_path())
            .unwrap_or_else(|_| generate_bridge_token())
    } else {
        generate_bridge_token()
    }
}
