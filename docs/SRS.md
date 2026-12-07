# TTL Smart Companion (v2.0) — Software Requirements & Architecture Specification

> **Methodology:** Problem-Based SRS (`CP.{n}` → `CN.{cp}.{n}` → Technical Architecture & Milestones)  
> **License:** MIT (Core and Starter Addons)  
> **Target Platforms:** Linux (`x86_64-unknown-linux-gnu`, Wayland & X11) and Windows (`x86_64-pc-windows-msvc` & `gnu`)

---

## 1. Problem & Risk Analysis

### 1.1 Customer Problems (`CP`)

| ID | Class | Problem Statement |
| :--- | :--- | :--- |
| **CP.01** | Obligation | Creators on Linux and resource-constrained Windows setups **must** monitor and moderate TikTok Live without Windows-only studio software or an open web browser, or they lose stream performance and face platform lock-in. |
| **CP.01.1** | Obligation | Linux creators **must** operate TikTok Live streams without TikTok Live Studio, or they cannot access native live social and moderation controls. |
| **CP.01.2** | Obligation | Creators **must** run stream monitoring without a browser engine, or they lose hundreds of megabytes of RAM and lack OS-level hardware control. |
| **CP.02** | Obligation | Creators **must** process chat, viewer history, moderation, and automation locally, or they expose session credentials to third-party clouds and lose reliability during cloud outages. |
| **CP.03** | Expectation | Dual-boot creators **expect** layouts, viewer history, rules, and profiles to persist identically across Windows and Linux from a shared `./data/` directory, or they corrupt state and repeat setup work. |
| **CP.04** | Expectation | Creators **expect** an adaptable workspace that supports desktop work streams, gaming, and VR without third-party VR overlay apps, or they face UI clutter and miss live interactions in VR. |
| **CP.05** | Hope | Creators and community developers **hope** to add specialized features as isolated extensions, or the application bloats into an unmaintainable monolith and community contributions stall. |

---

### 1.2 Critical Risk Register

| Risk ID | Traces To | Category | Risk Description | Conceptual & Operational Mitigation |
| :--- | :--- | :--- | :--- | :--- |
| **R.01** | `CP.01`, `CP.02` | Operational / Policy | **TikTok Anti-Automation & Rate Limiting:** TikTok restricts automated chat and moderation traffic. Unthrottled actions or polling bursts trigger captchas, silent shadow-mutes, session invalidation, or account penalties. | Separate **Read-Only Ingestion** (default, unauthenticated) from **Authenticated Actions** (explicit opt-in). Enforce human-paced action queues, strict per-action rate limits, and an automatic circuit breaker that pauses outbound actions when TikTok returns errors or challenges. |
| **R.02** | `CP.02`, `CP.03` | Security / Portability | **Credential Exposure in Portable `./data/`:** Storing authentication tokens in plain text inside a shared `./data/` folder exposes creator accounts if the folder is backed up, synced, or shared. | Store non-sensitive state (layouts, CRM, rules) in portable `./data/`. Store session credentials in the OS native credential store (`keyring`) by default, with an explicit opt-in encrypted vault (`Argon2id` + `XChaCha20-Poly1305`) for dual-boot portability. |
| **R.03** | `CP.03` | Operational / Data | **Dual-Boot Shared Storage Corruption & OS Drift:** Sharing `./data/` between Windows and Linux introduces dirty NTFS mounts (Windows Fast Startup), file-locking conflicts, case-sensitivity mismatches, path separator errors, and OS-specific hardware IDs (audio devices, process names). | Enforce OS-agnostic relative paths, atomic writes, SQLite non-WAL journal modes (`TRUNCATE`/`DELETE`), and startup integrity checks with read-only fallback on dirty mounts. Decouple logical aliases from OS-scoped binding files. |
| **R.04** | `CP.04` | UX / Ergonomics | **VR Usability Without Third-Party Overlay Apps:** Built-in desktop mirroring (SteamVR Desktop View, Virtual Desktop) renders standard desktop UIs with unreadable small text and unclickable controls. | Provide an optional **VR-HUD Mode** (borderless, high-contrast, large hit targets, minimal visual noise) designed for virtual desktop pinning, paired with hands-free offline TTS routed exclusively to the headset. |
| **R.05** | `CP.04`, `CP.05` | UX / Adoption | **Addon Discoverability & Cold-Start Friction:** Enforcing the rule that no niche feature is hardcoded into the Core layout risks leaving new users with an empty, intimidating workspace. | Ship curated **Starter Workspace Presets** (*Desktop Moderation*, *Work & Music*, *VRChat Creator*) that activate matching starter addons and dock layouts in one action, plus a built-in **Addon Manager** panel. |
| **R.06** | `CP.05` | Operational / Stability | **Addon Fault Propagation & Abuse:** A buggy or malicious out-of-process addon could stall the Event Bus, exhaust CPU/RAM, or spam TikTok chat through Core actions. | Run addons out-of-process with crash isolation, heartbeat supervision, and explicit least-privilege capability grants enforced at the Core boundary. |
| **R.07** | `CP.01`, `CP.05` | UX / Workflow | **Zero-Browser Overlay Preview Gap:** Because Core contains no embedded browser engine, creators cannot preview external OBS overlays inside TTL Smart Companion directly. | Combine the **External Overlay Host** with **Session Recording & Replay** (1x–5x offline playback) and a built-in synthetic event trigger so creators and addon authors can verify overlays in OBS without going live. |
| **R.08** | `CP.01`, `CP.02` | Operational / Trust | **AutoMod False Positives & Impersonation:** Reply-based moderation commands (`@username !mute 5`) or regex filters can punish legitimate viewers if display names are spoofed or rules misfire. | Authorize moderators and resolve targets strictly by immutable platform user ID (`user_id` / `sec_uid`). Provide a moderation audit log, a dry-run mode for new filters, and a one-click undo/unmute action. |

---

## 2. System Boundaries & User Personas

### 2.1 System Architecture & Boundary View

```mermaid
flowchart LR
    subgraph External["External Systems & Hardware"]
        TT["TikTok Live"]
        OBS["OBS Studio"]
        AUDIO["OS Audio & VR Headset"]
        VR["VR Environment (SteamVR / Virtual Desktop / VRChat)"]
        DATA["Portable ./data/ Storage (Shared Drive)"]
    end

    subgraph Core["TTL Smart Companion Core (MIT, Native Rust, Zero-Browser)"]
        INGEST["Ingestion & Rate-Limited Actions"]
        BUS["Local Event Bus & State Manager"]
        CRM["Social Monitor, Viewer CRM & AutoMod"]
        RULES["Automation Rule Engine & Context Profiles"]
        OBSCTL["OBS Controller"]
        TTS["Audio & Offline TTS Router"]
        OVHOST["External Overlay Host"]
        REPLAY["Session Recorder & Replayer"]
        UI["Dockable Workspace, VR-HUD & Localization"]
        SUP["Addon Supervisor & Capability Gate"]
    end

    subgraph Addons["Out-of-Process Addons (MIT / Community, Language-Agnostic)"]
        A1["vrchat-osc"]
        A2["stream-control"]
        A3["local-economy"]
        A4["spotify-queue"]
        A5["live-buddies"]
        A6["ja-zh-locales"]
        A7["3rd-Party Community Addons"]
    end

    TT <--> INGEST
    INGEST <--> BUS
    BUS <--> CRM
    BUS <--> RULES
    BUS <--> OBSCTL
    BUS <--> TTS
    BUS <--> OVHOST
    BUS <--> REPLAY
    BUS <--> UI
    BUS <--> SUP

    OBSCTL <--> OBS
    OVHOST --> OBS
    TTS --> AUDIO
    Core <--> DATA

    SUP <--> A1
    SUP <--> A2
    SUP <--> A3
    SUP <--> A4
    SUP <--> A5
    SUP <--> A6
    SUP <--> A7

    A1 --> VR
    A5 --> OVHOST
```

### 2.2 Exact Core vs. Addon Boundary Rules

