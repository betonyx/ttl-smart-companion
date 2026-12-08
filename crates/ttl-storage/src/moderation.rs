//! Moderation audit log, local moderator whitelist, and automatic `Troll`
//! strike-tag persistence executed inside the single-writer SQLite actor.

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use ttl_protocol::{
    ModerationActionKind, ModerationActorType, ModerationAuditEntry, ModerationStatus, ViewerId,
    ViewerSummary,
};
use uuid::Uuid;

use crate::error::StorageResult;

/// Inserts a moderation audit log record and applies the automatic `Troll` CRM
/// tag if the target viewer has reached `troll_strike_threshold` applied strikes.
///
/// Returns `true` if the `Troll` auto-tag was newly applied on this call.
pub(crate) fn insert_moderation_audit(
    conn: &Connection,
    entry: &ModerationAuditEntry,
    troll_strike_threshold: u64,
) -> StorageResult<bool> {
    let now = Utc::now().to_rfc3339();
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let res = (|| -> StorageResult<bool> {
        // Ensure target viewer exists so FK on moderation_audit_log(target_user_id) is satisfied
        // even for synthetic or manual moderation actions on an unseen user_id.
        conn.execute(
            "INSERT OR IGNORE INTO viewers (
                user_id, username, display_name, first_seen_at_utc, last_seen_at_utc
             ) VALUES (?1, ?2, ?2, ?3, ?3)",
            params![
                entry.target_user_id.as_str(),
                format!("user_{}", entry.target_user_id.as_str()),
                now,
            ],
        )?;

        // Only link session_id if the session row exists to avoid FK violations on
        // synthetic/unrecorded sessions.
        let valid_session_id: Option<String> = match entry.session_id {
            Some(sid) => {
                let sid_str = sid.to_string();
                let exists: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sessions WHERE session_id = ?1",
                    params![&sid_str],
                    |row| row.get(0),
                )?;
                (exists > 0).then_some(sid_str)
            }
            None => None,
        };

        conn.execute(
            "INSERT INTO moderation_audit_log (
                audit_id, session_id, timestamp_utc, actor_user_id, actor_type,
                target_user_id, action, duration_sec, reason, trigger_message_id,
                status, error_detail
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                entry.audit_id.to_string(),
                valid_session_id,
                entry.timestamp_utc.to_rfc3339(),
                entry.actor_user_id,
                actor_type_to_str(entry.actor_type),
                entry.target_user_id.as_str(),
                action_kind_to_str(entry.action),
                entry.duration_sec.map(i64::from),
                entry.reason,
                entry.trigger_message_id,
                status_to_str(entry.status),
                entry.error_detail,
            ],
        )?;

        let mut applied_troll_tag = false;
        if troll_strike_threshold > 0
            && entry.status == ModerationStatus::Applied
            && matches!(
                entry.action,
                ModerationActionKind::Mute | ModerationActionKind::Ban | ModerationActionKind::Clear
            )
        {
            let strike_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM moderation_audit_log
                 WHERE target_user_id = ?1
                   AND status = 'applied'
                   AND action IN ('mute', 'ban', 'clear')",
                params![entry.target_user_id.as_str()],
                |row| row.get(0),
            )?;
            let strikes = u64::try_from(strike_count.max(0)).unwrap_or(0);
            if strikes >= troll_strike_threshold {
                let inserted = conn.execute(
                    "INSERT OR IGNORE INTO viewer_tags (user_id, tag, source, assigned_at_utc)
                     VALUES (?1, 'Troll', 'auto', ?2)",
                    params![entry.target_user_id.as_str(), now],
                )?;
                applied_troll_tag = inserted > 0;
            }
        }

        Ok(applied_troll_tag)
    })();

    match res {
        Ok(applied) => {
            conn.execute_batch("COMMIT;")?;
            Ok(applied)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(err)
        }
    }
}

/// Queries recent moderation audit log entries ordered newest first.
pub(crate) fn query_moderation_audit(
    conn: &Connection,
    limit: u32,
) -> StorageResult<Vec<ModerationAuditEntry>> {
    let clamped = i64::from(limit.clamp(1, 500));
    let mut stmt = conn.prepare(
        "SELECT audit_id, session_id, timestamp_utc, actor_user_id, actor_type,
                target_user_id, action, duration_sec, reason, trigger_message_id,
                status, error_detail
         FROM moderation_audit_log
         ORDER BY timestamp_utc DESC, audit_id DESC
         LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![clamped], map_audit_row)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

/// Fetches a single moderation audit entry by `audit_id`.
pub(crate) fn get_moderation_audit_entry(
    conn: &Connection,
    audit_id: Uuid,
) -> StorageResult<Option<ModerationAuditEntry>> {
    let row = conn
        .query_row(
            "SELECT audit_id, session_id, timestamp_utc, actor_user_id, actor_type,
                    target_user_id, action, duration_sec, reason, trigger_message_id,
                    status, error_detail
             FROM moderation_audit_log
             WHERE audit_id = ?1",
            params![audit_id.to_string()],
            map_audit_row,
        )
        .optional()?;
    Ok(row)
}

/// Marks an existing moderation audit entry as `undone`.
/// Returns `Ok(true)` if a row was updated.
pub(crate) fn mark_moderation_undone(conn: &Connection, audit_id: Uuid) -> StorageResult<bool> {
    let updated = conn.execute(
        "UPDATE moderation_audit_log SET status = 'undone' WHERE audit_id = ?1",
        params![audit_id.to_string()],
    )?;
    Ok(updated > 0)
}

/// Toggles `viewers.is_local_mod_whitelisted` strictly by immutable `user_id`.
/// Creates a stub viewer row if the `user_id` has not yet been seen.
pub(crate) fn set_local_mod_whitelisted(
    conn: &Connection,
    user_id: &ViewerId,
    whitelisted: bool,
) -> StorageResult<()> {
    let now = Utc::now().to_rfc3339();
    let flag = i64::from(whitelisted);
    conn.execute(
        "INSERT INTO viewers (
            user_id, username, display_name, first_seen_at_utc, last_seen_at_utc,
            is_local_mod_whitelisted
         ) VALUES (?1, ?2, ?2, ?3, ?3, ?4)
         ON CONFLICT(user_id) DO UPDATE SET
            is_local_mod_whitelisted = excluded.is_local_mod_whitelisted",
        params![
            user_id.as_str(),
            format!("user_{}", user_id.as_str()),
            now,
            flag,
        ],
    )?;
    Ok(())
}

