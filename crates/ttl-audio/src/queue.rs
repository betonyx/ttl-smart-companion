//! Bounded TTS priority queue (capacity `32`, SRS Section 5.3).
//!
//! - `High` (Gifts / Mod Alerts) preempts queued `Normal` (Chat / Rule TTS) items.
//! - In-flight `High` utterances are never cut off by subsequent `High` or `Normal` items.

use std::collections::VecDeque;

use ttl_protocol::{TtsPriority, TtsQueueItem};

/// Hard capacity of the bounded TTS priority queue (SRS Section 5.3).
pub const TTS_QUEUE_CAPACITY: usize = 32;

/// Bounded priority queue separating `High` and `Normal` utterances.
#[derive(Debug, Default)]
pub struct TtsPriorityQueue {
    high: VecDeque<TtsQueueItem>,
    normal: VecDeque<TtsQueueItem>,
}

impl TtsPriorityQueue {
    /// Creates an empty bounded priority queue.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Total queued items across both priority tiers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.high.len() + self.normal.len()
    }

    /// Returns `true` if no utterances are pending.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Enqueues a [`TtsQueueItem`], enforcing capacity `32`.
    ///
    /// - If at capacity and a `High` item arrives, the newest/back `Normal` item is
    ///   evicted to make room for the `High` item.
    /// - If at capacity and a `Normal` item arrives (or all 32 slots are `High`), the
    ///   incoming item is dropped and `false` is returned.
    pub fn enqueue(&mut self, item: TtsQueueItem) -> bool {
        match item.priority {
            TtsPriority::High => {
                if self.len() >= TTS_QUEUE_CAPACITY && self.normal.pop_back().is_none() {
                    return false;
                }
                self.high.push_back(item);
                true
            }
            TtsPriority::Normal => {
                if self.len() >= TTS_QUEUE_CAPACITY {
                    return false;
                }
                self.normal.push_back(item);
                true
            }
        }
    }

    /// Pops the next utterance to synthesize/play (`High` always before `Normal`).
    pub fn pop_next(&mut self) -> Option<TtsQueueItem> {
        self.high.pop_front().or_else(|| self.normal.pop_front())
    }

    /// Clears all queued utterances and returns the number removed.
    pub fn flush(&mut self) -> usize {
        let count = self.len();
        self.high.clear();
        self.normal.clear();
        count
    }

    /// Returns a snapshot of queued items in execution order (`High` FIFO, then `Normal` FIFO).
    #[must_use]
    pub fn snapshot(&self) -> Vec<TtsQueueItem> {
        self.high
            .iter()
            .chain(self.normal.iter())
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn make_item(text: &str, priority: TtsPriority) -> TtsQueueItem {
        TtsQueueItem {
            id: Uuid::new_v4(),
            alias: "vr_headset".to_owned(),
            voice: "test".to_owned(),
            text: text.to_owned(),
            priority,
        }
    }

    #[test]
    fn high_priority_preempts_queued_normal_items_in_fifo_order() {
        let mut q = TtsPriorityQueue::new();
        assert!(q.enqueue(make_item("chat-1", TtsPriority::Normal)));
        assert!(q.enqueue(make_item("chat-2", TtsPriority::Normal)));
        assert!(q.enqueue(make_item("gift-1", TtsPriority::High)));
        assert!(q.enqueue(make_item("gift-2", TtsPriority::High)));

        assert_eq!(q.pop_next().unwrap().text, "gift-1");
        assert_eq!(q.pop_next().unwrap().text, "gift-2");
        assert_eq!(q.pop_next().unwrap().text, "chat-1");
        assert_eq!(q.pop_next().unwrap().text, "chat-2");
        assert!(q.pop_next().is_none());
    }

    #[test]
    fn queue_respects_capacity_32_and_high_evicts_normal() {
        let mut q = TtsPriorityQueue::new();
        for i in 0..TTS_QUEUE_CAPACITY {
            assert!(q.enqueue(make_item(&format!("n-{i}"), TtsPriority::Normal)));
        }
        // Normal dropped when full
        assert!(!q.enqueue(make_item("overflow-normal", TtsPriority::Normal)));
        assert_eq!(q.len(), TTS_QUEUE_CAPACITY);

        // High evicts a Normal item and jumps to the front
        assert!(q.enqueue(make_item("urgent-gift", TtsPriority::High)));
        assert_eq!(q.len(), TTS_QUEUE_CAPACITY);
        assert_eq!(q.pop_next().unwrap().text, "urgent-gift");
    }
}