| Responsibility | Owned by Core | Owned by Addons | Boundary Rule |
| :--- | :--- | :--- | :--- |
| **TikTok Live Connection** | Yes | No | Addons **must not** connect to TikTok directly. They subscribe to normalized events and request capability-gated actions through Core. |
| **Viewer Identity & CRM** | Yes | Read / Tag Extension | Core owns the canonical viewer record (`user_id`, history, coins, notes, base tags). Addons **may** read viewer attributes and store namespaced metadata. |
| **Moderation & Safety** | Yes | No | Core enforces AutoMod, mod whitelists, rate limits, and circuit breakers. Addons cannot bypass Core safety controls. |
| **OBS, Audio & Offline TTS** | Yes | Action Consumer | Core owns OBS connections and OS-scoped audio/TTS routing. Addons request OBS or audio actions through Core. |
| **Workspace Layout & VR-HUD** | Yes | Panel Contributor | Core owns docking, profiles, presets, and VR-HUD rendering. Addons register optional panels; no addon panel is hardcoded in Core. |
| **External Overlay Serving** | Yes (Host) | Overlay Content | Core hosts local overlay endpoints for OBS Browser Sources. Addons register overlay assets and receive live event streams from Core. |
| **Localization (`i18n`)** | `en-US`, `es-MX` + Registry | Community Packs | Core provides built-in `en-US` and `es-MX` plus the locale registry. Addons register additional language packs. |
| **Niche Stream Features** | No | Yes | VRChat OSC, soundboards/macros, viewer economy, music queues, and interactive avatars live strictly as decoupled out-of-process addons. |
| **Persistence (`./data/`)** | Core State & Shared Registry | Isolated Addon Subfolder | Each addon writes only to `./data/addons/<addon-id>/` to preserve portability and prevent corruption. |

### 2.3 User Personas, Customer Needs (`CN`) & Primary Workflows

* **Desktop Creator:** Needs browserless real-time feeds (`CN.01.1` `[Information]`), local AutoMod and OBS control (`CN.01.2` `[Control]`), and persistent local Viewer CRM (`CN.02.1` `[Information]`).
* **Dual-Boot Creator:** Needs identical state across Windows and Linux from `./data/` (`CN.03.1` `[Control]`) and OS-scoped hardware bindings with Context-Aware Profiles (`CN.03.2` `[Control]`).
* **Linux VR Creator:** Needs high-contrast borderless VR-HUD Mode (`CN.04.1` `[Information]`), headset-only offline TTS routing (`CN.04.2` `[Control]`), and `vrchat-osc` avatar interactivity (`CN.05.1` `[Entertainment]`).
* **Community Addon Developer:** Needs a language-agnostic out-of-process addon interface (`CN.05.2` `[Construction]`) and offline 1x–5x Session Replay (`CN.05.3` `[Control]`).

---

## 3. High-Level Milestone Roadmap

| Milestone | Title | Traces To | Verifiable Exit Criteria |
| :--- | :--- | :--- | :--- |
| **M1** | **Portable Microkernel, Event Bus & Session Replay** | `CP.01`, `CP.02`, `CP.03` | Boot on Linux and Windows using one shared `./data/` folder with zero corruption; replay recorded `.jsonl` sessions at 1x–5x speed; dock/restore panels; switch `en-US` ↔ `es-MX`. |
| **M2** | **TikTok Live Ingestion, Social Monitoring & Viewer CRM** | `CP.01`, `CP.02`, `CN.01.1`, `CN.02.1` | Ingest live TikTok events with zero browser processes; persist Viewer CRM records across OS reboots; apply Workspace Presets. |
| **M3** | **Authenticated Actions, Local AutoMod & Command Engine** | `CP.01`, `CP.02`, `CN.01.2` | Block all outbound writes in Read-Only mode; trip circuit breaker on simulated 429/captcha; authorize mod reply commands strictly by immutable `user_id` with audit log and undo. |
| **M4** | **OBS Control, Audio/TTS Routing & Automation Engine** | `CP.01`, `CP.03`, `CP.04`, `CN.01.2`, `CN.03.2`, `CN.04.2` | Control OBS scenes/mixers with live health metrics; route offline TTS and alerts to separate devices; auto-switch profiles by active OS app or OBS scene. |
| **M5** | **VR-HUD Mode, External Overlay Host & Addon Platform** | `CP.04`, `CP.05`, `CN.04.1`, `CN.05.2`, `CN.05.3` | Toggle borderless VR-HUD Mode; drive OBS Browser Source overlays offline via Replay; force-kill an addon and verify Core remains responsive. |
| **M6** | **Starter Addon Ecosystem & Dual-Boot Hardening** | `CP.03`, `CP.04`, `CP.05`, `CN.03.1`, `CN.05.1` | Run all 6 MIT starter addons (`vrchat-osc`, `stream-control`, `local-economy`, `spotify-queue`, `live-buddies`, `ja-zh-locales`) decoupled from Core; pass full Windows ↔ Linux dual-boot stress cycle. |

---

## 4. Core Technical Architecture (M1–M3)

This section defines the concrete Rust architecture for the Core backend covering **M1, M2, and M3**. UI rendering/docking, OBS integration, Audio/TTS routing, VR-HUD, and Addon IPC protocols are deferred to Section 5 (Prompt 3).

### 4.1 Cargo Workspace Layout & Dependency Rules

The repository is organized as a single **Cargo Workspace** on stable Rust. Every Core backend crate is strictly headless and **MUST NOT** depend on any UI, windowing, or graphics crate.

```text
ttl-smart-companion/
├── Cargo.toml                  # Workspace manifest + shared lints & dependency versions
└── crates/
    ├── ttl-protocol/           # Canonical CoreEvent, EventEnvelope, commands, Replay .jsonl types
    ├── ttl-storage/            # Portable ./data/ resolver, SQLite actor, migrations, config & vault
    ├── ttl-tiktok/             # Native WebSocket + Protobuf client, SignatureProvider, RateLimiter, CircuitBreaker
    ├── ttl-automod/            # Anti-spam filters, immutable-ID mod command parser, custom commands
    ├── ttl-core/               # Microkernel orchestrator: Event Bus, pipeline, Session Recorder/Replayer
    └── ttl-app/                # Binary entry point: CLI flags, Tokio runtime bootstrap, UI bridge (Prompt 3)
```

#### Workspace Dependency Graph

```mermaid
flowchart BT
    PROTO["ttl-protocol\n(Data types, CoreEvent, Replay schema)"]
    STOR["ttl-storage\n(SQLite actor, ./data/ config, Keyring/Vault)"]
    TT["ttl-tiktok\n(WS + Prost, Signer trait, RateLimiter, CircuitBreaker)"]
    AM["ttl-automod\n(Spam filters, Mod parser, Custom commands)"]
    CORE["ttl-core\n(Event Bus, Pipeline, Recorder/Replayer, Orchestrator)"]
    APP["ttl-app (binary)\n(CLI, Tokio runtime, Future UI/OBS/Addon glue)"]

    STOR --> PROTO
    TT --> PROTO
    AM --> PROTO
    CORE --> PROTO
    CORE --> STOR
    CORE --> TT
    CORE --> AM
    APP --> CORE
    APP --> PROTO
```

#### Crate Responsibilities & Rust Engineering Rules

| Crate | Primary Responsibility | Strict Isolation Rule |
| :--- | :--- | :--- |
| **`ttl-protocol`** | Pure domain types (`CoreEvent`, `EventEnvelope`, `ViewerId`, `ModAction`, `ReplayRecord`, `CoreCommand`). | Zero I/O, zero network, zero database, zero async runtime dependencies (`serde`, `chrono`, `uuid` only). |
| **`ttl-storage`** | `./data/` path resolution, `config.toml` vs. `os_bindings.<os>.toml`, SQLite single-writer actor, schema migrations, dirty-mount checks, `keyring` + optional Argon2id/XChaCha20-Poly1305 vault. | No network or UI dependencies. All synchronous SQLite calls execute on a dedicated OS writer thread behind an async `mpsc` channel so Tokio worker threads never block. |
| **`ttl-tiktok`** | Pure Rust WebSocket (`tokio-tungstenite`) + Protobuf (`prost`) ingestion, `SignatureProvider` trait, Read-Only vs. Authenticated session separation, Token Bucket Rate Limiter, Circuit Breaker. | No database or UI dependencies. Emits raw/normalized `CoreEvent` values over bounded channels. |
| **`ttl-automod`** | Deterministic evaluation of anti-spam rules, moderator whitelist verification, reply-command parsing, and basic custom commands (`!commands`, `!uptime`). | Pure stateful logic; no direct network or SQLite access. Returns structured `ModerationDecision` / `CommandAction` outputs for `ttl-core` to execute. |
| **`ttl-core`** | Owns the multi-producer Event Bus (`tokio::sync::broadcast`), the inbound command router (`tokio::sync::mpsc`), the 7-stage chat pipeline, `SessionRecorder` / `SessionReplayer`, and graceful shutdown via `CancellationToken` + `JoinSet`. | Zero UI dependencies. Can run completely headless for integration tests, CLI replay benchmarks, and CI verification. |
| **`ttl-app`** | Thin binary shell that parses CLI flags (`--data-dir`), initializes `tracing`, spawns the isolated multi-threaded `tokio` runtime, and connects the UI thread to `ttl-core` via bounded channels. | Only crate permitted to use `anyhow` and depend on future UI crates (Prompt 3). |

