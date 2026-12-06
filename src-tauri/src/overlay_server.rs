use crate::state::AppState;
use serde::Serialize;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Serialize)]
struct ObsStatePayload<'a> {
    queue: &'a [crate::models::QueueItem],
    playback: &'a Option<crate::models::PlaybackState>,
    goal: &'a crate::models::GoalConfig,
    overlay_canvas: &'a crate::models::OverlayCanvasConfig,
    latest_follower: &'a str,
    active_notification: &'a Option<crate::models::OverlayNotification>,
    language: &'a str,
    stats: &'a crate::models::StreamStats,
    chat_feed: Vec<&'a crate::models::ChatMessage>,
}

fn asset_mime(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".ogg") {
        "audio/ogg"
    } else {
        "application/octet-stream"
    }
}

pub fn start_server(state: Arc<AppState>) {
    tokio::spawn(async move {
        let listener = match TcpListener::bind("127.0.0.1:8890").await {
            Ok(l) => l,
            Err(e) => {
                state
                    .push_log(format!("Overlay server failed to bind 127.0.0.1:8890: {}", e))
                    .await;
                return;
            }
        };

        loop {
            if let Ok((mut socket, _)) = listener.accept().await {
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let raw_path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let path = raw_path.split('?').next().unwrap_or(raw_path);

                    let (status, content_type, body): (&str, &str, Vec<u8>) = if let Some(raw_name) = path.strip_prefix("/assets/") {
                        let safe_name = raw_name.replace("%20", " ");
                        let fname = std::path::Path::new(&safe_name)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("");
                        if fname.is_empty() {
                            ("404 Not Found", "text/plain", b"Not found".to_vec())
                        } else {
                            let full_path = st.app_dir.join("overlay_assets").join(fname);
                            match tokio::fs::read(&full_path).await {
                                Ok(bytes) => ("200 OK", asset_mime(fname), bytes),
                                Err(_) => ("404 Not Found", "text/plain", b"Asset not found".to_vec()),
                            }
                        }
                    } else if path == "/addons.js" {
                        let disabled = { st.inner.lock().await.config.disabled_addons.clone() };
                        let addons_dir = st.app_dir.join("addons");
                        let mut js = String::from("window.TTLOverlayAddons = window.TTLOverlayAddons || {};\n(function(){\nconst TTLAddons = {\n  registerLocale: ()=>{},\n  registerSettingsTab: ()=>{},\n  registerTheme: ()=>{},\n  registerWidgetType: (def)=>{ if(def && def.type && typeof def.renderOverlay==='function'){ window.TTLOverlayAddons[def.type] = def.renderOverlay; } }\n};\n");
                        if let Ok(mut rd) = tokio::fs::read_dir(&addons_dir).await {
                            while let Ok(Some(entry)) = rd.next_entry().await {
                                let p = entry.path();
                                if !p.is_dir() { continue; }
                                if let Ok(raw_m) = tokio::fs::read_to_string(p.join("addon.json")).await {
                                    if let Ok(m) = serde_json::from_str::<crate::models::AddonManifest>(&raw_m) {
                                        let id = if m.id.trim().is_empty() { entry.file_name().to_string_lossy().to_string() } else { m.id.clone() };
                                        if disabled.iter().any(|d| d == &id) { continue; }
                                        let sname = if m.script.trim().is_empty() { "addon.js" } else { m.script.trim() };
                                        if let Ok(code) = tokio::fs::read_to_string(p.join(crate::sanitize_asset_filename(sname))).await {
                                            js.push_str("\ntry {\n");
                                            js.push_str(&code);
                                            js.push_str("\n} catch (e) { console.error('Overlay addon error:', e); }\n");
                                        }
                                    }
                                }
                            }
                        }
                        js.push_str("})();\n");
                        ("200 OK", "application/javascript; charset=utf-8", js.into_bytes())
                    } else if path.starts_with("/api/state") {
                        let scene_param = raw_path
                            .split('?')
                            .nth(1)
                            .and_then(|qs| {
                                qs.split('&')
                                    .find_map(|kv| kv.strip_prefix("scene="))
                                    .and_then(|v| urlencoding::decode(v).ok())
                                    .map(|s| s.into_owned())
                            });
                        let guard = st.inner.lock().await;
                        let selected_canvas = scene_param
                            .as_deref()
                            .and_then(|sname| {
                                guard
                                    .config
                                    .overlay_scenes
                                    .iter()
                                    .find(|s| s.name.eq_ignore_ascii_case(sname))
                                    .map(|s| &s.canvas)
                            })
                            .unwrap_or(&guard.config.overlay_canvas);
                        let chat_len = guard.chat_feed.len();
                        let recent_chat: Vec<&crate::models::ChatMessage> =
                            guard.chat_feed.iter().skip(chat_len.saturating_sub(12)).collect();
                        let payload = ObsStatePayload {
                            queue: &guard.queue,
                            playback: &guard.playback,
                            goal: &guard.config.goal,
                            overlay_canvas: selected_canvas,
                            latest_follower: &guard.latest_follower,
                            active_notification: &guard.active_notification,
                            language: &guard.config.language,
                            stats: &guard.stats,
                            chat_feed: recent_chat,
                        };
                        let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
                        ("200 OK", "application/json; charset=utf-8", json.into_bytes())
                    } else if path.starts_with("/overlay") {
                        ("200 OK", "text/html; charset=utf-8", UNIFIED_OVERLAY_HTML.as_bytes().to_vec())
                    } else {
                        (
                            "200 OK",
                            "text/html; charset=utf-8",
                            "<html><body style='background:#121417;color:#fff;font-family:sans-serif;padding:24px'><h2>TTL Smart Companion OBS Overlay</h2><p>Use this URL in OBS Browser Source (1080x1920): <a style='color:#fe2c55;font-weight:bold' href='/overlay'>http://127.0.0.1:8890/overlay</a></p></body></html>".as_bytes().to_vec(),
                        )
                    };

                    let header = format!(
                        "HTTP/1.1 {}\r\nContent-Type: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nContent-Length: {}\r\n\r\n",
                        status,
                        content_type,
                        body.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                });
            }
        }
    });
}

