//! Token Bucket Rate Limiter (SRS Section 4.4, `R.01`).
//!
//! Enforces per-action class buckets plus the Global Outbound Cap:
//! - `SendChat`: burst 2 / 1 per 3.0s / queue 16 (drop oldest non-mod reply; emit `Warn`)
//! - `PinComment`: burst 1 / 1 per 10.0s / queue 4 (replace pending pin with latest)
//! - `MuteUser` / `UnmuteUser` / `BanUser`: burst 3 / 1 per 2.0s / queue 32 (never drop; FIFO)
//! - Global Outbound Cap: burst 4 / 1 per 1.5s across all classes combined

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ttl_protocol::{
    HealthSeverity, HealthSubsystem, OutboundAction, SystemHealthEvent,
};

/// Action class sharing a token bucket and pending queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionClass {
    /// Chat messages and custom command replies.
    SendChat,
    /// Pinning a comment.
    PinComment,
    /// Moderation actions (`MuteUser`, `UnmuteUser`, `BanUser`).
    Moderation,
}

impl ActionClass {
    /// Classifies an [`OutboundAction`] into its rate-limiter bucket class.
    #[must_use]
    pub const fn of(action: &OutboundAction) -> Self {
        match action {
            OutboundAction::SendChat { .. } => Self::SendChat,
            OutboundAction::PinComment { .. } => Self::PinComment,
            OutboundAction::MuteUser { .. }
            | OutboundAction::UnmuteUser { .. }
            | OutboundAction::BanUser { .. }
            | OutboundAction::UnbanUser { .. } => Self::Moderation,
        }
    }
}

/// Result of enqueueing an outbound action into the rate limiter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueOutcome {
    /// `true` if the action was accepted into the queue.
    pub accepted: bool,
    /// Optional `SystemHealth` warning (e.g. when a non-mod chat reply was dropped on overflow).
    pub health_warning: Option<SystemHealthEvent>,
}

/// Single continuous-refill token bucket.
#[derive(Debug, Clone)]
struct TokenBucket {
    capacity: f64,
    tokens: f64,
    refill_interval: Duration,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(capacity: u32, refill_interval: Duration, now: Instant) -> Self {
        Self {
            capacity: f64::from(capacity),
            tokens: f64::from(capacity),
            refill_interval,
            last_refill: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        if now <= self.last_refill {
            return;
        }
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        let interval = self.refill_interval.as_secs_f64();
        if interval > 0.0 {
            let added = elapsed / interval;
            self.tokens = (self.tokens + added).min(self.capacity);
        }
        self.last_refill = now;
    }

    fn has_token(&mut self, now: Instant) -> bool {
        self.refill(now);
        self.tokens >= 1.0
    }

    fn consume(&mut self) {
        self.tokens = (self.tokens - 1.0).max(0.0);
    }

    fn time_until_token(&mut self, now: Instant) -> Duration {
        self.refill(now);
        if self.tokens >= 1.0 {
            Duration::ZERO
        } else {
            let deficit = 1.0 - self.tokens;
            Duration::from_secs_f64(deficit * self.refill_interval.as_secs_f64())
        }
    }
}

/// Multi-class token bucket rate limiter with bounded queues and Global Outbound Cap.
#[derive(Debug)]
pub struct OutboundRateLimiter {
    global: TokenBucket,
    send_chat: TokenBucket,
    pin_comment: TokenBucket,
    moderation: TokenBucket,
    chat_queue: VecDeque<OutboundAction>,
    pin_queue: VecDeque<OutboundAction>,
    mod_queue: VecDeque<OutboundAction>,
    chat_queue_cap: usize,
    pin_queue_cap: usize,
    mod_queue_soft_cap: usize,
}

impl Default for OutboundRateLimiter {
    fn default() -> Self {
        Self::new_at(Instant::now())
    }
}

impl OutboundRateLimiter {
    /// Creates a rate limiter configured with the exact SRS Section 4.4 parameters.
    #[must_use]
    pub fn new() -> Self {
        Self::new_at(Instant::now())
    }

    /// Creates a rate limiter initialized at a deterministic `Instant` (ideal for tests).
    #[must_use]
    pub fn new_at(now: Instant) -> Self {
        Self {
            // Global Outbound Cap: burst 4 / 1 per 1.5s
            global: TokenBucket::new(4, Duration::from_millis(1500), now),
            // SendChat: burst 2 / 1 per 3.0s / queue 16
            send_chat: TokenBucket::new(2, Duration::from_secs(3), now),
            // PinComment: burst 1 / 1 per 10.0s / queue 4
            pin_comment: TokenBucket::new(1, Duration::from_secs(10), now),
            // Mute/Unmute/Ban: burst 3 / 1 per 2.0s / queue 32
            moderation: TokenBucket::new(3, Duration::from_secs(2), now),
            chat_queue: VecDeque::with_capacity(16),
            pin_queue: VecDeque::with_capacity(4),
            mod_queue: VecDeque::with_capacity(32),
            chat_queue_cap: 16,
            pin_queue_cap: 4,
            mod_queue_soft_cap: 32,
        }
    }

