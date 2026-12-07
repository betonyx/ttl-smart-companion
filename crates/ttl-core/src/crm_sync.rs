//! Viewer CRM mutation tracking and throttled cache synchronization.

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use ttl_protocol::{CoreEvent, ViewerQuery, ViewerSummary};
use ttl_storage::StorageHandle;

const CRM_SYNC_MIN_INTERVAL: Duration = Duration::from_millis(250);

/// Returns `true` when `event` mutates Viewer CRM aggregates or badges.
pub(crate) fn is_crm_mutating_event(event: &CoreEvent) -> bool {
    matches!(
        event,
        CoreEvent::Chat(_)
            | CoreEvent::Gift(_)
            | CoreEvent::Follow(_)
            | CoreEvent::LikeBatch(_)
            | CoreEvent::Join(_)
            | CoreEvent::Share(_)
    )
}

/// Manages throttled Viewer CRM cache refreshes so high-rate live chat/like bursts
/// do not saturate the single-writer SQLite actor.
pub(crate) struct CrmSyncState {
    pub last_query: ViewerQuery,
    dirty: bool,
    last_sync: Instant,
}

impl CrmSyncState {
    pub fn new() -> Self {
        Self {
            last_query: ViewerQuery::default(),
            dirty: false,
            last_sync: Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(Instant::now),
        }
    }

    /// Marks the cache dirty and refreshes immediately if the throttle window has elapsed.
    pub async fn notify_mutation(
        &mut self,
        storage: &StorageHandle,
        crm_cache: &Arc<RwLock<Vec<ViewerSummary>>>,
    ) {
        if self.last_sync.elapsed() >= CRM_SYNC_MIN_INTERVAL {
            self.refresh_now(storage, crm_cache).await;
        } else {
            self.dirty = true;
        }
    }

    /// Refreshes the cache if dirty and the throttle window has elapsed (called on 500ms tick).
    pub async fn flush_if_dirty(
        &mut self,
        storage: &StorageHandle,
        crm_cache: &Arc<RwLock<Vec<ViewerSummary>>>,
    ) {
        if self.dirty && self.last_sync.elapsed() >= CRM_SYNC_MIN_INTERVAL {
            self.refresh_now(storage, crm_cache).await;
        }
    }

    /// Unconditionally refreshes the cached viewer list using `self.last_query`.
    pub async fn refresh_now(
        &mut self,
        storage: &StorageHandle,
        crm_cache: &Arc<RwLock<Vec<ViewerSummary>>>,
    ) {
        if let Ok(rows) = storage.query_viewers(self.last_query.clone()).await
            && let Ok(mut guard) = crm_cache.write()
        {
            *guard = rows;
        }
        self.dirty = false;
        self.last_sync = Instant::now();
    }
}