**Workspace Quality Invariants:**
1. **Error Handling:** All library crates define typed error enums with `thiserror`; only `ttl-app` uses `anyhow`. Production code forbids `.unwrap()` and `.expect()`.
2. **Zero-Copy Fan-Out:** The Event Bus broadcasts `Arc<EventEnvelope>` to avoid cloning event payloads across subscribers. Large enum variants inside `CoreEvent` are boxed (`Box<T>`) to satisfy `clippy::large_enum_variant`.
3. **Async Hygiene:** No `std::thread::sleep` inside async tasks, no mutex guards held across `.await`, and all background tasks register with a `JoinSet` and observe a shared `CancellationToken`.

---

### 4.2 Canonical Event Bus Schema & Session Replay Format

#### Event Envelope & Bus Topology
* **Broadcast Channel:** `tokio::sync::broadcast::Sender<Arc<EventEnvelope>>` with a default bounded capacity of `2048` events. Slow subscribers log a `SystemHealth::SubscriberLagged` warning rather than stalling ingestion.
* **Command Channel:** `tokio::sync::mpsc::Sender<CoreCommand>` with a bounded capacity of `256` commands from UI, AutoMod, and future Addon IPC into `ttl-core`.

```text
EventEnvelope:
  event_id:      UUIDv7 (time-ordered, globally unique)
  seq:           u64 (strictly monotonic per session, starts at 1)
  session_id:    UUIDv4 (identifies the live or replayed stream session)
  timestamp_utc: RFC 3339 UTC timestamp (millisecond precision)
  offset_ms:     u64 (milliseconds elapsed since session start; drives deterministic replay)
  source:        EventSource { Live, Replay, Synthetic }
  payload:       CoreEvent
```

#### Canonical `CoreEvent` Variants

| Variant | Key Fields (Conceptual Schema) | Notes |
| :--- | :--- | :--- |
| **`Chat`** | `message_id`, `viewer: ViewerSnapshot`, `text`, `reply_to_user_id: Option<ViewerId>`, `reply_to_message_id: Option<String>`, `mentioned_user_ids: Vec<ViewerId>`, `badges`, `crm_tags`, `automod_disposition` | Boxed payload. Carries immutable `user_id` / `sec_uid` for both author and reply/mention targets (`R.08`). |
| **`Gift`** | `gift_id`, `gift_name`, `viewer: ViewerSnapshot`, `diamond_cost`, `repeat_count`, `repeat_end: bool`, `combo_group_id` | Distinguishes in-progress streak updates from final settled streaks (`repeat_end = true`) so CRM coin totals never double-count. |
| **`Follow`** | `viewer: ViewerSnapshot` | Emitted when a viewer follows the creator during the live session. |
| **`LikeBatch`** | `viewer: ViewerSnapshot`, `like_count: u32`, `total_room_likes: u64` | Represents TikTok's batched like packets to prevent event flooding. |
| **`ViewerCount`** | `concurrent_viewers: u64`, `top_viewers: Vec<ViewerSnapshot>` | Periodic room telemetry update. |
| **`Join`** | `viewer: ViewerSnapshot` | Emitted on viewer room entry (high-volume; filterable in UI and recorder). |
| **`Share`** | `viewer: ViewerSnapshot` | Emitted when a viewer shares the live room. |
| **`PollUpdate`** | `poll_id`, `question`, `status: { Active, Ended }`, `options: Vec<PollOption { id, label, votes }>` | Boxed payload. Supports native TikTok Live polls. |
| **`GoalUpdate`** | `goal_id`, `goal_type: { Gift, Like, Sub }`, `description`, `current_value`, `target_value`, `completed: bool` | Tracks native live goals. |
| **`BattleUpdate`** | `battle_id`, `status: { Started, ScoreTick, Ended }`, `remaining_sec`, `host_score`, `opponent_name`, `opponent_score` | Tracks PK/Battle state and score deltas. |
| **`ModerationAction`** | `audit_id`, `actor_user_id`, `actor_type`, `target_user_id`, `action`, `duration_sec`, `reason`, `status` | Emitted whenever AutoMod, a whitelisted mod, or the creator executes, flags, or undoes a moderation action. |
| **`SystemHealth`** | `subsystem: { TikTokIngest, Storage, RateLimiter, CircuitBreaker, EventBus }`, `severity: { Info, Warn, Degraded, Critical }`, `code`, `message` | Drives UI status indicators, dirty-mount banners, and circuit-breaker alerts. |

#### Session Replay `.jsonl` Format
Sessions are recorded as UTF-8 newline-delimited JSON files at `./data/sessions/<YYYY-MM-DD>_<session_id>.jsonl`.

* **Line 1 (Header Record):**
  ```json
  {"record_type":"session_header","schema_version":1,"session_id":"...","started_at_utc":"2026-12-07T06:00:00.000Z","room_handle":"@creator","app_version":"2.0.0"}
  ```
* **Lines 2..N (Event Records):**
  Each line serializes one `EventEnvelope` with `"record_type":"event"`.
* **Replay Semantics:**
  1. `SessionReplayer` reads line-by-line (streaming, constant memory) and schedules emission using `delta_ms = (next.offset_ms - prev.offset_ms) / speed_multiplier`, where `speed_multiplier` is clamped to `1.0..=5.0`.
  2. Replayed envelopes have `source` rewritten to `EventSource::Replay` and receive a fresh `session_id` so replay runs never pollute real live CRM coin totals or trigger outbound TikTok writes unless explicitly opted into dry-run testing.
  3. **Privacy Rule:** Session credentials, raw HTTP headers, and auth cookies are **never** written to `.jsonl` files.

---

### 4.3 Dual-Boot SQLite & Portable Storage Design

#### Portable `./data/` Directory Layout
Resolution order at startup:
1. CLI flag `--data-dir <path>`
2. Environment variable `TTL_DATA_DIR`
3. Default `<executable_directory>/data/`

```text
./data/
├── config.toml                  # Portable settings (locale, automod rules, presets, signer URL)
├── os_bindings.windows.toml     # Windows-only hardware/process aliases (audio devices, exe names)
├── os_bindings.linux.toml       # Linux-only hardware/process aliases (PipeWire/Pulse sinks, desktop/proc names)
├── db/
│   ├── ttl.db                   # Primary SQLite database (Viewer CRM + Moderation Audit Log)
│   └── backups/                 # Automatic pre-migration atomic backups (retained: last 5)
├── sessions/
│   └── *.jsonl                  # Recorded stream event logs for offline replay
├── vault/
│   └── credentials.enc          # Optional dual-boot encrypted credential vault (only created if user opts in)
└── addons/
    └── <addon-id>/              # Isolated per-addon storage namespace
```

#### SQLite Dual-Boot Safety Profile (NTFS / exFAT)
Because Windows NTFS/exFAT drivers and Linux `ntfs3`/FUSE do not share POSIX shared-memory (`-shm`) semantics safely across reboots, WAL mode (`journal_mode = WAL`) is **prohibited** on portable `./data/` databases.

