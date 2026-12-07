//! Viewer CRM persistence logic executed inside the single-writer SQLite actor.
//!
//! Enforces:
//! - Immutable `user_id` keying
//! - Zero double-counting of gift streaks (`repeat_end == true` only)
//! - Zero CRM pollution during `EventSource::Replay`
//! - Configurable automatic tags (`Regular`, `VIP`) alongside manual tags and `custom_notes`

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use ttl_protocol::{
    CrmAutoTagConfig, EventSource, TagSource, ViewerId, ViewerProfile, ViewerQuery,
    ViewerSessionHistory, ViewerSnapshot, ViewerSortBy, ViewerSummary, ViewerTag,
};
use uuid::Uuid;

use crate::error::StorageResult;

/// Input payload for enriching and persisting a viewer interaction in the CRM.
#[derive(Debug, Clone)]
pub struct ViewerEventUpdate {
    /// Active session identifier.
    pub session_id: Uuid,
    /// Room handle associated with the session.
    pub room_handle: String,
    /// Origin of the event (`Live`, `Replay`, or `Synthetic`).
    pub source: EventSource,
    /// Raw viewer identity observed on the incoming event.
    pub viewer: ViewerSnapshot,
    /// Number of chat messages to add (typically `1` for `Chat`, `0` otherwise).
    pub message_delta: u64,
    /// Number of likes to add (for `LikeBatch`).
    pub likes_delta: u64,
    /// Settled gift coins to add. Must already be gated by `gift.repeat_end == true`.
    pub settled_coins_delta: u64,
    /// Configurable auto-tag thresholds.
    pub auto_tags: CrmAutoTagConfig,
}

