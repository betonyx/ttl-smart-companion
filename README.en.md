# TTL Smart Companion

**English** | [Español (MX)](README.md) | [Addons Developer Guide](docs/ADDONS.md)

> Built with **Antigravity AI**.

## Screenshots

| Main Dashboard | 9:16 Overlay Editor | Stream Preview (OBS) |
| :---: | :---: | :---: |
| ![Main Dashboard](docs/images/main.png) | ![Overlay Editor](docs/images/overlay-editor.png) | ![Stream Preview](docs/images/stream-preview.jpg) |

A lightweight, native desktop companion for **TikTok Live** and **Spotify** built with **Tauri v2 (Rust)**, featuring an **OBS Studio–inspired 9:16 Overlay Editor**, **Text-to-Speech (TTS)**, **Music Queue**, **Multi-Goals**, **Top Tier widgets**, **Presets**, and an extensible **Addons SDK**.

---

## Features

- **TikTok Live & Spotify Music Queue**
  - Viewers request songs using configurable commands (`!rola`, `!sr`, `!song` — strict prefix match at message start).
  - Duplicate prevention (`Also requested by @user1, @user2, @user3...`) and optional **No Stream Repeats** rule.
  - Host **Play/Pause**, **Next**, **Skip**, **Ban**, **Clear**, and bulk selection.
- **Text-to-Speech (TTS)**
  - Reads live comments/gifts with cooldowns, blocked words, muted users, command filtering, and **instant stop** when disabled.
- **OBS Studio–Style 9:16 Overlay (`http://127.0.0.1:8890/overlay`)**
  - Responsive 9:16 preview with rulers, TikTok Safe Zone guides, lock/visibility/delete per panel, and multiple scene profiles (`?scene=Name`).
  - **Multi-Goal** bars (up to 5: Followers, Coins/Gifts, Likes, or Manual).
  - **Top Tier** widget (Top 3 Stream Overall, Top Gifters, Top Likes, Top Watch Time, or Latest Follower).
  - **AlertBox** with per-event GIF/Image, audio, accent color, and enter/exit animations.
- **Presets & Addons**
  - Save, Load, and Save As presets in `presets/*.json` (excluding installed addon states).
  - Built-in example addons in `addons/`:
    - **Live Buddies** (`addons/live-buddies`): arcade-style walking pixel/GIF viewer buddies with 3 gift tiers, goal dance, Top 3 pin, and `!jump`/`!sit`/`!dance`.
    - **Japanese & Chinese Locales** (`addons/ja-zh-locales`): adds `日本語 (JP)` and `中文 (简体)`.

---

## Installation

### Prerequisites (All Platforms)
1. **Python 3.10+** installed and available in your `PATH`.
2. **TikTokLive** Python package (separate subprocess; licensed under Modified AGPL-3.0 by its authors):
   - **Windows:** run `install_deps.bat` (or `python -m pip install -r requirements.txt`)
   - **macOS / Linux:** run `chmod +x install_deps.sh && ./install_deps.sh` (or `python3 -m pip install -r requirements.txt`)
3. **Spotify Developer App** (free): create an app at <https://developer.spotify.com/dashboard> with Redirect URI `http://127.0.0.1:8888/callback`.

### Platform Installers (GitHub Releases)
Download the latest installer from the **Releases** page:
- **Windows (x64):** `.msi` or `.exe` installer.
- **macOS ARM (Apple Silicon M1/M2/M3/M4):** `.dmg` (`aarch64-apple-darwin`).
  > If macOS warns about an unidentified developer on unsigned builds, run: `xattr -cr "/Applications/TTL Smart Companion.app"`
- **Linux (x64):** `.AppImage` or `.deb` (`sudo apt install speech-dispatcher` recommended for TTS).

---

## Quick Start

1. Launch **TTL Smart Companion** and open **Settings → General**.
2. Enter your **Spotify Client ID** & **Client Secret**, then click **Save & Authorize**.
3. Enter your **TikTok Username** (without `@`). *(Leave Session ID empty unless TikTok restricts anonymous reading).*
4. Open **Settings → Overlay**, arrange your panels on the 9:16 canvas, and click the **Link (`🔗`)** button to copy your scene URL (`http://127.0.0.1:8890/overlay?scene=Default`).
5. In **OBS Studio**, add a **Browser Source** with width `1080` and height `1920`, paste the URL, and start streaming!

---

## Building from Source

Requires **Rust** (`rustup.rs`) and Tauri CLI (`cargo install tauri-cli`):
```bash
cargo tauri build
```
On Linux, install WebKit/TTS dev headers first:
```bash
sudo apt-get install -y libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libasound2-dev libspeechd-dev speech-dispatcher
```

---

## License

Licensed under **GNU GPL v3.0** with an **Addon Exception** — see [LICENSE](LICENSE).
Third-party addons using `window.TTLAddons` may be distributed or sold under any license.