    /// Attempts to acquire a token immediately for `class` plus the global cap at `now`.
    /// Returns `Ok(())` if both tokens were consumed, or `Err(wait_duration)` indicating
    /// how long until both buckets will have a token.
    pub fn try_acquire_at(&mut self, class: ActionClass, now: Instant) -> Result<(), Duration> {
        let global_wait = self.global.time_until_token(now);
        let class_wait = self.bucket_mut(class).time_until_token(now);
        if global_wait.is_zero() && class_wait.is_zero() {
            self.global.consume();
            self.bucket_mut(class).consume();
            Ok(())
        } else {
            Err(global_wait.max(class_wait))
        }
    }

    /// Enqueues an action applying the SRS Section 4.4 per-class overflow policy:
    /// - `SendChat`: queue depth 16; drop oldest non-mod reply and emit `Warn`.
    /// - `PinComment`: queue depth 4; replace pending pin with latest.
    /// - `Moderation`: queue depth 32; never drop, preserve FIFO order.
    pub fn enqueue(&mut self, action: OutboundAction) -> EnqueueOutcome {
        match &action {
            OutboundAction::SendChat { .. } => {
                let mut warning = None;
                if self.chat_queue.len() >= self.chat_queue_cap {
                    // Drop oldest non-mod reply first; if all are mod-priority, drop oldest.
                    let drop_idx = self
                        .chat_queue
                        .iter()
                        .position(|item| {
                            matches!(
                                item,
                                OutboundAction::SendChat {
                                    is_mod_priority: false,
                                    ..
                                }
                            )
                        })
                        .unwrap_or(0);
                    self.chat_queue.remove(drop_idx);
                    warning = Some(SystemHealthEvent {
                        subsystem: HealthSubsystem::RateLimiter,
                        severity: HealthSeverity::Warn,
                        code: "SEND_CHAT_QUEUE_OVERFLOW".to_owned(),
                        message: "SendChat queue reached capacity (16); dropped oldest non-mod reply."
                            .to_owned(),
                    });
                }
                self.chat_queue.push_back(action);
                EnqueueOutcome {
                    accepted: true,
                    health_warning: warning,
                }
            }
            OutboundAction::PinComment { .. } => {
                if self.pin_queue.len() >= self.pin_queue_cap {
                    // Replace latest pending pin so the newest pin takes precedence.
                    self.pin_queue.pop_back();
                }
                self.pin_queue.push_back(action);
                EnqueueOutcome {
                    accepted: true,
                    health_warning: None,
                }
            }
            OutboundAction::MuteUser { .. }
            | OutboundAction::UnmuteUser { .. }
            | OutboundAction::BanUser { .. }
            | OutboundAction::UnbanUser { .. } => {
                let warning = if self.mod_queue.len() >= self.mod_queue_soft_cap {
                    Some(SystemHealthEvent {
                        subsystem: HealthSubsystem::RateLimiter,
                        severity: HealthSeverity::Warn,
                        code: "MOD_QUEUE_HIGH_WATER".to_owned(),
                        message: format!(
                            "Moderation queue depth ({}) exceeded nominal depth ({}); retaining all items in FIFO order.",
                            self.mod_queue.len() + 1,
                            self.mod_queue_soft_cap
                        ),
                    })
                } else {
                    None
                };
                self.mod_queue.push_back(action);
                EnqueueOutcome {
                    accepted: true,
                    health_warning: warning,
                }
            }
        }
    }

    /// Polls the next ready queued action at `now`, prioritizing Moderation > Pin > Chat
    /// while respecting both per-class and Global Outbound Cap buckets.
    pub fn poll_next_at(&mut self, now: Instant) -> Option<OutboundAction> {
        if !self.global.has_token(now) {
            return None;
        }

        if !self.mod_queue.is_empty() && self.moderation.has_token(now) {
            self.global.consume();
            self.moderation.consume();
            return self.mod_queue.pop_front();
        }
        if !self.pin_queue.is_empty() && self.pin_comment.has_token(now) {
            self.global.consume();
            self.pin_comment.consume();
            return self.pin_queue.pop_front();
        }
        if !self.chat_queue.is_empty() && self.send_chat.has_token(now) {
            self.global.consume();
            self.send_chat.consume();
            return self.chat_queue.pop_front();
        }

        None
    }