`ttl-storage` enforces the following connection pragmas on every open:
* `PRAGMA journal_mode = TRUNCATE;` (falls back to `DELETE` if the filesystem rejects truncate)
* `PRAGMA synchronous = FULL;` (guarantees durability before power-off or OS reboot)
* `PRAGMA foreign_keys = ON;`
* `PRAGMA busy_timeout = 5000;`
* **Single-Writer Actor Model:** One dedicated OS thread owns the sole read-write `rusqlite::Connection`. Async callers in `ttl-core` send typed `StorageRequest` messages over a bounded `mpsc` channel and await `oneshot::Receiver` responses. This eliminates concurrent writer lock contention and guarantees Tokio async worker threads never block on disk I/O.

#### SQLite Schema (Viewer CRM & Moderation Audit Log)

```sql
CREATE TABLE schema_migrations (
    version          INTEGER PRIMARY KEY,
    applied_at_utc   TEXT    NOT NULL
);

CREATE TABLE sessions (
    session_id       TEXT    PRIMARY KEY,
    room_handle      TEXT    NOT NULL,
    started_at_utc   TEXT    NOT NULL,
    ended_at_utc     TEXT,
    source           TEXT    NOT NULL CHECK (source IN ('live', 'replay', 'synthetic')),
    total_messages   INTEGER NOT NULL DEFAULT 0,
    total_coins      INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE viewers (
    user_id                  TEXT    PRIMARY KEY,       -- Immutable TikTok numeric user_id
    sec_uid                  TEXT,                      -- Secondary immutable TikTok identifier
    username                 TEXT    NOT NULL,          -- Latest observed @handle
    display_name             TEXT    NOT NULL,          -- Latest observed nickname
    first_seen_at_utc        TEXT    NOT NULL,
    last_seen_at_utc         TEXT    NOT NULL,
    message_count            INTEGER NOT NULL DEFAULT 0,
    total_coins_gifted       INTEGER NOT NULL DEFAULT 0,
    custom_notes             TEXT    NOT NULL DEFAULT '',
    is_tiktok_mod            INTEGER NOT NULL DEFAULT 0 CHECK (is_tiktok_mod IN (0, 1)),
    is_local_mod_whitelisted INTEGER NOT NULL DEFAULT 0 CHECK (is_local_mod_whitelisted IN (0, 1))
);

CREATE INDEX idx_viewers_username    ON viewers(username COLLATE NOCASE);
CREATE INDEX idx_viewers_last_seen   ON viewers(last_seen_at_utc DESC);
CREATE INDEX idx_viewers_total_coins ON viewers(total_coins_gifted DESC);

CREATE TABLE viewer_tags (
    user_id          TEXT    NOT NULL REFERENCES viewers(user_id) ON DELETE CASCADE,
    tag              TEXT    NOT NULL,                  -- e.g., 'Regular', 'VIP', 'Troll', or custom
    source           TEXT    NOT NULL CHECK (source IN ('auto', 'manual')),
    assigned_at_utc  TEXT    NOT NULL,
    PRIMARY KEY (user_id, tag)
);

CREATE INDEX idx_viewer_tags_tag ON viewer_tags(tag);

CREATE TABLE viewer_session_stats (
    session_id       TEXT    NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    user_id          TEXT    NOT NULL REFERENCES viewers(user_id) ON DELETE CASCADE,
    messages         INTEGER NOT NULL DEFAULT 0,
    likes            INTEGER NOT NULL DEFAULT 0,
    coins_gifted     INTEGER NOT NULL DEFAULT 0,
    joined_at_utc    TEXT    NOT NULL,
    PRIMARY KEY (session_id, user_id)
);

CREATE TABLE viewer_addon_metadata (
    user_id          TEXT    NOT NULL REFERENCES viewers(user_id) ON DELETE CASCADE,
    addon_id         TEXT    NOT NULL,
    meta_key         TEXT    NOT NULL,
    meta_value_json  TEXT    NOT NULL,
    updated_at_utc   TEXT    NOT NULL,
    PRIMARY KEY (user_id, addon_id, meta_key)
);

CREATE TABLE moderation_audit_log (
    audit_id           TEXT    PRIMARY KEY,             -- UUIDv7
    session_id         TEXT    REFERENCES sessions(session_id) ON DELETE SET NULL,
    timestamp_utc      TEXT    NOT NULL,
    actor_user_id      TEXT    NOT NULL,                -- 'system:automod', 'streamer:local', or mod user_id
    actor_type         TEXT    NOT NULL CHECK (actor_type IN ('tiktok_mod', 'local_whitelist', 'automod', 'streamer_ui')),
    target_user_id     TEXT    NOT NULL REFERENCES viewers(user_id) ON DELETE CASCADE,
    action             TEXT    NOT NULL CHECK (action IN ('mute', 'unmute', 'ban', 'clear', 'flag', 'dry_run')),
    duration_sec       INTEGER,                         -- NULL for permanent/non-timed actions
    reason             TEXT    NOT NULL,
    trigger_message_id TEXT,
    status             TEXT    NOT NULL CHECK (status IN ('applied', 'undone', 'failed', 'dry_run')),
    error_detail       TEXT
);

CREATE INDEX idx_mod_audit_timestamp ON moderation_audit_log(timestamp_utc DESC);
CREATE INDEX idx_mod_audit_target    ON moderation_audit_log(target_user_id, timestamp_utc DESC);
```

#### Startup Integrity Check, Migrations & Dirty-Mount Fallback Flow

1. **Writable Probe (Dirty-Mount Detection):** At startup, `ttl-storage` attempts an atomic probe (`create` → `fsync` → `remove` of `./data/.write_probe`).
   * If the probe fails with `ReadOnlyFilesystem` or permission error (typical of Linux mounting a Windows Fast-Startup NTFS partition read-only), `ttl-storage` opens `ttl.db` with `SQLITE_OPEN_READ_ONLY`, enters **`StorageMode::ReadOnlyDegraded`**, and emits `SystemHealth(Storage, Degraded, "DIRTY_MOUNT_READ_ONLY")` so the creator can still monitor chat without crashing or corrupting data.
2. **Integrity Check:** On writable open, execute `PRAGMA quick_check;`.
   * If `quick_check` fails, run `PRAGMA integrity_check;`, quarantine a copy of `ttl.db` to `./data/db/backups/corrupt_<timestamp>.db`, and emit `SystemHealth(Storage, Critical, "DB_INTEGRITY_FAILED")` prompting user-confirmed restore from the latest clean backup.
3. **Forward-Only Migrations:** Before applying any pending migration in `schema_migrations`, atomically copy `ttl.db` to `./data/db/backups/pre_v<N>_<timestamp>.db`, execute all SQL statements inside a single `BEGIN IMMEDIATE ... COMMIT` transaction, and prune backups beyond the 5 most recent files.
4. **Atomic Config Writes:** All TOML config updates write to `<file>.tmp`, call `sync_all()`, and atomically rename over the target file.

---

### 4.4 TikTok Ingestion & Security State Machine

#### Connection Lifecycle State Machine

```mermaid
stateDiagram-v2
    [*] --> Disconnected
    Disconnected --> Signing: Connect(room_handle)
    Signing --> Connecting: SignedUrlReady
    Signing --> Reconnecting: SignerTimeout / Http5xx
    Signing --> FatalError: RoomOffline / InvalidHandle / SignerAuthFailed

    Connecting --> Connected: WebSocketHandshakeOk
    Connecting --> Reconnecting: NetworkError / HandshakeTimeout

    Connected --> Connected: ProtobufFrame / HeartbeatAck
    Connected --> Reconnecting: SocketClosed / HeartbeatTimeout / RoomMigrated
    Connected --> Disconnected: UserDisconnect / StreamEnded

    Reconnecting --> Signing: BackoffElapsed (Jittered Exponential)
    Reconnecting --> FatalError: MaxRetriesExceeded
    Reconnecting --> Disconnected: UserDisconnect

    FatalError --> Disconnected: Acknowledge / Reset
```

* **Pure Rust Transport:** Uses `tokio-tungstenite` for WebSocket framing and `prost` for decoding TikTok PushFrame / Webcast Protobuf payloads.
* **Pluggable `SignatureProvider` Trait:** Abstracts URL signing (`X-Bogus` / `msToken`) behind an async trait:
  ```text
  trait SignatureProvider: Send + Sync {
      async fn sign_room_url(&self, room_handle: &str, cursor: Option<&str>) -> Result<SignedSessionParams, SignerError>;
  }
  ```
  Supports configurable providers in `config.toml`:
  1. Community signer endpoint (e.g., EulerStream URL + optional API key from credential store).
  2. Custom self-hosted / local signer HTTP endpoint.
