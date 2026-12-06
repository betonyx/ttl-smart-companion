# TTL Smart Companion

**Español (MX)** | [English](README.en.md) | [Guía de Addons](docs/ADDONS.es-MX.md)

> Desarrollado con **Antigravity AI**.

## Capturas

| Panel Principal | Editor de Overlay 9:16 | Vista en Stream (OBS) |
| :---: | :---: | :---: |
| ![Panel Principal](docs/images/main.png) | ![Editor de Overlay](docs/images/overlay-editor.png) | ![Vista en Stream](docs/images/stream-preview.jpg) |

Compañero de escritorio nativo y ligero para **TikTok Live** y **Spotify** hecho con **Tauri v2 (Rust)**, con **Editor de Overlay 9:16 estilo OBS Studio**, **TTS (Texto a Voz)**, **Cola de Música**, **Múltiples Metas**, **Top Tier**, **Presets** y sistema extensible de **Addons**.

---

## Funciones principales

- **Cola de Música (TikTok Live + Spotify)**
  - Los espectadores piden rolas con comandos configurables (`!rola`, `!sr`, `!song` — validado estrictamente al inicio del comentario).
  - Control de duplicadas (*"También pedida por @u1, @u2, @u3..."*) y opción **No repetir en directo**.
  - Botones de **Pausar/Reanudar**, **Siguiente**, **Saltar**, **Banear**, **Limpiar** y selección múltiple.
- **TTS (Voz)**
  - Lee comentarios y regalos con cooldown, palabras bloqueadas, usuarios silenciados y **corte inmediato** al desactivar TTS.
- **Overlay 9:16 estilo OBS Studio (`http://127.0.0.1:8890/overlay`)**
  - Previsualización proporcional 9:16, reglas, zona segura de TikTok, visibilidad/bloqueo/eliminación por panel y múltiples escenas (`?scene=Nombre`).
  - **Metas múltiples** (hasta 5: Seguidores, Monedas/Regalos, Likes o Manual).
  - Widget **Top Tier** (Top 3 del directo, Top Donaciones, Top Likes, Top Tiempo en pantalla o Último Seguidor).
  - **AlertBox** con GIF/Imagen, audio, color de acento y animaciones independientes.
- **Presets y Addons**
  - **Guardar**, **Cargar** y **Guardar como** en `presets/*.json` (sin tocar tu configuración de addons).
  - Addons incluidos en `addons/`:
    - **Live Buddies** (`addons/live-buddies`): personajes pixel-art/GIF estilo arcade con 3 tiers de regalo, baile al cumplir meta, Top 3 fijo en dorado y comandos `!jump` / `!sit` / `!dance`.
    - **Japanese & Chinese Locales** (`addons/ja-zh-locales`): agrega `日本語 (JP)` y `中文 (简体)`.

---

## Instalación

### Requisitos previos (Windows, macOS ARM y Linux)
1. **Python 3.10+** instalado en el sistema.
2. Librería **TikTokLive** de Python (se ejecuta como subproceso separado; licencia Modified AGPL-3.0 de sus autores):
   - **Windows:** ejecuta `install_deps.bat` (o `python -m pip install -r requirements.txt`)
   - **macOS / Linux:** ejecuta `chmod +x install_deps.sh && ./install_deps.sh` (o `python3 -m pip install -r requirements.txt`)
3. **App gratuita de Spotify Developer:** créala en <https://developer.spotify.com/dashboard> con Redirect URI `http://127.0.0.1:8888/callback`.

### Instaladores (GitHub Releases)
Descarga el instalador correspondiente desde **Releases**:
- **Windows (x64):** `.msi` o `.exe`.
- **macOS ARM (Apple Silicon M1/M2/M3/M4):** `.dmg` (`aarch64-apple-darwin`).
  > Si macOS bloquea la app por no estar firmada, ejecuta en Terminal: `xattr -cr "/Applications/TTL Smart Companion.app"`
- **Linux (x64):** `.AppImage` o `.deb` (se recomienda `sudo apt install speech-dispatcher` para TTS).

---

## Guía rápida de uso

1. Abre **TTL Smart Companion** y entra a **Opciones → General**.
2. Pon tu **Spotify Client ID** y **Client Secret**, y haz clic en **Guardar y autorizar Spotify**.
3. Escribe tu **Usuario de TikTok** (sin `@`). *(Deja Session ID vacío salvo que TikTok restrinja la lectura anónima).*
4. En **Opciones → Overlay**, acomoda tus paneles en el lienzo 9:16 y haz clic en el ícono de **enlace (`🔗`)** para copiar la URL (`http://127.0.0.1:8890/overlay?scene=Default`).
5. En **OBS Studio**, agrega una fuente **Navegador** de `1080 × 1920`, pega la URL y ¡listo!

---

## Compilar desde código fuente

Requiere **Rust** (`rustup.rs`) y Tauri CLI (`cargo install tauri-cli`):
```bash
cargo tauri build
```

---

## Licencia

Publicado bajo **GNU GPL v3.0** con **Excepción para Addons de terceros** — consulta [LICENSE](LICENSE).
Los addons creados usando la API `window.TTLAddons` pueden distribuirse o cobrarse bajo cualquier licencia.