const UNIFIED_OVERLAY_HTML: &str = r###"<!doctype html>
<html>
<head>
<meta charset="utf-8"/>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 1080px;
    height: 1920px;
    background: transparent !important;
    overflow: hidden;
    font-family: 'Segoe UI', system-ui, sans-serif;
    color: #fff;
  }
  .stage {
    position: relative;
    width: 1080px;
    height: 1920px;
    background: transparent;
  }
  .widget {
    position: absolute;
    overflow: hidden;
    display: none;
  }
  .card-inner {
    width: 100%;
    height: 100%;
    padding: 16px 20px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .row-item {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 14px;
    border-radius: 10px;
    background: rgba(255,255,255,0.06);
  }
  .row-item.now {
    background: rgba(30,215,96,0.16);
    border: 1px solid rgba(30,215,96,0.45);
  }
  .dot { width: 10px; height: 10px; border-radius: 50%; flex-shrink: 0; }
  .turn { font-weight: 800; min-width: 34px; text-align: center; opacity: 0.9; }
  .meta { flex: 1; min-width: 0; }
  .title { font-weight: 700; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .sub { font-size: 0.78em; color: rgba(255,255,255,0.72); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .badge { font-size: 0.65em; font-weight: 800; letter-spacing: 0.08em; padding: 3px 8px; border-radius: 99px; background: rgba(255,255,255,0.12); }

  @keyframes songSlideIn { 0% { opacity: 0; transform: translateX(-32px) scale(0.97); } 100% { opacity: 1; transform: translateX(0) scale(1); } }
  @keyframes songPop { 0% { opacity: 0; transform: scale(0.84); } 65% { transform: scale(1.04); } 100% { opacity: 1; transform: scale(1); } }
  @keyframes songGlow { 0% { box-shadow: 0 0 0 rgba(30,215,96,0); transform: scale(0.97); } 50% { box-shadow: 0 0 28px rgba(30,215,96,0.7); transform: scale(1.02); } 100% { box-shadow: 0 0 0 rgba(30,215,96,0); transform: scale(1); } }
  @keyframes songFade { 0% { opacity: 0; } 100% { opacity: 1; } }
  .anim-song-slide-in { animation: songSlideIn 0.55s cubic-bezier(.22,1,.36,1) both; }
  .anim-song-pop { animation: songPop 0.5s cubic-bezier(.22,1,.36,1) both; }
  .anim-song-glow { animation: songGlow 0.9s ease both; }
  .anim-song-fade { animation: songFade 0.5s ease both; }

  #w-notify { background: transparent !important; border: none !important; }
  .goal-fill-bar { position: absolute; left: 0; top: 0; bottom: 0; transition: width 0.5s ease; z-index: 0; pointer-events: none; }
  .goal-content { position: relative; z-index: 1; width: 100%; height: 100%; padding: 0 22px; display: flex; align-items: center; justify-content: space-between; gap: 14px; font-weight: 800; color: #ffffff; text-shadow: 0 2px 6px rgba(0,0,0,0.65); font-variant-numeric: tabular-nums; }

  .lf-wrap { width: 100%; height: 100%; padding: 12px 18px; display: flex; align-items: center; justify-content: space-between; gap: 12px; }
  .lf-lbl { font-size: 0.7em; font-weight: 800; letter-spacing: 0.08em; opacity: 0.78; text-transform: uppercase; }
  .lf-val { font-weight: 800; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }

  .alert-stage {
    width: 100%;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    position: relative;
  }
  .alert-box {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 16px;
    max-width: 100%;
    max-height: 100%;
    text-align: center;
  }
  .alert-box.layout-row { flex-direction: row; text-align: left; }
  .alert-box.layout-column { flex-direction: column; text-align: center; }
  .alert-box.layout-overlap { position: relative; }
  .alert-box.layout-overlap .alert-text {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 12px;
  }
  .alert-img {
    max-width: 180px;
    max-height: 160px;
    object-fit: contain;
    border-radius: 12px;
    flex-shrink: 0;
  }
  .alert-text {
    font-weight: 800;
    line-height: 1.2;
    word-break: break-word;
  }

  @keyframes aFadeIn { from { opacity: 0; } to { opacity: 1; } }
  @keyframes aFadeOut { from { opacity: 1; } to { opacity: 0; } }
  @keyframes aFadeInUp { from { opacity: 0; transform: translateY(36px); } to { opacity: 1; transform: translateY(0); } }
  @keyframes aFadeOutDown { from { opacity: 1; transform: translateY(0); } to { opacity: 0; transform: translateY(36px); } }
  @keyframes aFadeInRight { from { opacity: 0; transform: translateX(48px); } to { opacity: 1; transform: translateX(0); } }
  @keyframes aFadeOutRight { from { opacity: 1; transform: translateX(0); } to { opacity: 0; transform: translateX(48px); } }
  @keyframes aBounceIn { 0% { opacity: 0; transform: scale(0.4); } 60% { opacity: 1; transform: scale(1.08); } 100% { transform: scale(1); } }
  @keyframes aZoomIn { from { opacity: 0; transform: scale(0.7); } to { opacity: 1; transform: scale(1); } }
  @keyframes aZoomOut { from { opacity: 1; transform: scale(1); } to { opacity: 0; transform: scale(0.7); } }
</style>
</head>
<body>
<audio id="alert-audio" preload="auto"></audio>
<div class="stage">
  <div id="w-music" class="widget"></div>
  <div id="w-goal" class="widget"></div>
  <div id="w-latest" class="widget"></div>
  <div id="extra-widgets"></div>
  <div id="w-notify" class="widget"><div id="alert-stage" class="alert-stage"></div></div>
</div>
<script>
const ANIM_MAP = {
  "fade-in": "aFadeIn",
  "fade-out": "aFadeOut",
  "fade-in-up": "aFadeInUp",
  "fade-out-down": "aFadeOutDown",
  "fade-in-right": "aFadeInRight",
  "fade-out-right": "aFadeOutRight",
  "bounce-in": "aBounceIn",
  "zoom-in": "aZoomIn",
  "zoom-out": "aZoomOut"
};

let lastTrackKey = "";
let lastMusicRenderKey = "";
let lastNotifId = null;
let exitTimer = null;
let removeTimer = null;
let soundStopTimer = null;

function stopAlertAudio() {
  clearTimeout(soundStopTimer);
  const el = document.getElementById("alert-audio");
  if (el) {
    try {
      el.pause();
      el.currentTime = 0;
      el.removeAttribute("src");
      el.load();
    } catch (_) {}
  }
}

function esc(s) {
  return String(s || "").replace(/[&<>"']/g, c => ({ "&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;" }[c]));
}

function applyBoxStyle(el, box, autoHeight) {
  if (!box || !box.enabled || box.removed) {
    el.style.display = "none";
    return false;
  }
  el.style.display = "block";
  el.style.left = `${box.x}px`;
  el.style.top = `${box.y}px`;
  el.style.width = `${box.w}px`;
  el.style.height = autoHeight ? "auto" : `${box.h}px`;
  el.style.fontFamily = box.font_family || "'Segoe UI', sans-serif";
  el.style.fontSize = `${box.font_size || 20}px`;
  el.style.borderRadius = `${box.border_radius ?? 14}px`;
  el.style.textAlign = box.align || "left";
  const op = Math.max(0, Math.min(1, (box.bg_opacity ?? 88) / 100));
  el.style.background = box.has_bg ? `rgba(18, 20, 23, ${op})` : "transparent";
  el.style.border = box.show_border ? `2px solid ${box.accent_color || "#fe2c55"}` : "none";
  return true;
}

function renderMusic(el, box, data) {
  if (!applyBoxStyle(el, box, true)) return;
  const accent = box.accent_color || "#1ed760";
  const maxSongs = Math.max(1, Math.min(10, Number(box.max_songs || 4)));
  const pb = data.playback;
  const trackKey = pb ? `${pb.track_name}|${pb.artists}` : "";
  const onQueue = (data.queue || []).filter(q => q.status === "On Queue").slice(0, maxSongs);
  const qKey = onQueue.map(q => `${q.id}:${q.turn}:${q.title}:${(q.also_requested_by || []).join(",")}`).join(";");
  const styleKey = `${accent}|${box.font_size}|${box.font_family}|${box.align}|${maxSongs}|${box.has_bg}|${box.bg_opacity}|${box.show_border}|${box.border_radius}|${box.show_also_requested !== false}|${data.language || "en"}`;
  const renderKey = `${trackKey}||${qKey}||${styleKey}`;
  if (renderKey === lastMusicRenderKey) return;
  lastMusicRenderKey = renderKey;

  let animClass = "";
  if (trackKey && trackKey !== lastTrackKey) {
    lastTrackKey = trackKey;
    const animType = box.anim || "slide-in";
    if (animType !== "none") {
      animClass = `anim-song-${animType}`;
    }
  } else if (!trackKey) {
    lastTrackKey = "";
  }

  let html = `<div class="card-inner">`;
  if (pb && pb.track_name) {
    html += `<div class="row-item now ${animClass}" style="border-color:${accent};background:${accent}26">
      <div class="dot" style="background:${accent}"></div>
      <div class="meta"><div class="title" style="color:${accent}">${esc(pb.track_name)}</div><div class="sub">${esc(pb.artists)}</div></div>
      <div class="badge" style="color:${accent}">NOW</div>
    </div>`;
  } else {
    html += `<div class="row-item"><div class="meta"><div class="sub">Nothing playing on Spotify</div></div></div>`;
  }
  const isEs = (data.language || "en").startsWith("es");
  const showAlso = box.show_also_requested !== false;
  function fmtAlso(list) {
    if (!showAlso || !list || !list.length) return "";
    const top = list.slice(0, 3).map(u => `@${esc(u)}`).join(", ");
    const extra = list.length > 3 ? (isEs ? ` y ${list.length - 3} más` : ` and ${list.length - 3} more`) : "";
    const lbl = isEs ? "También pedida por" : "Also requested by";
    return `<div class="sub" style="opacity:0.85">${lbl} ${top}${extra}</div>`;
  }
  onQueue.forEach((q, idx) => {
    html += `<div class="row-item">
      <div class="turn" style="color:${idx === 0 ? accent : '#fff'}">#${q.turn}</div>
      <div class="meta"><div class="title">${esc(q.title)}</div><div class="sub">${esc(q.artist)} • ${esc(q.requester_name)}</div>${fmtAlso(q.also_requested_by)}</div>
      ${idx === 0 ? `<div class="badge" style="color:${accent}">NEXT</div>` : ""}
    </div>`;
  });
  html += `</div>`;
  el.innerHTML = html;
}

function resolveGoalCurrent(goalType, fallbackCurrent, data) {
  const st = data.stats || {};
  if (goalType === "coins") return st.total_coins || 0;
  if (goalType === "likes") return st.likes || 0;
  if (goalType === "followers") return data.goal?.current_followers || 0;
  return fallbackCurrent || 0;
}

function renderGoalBox(el, box, goalType, labelText, curVal, targetVal, showBar) {
  if (!applyBoxStyle(el, box, false)) return;
  const accent = box.accent_color || "#fe2c55";
  const cur = curVal || 0;
  const target = Math.max(1, targetVal || 100);
  const pct = Math.min(100, (cur / target) * 100);
  const label = esc(labelText || "Goal");
  const align = box.align || "left";
  const jc = align === "center" ? "center" : align === "right" ? "flex-end" : "space-between";
  const barHtml = showBar !== false
    ? `<div class="goal-fill-bar" style="width:${pct}%;background:${accent}"></div>`
    : "";
  el.innerHTML = `${barHtml}<div class="goal-content" style="justify-content:${jc}"><span>${label}</span><span>${cur}/${target}</span></div>`;
}

function renderGoal(el, box, data) {
  const g = data.goal || {};
  const cur = resolveGoalCurrent(g.goal_type || "followers", g.current_followers || 0, data);
  renderGoalBox(el, box, g.goal_type, g.goal_label || "Follower Goal", cur, g.follower_goal || 100, g.goal_show_bar !== false);
}

function renderTopTierBox(el, box, mode, data) {
  if (!applyBoxStyle(el, box, false)) return;
  const accent = box.accent_color || "#1ed760";
  const st = data.stats || {};
  const m = mode || box.top_tier_mode || "overall";
  const isEs = (data.language || "en").startsWith("es");
  if (m === "latest_follower") {
    const align = box.align || "left";
    const jc = align === "center" ? "center" : align === "right" ? "flex-end" : "space-between";
    el.innerHTML = `<div class="lf-wrap" style="justify-content:${jc}">
      <span class="lf-lbl" style="color:${accent}">${isEs ? "ÚLTIMO SEGUIDOR" : "LATEST FOLLOWER"}</span>
      <span class="lf-val">${esc(data.latest_follower || "...")}</span>
    </div>`;
    return;
  }
  let title = isEs ? "TOP 3 DIRECTO" : "TOP 3 STREAM";
  let list = st.top_overall || [];
  let unit = "pts";
  if (m === "gifts") {
    title = isEs ? "TOP DONACIONES" : "TOP GIFTERS";
    list = st.top_gifters || [];
    unit = "c";
  } else if (m === "likes") {
    title = isEs ? "TOP LIKES" : "TOP LIKES";
    list = st.top_likes || [];
    unit = "❤";
  } else if (m === "watch_time") {
    title = isEs ? "TOP TIEMPO" : "TOP WATCH TIME";
    list = st.top_watch_time || [];
    unit = "m";
  }
  const rows = list.length
    ? list.slice(0, 3).map((u, i) => `<div style="display:flex;justify-content:space-between;gap:8px;font-weight:700"><span style="color:${i===0?accent:'#fff'}">#${i+1} ${esc(u.nickname)}</span><span style="opacity:0.85">${u.coins}${unit}</span></div>`).join("")
    : `<div style="opacity:0.6;font-size:0.85em">${isEs ? "Esperando actividad..." : "Waiting for activity..."}</div>`;
  el.innerHTML = `<div class="card-inner" style="justify-content:center;gap:4px">
    <div style="font-size:0.7em;font-weight:800;letter-spacing:0.06em;color:${accent}">${title}</div>
    ${rows}
  </div>`;
}

function renderExtras(cfg, data) {
  const host = document.getElementById("extra-widgets");
  if (!host) return;
  const eg = cfg.extra_goals || [];
  const et = cfg.extra_top_tiers || [];
  const aw = cfg.addon_widgets || [];
  const neededIds = [
    ...eg.map(g => `eg-${g.id}`),
    ...et.map(t => `et-${t.id}`),
    ...aw.map(a => `aw-${a.id}`)
  ];
  Array.from(host.children).forEach(ch => {
    if (!neededIds.includes(ch.id)) ch.remove();
  });
  eg.forEach(g => {
    let el = document.getElementById(`eg-${g.id}`);
    if (!el) { el = document.createElement("div"); el.id = `eg-${g.id}`; el.className = "widget"; host.appendChild(el); }
    const cur = resolveGoalCurrent(g.goal_type, g.current, data);
    renderGoalBox(el, g.box_style, g.goal_type, g.goal_label, cur, g.target, g.show_bar);
  });
  et.forEach(t => {
    let el = document.getElementById(`et-${t.id}`);
    if (!el) { el = document.createElement("div"); el.id = `et-${t.id}`; el.className = "widget"; host.appendChild(el); }
    renderTopTierBox(el, t.box_style, t.mode, data);
  });
  aw.forEach(a => {
    let el = document.getElementById(`aw-${a.id}`);
    if (!el) { el = document.createElement("div"); el.id = `aw-${a.id}`; el.className = "widget"; host.appendChild(el); }
    if (!applyBoxStyle(el, a.box_style, false)) return;
    const fn = window.TTLOverlayAddons && window.TTLOverlayAddons[a.widget_type];
    if (typeof fn === "function") fn(el, a, data);
    else el.innerHTML = `<div class="card-inner" style="justify-content:center;align-items:center"><span>${esc(a.name || a.widget_type)}</span></div>`;
  });
}

function renderNotify(el, box, alertsCfg, notif, masterVol) {
  if (!applyBoxStyle(el, box, false)) return;
  el.style.background = "transparent";
  el.style.border = "none";
  const stage = document.getElementById("alert-stage");
  if (!notif) {
    if (lastNotifId !== null) {
      lastNotifId = null;
      stage.innerHTML = "";
      stopAlertAudio();
    }
    return;
  }
  if (notif.id === lastNotifId) return;
  lastNotifId = notif.id;
  clearTimeout(exitTimer);
  clearTimeout(removeTimer);
  stopAlertAudio();

  const kindKey = notif.kind === "sub" ? "sub" : (notif.kind === "gift" ? "gift" : (notif.kind === "goal_reached" ? "goal_reached" : "follow"));
  const rule = (alertsCfg && alertsCfg[kindKey]) || {};
  if (rule.enabled === false) {
    stage.innerHTML = "";
    return;
  }

  const accent = rule.accent_color || box.accent_color || "#fe2c55";
  const rawMsg = rule.message || "{name}";
  let msgHtml = esc(rawMsg)
    .replace(/\{name\}/g, `<span style="color:${accent}">${esc(notif.name || notif.title || "")}</span>`)
    .replace(/\{gift\}/g, `<span style="color:${accent}">${esc(notif.gift || "")}</span>`)
    .replace(/\{count\}/g, `<span style="color:${accent}">${esc(notif.count ?? 1)}</span>`)
    .replace(/\{coins\}/g, `<span style="color:${accent}">${esc(notif.coins ?? 0)}</span>`);

  const layout = rule.layout || "row";
  const animSec = Math.max(0.1, Number(rule.anim_sec || 0.45));
  const durMs = Math.max(500, Number(rule.duration_sec || 3.5) * 1000);
  const enterKf = ANIM_MAP[rule.enter_anim] || "";
  const exitKf = ANIM_MAP[rule.exit_anim] || "";

  const imgHtml = rule.image_file
    ? `<img class="alert-img" src="/assets/${encodeURIComponent(rule.image_file)}" alt=""/>`
    : "";
  const shadow = rule.text_shadow !== false ? "text-shadow: 0 3px 12px rgba(0,0,0,0.9);" : "";
  const textStyle = `font-family:${rule.font_family || 'Impact'};color:${rule.font_color || '#ffffff'};font-size:${rule.font_size || 30}px;${shadow}`;

  const op = Math.max(0, Math.min(1, (box.bg_opacity ?? 88) / 100));
  const boxBg = box.has_bg ? `background:rgba(18,20,23,${op});` : "background:transparent;";
  const boxBrd = box.show_border ? `border:2px solid ${accent};` : "border:none;";
  const boxRad = `border-radius:${box.border_radius ?? 14}px;padding:14px 20px;`;
  const animStyle = enterKf ? `animation:${enterKf} ${animSec}s ease both;` : "";

  stage.innerHTML = `<div id="active-alert" class="alert-box layout-${esc(layout)}" style="${boxBg}${boxBrd}${boxRad}${animStyle}">
    ${imgHtml}
    <div class="alert-text" style="${textStyle}">${msgHtml}</div>
  </div>`;

  if (rule.sound_file) {
    try {
      const audio = document.getElementById("alert-audio");
      const v1 = Math.max(0, Math.min(1, Number(rule.volume ?? 60) / 100));
      const v2 = Math.max(0, Math.min(1, Number(masterVol ?? 100) / 100));
      audio.src = `/assets/${encodeURIComponent(rule.sound_file)}`;
      audio.volume = v1 * v2;
      audio.currentTime = 0;
      audio.play().catch(() => {});
      soundStopTimer = setTimeout(stopAlertAudio, durMs);
    } catch (_) {}
  }

  if (exitKf) {
    exitTimer = setTimeout(() => {
      const boxEl = document.getElementById("active-alert");
      if (boxEl) {
        boxEl.style.animation = `${exitKf} ${animSec}s ease both`;
      }
    }, durMs);
  }
  removeTimer = setTimeout(() => {
    const boxEl = document.getElementById("active-alert");
    if (boxEl) boxEl.remove();
  }, durMs + animSec * 1000);
}

const SCENE_PARAM = new URLSearchParams(location.search).get("scene");
const STATE_URL = SCENE_PARAM ? `/api/state?scene=${encodeURIComponent(SCENE_PARAM)}` : "/api/state";

async function tick() {
  try {
    const r = await fetch(STATE_URL, { cache: "no-store" });
    const d = await r.json();
    const cfg = d.overlay_canvas || {};
    renderMusic(document.getElementById("w-music"), cfg.music, d);
    renderGoal(document.getElementById("w-goal"), cfg.goal, d);
    renderTopTierBox(document.getElementById("w-latest"), cfg.latest_follower, null, d);
    renderExtras(cfg, d);
    renderNotify(document.getElementById("w-notify"), cfg.notify, cfg.alerts, d.active_notification, cfg.master_alert_volume);
  } catch (_) {}
}

tick();
setInterval(tick, 400);
</script>
<script src="/addons.js"></script>
</body></html>"###;