/// Enriches a viewer snapshot from SQLite, persisting updates when `source != Replay`
/// and incrementing coin totals strictly when `source == EventSource::Live`.
pub(crate) fn enrich_viewer_event(
    conn: &Connection,
    input: &ViewerEventUpdate,
    writable: bool,
) -> StorageResult<ViewerSnapshot> {
    // Replay events and ReadOnlyDegraded storage never mutate CRM state.
    if input.source == EventSource::Replay || !writable {
        return enrich_readonly(conn, &input.viewer);
    }

    let now = Utc::now().to_rfc3339();
    // Coins are strictly accounted for live settled gifts (`source == EventSource::Live`).
    let live_coins_delta = if input.source == EventSource::Live {
        input.settled_coins_delta
    } else {
        0
    };

    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let res = (|| -> StorageResult<ViewerSnapshot> {
        // Ensure parent session row exists so viewer_session_stats FK is always valid.
        conn.execute(
            "INSERT OR IGNORE INTO sessions (
                session_id, room_handle, started_at_utc, source, total_messages, total_coins
             ) VALUES (?1, ?2, ?3, ?4, 0, 0)",
            params![
                input.session_id.to_string(),
                input.room_handle,
                now,
                input.source.as_str(),
            ],
        )?;

        conn.execute(
            "INSERT INTO viewers (
                user_id, sec_uid, username, display_name,
                first_seen_at_utc, last_seen_at_utc,
                message_count, total_coins_gifted,
                is_tiktok_mod, is_local_mod_whitelisted
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(user_id) DO UPDATE SET
                sec_uid = COALESCE(excluded.sec_uid, viewers.sec_uid),
                username = excluded.username,
                display_name = excluded.display_name,
                last_seen_at_utc = excluded.last_seen_at_utc,
                message_count = viewers.message_count + excluded.message_count,
                total_coins_gifted = viewers.total_coins_gifted + excluded.total_coins_gifted,
                is_tiktok_mod = excluded.is_tiktok_mod",
            params![
                input.viewer.user_id.as_str(),
                input.viewer.sec_uid,
                input.viewer.username,
                input.viewer.display_name,
                now,
                input.message_delta as i64,
                live_coins_delta as i64,
                i64::from(input.viewer.is_tiktok_mod),
                i64::from(input.viewer.is_local_mod_whitelisted),
            ],
        )?;

        conn.execute(
            "INSERT INTO viewer_session_stats (
                session_id, user_id, messages, likes, coins_gifted, joined_at_utc
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(session_id, user_id) DO UPDATE SET
                messages = viewer_session_stats.messages + excluded.messages,
                likes = viewer_session_stats.likes + excluded.likes,
                coins_gifted = viewer_session_stats.coins_gifted + excluded.coins_gifted",
            params![
                input.session_id.to_string(),
                input.viewer.user_id.as_str(),
                input.message_delta as i64,
                input.likes_delta as i64,
                live_coins_delta as i64,
                now,
            ],
        )?;

        if input.message_delta > 0 || live_coins_delta > 0 {
            conn.execute(
                "UPDATE sessions
                 SET total_messages = total_messages + ?2,
                     total_coins = total_coins + ?3
                 WHERE session_id = ?1",
                params![
                    input.session_id.to_string(),
                    input.message_delta as i64,
                    live_coins_delta as i64,
                ],
            )?;
        }

        // Read back authoritative counters to evaluate automatic tags.
        let (msg_count, total_coins, is_local_mod): (i64, i64, i64) = conn.query_row(
            "SELECT message_count, total_coins_gifted, is_local_mod_whitelisted
             FROM viewers WHERE user_id = ?1",
            params![input.viewer.user_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;

        let session_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM viewer_session_stats WHERE user_id = ?1",
            params![input.viewer.user_id.as_str()],
            |row| row.get(0),
        )?;

        let msg_count_u64 = u64::try_from(msg_count.max(0)).unwrap_or(0);
        let total_coins_u64 = u64::try_from(total_coins.max(0)).unwrap_or(0);
        let session_count_u64 = u64::try_from(session_count.max(0)).unwrap_or(0);

        if (input.auto_tags.regular_message_threshold > 0
            && msg_count_u64 >= input.auto_tags.regular_message_threshold)
            || (input.auto_tags.regular_session_threshold > 0
                && session_count_u64 >= input.auto_tags.regular_session_threshold)
        {
            conn.execute(
                "INSERT OR IGNORE INTO viewer_tags (user_id, tag, source, assigned_at_utc)
                 VALUES (?1, 'Regular', 'auto', ?2)",
                params![input.viewer.user_id.as_str(), now],
            )?;
        }

        if input.auto_tags.vip_coins_threshold > 0
            && total_coins_u64 >= input.auto_tags.vip_coins_threshold
        {
            conn.execute(
                "INSERT OR IGNORE INTO viewer_tags (user_id, tag, source, assigned_at_utc)
                 VALUES (?1, 'VIP', 'auto', ?2)",
                params![input.viewer.user_id.as_str(), now],
            )?;
        }

        let tags = load_viewer_tag_names(conn, input.viewer.user_id.as_str())?;

        Ok(ViewerSnapshot {
            user_id: input.viewer.user_id.clone(),
            sec_uid: input.viewer.sec_uid.clone(),
            username: input.viewer.username.clone(),
            display_name: input.viewer.display_name.clone(),
            is_tiktok_mod: input.viewer.is_tiktok_mod,
            is_local_mod_whitelisted: is_local_mod != 0,
            total_coins_gifted: total_coins_u64,
            message_count: msg_count_u64,
            tags,
        })
    })();

    match res {
        Ok(snapshot) => {
            conn.execute_batch("COMMIT;")?;
            Ok(snapshot)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(err)
        }
    }
}