    /// Returns total pending actions across all class queues.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.chat_queue.len() + self.pin_queue.len() + self.mod_queue.len()
    }

    /// Returns pending queue depth for a specific action class.
    #[must_use]
    pub fn queue_len(&self, class: ActionClass) -> usize {
        match class {
            ActionClass::SendChat => self.chat_queue.len(),
            ActionClass::PinComment => self.pin_queue.len(),
            ActionClass::Moderation => self.mod_queue.len(),
        }
    }

    fn bucket_mut(&mut self, class: ActionClass) -> &mut TokenBucket {
        match class {
            ActionClass::SendChat => &mut self.send_chat,
            ActionClass::PinComment => &mut self.pin_comment,
            ActionClass::Moderation => &mut self.moderation,
        }
    }
}

#[cfg(test)]
mod tests {
    use ttl_protocol::ViewerId;

    use super::*;

    #[test]
    fn send_chat_burst_refill_and_overflow_drops_oldest_non_mod() {
        let t0 = Instant::now();
        let mut rl = OutboundRateLimiter::new_at(t0);

        // SendChat burst = 2, refill = 1 / 3.0s
        assert!(rl.try_acquire_at(ActionClass::SendChat, t0).is_ok());
        assert!(rl.try_acquire_at(ActionClass::SendChat, t0).is_ok());
        let wait = rl.try_acquire_at(ActionClass::SendChat, t0).unwrap_err();
        assert!(wait >= Duration::from_secs(2));

        // After 3.0s, 1 token refills.
        assert!(
            rl.try_acquire_at(ActionClass::SendChat, t0 + Duration::from_secs(3))
                .is_ok()
        );

        // Enqueue 16 items (first is mod-priority, second is non-mod, rest non-mod).
        rl.enqueue(OutboundAction::SendChat {
            text: "mod-0".to_owned(),
            is_mod_priority: true,
        });
        for i in 1..16 {
            let outcome = rl.enqueue(OutboundAction::SendChat {
                text: format!("msg-{i}"),
                is_mod_priority: false,
            });
            assert!(outcome.health_warning.is_none());
        }
        assert_eq!(rl.queue_len(ActionClass::SendChat), 16);

        // 17th item triggers overflow: drops oldest non-mod ("msg-1"), keeps "mod-0", emits Warn.
        let overflow = rl.enqueue(OutboundAction::SendChat {
            text: "msg-16".to_owned(),
            is_mod_priority: false,
        });
        assert!(overflow.accepted);
        assert!(overflow.health_warning.is_some());
        assert_eq!(rl.queue_len(ActionClass::SendChat), 16);

        // Poll at t0 + 10s: first item out must still be "mod-0", second "msg-2".
        let t1 = t0 + Duration::from_secs(10);
        let first = rl.poll_next_at(t1).unwrap();
        assert_eq!(
            first,
            OutboundAction::SendChat {
                text: "mod-0".to_owned(),
                is_mod_priority: true
            }
        );
        let second = rl.poll_next_at(t1).unwrap();
        assert_eq!(
            second,
            OutboundAction::SendChat {
                text: "msg-2".to_owned(),
                is_mod_priority: false
            }
        );
    }

    #[test]
    fn global_cap_limits_combined_classes_and_moderation_never_drops() {
        let t0 = Instant::now();
        let mut rl = OutboundRateLimiter::new_at(t0);

        // Global cap = 4 tokens / 1 per 1.5s.
        // Consume 3 moderation + 1 pin = 4 global tokens.
        assert!(rl.try_acquire_at(ActionClass::Moderation, t0).is_ok());
        assert!(rl.try_acquire_at(ActionClass::Moderation, t0).is_ok());
        assert!(rl.try_acquire_at(ActionClass::Moderation, t0).is_ok());
        assert!(rl.try_acquire_at(ActionClass::PinComment, t0).is_ok());

        // Even though SendChat still has 2 tokens, global cap is exhausted!
        assert!(rl.try_acquire_at(ActionClass::SendChat, t0).is_err());

        // After 1.5s global cap refills 1 token.
        assert!(
            rl.try_acquire_at(ActionClass::SendChat, t0 + Duration::from_millis(1500))
                .is_ok()
        );

        // Moderation queue never drops even beyond 32 entries (FIFO preserved).
        for i in 0..35 {
            let out = rl.enqueue(OutboundAction::MuteUser {
                target_user_id: ViewerId::new(format!("u{i}")),
                target_username: None,
                target_nickname: None,
                duration_sec: 60,
            });
            assert!(out.accepted);
        }
        assert_eq!(rl.queue_len(ActionClass::Moderation), 35);
    }
}