* **Reconnect Backoff Policy:** Jittered exponential backoff starting at `1s`, multiplying by `2x`, capped at `60s`, with `±20%` random jitter. Resets to `1s` after `60s` of healthy `Connected` state.

#### Read-Only vs. Authenticated Action Boundary & Credential Security (`R.02`)

* **Structural Capability Separation:**
  * `IngestSession<ReadOnly>` (default) holds **no** outbound action client and **no** session cookies. Outbound actions are impossible at the type level unless the user explicitly activates an authenticated session.
  * `IngestSession<Authenticated>` is constructed only after explicit user opt-in and attaches a gated `ActionDispatcher` bound to the Rate Limiter and Circuit Breaker.
* **Credential Storage Hierarchy:**
  1. **Primary (Default):** OS native credential store via the `keyring` crate (Windows Credential Manager; Linux Secret Service / KWallet). Nothing sensitive touches `./data/`.
  2. **Secondary (Explicit Opt-In for Dual-Boot):** Encrypted vault at `./data/vault/credentials.enc` using **Argon2id** key derivation (from a user-entered passphrase at startup) and **XChaCha20-Poly1305** authenticated encryption. Zeroized from memory (`zeroize`) on lock or shutdown.

#### Outbound Rate Limiter & Circuit Breaker (`R.01`)

Every outbound TikTok request (`SendChat`, `PinComment`, `MuteUser`, `UnmuteUser`, `BanUser`) must pass through two sequential guards before touching the network:

1. **Token Bucket Rate Limiter (Per-Action Class + Global Cap):**
   | Action Class | Burst Capacity | Refill Rate | Queue Depth | Overflow Policy |
   | :--- | :--- | :--- | :--- | :--- |
   | `SendChat` (Commands/Replies) | 2 tokens | 1 token / 3.0 s | 16 | Drop oldest non-mod reply; emit `Warn` |
   | `PinComment` | 1 token | 1 token / 10.0 s | 4 | Replace pending pin with latest |
   | `MuteUser` / `UnmuteUser` / `BanUser` | 3 tokens | 1 token / 2.0 s | 32 | Never drop; queue in FIFO order |
   | **Global Outbound Cap** | 4 tokens | 1 token / 1.5 s | — | Enforced across all classes combined |

2. **Automatic Circuit Breaker:**
   * **`Closed` (Normal):** All rate-limited requests proceed.
   * **Trip Conditions (`Closed` → `Open`):**
     * Any single HTTP `429 Too Many Requests`, captcha/verification challenge, or `401/403` session invalidation response.
     * `3` consecutive `5xx` or timeout failures within `60s`.
   * **`Open` (Tripped):** Immediately pauses all outbound TikTok writes, emits `SystemHealth(CircuitBreaker, Critical, "OUTBOUND_PAUSED")`, and keeps read-only ingestion running uninterrupted.
     * Cooldown duration: `120s` for `429`/transient errors; **manual user reset required** for captcha or session-invalidation trips.
   * **`HalfOpen` (Probe):** After cooldown, allows `1` probe action. Success returns to `Closed`; failure immediately re-trips to `Open` with doubled cooldown (capped at `15 min`).

---

### 4.5 AutoMod & Command Pipeline

Incoming TikTok `ChatMessage` frames execute through a strict, deterministic **7-stage pipeline** inside `ttl-core`. No stage blocks the WebSocket reader task; frames enter via a bounded `mpsc` channel.

```mermaid
flowchart TD
    S1["1. Ingestion & Normalization\nExtract immutable user_id, sec_uid, reply/mention IDs, badges"]
    S2["2. CRM Enrichment\nUpsert viewer, load tags, coin totals, local mod whitelist"]
    S3["3. AutoMod & Local Anti-Spam\nSkip whitelisted mods; check blacklists, regex, links, emoji, cooldowns"]
    S4["4. Mod Reply Command Parser\nVerify actor immutable user_id; resolve target immutable user_id\nParse !mute <min>, !ban, !clear"]
    S5["5. Basic Custom Command Engine\nEvaluate !commands, !uptime with per-command & per-user cooldowns"]
    S6["6. Automation Rule Engine Hook\nEvaluate IFTTT rules against enriched event + viewer attributes"]
    S7["7. Event Bus Broadcast & Recording\nPublish Arc<EventEnvelope> to UI, SessionRecorder, Overlays, Addons"]

    S1 --> S2 --> S3
    S3 -- "Blocked (Enforce Mode)" --> AUDIT["Log to Moderation Audit\n& Queue Outbound Action"] --> S7
    S3 -- "Passed / Dry-Run / Mod" --> S4
    S4 -- "Valid Mod Command" --> AUDIT
    S4 -- "Not a Mod Command" --> S5 --> S6 --> S7
```

#### Stage-by-Stage Execution Rules

1. **Ingestion & Normalization (`ttl-tiktok`):** Decodes Protobuf `ChatMessage`, extracts immutable `user_id` and `sec_uid`, parses native reply/mention structs to extract target `user_id`s, and discards malformed frames with a `tracing::warn!`.
2. **CRM Enrichment (`ttl-core` + `ttl-storage`):** Updates `last_seen_at_utc`, increments `message_count`, syncs `is_tiktok_mod` from live badges, evaluates automatic CRM tags (`Regular` by message/session threshold, `VIP` by coin threshold, `Troll` by moderation strike threshold), and attaches `ViewerSnapshot` to the event.
3. **AutoMod & Local Anti-Spam Filter (`ttl-automod`):**
   * **Bypass Rule:** Viewers with `is_tiktok_mod == true` OR `is_local_mod_whitelisted == true` bypass spam filters.
   * **Filter Order:** (a) Per-user flood/cooldown check → (b) Word/substring blacklist → (c) Bounded-time regex blacklist (compiled with linear-time engine, zero backtracking DoS) → (d) Link filter → (e) Excessive emoji/caps ratio filter.
   * **Modes:** `DryRun` logs a `dry_run` audit entry and flags the message in the UI without sending outbound TikTok actions; `Enforce` logs the audit entry and submits a `MuteUser` action to the Rate Limiter / Circuit Breaker.
4. **Mod Reply Command Parser (`ttl-automod`):**
   * **Authorization (`R.08`):** Checks `actor.is_tiktok_mod || actor.is_local_mod_whitelisted` strictly by immutable `user_id`. Display names are never used for authorization.
   * **Target Resolution (`R.08`):** Extracts target `user_id` from the TikTok reply reference or mention metadata. If a mod types `@username !mute 5` without a native mention payload, `ttl-core` resolves `@username` against the active session's recent viewer cache; if ambiguous (multiple matches or unseen user), the command is rejected with an audit warning rather than risking a wrong mute.
   * **Supported Commands:** `!mute <minutes>` (clamped to `1..=1440`), `!unmute`, `!ban`, `!clear`.
   * **Audit & Undo:** Every executed command writes to `moderation_audit_log` and emits `CoreEvent::ModerationAction`, enabling one-click undo in the UI.
5. **Basic Custom Command Engine (`ttl-automod`):** Evaluates built-in (`!commands`, `!uptime`) and user-defined text commands. Enforces per-command global cooldown and per-user cooldown before queuing a `SendChat` action through the Rate Limiter. Skipped if the message was blocked in Stage 3 or consumed as a mod command in Stage 4.
6. **Automation Rule Engine Hook (`ttl-core`):** Passes the enriched `CoreEvent` (plus CRM attributes such as `total_coins_gifted` and `tags`) to the local rule evaluator (detailed in Prompt 3 / M4).
7. **Event Bus Broadcast & Persistence (`ttl-core`):** Wraps the final enriched `CoreEvent` in `Arc<EventEnvelope>`, writes it to `SessionRecorder` (if recording is active), and broadcasts it to all subscribers (UI panels, External Overlay Host, and future Addon IPC).


---