fn enrich_readonly(conn: &Connection, incoming: &ViewerSnapshot) -> StorageResult<ViewerSnapshot> {
    let existing: Option<(i64, i64, i64)> = conn
        .query_row(
            "SELECT message_count, total_coins_gifted, is_local_mod_whitelisted
             FROM viewers WHERE user_id = ?1",
            params![incoming.user_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;

    let Some((msg_count, total_coins, is_local_mod)) = existing else {
        return Ok(incoming.clone());
    };
    let tags = load_viewer_tag_names(conn, incoming.user_id.as_str())?;

    Ok(ViewerSnapshot {
        user_id: incoming.user_id.clone(),
        sec_uid: incoming.sec_uid.clone(),
        username: incoming.username.clone(),
        display_name: incoming.display_name.clone(),
        is_tiktok_mod: incoming.is_tiktok_mod,
        is_local_mod_whitelisted: is_local_mod != 0,
        total_coins_gifted: u64::try_from(total_coins.max(0)).unwrap_or(0),
        message_count: u64::try_from(msg_count.max(0)).unwrap_or(0),
        tags,
    })
}

pub(crate) fn update_viewer_notes(
    conn: &Connection,
    user_id: &ViewerId,
    notes: &str,
) -> StorageResult<()> {
    conn.execute(
        "UPDATE viewers SET custom_notes = ?2 WHERE user_id = ?1",
        params![user_id.as_str(), notes],
    )?;
    Ok(())
}

pub(crate) fn add_viewer_tag(
    conn: &Connection,
    user_id: &ViewerId,
    tag: &str,
    source: TagSource,
) -> StorageResult<()> {
    let clean = tag.trim();
    if clean.is_empty() {
        return Ok(());
    }
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO viewer_tags (user_id, tag, source, assigned_at_utc)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(user_id, tag) DO UPDATE SET
            source = excluded.source,
            assigned_at_utc = excluded.assigned_at_utc",
        params![user_id.as_str(), clean, source.as_str(), now],
    )?;
    Ok(())
}

pub(crate) fn remove_viewer_tag(
    conn: &Connection,
    user_id: &ViewerId,
    tag: &str,
) -> StorageResult<()> {
    conn.execute(
        "DELETE FROM viewer_tags WHERE user_id = ?1 AND tag = ?2",
        params![user_id.as_str(), tag.trim()],
    )?;
    Ok(())
}

pub(crate) fn query_viewers(
    conn: &Connection,
    query: &ViewerQuery,
) -> StorageResult<Vec<ViewerSummary>> {
    let order_clause = match query.sort_by {
        ViewerSortBy::LastSeen => "v.last_seen_at_utc DESC, v.user_id ASC",
        ViewerSortBy::TotalCoins => "v.total_coins_gifted DESC, v.last_seen_at_utc DESC",
    };

    let search_pattern = query
        .search
        .as_deref()
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{s}%"));

    let tag_filter = query
        .tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let sql = format!(
        "SELECT v.user_id, v.sec_uid, v.username, v.display_name,
                v.first_seen_at_utc, v.last_seen_at_utc,
                v.message_count, v.total_coins_gifted,
                v.is_tiktok_mod, v.is_local_mod_whitelisted
         FROM viewers v
         WHERE (?1 IS NULL OR v.username LIKE ?1 COLLATE NOCASE OR v.display_name LIKE ?1 COLLATE NOCASE)
           AND (?2 IS NULL OR EXISTS (
                SELECT 1 FROM viewer_tags t
                WHERE t.user_id = v.user_id AND t.tag = ?2 COLLATE NOCASE
           ))
         ORDER BY {order_clause}
         LIMIT ?3"
    );

    let limit = i64::from(query.limit.clamp(1, 1000));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![search_pattern, tag_filter, limit], |row| {
        let user_id: String = row.get(0)?;
        let msg_count: i64 = row.get(6)?;
        let coins: i64 = row.get(7)?;
        let is_tt_mod: i64 = row.get(8)?;
        let is_local_mod: i64 = row.get(9)?;
        Ok(ViewerSummary {
            user_id: ViewerId::new(user_id),
            sec_uid: row.get(1)?,
            username: row.get(2)?,
            display_name: row.get(3)?,
            first_seen_at_utc: row.get(4)?,
            last_seen_at_utc: row.get(5)?,
            message_count: u64::try_from(msg_count.max(0)).unwrap_or(0),
            total_coins_gifted: u64::try_from(coins.max(0)).unwrap_or(0),
            is_tiktok_mod: is_tt_mod != 0,
            is_local_mod_whitelisted: is_local_mod != 0,
            tags: Vec::new(),
        })
    })?;

    let mut out = Vec::new();
    for item in rows {
        let mut summary = item?;
        summary.tags = load_viewer_tags(conn, summary.user_id.as_str())?;
        out.push(summary);
    }
    Ok(out)
}