/// Lists all viewers currently locally whitelisted as moderators.
pub(crate) fn list_whitelisted_mods(conn: &Connection) -> StorageResult<Vec<ViewerSummary>> {
    let mut stmt = conn.prepare(
        "SELECT user_id, sec_uid, username, display_name,
                first_seen_at_utc, last_seen_at_utc,
                message_count, total_coins_gifted,
                is_tiktok_mod, is_local_mod_whitelisted
         FROM viewers
         WHERE is_local_mod_whitelisted = 1
         ORDER BY username COLLATE NOCASE ASC",
    )?;
    let rows = stmt.query_map([], |row| {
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
        out.push(item?);
    }
    Ok(out)
}

fn map_audit_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModerationAuditEntry> {
    let audit_id_str: String = row.get(0)?;
    let session_id_str: Option<String> = row.get(1)?;
    let ts_str: String = row.get(2)?;
    let actor_user_id: String = row.get(3)?;
    let actor_type_str: String = row.get(4)?;
    let target_user_id: String = row.get(5)?;
    let action_str: String = row.get(6)?;
    let duration_raw: Option<i64> = row.get(7)?;
    let reason: String = row.get(8)?;
    let trigger_message_id: Option<String> = row.get(9)?;
    let status_str: String = row.get(10)?;
    let error_detail: Option<String> = row.get(11)?;

    let audit_id = Uuid::parse_str(&audit_id_str).unwrap_or_else(|_| Uuid::nil());
    let session_id = session_id_str.and_then(|s| Uuid::parse_str(&s).ok());
    let timestamp_utc = DateTime::parse_from_rfc3339(&ts_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let duration_sec = duration_raw.and_then(|d| u32::try_from(d).ok());

    Ok(ModerationAuditEntry {
        audit_id,
        session_id,
        timestamp_utc,
        actor_user_id,
        actor_type: str_to_actor_type(&actor_type_str),
        target_user_id: ViewerId::new(target_user_id),
        action: str_to_action_kind(&action_str),
        duration_sec,
        reason,
        trigger_message_id,
        status: str_to_status(&status_str),
        error_detail,
    })
}

const fn actor_type_to_str(actor: ModerationActorType) -> &'static str {
    match actor {
        ModerationActorType::TiktokMod => "tiktok_mod",
        ModerationActorType::LocalWhitelist => "local_whitelist",
        ModerationActorType::Automod => "automod",
        ModerationActorType::StreamerUi => "streamer_ui",
    }
}

fn str_to_actor_type(s: &str) -> ModerationActorType {
    match s {
        "tiktok_mod" => ModerationActorType::TiktokMod,
        "local_whitelist" => ModerationActorType::LocalWhitelist,
        "streamer_ui" => ModerationActorType::StreamerUi,
        _ => ModerationActorType::Automod,
    }
}

const fn action_kind_to_str(kind: ModerationActionKind) -> &'static str {
    match kind {
        ModerationActionKind::Mute => "mute",
        ModerationActionKind::Unmute => "unmute",
        ModerationActionKind::Ban => "ban",
        ModerationActionKind::Unban => "unban",
        ModerationActionKind::Pin => "pin",
        ModerationActionKind::Clear => "clear",
        ModerationActionKind::Flag => "flag",
        ModerationActionKind::DryRun => "dry_run",
    }
}

fn str_to_action_kind(s: &str) -> ModerationActionKind {
    match s {
        "mute" => ModerationActionKind::Mute,
        "unmute" => ModerationActionKind::Unmute,
        "ban" => ModerationActionKind::Ban,
        "unban" => ModerationActionKind::Unban,
        "pin" => ModerationActionKind::Pin,
        "clear" => ModerationActionKind::Clear,
        "flag" => ModerationActionKind::Flag,
        _ => ModerationActionKind::DryRun,
    }
}

const fn status_to_str(status: ModerationStatus) -> &'static str {
    match status {
        ModerationStatus::Applied => "applied",
        ModerationStatus::Undone => "undone",
        ModerationStatus::Failed => "failed",
        ModerationStatus::DryRun => "dry_run",
    }
}

fn str_to_status(s: &str) -> ModerationStatus {
    match s {
        "applied" => ModerationStatus::Applied,
        "undone" => ModerationStatus::Undone,
        "failed" => ModerationStatus::Failed,
        _ => ModerationStatus::DryRun,
    }
}