## 5. Presentation, Hardware Integration & Addon Ecosystem Architecture (M4–M6)

This section completes the technical specification for **M4, M5, and M6**: native GPU docking UI (`egui`/`egui_dock`), VR-HUD Mode, OBS Studio control, Audio/Offline Piper TTS routing, Context-Aware Profiles, External Overlay Host, and the Out-of-Process Addon IPC platform.

---

### 5.1 Updated Cargo Workspace Graph (Complete Platform)

Four new headless crates join the Cargo Workspace alongside the M1–M3 foundation. **`ttl-app` remains the sole crate permitted to depend on UI/graphics crates (`eframe`, `egui`, `egui_dock`, `wgpu`).**

```text
ttl-smart-companion/
├── Cargo.toml
├── crates/
│   ├── ttl-protocol/           # Canonical CoreEvent, commands, Replay, Rule & Addon IPC message types
│   ├── ttl-storage/            # Portable ./data/ resolver, SQLite actor, config, OS bindings & vault
│   ├── ttl-tiktok/             # Native WebSocket + Protobuf client, Signer, RateLimiter, CircuitBreaker
│   ├── ttl-automod/            # Spam filters, immutable-ID mod parser, custom commands
│   ├── ttl-obs/                # Async obs-websocket v5 client, health telemetry, scene/audio control
│   ├── ttl-audio/              # Cross-platform cpal/rodio router, alias resolver, Piper ONNX offline TTS
│   ├── ttl-overlay-host/       # Loopback-only axum HTTP + WS server for OBS Browser Sources
│   ├── ttl-addons/             # Addon manifest loader, IPC server, capability gate & process supervisor
│   ├── ttl-core/               # Microkernel orchestrator: Event Bus, Rule Engine, Profiles, Replay
│   └── ttl-app/                # Native eframe/egui + egui_dock + wgpu UI, VR-HUD & i18n renderer
└── addons/                     # Decoupled MIT Starter Addons (separate build/run units, M6)
    ├── vrchat-osc/
    ├── stream-control/
    ├── local-economy/
    ├── spotify-queue/
    ├── live-buddies/
    └── ja-zh-locales/
```

```mermaid
flowchart BT
    PROTO["ttl-protocol\n(Events, Commands, Rule & IPC Types)"]
    STOR["ttl-storage\n(SQLite, ./data/, Vault)"]
    TT["ttl-tiktok\n(WS+Prost, Signer, Guards)"]
    AM["ttl-automod\n(Spam, Mod Parser)"]
    OBS["ttl-obs\n(obs-websocket v5)"]
    AUD["ttl-audio\n(cpal/rodio, Piper ONNX)"]
    OVH["ttl-overlay-host\n(axum 127.0.0.1 HTTP/WS)"]
    ADD["ttl-addons\n(IPC Server, Supervisor)"]
    CORE["ttl-core\n(Event Bus, Rules, Profiles, Orchestrator)"]
    APP["ttl-app (binary)\n(eframe/egui/egui_dock/wgpu, VR-HUD, i18n)"]

    STOR --> PROTO
    TT --> PROTO
    AM --> PROTO
    OBS --> PROTO
    AUD --> PROTO
    OVH --> PROTO
    ADD --> PROTO

    CORE --> PROTO
    CORE --> STOR
    CORE --> TT
    CORE --> AM
    CORE --> OBS
    CORE --> AUD
    CORE --> OVH
    CORE --> ADD

    APP --> CORE
    APP --> PROTO
```

**Dependency & Threading Invariants:**
1. `ttl-obs`, `ttl-audio`, `ttl-overlay-host`, and `ttl-addons` depend **only** on `ttl-protocol` (never on `ttl-storage` or `ttl-app`); `ttl-core` injects resolved configuration and OS bindings.
2. `ttl-app` runs `eframe` on the main OS thread and **never** calls `.await` or blocks on I/O. A dedicated UI bridge task drains `broadcast::Receiver<Arc<EventEnvelope>>` into bounded in-memory ring buffers and invokes `ctx.request_repaint()` only when visible state changes.

---

### 5.2 UI Docking, VR-HUD & Localization Specification (`ttl-app`)

#### Operate-Mode Craft & Rendering Architecture
* **Stack:** `eframe` / `egui` + `egui_dock` rendered via `wgpu` (Vulkan on Linux Wayland/X11; DX12 with Vulkan fallback on Windows). Zero embedded browser engines.
* **Scanability & Live Telemetry:** All numeric counters (FPS, bitrate, dropped frames, viewer count, coin totals, mute timers) render with tabular monospace numerals to eliminate horizontal jitter during rapid updates. Destructive actions (`Ban`, `Clear`, `Flush TTS`) require distinct visual separation from passive monitoring feeds.

#### Dynamic Panel Registry & Layout Persistence
Every UI surface registers under a typed `PanelId`:
* **Core Panels:** `core.chat_feed`, `core.gifts_goals`, `core.viewer_crm`, `core.mod_audit`, `core.obs_control`, `core.audio_tts`, `core.rule_engine`, `core.session_replay`, `core.addon_manager`.
* **Addon Panels:** `addon.<addon_id>.settings` (auto-generated from `manifest.json`) and optional `addon.<addon_id>.status`.
* **Strict Modularity Rule:** No niche feature panel is hardcoded into the Core dock tree.
* **Portable Layout Files (`./data/layouts/<name>.json`):** Persist only the `egui_dock` tree topology (splits, tab order, relative ratios, `PanelId`s). OS-specific window position, monitor index, and DPI scaling live exclusively in `os_bindings.<os>.toml`.
* **Tombstone Preservation:** If a layout references an `addon.<id>.*` panel whose addon is currently disabled or uninstalled, `ttl-app` hides the tab while preserving its slot in the layout JSON so re-enabling the addon restores its exact position.
* **Starter Workspace Presets (`R.05`):** First-run onboarding offers one-click presets (`desktop_moderation`, `work_music`, `vrchat_creator`) that load a curated dock layout and prompt to enable the matching starter addons.

#### VR-HUD Mode Ergonomic & Visual Constraints (`R.04`, `CN.04.1`)
Activated via a 1-click toolbar toggle, global hotkey, or Context-Aware Profile trigger:

| Constraint | Desktop Mode | VR-HUD Mode | Rationale |
| :--- | :--- | :--- | :--- |
| **Window Chrome** | Standard OS frame | Borderless (`decorations = false`), optional Always-on-Top | Clean pinning in SteamVR Desktop View & Virtual Desktop without titlebar waste. |
| **Canvas Background** | Dark neutral surface (`#121418`) | Pure black (`#000000`) | Eliminates Fresnel/pancake lens glare and background haloing in VR headsets. |
| **Contrast Ratio** | ≥ `7:1` primary text | ≥ `12:1` (`#FFFFFF` on `#000000`; high-saturation semantic accents: Gifts `#FFD60A`, Alerts `#FF453A`, VIP `#30D158`) | Preserves readability at lower effective PPD in mirrored desktop windows. |
| **Typography Scale** | `13–14 pt` body | `≥ 20 pt` body (`1.5x–2.0x` scale), `24–28 pt` alerts | Legible at arm's length in VR without leaning forward. |
| **Hit Targets & Spacing** | `28–32 px` controls | Minimum `56 × 56 logical px`, `≥ 12 px` gap | Prevents VR laser-pointer / hand-raycast mis-clicks. |
| **Layout Density** | Full multi-tab dock tree | Focused 2–3 zone HUD (Live Chat/Mentions, Gift/Alert Strip, Quick TTS Skip/Mute & Mod Undo) | Hides dense editing forms (CRM notes, Rule Builder) while in headset. |

#### Localization (`i18n`) & Fallback Resolution
* **Built-in Locales:** `en-US` and `es-MX` compiled into `ttl-app` as Fluent (`.ftl`) or key-value JSON catalogs.
* **Hot-Loaded Community Locales:** Addons holding the `locale:register` capability (such as `ja-zh-locales`) register additional locale catalogs (`ja-JP`, `zh-CN`, `zh-TW`) at runtime without restarting `ttl-app`.
* **Deterministic Fallback Chain:**
  1. Active selected locale (Core or Addon catalog)
  2. Base language tag (e.g., `es-AR` → `es-MX`)
  3. Core default (`en-US`)
  4. Raw translation key + `tracing::warn!` (never panics or renders empty buttons)

