//! Broadcast Event Bus (`Arc<EventEnvelope>`) with monotonic sequencing.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use tokio::sync::broadcast;
use ttl_protocol::{CoreEvent, EventEnvelope, EventSource};
use uuid::Uuid;

/// Default bounded capacity of the Core Event Bus broadcast channel (SRS 4.2).
pub const EVENT_BUS_CAPACITY: usize = 2048;

/// Multi-producer, multi-consumer zero-copy Event Bus.
///
/// Broadcasts `Arc<EventEnvelope>` to prevent cloning payloads across UI,
/// `SessionRecorder`, and future overlay/addon subscribers.
#[derive(Debug, Clone)]
pub struct EventBus {
    sender: broadcast::Sender<Arc<EventEnvelope>>,
    session_id: Uuid,
    started_at: Instant,
    seq: Arc<AtomicU64>,
}

impl EventBus {
    /// Creates a new Event Bus with the SRS default capacity (`2048`).
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(EVENT_BUS_CAPACITY)
    }

    /// Creates a new Event Bus with a custom bounded capacity.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity);
        Self {
            sender,
            session_id: Uuid::new_v4(),
            started_at: Instant::now(),
            seq: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Subscribes a new receiver to the broadcast bus.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<EventEnvelope>> {
        self.sender.subscribe()
    }

    /// Returns a cloned broadcast sender for headless subscribers (`ttl-overlay-host`, `ttl-addons`).
    #[must_use]
    pub fn sender(&self) -> broadcast::Sender<Arc<EventEnvelope>> {
        self.sender.clone()
    }

    /// Returns the active session ID for live/synthetic events.
    #[must_use]
    pub const fn session_id(&self) -> Uuid {
        self.session_id
    }

    /// Wraps `payload` in a sequenced [`EventEnvelope`] and broadcasts it.
    pub fn emit(&self, source: EventSource, payload: CoreEvent) -> Arc<EventEnvelope> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let offset_ms = self.started_at.elapsed().as_millis() as u64;
        let envelope = EventEnvelope::new(seq, self.session_id, offset_ms, source, payload);
        self.publish_envelope(envelope)
    }

    /// Broadcasts a pre-built [`EventEnvelope`] (used by [`crate::SessionReplayer`]).
    pub fn publish_envelope(&self, envelope: EventEnvelope) -> Arc<EventEnvelope> {
        let arc = Arc::new(envelope);
        // `send` returns Err only when there are zero active receivers, which is normal in headless runs.
        let _ = self.sender.send(Arc::clone(&arc));
        arc
    }

    /// Returns the number of currently active broadcast subscribers.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.sender.receiver_count()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}