pub(crate) fn get_viewer_profile(
    conn: &Connection,
    user_id: &ViewerId,
) -> StorageResult<Option<ViewerProfile>> {
    let row = conn
        .query_row(
            "SELECT user_id, sec_uid, username, display_name,
                    first_seen_at_utc, last_seen_at_utc,
                    message_count, total_coins_gifted,
                    custom_notes, is_tiktok_mod, is_local_mod_whitelisted
             FROM viewers
             WHERE user_id = ?1",
            params![user_id.as_str()],
            |row| {
                let uid: String = row.get(0)?;
                let msg_count: i64 = row.get(6)?;
                let coins: i64 = row.get(7)?;
                let notes: String = row.get(8)?;
                let is_tt_mod: i64 = row.get(9)?;
                let is_local_mod: i64 = row.get(10)?;
                Ok((
                    ViewerSummary {
                        user_id: ViewerId::new(uid),
                        sec_uid: row.get(1)?,
                        username: row.get(2)?,
                        display_name: row.get(3)?,
                        first_seen_at_utc: row.get(4)?,
                        last_seen_at_utc: row.get(5)?,
                        message_count: u64::try_from(msg_count.max(0)).unwrap_or(0),
                        total_coins_gifted: u64::try_from(coins.max(0)).unwrap_or(0),
                        is_tiktok_mod: is_tt_mod != 0,
                        is_local_mod_whitelisted: is_local_mod != 0,
                        tags: Vec::new(),
                    },
                    notes,
                ))
            },
        )
        .optional()?;

    let Some((mut summary, custom_notes)) = row else {
        return Ok(None);
    };

    summary.tags = load_viewer_tags(conn, user_id.as_str())?;

    let mut stmt = conn.prepare(
        "SELECT s.session_id, s.room_handle, s.started_at_utc,
                vss.messages, vss.likes, vss.coins_gifted, vss.joined_at_utc
         FROM viewer_session_stats vss
         JOIN sessions s ON s.session_id = vss.session_id
         WHERE vss.user_id = ?1
         ORDER BY vss.joined_at_utc DESC
         LIMIT 50",
    )?;
    let session_rows = stmt.query_map(params![user_id.as_str()], |row| {
        let messages: i64 = row.get(3)?;
        let likes: i64 = row.get(4)?;
        let coins: i64 = row.get(5)?;
        Ok(ViewerSessionHistory {
            session_id: row.get(0)?,
            room_handle: row.get(1)?,
            started_at_utc: row.get(2)?,
            messages: u64::try_from(messages.max(0)).unwrap_or(0),
            likes: u64::try_from(likes.max(0)).unwrap_or(0),
            coins_gifted: u64::try_from(coins.max(0)).unwrap_or(0),
            joined_at_utc: row.get(6)?,
        })
    })?;

    let mut sessions = Vec::new();
    for item in session_rows {
        sessions.push(item?);
    }

    Ok(Some(ViewerProfile {
        summary,
        custom_notes,
        sessions,
    }))
}

fn load_viewer_tags(conn: &Connection, user_id: &str) -> StorageResult<Vec<ViewerTag>> {
    let mut stmt = conn.prepare(
        "SELECT tag, source, assigned_at_utc
         FROM viewer_tags
         WHERE user_id = ?1
         ORDER BY source ASC, tag ASC",
    )?;
    let rows = stmt.query_map(params![user_id], |row| {
        let source_str: String = row.get(1)?;
        let source = if source_str == "manual" {
            TagSource::Manual
        } else {
            TagSource::Auto
        };
        Ok(ViewerTag {
            tag: row.get(0)?,
            source,
            assigned_at_utc: row.get(2)?,
        })
    })?;

    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn load_viewer_tag_names(conn: &Connection, user_id: &str) -> StorageResult<Vec<String>> {
    let tags = load_viewer_tags(conn, user_id)?;
    Ok(tags.into_iter().map(|t| t.tag).collect())
}

/// Upserts a namespaced JSON metadata value for `(user_id, addon_id, meta_key)` in
/// `viewer_addon_metadata` (SRS Section 4.3 / 5.5 `crm:meta_write`).
pub(crate) fn set_viewer_addon_meta(
    conn: &Connection,
    user_id: &ViewerId,
    addon_id: &str,
    meta_key: &str,
    meta_value_json: &str,
) -> StorageResult<()> {
    let now = Utc::now().to_rfc3339();
    // Ensure viewer row exists to satisfy foreign key constraint if called before chat.
    conn.execute(
        "INSERT OR IGNORE INTO viewers (
            user_id, username, display_name, first_seen_at_utc, last_seen_at_utc
         ) VALUES (?1, ?1, ?1, ?2, ?2)",
        params![user_id.as_str(), now],
    )?;
    conn.execute(
        "INSERT INTO viewer_addon_metadata (
            user_id, addon_id, meta_key, meta_value_json, updated_at_utc
         ) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(user_id, addon_id, meta_key) DO UPDATE SET
            meta_value_json = excluded.meta_value_json,
            updated_at_utc = excluded.updated_at_utc",
        params![user_id.as_str(), addon_id, meta_key, meta_value_json, now],
    )?;
    Ok(())
}

/// Reads a namespaced JSON metadata value for `(user_id, addon_id, meta_key)` from
/// `viewer_addon_metadata`.
pub(crate) fn get_viewer_addon_meta(
    conn: &Connection,
    user_id: &ViewerId,
    addon_id: &str,
    meta_key: &str,
) -> StorageResult<Option<String>> {
    let val = conn
        .query_row(
            "SELECT meta_value_json
             FROM viewer_addon_metadata
             WHERE user_id = ?1 AND addon_id = ?2 AND meta_key = ?3",
            params![user_id.as_str(), addon_id, meta_key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(val)
}