---

### 5.3 OBS, Audio/TTS & Context-Aware Profile Engine

#### OBS Studio Control (`ttl-obs`)
Uses an async `obs-websocket` v5 client with automatic reconnection:

```mermaid
stateDiagram-v2
    [*] --> Disconnected
    Disconnected --> Connecting: Enable / Configure
    Connecting --> Authenticating: HelloReceived
    Connecting --> Reconnecting: TcpError / Timeout
    Authenticating --> Connected: IdentifiedOk
    Authenticating --> AuthFailed: InvalidPassword
    Connected --> Connected: EventStream / 1Hz GetStats
    Connected --> Reconnecting: SocketClosed / PingTimeout
    Reconnecting --> Connecting: JitteredBackoff (1s..30s)
    Connected --> Disconnected: UserDisconnect
    AuthFailed --> Disconnected: UpdateCredentials
```

* **Telemetry (`1 Hz`):** Polls `GetStats` + `GetStreamStatus` for FPS, output bitrate (kbps), CPU usage %, and skipped/dropped frames; publishes normalized updates to the Event Bus.
* **Controls:** `SetCurrentProgramScene`, `SetSceneItemEnabled`, `SetInputMute`, `SetInputVolume` — callable from `core.obs_control`, the Automation Rule Engine, and capability-gated addons (`obs:control`).
* **Credential Rule:** The OBS WebSocket password is stored in the OS `keyring` (or opt-in encrypted vault), never in plaintext `config.toml`.

#### Audio Routing & Offline Piper TTS (`ttl-audio`)
* **Backend:** `cpal` + `rodio` over PipeWire/PulseAudio on Linux and WASAPI on Windows.
* **Logical-to-Physical Alias Resolution (`R.03`):**
  * Portable `config.toml` and automation rules reference **only** logical aliases (`vr_headset`, `obs_alerts`, `desktop_monitor`).
  * `os_bindings.windows.toml` / `os_bindings.linux.toml` bind each alias to an OS device identifier plus a `missing_device_policy` (`Mute` or `FallbackDefault`).
  * **Privacy Default:** `vr_headset` defaults to `Mute` when unplugged so private headset TTS never leaks to room speakers or stream audio; emits `SystemHealth(Audio, Warn, "ALIAS_UNBOUND")`.
* **Offline Piper (ONNX) TTS Engine:**
  * Voice models (`.onnx` + `.onnx.json`) live under `./data/tts_models/`.
  * Synthesis runs on a dedicated CPU worker thread pool (isolated from Tokio and UI) and streams PCM directly to the target logical audio alias.
  * **Queue & Interruption Policy:**
    * Bounded priority queue (capacity `32`): `High` (Gifts / Mod Alerts) preempts queued `Normal` (Chat / Rule TTS) items without cutting off an in-flight `High` utterance.
    * Text sanitization strips URLs, repeated characters, and excessive emoji; utterances are capped at `240` characters / `15s` max duration.
    * Supports instant `SkipCurrent`, `FlushQueue`, and `ToggleMute` commands (bound to VR-HUD buttons and `stream-control`).

#### Automation Rule Engine Schema (`ttl-core`)
Evaluated in Stage 6 of the event pipeline against enriched `CoreEvent`s + Viewer CRM snapshots:

```toml
# Conceptual rule definition in ./data/rules.toml
[[rules]]
id = "gift_vr_celebration"
enabled = true
profile_scope = ["vrchat_creator"]          # Optional: active only in listed profiles
trigger = { event = "Gift", repeat_end = true }
conditions = [
  { field = "gift.diamond_cost", op = ">=", value = 50 },
  { field = "viewer.tags", op = "not_contains", value = "Troll" }
]
cooldown = { global_sec = 5, per_viewer_sec = 30 }
actions = [
  { type = "tts_speak", alias = "vr_headset", voice = "es_MX-claude", template = "{viewer.display_name} envió {gift.name}", priority = "high" },
  { type = "audio_play_sfx", alias = "obs_alerts", file = "sfx/chime.ogg", volume = 0.8 },
  { type = "obs_toggle_source", scene = "VR_Main", source = "GiftConfetti", visible = true, auto_revert_sec = 4 },
  { type = "addon_dispatch", addon_id = "vrchat-osc", action = "trigger_param", params = { name = "GiftSparkle", value = true } }
]
```

#### Context-Aware Profile Engine (`ttl-core`)
* **Detectors:**
  1. **Active OS Application:** Win32 `GetForegroundWindow` + executable name on Windows; Wayland compositor / X11 active window with `/proc/<pid>/comm` running-process fallback on Linux (polled at `1 Hz`).
  2. **OBS Active Scene:** Driven reactively by `obs-websocket` `CurrentProgramSceneChanged`.
* **Matching & Stability:** Rules match process names via logical app aliases (`work_cad`, `vrchat`, `competitive_game`) mapped in `os_bindings.<os>.toml`. A `2.0s` hysteresis debounce prevents layout flicker on quick Alt-Tab. An explicit **Manual Profile Lock** pauses automatic switching until released.
* **Atomic Profile Switch:** Applying a profile updates (1) active dock layout, (2) VR-HUD Mode state, (3) active automation rule subset, and (4) desired running addon set.

---

### 5.4 External Overlay Host Specification (`ttl-overlay-host`)

Serves lightweight web overlays to OBS Browser Sources with **zero browser engine inside `ttl-app`**.

* **Server Binding:** `axum` HTTP + WebSocket server bound strictly to `127.0.0.1:<port>` (default `17845`, configurable in `config.toml`). Non-loopback bindings are rejected by default.
* **Endpoints:**
  | Endpoint | Method | Purpose |
  | :--- | :--- | :--- |
  | `/overlays/core/*path` | `GET` | Static HTML/CSS/JS assets for built-in Core overlays (alerts, goals, polls). |
  | `/overlays/<addon-id>/*path` | `GET` | Static assets registered by addons with `overlay:register`. Canonical path check rejects any traversal outside `./data/addons/<addon-id>/overlays/`. |
  | `/ws/events?filter=Gift,Chat,PollUpdate` | `GET` (WS) | Streams filtered `EventEnvelope` JSON directly from the Core Event Bus to OBS Browser Sources. |
  | `/health` | `GET` | Returns `200 OK` JSON with active overlay registry and session source (`live` / `replay` / `idle`). |
* **Security & CORS:** `Access-Control-Allow-Origin` limited to `http://127.0.0.1:<port>` and `null` (OBS local browser context); `X-Content-Type-Options: nosniff`; strict read-only static serving (no write endpoints exposed to overlays).
* **Offline Replay Compatibility (`R.07`):** Because `/ws/events` subscribes to the same `broadcast::Sender<Arc<EventEnvelope>>` as Core, replaying a recorded `.jsonl` session at `1x–5x` speed drives live OBS Browser Sources identically to an active TikTok stream without going live.

---

### 5.5 Addon IPC Protocol & Manifest Schema (`ttl-addons`)

