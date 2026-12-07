//! Forward-only SQLite schema migrations matching SRS Section 4.3.

/// Latest database schema version implemented by `ttl-storage`.
pub const LATEST_SCHEMA_VERSION: u32 = 1;

/// Full Section 4.3 Viewer CRM & Moderation Audit Log DDL for migration v1.
pub const MIGRATION_V1_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version          INTEGER PRIMARY KEY,
    applied_at_utc   TEXT    NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    session_id       TEXT    PRIMARY KEY,
    room_handle      TEXT    NOT NULL,
    started_at_utc   TEXT    NOT NULL,
    ended_at_utc     TEXT,
    source           TEXT    NOT NULL CHECK (source IN ('live', 'replay', 'synthetic')),
    total_messages   INTEGER NOT NULL DEFAULT 0,
    total_coins      INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS viewers (
    user_id                  TEXT    PRIMARY KEY,
    sec_uid                  TEXT,
    username                 TEXT    NOT NULL,
    display_name             TEXT    NOT NULL,
    first_seen_at_utc        TEXT    NOT NULL,
    last_seen_at_utc         TEXT    NOT NULL,
    message_count            INTEGER NOT NULL DEFAULT 0,
    total_coins_gifted       INTEGER NOT NULL DEFAULT 0,
    custom_notes             TEXT    NOT NULL DEFAULT '',
    is_tiktok_mod            INTEGER NOT NULL DEFAULT 0 CHECK (is_tiktok_mod IN (0, 1)),
    is_local_mod_whitelisted INTEGER NOT NULL DEFAULT 0 CHECK (is_local_mod_whitelisted IN (0, 1))
);

CREATE INDEX IF NOT EXISTS idx_viewers_username    ON viewers(username COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_viewers_last_seen   ON viewers(last_seen_at_utc DESC);
CREATE INDEX IF NOT EXISTS idx_viewers_total_coins ON viewers(total_coins_gifted DESC);

CREATE TABLE IF NOT EXISTS viewer_tags (
    user_id          TEXT    NOT NULL REFERENCES viewers(user_id) ON DELETE CASCADE,
    tag              TEXT    NOT NULL,
    source           TEXT    NOT NULL CHECK (source IN ('auto', 'manual')),
    assigned_at_utc  TEXT    NOT NULL,
    PRIMARY KEY (user_id, tag)
);

CREATE INDEX IF NOT EXISTS idx_viewer_tags_tag ON viewer_tags(tag);

CREATE TABLE IF NOT EXISTS viewer_session_stats (
    session_id       TEXT    NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    user_id          TEXT    NOT NULL REFERENCES viewers(user_id) ON DELETE CASCADE,
    messages         INTEGER NOT NULL DEFAULT 0,
    likes            INTEGER NOT NULL DEFAULT 0,
    coins_gifted     INTEGER NOT NULL DEFAULT 0,
    joined_at_utc    TEXT    NOT NULL,
    PRIMARY KEY (session_id, user_id)
);

CREATE TABLE IF NOT EXISTS viewer_addon_metadata (
    user_id          TEXT    NOT NULL REFERENCES viewers(user_id) ON DELETE CASCADE,
    addon_id         TEXT    NOT NULL,
    meta_key         TEXT    NOT NULL,
    meta_value_json  TEXT    NOT NULL,
    updated_at_utc   TEXT    NOT NULL,
    PRIMARY KEY (user_id, addon_id, meta_key)
);

CREATE TABLE IF NOT EXISTS moderation_audit_log (
    audit_id           TEXT    PRIMARY KEY,
    session_id         TEXT    REFERENCES sessions(session_id) ON DELETE SET NULL,
    timestamp_utc      TEXT    NOT NULL,
    actor_user_id      TEXT    NOT NULL,
    actor_type         TEXT    NOT NULL CHECK (actor_type IN ('tiktok_mod', 'local_whitelist', 'automod', 'streamer_ui')),
    target_user_id     TEXT    NOT NULL REFERENCES viewers(user_id) ON DELETE CASCADE,
    action             TEXT    NOT NULL CHECK (action IN ('mute', 'unmute', 'ban', 'clear', 'flag', 'dry_run')),
    duration_sec       INTEGER,
    reason             TEXT    NOT NULL,
    trigger_message_id TEXT,
    status             TEXT    NOT NULL CHECK (status IN ('applied', 'undone', 'failed', 'dry_run')),
    error_detail       TEXT
);

CREATE INDEX IF NOT EXISTS idx_mod_audit_timestamp ON moderation_audit_log(timestamp_utc DESC);
CREATE INDEX IF NOT EXISTS idx_mod_audit_target    ON moderation_audit_log(target_user_id, timestamp_utc DESC);
"#;
