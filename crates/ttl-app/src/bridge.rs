//! Non-blocking bridge draining `ttl-core` Event Bus updates into bounded
//! in-memory ring buffers and waking `egui` only when visible state changes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::broadcast::error::RecvError;
use ttl_core::CoreHandle;
use ttl_protocol::{CoreEvent, EventEnvelope, SystemHealthEvent};

const MAX_FEED_EVENTS: usize = 500;
const MAX_HEALTH_ALERTS: usize = 200;

/// Timestamped health alert stored for `core.system_health`.
#[derive(Debug, Clone)]
pub struct HealthAlertEntry {
    /// UTC timestamp when the alert was observed.
    pub timestamp_utc: DateTime<Utc>,
    /// Underlying `SystemHealthEvent`.
    pub event: SystemHealthEvent,
}

/// Bounded ring buffers shared between the Tokio bridge task and `egui`.
#[derive(Debug, Default)]
pub struct UiSharedState {
    /// Recent event envelopes for `core.chat_feed`.
    pub feed_events: VecDeque<Arc<EventEnvelope>>,
    /// Chronological `SystemHealth` alerts for `core.system_health`.
    pub health_alerts: VecDeque<HealthAlertEntry>,
    /// Most recently observed concurrent viewer count.
    pub latest_viewer_count: Option<u64>,
    /// Total events received by the UI bridge since startup.
    pub total_events_received: u64,
}

impl UiSharedState {
    /// Seeds initial startup health alerts captured before the UI subscribed.
    pub fn seed_startup_alerts(&mut self, alerts: &[SystemHealthEvent]) {
        let now = Utc::now();
        for alert in alerts {
            self.push_health(now, alert.clone());
        }
    }

    /// Pushes one event envelope into the bounded ring buffers.
    pub fn push_envelope(&mut self, envelope: Arc<EventEnvelope>) {
        self.total_events_received += 1;

        match &envelope.payload {
            CoreEvent::ViewerCount(vc) => {
                self.latest_viewer_count = Some(vc.concurrent_viewers);
            }
            CoreEvent::SystemHealth(health) => {
                self.push_health(envelope.timestamp_utc, (**health).clone());
            }
            _ => {}
        }

        if self.feed_events.len() >= MAX_FEED_EVENTS {
            self.feed_events.pop_front();
        }
        self.feed_events.push_back(envelope);
    }

    fn push_health(&mut self, timestamp_utc: DateTime<Utc>, event: SystemHealthEvent) {
        if self.health_alerts.len() >= MAX_HEALTH_ALERTS {
            self.health_alerts.pop_front();
        }
        self.health_alerts.push_back(HealthAlertEntry {
            timestamp_utc,
            event,
        });
    }

    /// Clears the event feed ring buffer.
    pub fn clear_feed(&mut self) {
        self.feed_events.clear();
    }
}

/// Spawns the async UI bridge task on the isolated Tokio runtime.
///
/// Calls `ctx.request_repaint()` exclusively when an event arrives or lag occurs,
/// keeping idle CPU/GPU usage near zero.
pub fn spawn_ui_bridge(
    rt: &TokioHandle,
    core: &CoreHandle,
    shared: Arc<Mutex<UiSharedState>>,
    ctx: egui::Context,
) {
    let mut rx = core.subscribe();
    rt.spawn(async move {
        loop {
            match rx.recv().await {
                Ok(envelope) => {
                    if let Ok(mut guard) = shared.lock() {
                        guard.push_envelope(envelope);
                    }
                    ctx.request_repaint();
                }
                Err(RecvError::Lagged(skipped)) => {
                    if let Ok(mut guard) = shared.lock() {
                        guard.push_health(
                            Utc::now(),
                            SystemHealthEvent {
                                subsystem: ttl_protocol::HealthSubsystem::EventBus,
                                severity: ttl_protocol::HealthSeverity::Warn,
                                code: "UI_SUBSCRIBER_LAGGED".to_owned(),
                                message: format!("UI bridge skipped {skipped} events under burst."),
                            },
                        );
                    }
                    ctx.request_repaint();
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}
