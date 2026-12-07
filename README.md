# TTL Smart Companion (v2.0)

Native, browserless, dual-boot portable TikTok Live companion built in **Rust** (`eframe`/`egui` + `egui_dock` + `wgpu` + `tokio`), licensed under **MIT**.

## Highlights

- **Zero Embedded Browser:** Native GPU docking workspace + borderless high-contrast **VR-HUD Mode** for SteamVR / Virtual Desktop.
- **Local-First & Dual-Boot Safe:** Shares a single portable `./data/` folder identically across Windows and Linux (`PRAGMA journal_mode = TRUNCATE`, `synchronous = FULL`, OS-scoped `os_bindings.<os>.toml`, dirty NTFS read-only fallback, OS Keyring + opt-in Argon2id/XChaCha20-Poly1305 vault).
- **Safe TikTok Live Ingestion & AutoMod:** Strict separation between Read-Only ingestion (default) and opt-in Authenticated actions guarded by a Token Bucket Rate Limiter and Circuit Breaker, plus immutable-`user_id` moderator reply commands.
- **Hardware & OBS Integration:** `obs-websocket` v5 telemetry/control, logical audio alias routing, offline Piper ONNX TTS, Context-Aware Profiles, and a loopback-only External Overlay Host (`127.0.0.1:17845`).
- **Decoupled Out-of-Process Addon Ecosystem:** Language-agnostic local WebSocket IPC with 256-bit ephemeral env-injected tokens, least-privilege capabilities, declarative `egui` settings panels, and crash-isolated process supervision.

## Starter Addons (`addons/`, MIT)

| Addon ID | Capabilities | Purpose |
| :--- | :--- | :--- |
| `vrchat-osc` | `events:read`, `crm:meta_write` | Pure-Rust UDP OSC bridge for VRChat `/avatar/parameters/*` (with timed auto-revert pulses) and `/chatbox/input`. |
| `stream-control` | `events:read`, `obs:control`, `audio:play` | Local soundboard SFX triggers and OBS scene/source/mixer macro presets. |
| `local-economy` | `events:read`, `chat:send`, `crm:meta_write`, `audio:play`, `overlay:register` | Viewer points persisted in CRM metadata, `!points` / `!duel` / `!redeem`, and live leaderboard overlay (`/overlays/local-economy/index.html`). |
| `spotify-queue` | `events:read`, `chat:send`, `crm:meta_write`, `overlay:register` | `!sr` / `!rola` song request queue with banlists, per-user caps, VIP priority, Spotify Web API client, and Now-Playing overlay (`/overlays/spotify-queue/index.html`). |
| `live-buddies` | `events:read`, `overlay:register` | Lightweight Canvas OBS Browser Source overlay (`/overlays/live-buddies/index.html`) driven purely by `/ws/events`. |
| `ja-zh-locales` | `locale:register` | Declarative community language pack adding complete `ja-JP`, `zh-CN`, and `zh-TW` UI translations. |

## Building & Testing

```bash
# Run all workspace unit & integration tests (including M6 ecosystem & dual-boot stress tests)
cargo test --workspace

# Run strict workspace Clippy checks
cargo clippy --workspace --all-targets -- -D warnings

# Launch the native desktop app with a custom portable data directory
cargo run -p ttl-app -- --data-dir ./data
```

## Release Packaging (Portable Dual-Boot Bundles)

- **Windows (PowerShell):** `.\scripts\package-release.ps1` → produces `dist/ttl-smart-companion-v2.0.0-windows-x86_64.zip` + `.sha256`
- **Linux (Bash):** `./scripts/package-release.sh` → produces `dist/ttl-smart-companion-v2.0.0-linux-x86_64.tar.gz` + `.sha256`

To share state across Windows and Linux dual-boot, place both OS binaries next to (or point `--data-dir` / `TTL_DATA_DIR` at) the same `./data/` directory. Hardware bindings stay cleanly isolated in `os_bindings.windows.toml` and `os_bindings.linux.toml`.