#### Transport & Ephemeral Session Authentication
* **Primary Transport:** Local WebSocket server on `127.0.0.1:<ephemeral_port>` (universally accessible from Rust, Python, Node.js, Go, C#, etc.), with an abstracted transport trait supporting optional Unix Domain Sockets (Linux) and Named Pipes (Windows).
* **Per-Session Ephemeral Secret:** On startup, `ttl-addons` generates a 256-bit cryptographically random hex token (`TTL_IPC_TOKEN`). When spawning an addon process, Core injects connection parameters **exclusively via environment variables** (never CLI arguments, avoiding `/proc/<pid>/cmdline` exposure):
  * `TTL_IPC_URL` (e.g., `ws://127.0.0.1:54321/ipc`)
  * `TTL_IPC_TOKEN` (ephemeral session secret)
  * `TTL_ADDON_ID` (matches `manifest.json` `id`)
  * `TTL_ADDON_DATA_DIR` (absolute path to `./data/addons/<addon-id>/`)

#### Exact `manifest.json` Schema
Placed at `./data/addons/<addon-id>/manifest.json`:

```json
{
  "schema_version": 1,
  "id": "vrchat-osc",
  "name": "VRChat OSC Bridge",
  "version": "1.0.0",
  "license": "MIT",
  "description": "Triggers VRChat avatar parameters and Chatbox messages from TikTok Live events.",
  "entry_command": {
    "windows": ["vrchat-osc.exe"],
    "linux": ["./vrchat-osc"]
  },
  "capabilities": [
    "events:read",
    "crm:meta_write"
  ],
  "default_subscriptions": ["Chat", "Gift", "Follow"],
  "overlays": [],
  "locales": [],
  "settings_schema": [
    {
      "key": "osc_host",
      "type": "string",
      "label": "VRChat OSC Host",
      "default": "127.0.0.1"
    },
    {
      "key": "osc_port",
      "type": "int",
      "label": "VRChat OSC UDP Port",
      "min": 1024,
      "max": 65535,
      "default": 9000
    },
    {
      "key": "chatbox_enabled",
      "type": "toggle",
      "label": "Mirror Gifts to VRChat Chatbox",
      "default": true
    },
    {
      "key": "gift_pulse_sec",
      "type": "slider",
      "label": "Avatar Toggle Duration (s)",
      "min": 0.5,
      "max": 10.0,
      "step": 0.5,
      "default": 3.0
    },
    {
      "key": "target_mode",
      "type": "select",
      "label": "Trigger Mode",
      "options": ["all_gifts", "vip_only", "min_coins"],
      "default": "all_gifts"
    }
  ]
}
```

**Supported Capability Flags (Least-Privilege Gate):**
* `events:read` — Subscribe to normalized `CoreEvent` streams.
* `chat:send` — Request outbound TikTok chat messages (subject to Core Rate Limiter, Circuit Breaker & Authenticated session).
* `obs:control` — Request OBS scene, source, or mixer actions through `ttl-obs`.
* `audio:play` — Request SFX playback or Piper TTS synthesis via logical aliases through `ttl-audio`.
* `overlay:register` — Register static overlay bundles under `/overlays/<addon-id>/` in `ttl-overlay-host`.
* `locale:register` — Register UI translation catalogs (`*.ftl` / `*.json`) in `ttl-app`.
* `crm:meta_write` — Read viewer CRM snapshots and write namespaced keys in `viewer_addon_metadata`.

**Declarative UI Control Types (`settings_schema`):** `string`, `int`, `float`, `slider`, `toggle`, `select`, `secret` (stored via `keyring`/vault, masked in UI), and `audio_alias` (dropdown populated dynamically from Core's logical audio aliases). `ttl-app` renders these natively in `egui` without requiring addons to ship any GUI toolkit.

#### IPC Wire Protocol Envelopes (JSON / Optional MessagePack)

1. **Handshake (Addon → Core → Addon):**
   ```json
   // Addon -> Core (must arrive within 10s of spawn)
   {"v":1,"type":"hello","addon_id":"vrchat-osc","token":"<TTL_IPC_TOKEN>","protocol":"json"}

   // Core -> Addon
   {"v":1,"type":"hello_ack","session_id":"<uuid>","granted_capabilities":["events:read","crm:meta_write"],"settings":{"osc_port":9000}}
   ```
2. **Event Subscription & Push:**
   ```json
   // Addon -> Core
   {"v":1,"type":"subscribe_events","events":["Chat","Gift"]}

   // Core -> Addon
   {"v":1,"type":"event_push","envelope":{ "...EventEnvelope..." }}
   ```
3. **Capability-Gated Action Request & Response:**
   ```json
   // Addon -> Core
   {"v":1,"type":"action_request","req_id":"req-001","capability":"audio:play","action":"play_sfx","params":{"alias":"obs_alerts","file":"airhorn.ogg","volume":0.75}}

   // Core -> Addon (success or capability/rate-limit denial)
   {"v":1,"type":"action_response","req_id":"req-001","ok":true,"data":null}
   {"v":1,"type":"action_response","req_id":"req-001","ok":false,"error":{"code":"CAPABILITY_DENIED","message":"Addon lacks audio:play capability"}}
   ```
4. **Live Settings & Heartbeat:**
   ```json
   // Core -> Addon (when user edits declarative egui panel)
   {"v":1,"type":"settings_updated","settings":{"osc_port":9001,"chatbox_enabled":false}}

   // Core <-> Addon (every 5s; 15s missed-pong timeout)
   {"v":1,"type":"heartbeat_ping","ts_ms":1733572800000}
   {"v":1,"type":"heartbeat_pong","ts_ms":1733572800000}
   ```

#### Addon Supervisor Crash-Recovery State Machine

```mermaid
stateDiagram-v2
    [*] --> Stopped
    Stopped --> Starting: EnableAddon / ProfileSwitch
    Starting --> Handshaking: ProcessSpawned
    Starting --> Faulted: BinaryMissing / SpawnDenied

    Handshaking --> Running: HelloAckOk
    Handshaking --> Restarting: HandshakeTimeout(10s) / AuthFailed

    Running --> Running: HeartbeatPongOk
    Running --> Restarting: ProcessExited / HeartbeatTimeout(15s)
    Running --> Stopped: UserDisable / GracefulShutdown

    Restarting --> Starting: BackoffElapsed (1s, 2s, 4s, 8s, 16s)
    Restarting --> Faulted: Crashes >= 5 in 5min
    Restarting --> Stopped: UserDisable

    Faulted --> Starting: UserManualRestart
    Faulted --> Stopped: UserDisable
```

* **Crash Isolation (`R.06`):** Addons run in separate OS processes with bounded stdout/stderr log capture routed into `tracing`. A panic, OOM, or hang in any addon never blocks the Core Event Bus or UI thread.

---

### 5.6 Starter Addon Blueprints (M6)

All six starter addons ship under the **MIT License** as decoupled out-of-process packages under `addons/`, validating every Core extension point.

| Addon ID | Primary Responsibility | Required Capabilities | Declarative Settings / UI | Overlays / Locales | External Interface |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`vrchat-osc`** | Maps TikTok gifts, follows, and chat to VRChat avatar parameters, timed toggles, and Chatbox messages. | `events:read`, `crm:meta_write` | OSC host/port, Chatbox toggle, pulse duration, gift-to-parameter mapping table. | None | Local UDP OSC (`127.0.0.1:9000` out / `9001` in). |
| **`stream-control`** | Local soundboard, global/panel hotkeys, TTS skip/flush triggers, and safe user-defined OS/OBS macros. | `events:read`, `obs:control`, `audio:play` | Hotkey bindings, soundboard slot list, target `audio_alias` selector, macro presets. | None | Local OS hotkey listener (Windows/Linux). |
| **`local-economy`** | Awards viewer points from watch time, likes, and gifts; manages redemptions and chat minigames (`!points`, `!duel`). | `events:read`, `chat:send`, `crm:meta_write`, `audio:play` | Points-per-minute/like/coin sliders, minigame cooldowns, redemption catalog. | Optional leaderboard widget via `overlay:register`. | None (persists state in `viewer_addon_metadata` + addon subfolder). |
| **`spotify-queue`** | Song request queue (`!sr` / `!rola`) with track/artist banlists, per-user queue caps, and VIP priority. | `events:read`, `chat:send`, `crm:meta_write`, `overlay:register` | Max queue size, per-user limit, VIP bypass toggle, banlist editor, OAuth secret field. | Now-Playing & Queue overlay at `/overlays/spotify-queue/`. | Spotify Web API (user-supplied OAuth token stored via `secret`). |
| **`live-buddies`** | Renders interactive on-screen viewer avatars in OBS that walk, jump, and react to chat, gifts, and goals. | `events:read`, `overlay:register` | Avatar scale, idle timeout, max on-screen buddies, gift reaction intensity. | Canvas/WebGL overlay bundle at `/overlays/live-buddies/`. | None (driven purely via `/ws/events`). |
| **`ja-zh-locales`** | Reference community language pack adding Japanese (`ja-JP`), Simplified Chinese (`zh-CN`), and Traditional Chinese (`zh-TW`) UI translations. | `locale:register` | Enabled locale checkboxes (minimal settings panel). | Registers `ja-JP`, `zh-CN`, `zh-TW` catalogs. | None (pure declarative locale registration). |
