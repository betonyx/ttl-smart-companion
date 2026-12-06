const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

let snap = null;
let queueMode = "actual"; // "actual" | "previous"
let inSettings = false;
let settingsTab = "general"; // "general" | "overlay"
let checkerMode = false;
let selectedId = null;
let selectedChatUser = null;
let checkedIds = new Set();
let selectedWidget = "music";
let selectedAlertKind = "follow";
let isDraggingCanvas = false;

const $ = (id) => document.getElementById(id);

const ICONS = {
  "arrow-left": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="m12 19l-7-7l7-7m7 7H5"/></svg>',
  "bell": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M10.268 21a2 2 0 0 0 3.464 0m-10.47-5.674A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326"/></svg>',
  "check-square": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><path fill="currentColor" d="M21 10.656V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h12.344"/><path fill="currentColor" d="m9 11l3 3L22 4"/></g></svg>',
  "check": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M20 6L9 17l-5-5"/></svg>',
  "eye-off": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><path fill="currentColor" d="M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575a1 1 0 0 1 0 .696a10.8 10.8 0 0 1-1.444 2.49m-6.41-.679a3 3 0 0 1-4.242-4.242"/><path fill="currentColor" d="M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151a1 1 0 0 1 0-.696a10.75 10.75 0 0 1 4.446-5.143M2 2l20 20"/></g></svg>',
  "eye": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><path fill="currentColor" d="M2.062 12.348a1 1 0 0 1 0-.696a10.75 10.75 0 0 1 19.876 0a1 1 0 0 1 0 .696a10.75 10.75 0 0 1-19.876 0"/><circle fill="currentColor" cx="12" cy="12" r="3"/></g></svg>',
  "grid": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><rect fill="currentColor" width="18" height="18" x="3" y="3" rx="2"/><path fill="currentColor" d="M3 9h18M3 15h18M9 3v18m6-18v18"/></g></svg>',
  "link": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="m11 6l1.5-1.5a5 5 0 0 1 8.415 3.51A5 5 0 0 1 19.5 11.5L18 13m-5 5l-1.5 1.5a5 5 0 0 1-8.415-3.51A5 5 0 0 1 4.5 12.5L6 11m3 4l6-6"/></svg>',
  "lock": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><rect fill="currentColor" width="18" height="11" x="3" y="11" rx="2" ry="2"/><path fill="currentColor" d="M7 11V7a5 5 0 0 1 10 0v4"/></g></svg>',
  "more-horizontal": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><circle fill="currentColor" cx="12" cy="12" r="1"/><circle fill="currentColor" cx="19" cy="12" r="1"/><circle fill="currentColor" cx="5" cy="12" r="1"/></g></svg>',
  "move-horizontal": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="m18 8l4 4l-4 4M2 12h20M6 8l-4 4l4 4"/></svg>',
  "move-vertical": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 2v20m-4-4l4 4l4-4M8 6l4-4l4 4"/></svg>',
  "pause": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><rect fill="currentColor" width="5" height="18" x="14" y="3" rx="1"/><rect fill="currentColor" width="5" height="18" x="5" y="3" rx="1"/></g></svg>',
  "play": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M5 5a2 2 0 0 1 3.008-1.728l11.997 6.998a2 2 0 0 1 .003 3.458l-12 7A2 2 0 0 1 5 19z"/></svg>',
  "plus": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M5 12h14m-7-7v14"/></svg>',
  "settings": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><path fill="currentColor" d="M9.671 4.136a2.34 2.34 0 0 1 4.659 0a2.34 2.34 0 0 0 3.319 1.915a2.34 2.34 0 0 1 2.33 4.033a2.34 2.34 0 0 0 0 3.831a2.34 2.34 0 0 1-2.33 4.033a2.34 2.34 0 0 0-3.319 1.915a2.34 2.34 0 0 1-4.659 0a2.34 2.34 0 0 0-3.32-1.915a2.34 2.34 0 0 1-2.33-4.033a2.34 2.34 0 0 0 0-3.831A2.34 2.34 0 0 1 6.35 6.051a2.34 2.34 0 0 0 3.319-1.915"/><circle fill="currentColor" cx="12" cy="12" r="3"/></g></svg>',
  "skip-forward": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M21 4v16M6.029 4.285A2 2 0 0 0 3 6v12a2 2 0 0 0 3.029 1.715l9.997-5.998a2 2 0 0 0 .003-3.432z"/></svg>',
  "smartphone": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><rect fill="currentColor" width="12" height="20" x="6" y="2" rx="2" ry="2"/><path fill="currentColor" d="M12 18h.01"/></g></svg>',
  "square": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><rect width="18" height="18" x="3" y="3" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" rx="2"/></svg>',
  "trash-2": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M10 11v6m4-6v6m5-11v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6M3 6h18M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/></svg>',
  "unlock": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2"><rect fill="currentColor" width="18" height="11" x="3" y="11" rx="2" ry="2"/><path fill="currentColor" d="M7 11V7a5 5 0 0 1 9.9-1"/></g></svg>',
  "x": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M18 6L6 18M6 6l12 12"/></svg>',
};

function setIcon(el, name) {
  if (!el) return;
  el.setAttribute("data-icon", name);
  el.innerHTML = ICONS[name] || "";
}

function hydrateIcons() {
  document.querySelectorAll("[data-icon]").forEach((el) => {
    const k = el.getAttribute("data-icon");
    if (ICONS[k]) el.innerHTML = ICONS[k];
  });
}
hydrateIcons();

const I18N = {
  en: {
    now_playing: "Now Playing",
    actual_queue: "Actual queue",
    previous: "Previous",
    add_song_btn: "+ Add Song",
    your_song: "Your Song",
    add: "Add",
    clear: "Clear",
    ban: "Ban",
    skip: "Skip",
    pause_btn: "Pause",
    play_btn: "Play",
    next_btn: "Next",
    comments: "Comments",
    skip_voice: "Skip Voice",
    test: "Test",
    mute_user: "Mute User",
    settings_btn: "Settings",
    back: "Back",
    alert_vol: "Alert Vol",
    general: "General",
    overlay: "Overlay",
    language: "Language",
    save_cfg: "Save",
    saved_cfg: "Saved!",
    load_cfg: "Load",
    save_as_cfg: "Save As",
    tts_and_music: "TTS & Music",
    songs_settings: "Songs Settings",
    addons_section: "Addons & Themes",
    load_addon: "+ Load Addon",
    addons_hint: "Addons can register extra Settings tabs, Overlay widgets, themes, and languages.",
    overlay_lbl: "OVERLAY:",
    panels: "PANELS",
    goal_type: "Type",
    gt_followers: "Followers",
    gt_coins: "Coins / Gifts",
    gt_likes: "Likes",
    gt_manual: "Manual",
    top_tier_mode: "Mode",
    tt_overall: "Top 3 Stream (Overall)",
    tt_gifts: "Top Gifters",
    tt_likes: "Top Likes",
    tt_watch: "Top Watch Time",
    tt_latest: "Latest Follower",
    w_latest_follower: "Top Tier",
    prevent_dup: "No Duplicates",
    prevent_stream_rep: "No Stream Repeats",
    show_also_requested: "Show Also Requested",
    also_requested_by: "Also requested by",
    and_more: "more",
    already_played_tag: "Already played",
    connections: "Connections",
    sp_client_id: "Spotify Client ID",
    sp_client_secret: "Spotify Client Secret",
    tt_username: "TikTok Username",
    tt_session: "Session ID (Optional)",
    save_authorize: "Save & Authorize Spotify",
    commands: "Commands & Rules",
    tts_cmd: "Request Commands",
    gifts_only: "Gifts Only",
    block_explicit: "Block Explicit",
    max_songs: "Max Songs/User",
    max_secs: "Max Secs",
    read_tts: "TTS (Voice)",
    enable_tts: "Enable TTS",
    ignore_cmds: "Ignore !cmds",
    require_cmd: "Require !tts",
    read_names: "Read Names",
    strip_emojis: "Strip Emojis",
    read_gifts: "Read Gifts",
    speed: "Speed",
    max_user: "Max/User(s)",
    streak_s: "Streak(s)",
    max_chars: "Max Chars",
    gift_tpl: "Gift Template",
    blocked_words: "Blocked Words",
    rules_banned: "Banned Songs & Muted Users",
    banned_songs: "Banned Songs",
    muted_users: "Muted Users",
    system_log: "System Log",
    rename: "Rename",
    duplicate: "Duplicate",
    delete: "Delete",
    save_preset: "Save Preset",
    load_preset: "Load Preset",
    rulers: "Rulers",
    tiktok_safe: "TikTok Safe",
    copy_scene_url: "Copy Scene URL",
    copied: "Copied!",
    layers: "Widgets",
    style: "Style",
    background: "Background",
    opacity: "Opacity %",
    radius: "Radius",
    font: "Font",
    size: "Size",
    border: "Border",
    goal_label: "Label",
    show_bar: "Show Bar",
    current: "Current",
    target: "Target",
    song_anim: "Song Anim",
    alertbox_events: "AlertBox Events",
    follow: "Follow",
    sub: "Sub",
    gift: "Gift",
    goal: "Goal",
    enabled: "Enabled",
    pick_img: "Pick GIF/Image",
    pick_audio: "Pick Audio",
    layout: "Layout",
    alert_msg: "Message",
    duration_s: "Duration(s)",
    anim_s: "Anim(s)",
    text_color: "Text Color",
    accent: "Accent",
    text_shadow: "Shadow",
    enter: "Enter",
    exit: "Exit",
    align_and_test: "Align & Test",
    align: "Align",
    left: "Left",
    center: "Center",
    right: "Right",
    center_h: "Center H",
    center_v: "Center V",
    test_follow: "Test Follow",
    test_sub: "Test Sub",
    test_gift: "Test Gift",
    test_goal: "Test Goal",
    w_music: "Music Queue",
    w_notify: "AlertBox",
    w_goal: "Follower Goal",
    w_latest_follower: "Latest Follower",
    start_live: "START LIVE",
    connecting: "CONNECTING...",
    on_live: "ON LIVE",
    tts_on: "TTS : ON",
    tts_off: "TTS : OFF",
    coins: "Coins",
    viewers: "Viewers",
    followers: "Followers",
    likes: "Likes",
    empty_queue: "Queue is empty — waiting for !sr requests",
    empty_chat: "Waiting for live comments, follows & gifts...",
    no_banned: "No banned songs",
    no_muted: "No muted users",
    unban: "Unban",
    unmute: "Unmute",
  },
  "es-MX": {
    now_playing: "Reproduciendo",
    actual_queue: "Cola actual",
    previous: "Anteriores",
    add_song_btn: "+ Agregar rola",
    your_song: "Tu rola",
    add: "Agregar",
    clear: "Limpiar",
    ban: "Banear",
    skip: "Saltar",
    pause_btn: "Pausar",
    play_btn: "Reanudar",
    next_btn: "Siguiente",
    comments: "Comentarios",
    skip_voice: "Saltar voz",
    test: "Probar",
    mute_user: "Silenciar",
    settings_btn: "Opciones",
    back: "Volver",
    alert_vol: "Vol. Alertas",
    general: "General",
    overlay: "Overlay",
    language: "Idioma",
    save_cfg: "Guardar",
    saved_cfg: "¡Guardado!",
    load_cfg: "Cargar",
    save_as_cfg: "Guardar como",
    tts_and_music: "TTS y Música",
    songs_settings: "Ajustes de Música",
    addons_section: "Addons y Temas",
    load_addon: "+ Cargar Addon",
    addons_hint: "Los addons pueden agregar pestañas, widgets de Overlay, temas e idiomas.",
    overlay_lbl: "OVERLAY:",
    panels: "PANELES",
    goal_type: "Tipo",
    gt_followers: "Seguidores",
    gt_coins: "Monedas / Regalos",
    gt_likes: "Likes",
    gt_manual: "Manual",
    top_tier_mode: "Modo",
    tt_overall: "Top 3 Directo (General)",
    tt_gifts: "Top Donaciones",
    tt_likes: "Top Likes",
    tt_watch: "Top Tiempo en pantalla",
    tt_latest: "Último Seguidor",
    w_latest_follower: "Top Tier",
    prevent_dup: "Sin duplicadas",
    prevent_stream_rep: "No repetir en directo",
    show_also_requested: "Mostrar quién más la pidió",
    also_requested_by: "También pedida por",
    and_more: "más",
    already_played_tag: "Ya sonó",
    connections: "Conexiones",
    sp_client_id: "Spotify Client ID",
    sp_client_secret: "Spotify Client Secret",
    tt_username: "Usuario de TikTok",
    tt_session: "Session ID (Opcional)",
    save_authorize: "Guardar y autorizar Spotify",
    commands: "Comandos y reglas",
    tts_cmd: "Comandos de pedido",
    gifts_only: "Solo regalos",
    block_explicit: "Bloquear explícitas",
    max_songs: "Máx. rolas/usuario",
    max_secs: "Máx. segs",
    read_tts: "TTS (Voz)",
    enable_tts: "Activar TTS",
    ignore_cmds: "Ignorar !cmds",
    require_cmd: "Requerir !tts",
    read_names: "Leer nombres",
    strip_emojis: "Quitar emojis",
    read_gifts: "Leer regalos",
    speed: "Velocidad",
    max_user: "Máx./usuario(s)",
    streak_s: "Racha(s)",
    max_chars: "Máx. caracteres",
    gift_tpl: "Plantilla regalo",
    blocked_words: "Palabras bloqueadas",
    rules_banned: "Rolas baneadas y silenciados",
    banned_songs: "Rolas baneadas",
    muted_users: "Usuarios silenciados",
    system_log: "Registro del sistema",
    rename: "Renombrar",
    duplicate: "Duplicar",
    delete: "Eliminar",
    save_preset: "Guardar Preset",
    load_preset: "Cargar Preset",
    rulers: "Reglas",
    tiktok_safe: "Zona TikTok",
    copy_scene_url: "Copiar URL escena",
    copied: "¡Copiado!",
    layers: "Widgets",
    style: "Estilo",
    background: "Fondo",
    opacity: "Opacidad %",
    radius: "Radio",
    font: "Fuente",
    size: "Tamaño",
    border: "Borde",
    goal_label: "Etiqueta",
    show_bar: "Mostrar barra",
    current: "Actual",
    target: "Meta",
    song_anim: "Anim. rola",
    alertbox_events: "Eventos de AlertBox",
    follow: "Seguidor",
    sub: "Suscriptor",
    gift: "Regalo",
    goal: "Meta",
    enabled: "Activado",
    pick_img: "Elegir GIF/Imagen",
    pick_audio: "Elegir audio",
    layout: "Diseño",
    alert_msg: "Mensaje",
    duration_s: "Duración(s)",
    anim_s: "Anim.(s)",
    text_color: "Color texto",
    accent: "Acento",
    text_shadow: "Sombra",
    enter: "Entrada",
    exit: "Salida",
    align_and_test: "Alinear y probar",
    align: "Alinear",
    left: "Izquierda",
    center: "Centro",
    right: "Derecha",
    center_h: "Centrar H",
    center_v: "Centrar V",
    test_follow: "Probar Seguidor",
    test_sub: "Probar Sub",
    test_gift: "Probar Regalo",
    test_goal: "Probar Meta",
    w_music: "Cola de Música",
    w_notify: "Alertas",
    w_goal: "Meta de Seguidores",
    w_latest_follower: "Último Seguidor",
    start_live: "INICIAR LIVE",
    connecting: "CONECTANDO...",
    on_live: "EN VIVO",
    tts_on: "TTS : ON",
    tts_off: "TTS : OFF",
    coins: "Monedas",
    viewers: "Espectadores",
    followers: "Seguidores",
    likes: "Me gusta",
    empty_queue: "Cola vacía — esperando pedidos !sr",
    empty_chat: "Esperando comentarios, seguidores y regalos...",
    no_banned: "Sin rolas baneadas",
    no_muted: "Sin usuarios silenciados",
    unban: "Desbanear",
    unmute: "Desilenciar",
  },
};

function currentLang() {
  return (snap && snap.config && snap.config.language) || ($("cfg-lang") && $("cfg-lang").value) || "en";
}

function t(key) {
  const lang = currentLang();
  return (I18N[lang] && I18N[lang][key]) || I18N.en[key] || key;
}

function applyI18n(lang) {
  const dict = I18N[lang] || I18N.en;
  document.querySelectorAll("[data-i18n]").forEach((el) => {
    const k = el.getAttribute("data-i18n");
    if (dict[k]) el.textContent = dict[k];
  });
  const stBtn = $("btn-settings");
  if (stBtn) {
    const ico = stBtn.querySelector(".ico");
    const lbl = stBtn.querySelector("[data-i18n]");
    if (ico) setIcon(ico, inSettings ? "arrow-left" : "settings");
    if (lbl) lbl.textContent = inSettings ? t("back") : t("settings_btn");
  }
}

function esc(str) {
  return String(str || "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

function render() {
  if (!snap) return;

  // Footer status
  const stTik = $("status-tiktok");
  if (snap.tiktok_connected) {
    stTik.textContent = "TIKTOK : ONLINE";
    stTik.className = "dock-status st-ttl";
  } else if (snap.tiktok_running) {
    stTik.textContent = "TIKTOK : RECONNECTING";
    stTik.className = "dock-status st-yellow";
  } else {
    stTik.textContent = "TIKTOK : OFFLINE";
    stTik.className = "dock-status";
  }

  const stSp = $("status-spotify");
  if (snap.playback || snap.spotify_authenticated) {
    stSp.textContent = "SPOTIFY : ONLINE";
    stSp.className = "dock-status st-green";
  } else {
    stSp.textContent = "SPOTIFY : OFFLINE";
    stSp.className = "dock-status";
  }

  // Live pill
  const liveBtn = $("btn-live");
  if (snap.tiktok_connected) {
    liveBtn.textContent = t("on_live");
    liveBtn.className = "live-pill on";
  } else if (snap.tiktok_running) {
    liveBtn.textContent = t("connecting");
    liveBtn.className = "live-pill connecting";
  } else {
    liveBtn.textContent = t("start_live");
    liveBtn.className = "live-pill";
  }

  // TTS bar state
  const ttsBtn = $("btn-tts-toggle");
  if (snap.config.tts.enabled) {
    ttsBtn.textContent = t("tts_on");
    ttsBtn.className = "pill-btn active-ttl";
  } else {
    ttsBtn.textContent = t("tts_off");
    ttsBtn.className = "pill-btn";
  }

  applyI18n(currentLang());

  const ppBtn = $("btn-play-pause");
  if (ppBtn) {
    const playing = !!(snap.playback && snap.playback.is_playing);
    setIcon(ppBtn.querySelector(".ico"), playing ? "pause" : "play");
    const lbl = ppBtn.querySelector("[data-i18n]");
    if (lbl) lbl.textContent = playing ? t("pause_btn") : t("play_btn");
  }

  // Master Notification Volume in bottom dock
  const mv = snap.config.overlay_canvas ? (snap.config.overlay_canvas.master_alert_volume ?? 100) : 100;
  if (document.activeElement !== $("dock-notif-vol")) {
    $("dock-notif-vol").value = mv;
    $("dock-notif-val").textContent = `${mv}%`;
  }

  renderQueuePane();
  renderCommentsPane();
  renderSettingsLists();
  if (inSettings && settingsTab === "overlay" && !isDraggingCanvas) {
    renderOverlayEditor();
  }
}

function renderQueuePane() {
  const box = $("queue-list");
  box.innerHTML = "";

  if (queueMode === "actual") {
    const playing = snap.queue.find((q) => q.status === "Playing");
    const waiting = snap.queue.filter((q) => q.id !== (playing && playing.id));

    if (!playing && (!snap.playback || !snap.playback.track_name || snap.playback.track_name === "Nothing playing") && waiting.length === 0) {
      box.innerHTML = `<div class="empty-msg">${esc(t("empty_queue"))}</div>`;
      return;
    }

    if (playing) {
      box.appendChild(makeSongCard(playing, `● #${playing.turn}`, "playing", true));
    } else if (snap.playback && snap.playback.track_name && snap.playback.track_name !== "Nothing playing") {
      box.appendChild(
        makeSongCard(
          {
            id: "__live__",
            title: snap.playback.track_name,
            artist: snap.playback.artists,
            requester_name: (snap.playback.device || "SPOTIFY").toUpperCase(),
            explicit: snap.playback.explicit,
          },
          "●",
          "playing",
          false
        )
      );
    }

    waiting.forEach((item, idx) => {
      const cls = idx === 0 ? "next" : "waiting";
      const prefix = idx === 0 ? `▲ #${item.turn}` : `#${item.turn}`;
      box.appendChild(makeSongCard(item, prefix, cls, true));
    });
  } else {
    if (!snap.history.length) {
      box.innerHTML = `<div class="empty-msg">No previous songs yet</div>`;
      return;
    }
    snap.history.forEach((item) => {
      const st = (item.status || "Played").toLowerCase();
      box.appendChild(makeSongCard(item, `#${item.turn}`, st, true));
    });
  }
}

function renderCommentsPane() {
  const box = $("comments-list");
  box.innerHTML = "";
  $("btn-mute-chat").classList.toggle("hidden", !selectedChatUser);

  const perf = document.createElement("div");
  perf.className = "perf-card";
  const s = snap.stats;
  const topHtml = (s.top_gifters || []).length
    ? s.top_gifters.map((g, i) => `<span>${i + 1}. ${esc(g.nickname)} (${g.coins}c)</span>`).join("")
    : `<span style="color:var(--dim)">No gifts yet this stream</span>`;
  perf.innerHTML = `
    <div class="perf-metrics">
      <div><div class="metric-val" style="color:var(--yellow)">${s.total_coins}</div><div class="metric-lbl">${esc(t("coins"))}</div></div>
      <div><div class="metric-val">${s.viewers}</div><div class="metric-lbl">${esc(t("viewers"))}</div></div>
      <div><div class="metric-val" style="color:var(--green)">${s.new_followers}</div><div class="metric-lbl">${esc(t("followers"))}</div></div>
      <div><div class="metric-val" style="color:var(--ttl)">${s.likes}</div><div class="metric-lbl">${esc(t("likes"))}</div></div>
    </div>
    <div class="top-gifters">${topHtml}</div>
  `;
  box.appendChild(perf);

  (s.pinned_gifts || []).forEach((g) => {
    const b = document.createElement("div");
    b.className = "gift-banner";
    b.textContent = `${g.nickname} sent ${g.gift} x${g.count}`;
    box.appendChild(b);
  });

  if (!snap.chat_feed.length) {
    const empty = document.createElement("div");
    empty.className = "empty-msg";
    empty.textContent = t("empty_chat");
    box.appendChild(empty);
    return;
  }

  [...snap.chat_feed].reverse().forEach((c) => {
    const row = document.createElement("div");
    const isSel = selectedChatUser && selectedChatUser.msgId === c.id;
    row.className = `chat-row ${c.kind} ${isSel ? "selected" : ""}`;
    row.innerHTML = `<span class="chat-time">${esc(c.time)}</span><span class="chat-nick">@${esc(c.nickname)}</span><span>${esc(c.text)}</span>`;
    row.onclick = () => {
      if (selectedChatUser && selectedChatUser.msgId === c.id) {
        selectedChatUser = null;
      } else {
        selectedChatUser = { msgId: c.id, user_id: c.user_id, nickname: c.nickname };
      }
      renderCommentsPane();
    };
    box.appendChild(row);
  });
}

function makeSongCard(item, prefix, cls, selectable) {
  const el = document.createElement("div");
  const isSel = selectable && (checkerMode ? checkedIds.has(item.id) : selectedId === item.id);
  el.className = `song-card ${cls} ${isSel ? "selected" : ""}`;

  const leftText = selectable && checkerMode ? (checkedIds.has(item.id) ? "☑" : "☐") : prefix;
  const req = item.requester_name === "THIS COMPUTER" || item.requester_name.startsWith("@") ? item.requester_name : `@${item.requester_name}`;

  const alsoList = item.also_requested_by || [];
  let alsoHtml = "";
  if (alsoList.length) {
    const top = alsoList.slice(0, 3).map((u) => `@${esc(u)}`).join(", ");
    const extra = alsoList.length > 3
      ? ` ${currentLang().startsWith("es") ? "y" : "and"} ${alsoList.length - 3} ${esc(t("and_more"))}`
      : "";
    alsoHtml = `<div class="song-sub" style="color:var(--text-muted);margin-top:2px">${esc(t("also_requested_by"))} ${top}${extra}</div>`;
  }
  const playedTag = item.already_played_in_stream
    ? `<span style="color:var(--yellow);font-size:10px;font-weight:700;margin-left:6px">[${esc(t("already_played_tag"))}]</span>`
    : "";

  el.innerHTML = `
    <div class="turn-badge">${esc(leftText)}</div>
    <div class="song-meta">
      <div class="song-title">${esc(item.title)}${playedTag}</div>
      <div class="song-sub">
        <span>${esc(item.artist)}</span>
        <span>${esc(req)}</span>
      </div>
      ${alsoHtml}
    </div>
    ${item.explicit ? `<div class="e-badge"><span>E</span></div>` : ""}
  `;

  if (selectable) {
    el.onclick = () => {
      if (checkerMode) {
        if (checkedIds.has(item.id)) checkedIds.delete(item.id);
        else checkedIds.add(item.id);
      } else {
        selectedId = selectedId === item.id ? null : item.id;
      }
      renderQueuePane();
    };
  }
  return el;
}

function renderSettingsLists() {
  const bl = $("banned-list");
  bl.innerHTML = snap.banned_songs.length
    ? snap.banned_songs
        .map(
          (b) => `<div class="row-inline" style="font-size:11px"><span>${esc(b.title)} - ${esc(b.artist)}</span><button class="pill-btn" onclick="unban('${esc(b.uri)}')">${esc(t("unban"))}</button></div>`
        )
        .join("")
    : `<span style="font-size:11px;color:var(--dim)">${esc(t("no_banned"))}</span>`;

  const ml = $("muted-list");
  ml.innerHTML = snap.muted_users.length
    ? snap.muted_users
        .map(
          (u) => `<div class="row-inline" style="font-size:11px"><span>@${esc(u.nickname)}</span><button class="pill-btn" onclick="unmute('${esc(u.user_id)}')">${esc(t("unmute"))}</button></div>`
        )
        .join("")
    : `<span style="font-size:11px;color:var(--dim)">${esc(t("no_muted"))}</span>`;

  $("sys-log").textContent = (snap.logs || []).slice(-35).join("\n");
}

function populateInputs() {
  if (!snap) return;
  const c = snap.config;
  $("cfg-preset-name").value = c.preset_name || "Default";
  $("cfg-theme-mod").value = (c.theme_overrides && c.theme_overrides.theme) || "obs";
  applyThemeMod($("cfg-theme-mod").value);
  $("cfg-lang").value = c.language || "en";
  $("cfg-sp-id").value = c.spotify.client_id || "";
  $("cfg-sp-secret").value = c.spotify.client_secret || "";
  $("cfg-tt-user").value = c.tiktok.username || "";
  $("cfg-tt-sid").value = c.tiktok.session_id || "";
  $("cfg-cmd").value = c.tiktok.command_prefix || "!sr, !rola, !song";
  $("cfg-donor-only").checked = !!c.rules.donor_only;
  $("cfg-explicit").checked = !!c.rules.filter_explicit;
  $("cfg-prevent-dup").checked = c.rules.prevent_duplicates !== false;
  $("cfg-prevent-stream-rep").checked = c.rules.prevent_stream_repeats !== false;
  $("cfg-max-songs").value = c.rules.max_songs_per_user;
  $("cfg-max-dur").value = c.rules.max_duration_seconds;

  $("cfg-tts-en").checked = !!c.tts.enabled;
  $("cfg-tts-ign").checked = !!c.tts.ignore_commands;
  $("cfg-tts-req").checked = !!c.tts.require_command;
  $("cfg-tts-names").checked = !!c.tts.read_username;
  $("cfg-tts-strip").checked = !!c.tts.strip_emojis_urls;
  $("cfg-tts-gifts").checked = !!c.tts.read_gifts;
  $("cfg-tts-rate").value = c.tts.rate;
  $("cfg-tts-vol").value = c.tts.volume;
  $("cfg-tts-cd").value = c.tts.cooldown_seconds;
  $("cfg-tts-cmd").value = c.tts.tts_command || "!tts";
  $("cfg-tts-gtpl").value = c.tts.gift_template || "Gracias {user} por {count} {gift}";
  $("cfg-tts-gdelay").value = c.tts.gift_streak_delay ?? 2.5;
  $("cfg-tts-chars").value = c.tts.max_chars;
  $("cfg-tts-bw").value = snap.banned_words_text || "";

  $("cfg-goal-label").value = c.goal.goal_label || "FOLLOWER GOAL";
  $("cfg-goal-bar").checked = c.goal.goal_show_bar !== false;
  $("cfg-goal-curr").value = c.goal.current_followers;
  $("cfg-goal-target").value = c.goal.follower_goal;
  applyI18n(c.language || "en");
}

async function saveAllConfig() {
  if (!snap) return;
  const c = structuredClone(snap.config);
  c.preset_name = ($("cfg-preset-name") && $("cfg-preset-name").value.trim()) || "Default";
  c.theme_overrides = c.theme_overrides || {};
  c.theme_overrides.theme = ($("cfg-theme-mod") && $("cfg-theme-mod").value) || "obs";
  c.language = $("cfg-lang").value || "en";
  c.spotify.client_id = $("cfg-sp-id").value.trim();
  c.spotify.client_secret = $("cfg-sp-secret").value.trim();
  c.tiktok.username = $("cfg-tt-user").value.trim();
  c.tiktok.session_id = $("cfg-tt-sid").value.trim();
  c.tiktok.command_prefix = $("cfg-cmd").value.trim();
  c.rules.donor_only = $("cfg-donor-only").checked;
  c.rules.filter_explicit = $("cfg-explicit").checked;
  c.rules.prevent_duplicates = $("cfg-prevent-dup").checked;
  c.rules.prevent_stream_repeats = $("cfg-prevent-stream-rep").checked;
  c.rules.max_songs_per_user = parseInt($("cfg-max-songs").value || "2", 10);
  c.rules.max_duration_seconds = parseInt($("cfg-max-dur").value || "270", 10);

  c.tts.enabled = $("cfg-tts-en").checked;
  c.tts.ignore_commands = $("cfg-tts-ign").checked;
  c.tts.require_command = $("cfg-tts-req").checked;
  c.tts.read_username = $("cfg-tts-names").checked;
  c.tts.strip_emojis_urls = $("cfg-tts-strip").checked;
  c.tts.read_gifts = $("cfg-tts-gifts").checked;
  c.tts.rate = parseFloat($("cfg-tts-rate").value || "1.0");
  c.tts.volume = parseInt($("cfg-tts-vol").value || "90", 10);
  c.tts.cooldown_seconds = parseInt($("cfg-tts-cd").value || "6", 10);
  c.tts.tts_command = $("cfg-tts-cmd").value.trim() || "!tts";
  c.tts.gift_template = $("cfg-tts-gtpl").value;
  c.tts.gift_streak_delay = parseFloat($("cfg-tts-gdelay").value || "2.5");
  c.tts.max_chars = parseInt($("cfg-tts-chars").value || "120", 10);

  c.goal.goal_type = ($("cfg-goal-type") && $("cfg-goal-type").value) || "followers";
  c.goal.goal_label = $("cfg-goal-label").value || "FOLLOWER GOAL";
  c.goal.goal_show_bar = $("cfg-goal-bar").checked;
  c.goal.current_followers = parseInt($("cfg-goal-curr").value || "0", 10);
  c.goal.follower_goal = parseInt($("cfg-goal-target").value || "100", 10);

  await invoke("save_config", { config: c, bannedWordsText: $("cfg-tts-bw").value });
}

window.unban = (uri) => invoke("unban_song", { uri });
window.unmute = (userId) => invoke("unmute_tts_user", { userId });
window.sim = (kind) => invoke("simulate_event", { kind });

// Queue Mode Dropdown
$("queue-mode-sel").onchange = () => {
  queueMode = $("queue-mode-sel").value;
  selectedId = null;
  checkedIds.clear();
  renderQueuePane();
};

// Settings 3-Tab + Addon-Tab Navigation
function switchSettingsTab(tab) {
  settingsTab = tab;
  document.querySelectorAll(".s-tab").forEach((b) => {
    b.classList.toggle("active", b.dataset.stab === tab);
  });
  $("stab-general").classList.toggle("hidden", tab !== "general");
  $("stab-tts-music").classList.toggle("hidden", tab !== "tts-music");
  $("stab-overlay").classList.toggle("hidden", tab !== "overlay");
  const isAddon = tab.startsWith("addon:");
  $("stab-addon-host").classList.toggle("hidden", !isAddon);
  if (isAddon) {
    const def = ADDON_TABS.find((x) => `addon:${x.id}` === tab);
    if (def && typeof def.render === "function") {
      $("stab-addon-host").innerHTML = "";
      def.render($("stab-addon-host"), snap);
    }
  }
  if (tab === "overlay") renderOverlayEditor();
}

function wireSettingsTabClicks() {
  document.querySelectorAll(".s-tab").forEach((btn) => {
    btn.onclick = () => switchSettingsTab(btn.dataset.stab);
  });
}
wireSettingsTabClicks();

// Toggle Main <-> Settings from Bottom Dock
$("btn-settings").onclick = async () => {
  if (!inSettings) {
    populateInputs();
    inSettings = true;
    $("main-view").classList.add("hidden");
    $("settings-view").classList.remove("hidden");
    $("btn-settings").classList.add("active-ttl");
    applyI18n(currentLang());
    if (settingsTab === "overlay") renderOverlayEditor();
  } else {
    await saveAllConfig();
    inSettings = false;
    $("settings-view").classList.add("hidden");
    $("main-view").classList.remove("hidden");
    $("btn-settings").classList.remove("active-ttl");
    applyI18n(currentLang());
  }
};

// Dock Notification Volume
$("dock-notif-vol").oninput = () => {
  $("dock-notif-val").textContent = `${$("dock-notif-vol").value}%`;
};
$("dock-notif-vol").onchange = async () => {
  if (!snap) return;
  snap.config.overlay_canvas.master_alert_volume = parseInt($("dock-notif-vol").value || "100", 10);
  await saveOverlayCanvas();
};

$("btn-toggle-add").onclick = () => {
  $("add-bar").classList.toggle("hidden");
  if (!$("add-bar").classList.contains("hidden")) $("input-your-song").focus();
};

const submitHostSong = async () => {
  const q = $("input-your-song").value.trim();
  if (!q) return;
  $("input-your-song").value = "";
  await invoke("add_manual_song", { query: q }).catch((e) => alert(e));
};
$("btn-add-song").onclick = submitHostSong;
$("input-your-song").onkeydown = (e) => { if (e.key === "Enter") submitHostSong(); };

$("btn-checker").onclick = () => {
  checkerMode = !checkerMode;
  checkedIds.clear();
  setIcon($("btn-checker").querySelector(".ico"), checkerMode ? "check-square" : "square");
  $("btn-checker").classList.toggle("active", checkerMode);
  renderQueuePane();
};

$("btn-play-pause").onclick = () => invoke("toggle_playback").catch((e) => alert(e));
$("btn-next-song").onclick = () => invoke("next_track").catch((e) => alert(e));

$("btn-skip").onclick = async () => {
  if (queueMode !== "actual") return;
  const ids = checkerMode ? [...checkedIds] : selectedId ? [selectedId] : [];
  if (!ids.length) return;
  selectedId = null; checkedIds.clear();
  await invoke("skip_songs", { ids });
};

$("btn-ban").onclick = async () => {
  const ids = checkerMode ? [...checkedIds] : selectedId ? [selectedId] : [];
  if (!ids.length) return;
  const source = queueMode === "actual" ? "active" : "history";
  selectedId = null; checkedIds.clear();
  await invoke("ban_songs", { ids, source });
};

$("btn-clear").onclick = async () => {
  if (queueMode === "actual") await invoke("clear_queue");
  else await invoke("clear_history");
};

$("btn-mute-chat").onclick = async () => {
  if (!selectedChatUser) return;
  await invoke("mute_tts_user", { userId: selectedChatUser.user_id, nickname: selectedChatUser.nickname });
  selectedChatUser = null;
  renderCommentsPane();
};

$("btn-live").onclick = async () => {
  if (snap && snap.tiktok_running) await invoke("stop_tiktok");
  else await invoke("start_tiktok").catch((e) => alert(e));
};

$("btn-tts-toggle").onclick = () => invoke("toggle_tts");
$("btn-tts-skip").onclick = () => invoke("skip_tts");
$("btn-tts-test").onclick = () => invoke("test_tts");

$("btn-sp-auth").onclick = async () => {
  await saveAllConfig();
  await invoke("start_spotify_auth").catch((e) => alert(e));
};

document.querySelectorAll("#stab-general input, #stab-tts-music input").forEach((el) => {
  if (el.type === "file") return;
  el.addEventListener("change", saveAllConfig);
});
$("cfg-lang").addEventListener("change", async () => {
  applyI18n($("cfg-lang").value);
  await saveAllConfig();
});
$("cfg-theme-mod").addEventListener("change", async () => {
  applyThemeMod($("cfg-theme-mod").value);
  await saveAllConfig();
});

function buildCurrentConfigPayload() {
  const c = structuredClone(snap.config);
  c.preset_name = ($("cfg-preset-name") && $("cfg-preset-name").value.trim()) || "Default";
  c.theme_overrides = c.theme_overrides || {};
  c.theme_overrides.theme = ($("cfg-theme-mod") && $("cfg-theme-mod").value) || "obs";
  c.language = $("cfg-lang").value || "en";
  c.spotify.client_id = $("cfg-sp-id").value.trim();
  c.spotify.client_secret = $("cfg-sp-secret").value.trim();
  c.tiktok.username = $("cfg-tt-user").value.trim();
  c.tiktok.session_id = $("cfg-tt-sid").value.trim();
  c.tiktok.command_prefix = $("cfg-cmd").value.trim();
  c.rules.donor_only = $("cfg-donor-only").checked;
  c.rules.filter_explicit = $("cfg-explicit").checked;
  c.rules.prevent_duplicates = $("cfg-prevent-dup").checked;
  c.rules.prevent_stream_repeats = $("cfg-prevent-stream-rep").checked;
  c.rules.max_songs_per_user = parseInt($("cfg-max-songs").value || "2", 10);
  c.rules.max_duration_seconds = parseInt($("cfg-max-dur").value || "270", 10);

  c.tts.enabled = $("cfg-tts-en").checked;
  c.tts.ignore_commands = $("cfg-tts-ign").checked;
  c.tts.require_command = $("cfg-tts-req").checked;
  c.tts.read_username = $("cfg-tts-names").checked;
  c.tts.strip_emojis_urls = $("cfg-tts-strip").checked;
  c.tts.read_gifts = $("cfg-tts-gifts").checked;
  c.tts.rate = parseFloat($("cfg-tts-rate").value || "1.0");
  c.tts.volume = parseInt($("cfg-tts-vol").value || "90", 10);
  c.tts.cooldown_seconds = parseInt($("cfg-tts-cd").value || "6", 10);
  c.tts.tts_command = $("cfg-tts-cmd").value.trim() || "!tts";
  c.tts.gift_template = $("cfg-tts-gtpl").value;
  c.tts.gift_streak_delay = parseFloat($("cfg-tts-gdelay").value || "2.5");
  c.tts.max_chars = parseInt($("cfg-tts-chars").value || "120", 10);

  c.goal.goal_type = ($("cfg-goal-type") && $("cfg-goal-type").value) || "followers";
  c.goal.goal_label = $("cfg-goal-label").value || "FOLLOWER GOAL";
  c.goal.goal_show_bar = $("cfg-goal-bar").checked;
  c.goal.current_followers = parseInt($("cfg-goal-curr").value || "0", 10);
  c.goal.follower_goal = parseInt($("cfg-goal-target").value || "100", 10);
  return c;
}

$("btn-save-cfg").onclick = async () => {
  if (!snap) return;
  const c = buildCurrentConfigPayload();
  const savedName = await invoke("save_preset", { name: c.preset_name, config: c });
  await invoke("save_config", { config: c, bannedWordsText: $("cfg-tts-bw").value });
  $("cfg-preset-name").value = savedName;
  $("btn-save-cfg").textContent = t("saved_cfg");
  setTimeout(() => { $("btn-save-cfg").textContent = t("save_cfg"); }, 1200);
};

$("btn-export-cfg").onclick = async () => {
  if (!snap) return;
  const cur = ($("cfg-preset-name") && $("cfg-preset-name").value.trim()) || "Default";
  const newName = prompt("Save preset as:", cur);
  if (!newName || !newName.trim()) return;
  const c = buildCurrentConfigPayload();
  const savedName = await invoke("save_preset", { name: newName.trim(), config: c });
  $("cfg-preset-name").value = savedName;
  snap = await invoke("get_snapshot");
  populateInputs();
  $("btn-save-cfg").textContent = t("saved_cfg");
  setTimeout(() => { $("btn-save-cfg").textContent = t("save_cfg"); }, 1200);
};

$("btn-import-cfg").onclick = async (e) => {
  e.stopPropagation();
  const menu = $("cfg-preset-menu");
  menu.classList.toggle("hidden");
  if (menu.classList.contains("hidden")) return;
  menu.innerHTML = "";
  const presets = await invoke("list_presets").catch(() => []);
  presets.forEach((name) => {
    const b = document.createElement("button");
    b.className = "obs-menu-item";
    b.textContent = name;
    b.onclick = async () => {
      menu.classList.add("hidden");
      await invoke("load_preset", { name });
      snap = await invoke("get_snapshot");
      populateInputs();
      render();
    };
    menu.appendChild(b);
  });
  const fileBtn = document.createElement("button");
  fileBtn.className = "obs-menu-item";
  fileBtn.style.borderTop = presets.length ? "1px solid var(--border-hairline)" : "none";
  fileBtn.textContent = "From .json file...";
  fileBtn.onclick = () => {
    menu.classList.add("hidden");
    $("cfg-import-file").click();
  };
  menu.appendChild(fileBtn);
};

$("cfg-import-file").onchange = () => {
  const f = $("cfg-import-file").files[0];
  if (!f) return;
  const reader = new FileReader();
  reader.onload = async () => {
    try {
      const hint = f.name.replace(/\.json$/i, "");
      await invoke("import_preset_json", { jsonStr: String(reader.result || "{}"), nameHint: hint });
      snap = await invoke("get_snapshot");
      populateInputs();
      render();
    } catch (e) {
      alert("Invalid config JSON: " + e);
    }
  };
  reader.readAsText(f);
  $("cfg-import-file").value = "";
};

(async () => {
  await loadInstalledAddons();
  snap = await invoke("get_snapshot");
  populateInputs();
  render();
  await listen("state-updated", (ev) => {
    snap = ev.payload;
    render();
  });
})();

// =========================================================================
// ADDONS & THEME MODS SDK
// =========================================================================
const ADDON_TABS = [];
const ADDON_WIDGET_TYPES = [];
const ADDON_THEMES = {};

function applyThemeMod(themeId) {
  if (!themeId || themeId === "obs") {
    document.body.removeAttribute("data-theme");
  } else {
    document.body.setAttribute("data-theme", themeId);
  }
  const custom = ADDON_THEMES[themeId];
  if (custom) {
    Object.entries(custom).forEach(([k, v]) => document.documentElement.style.setProperty(k, v));
  }
}

window.TTLAddons = {
  registerLocale(code, label, dict) {
    I18N[code] = { ...I18N.en, ...dict };
    const sel = $("cfg-lang");
    if (sel && !Array.from(sel.options).some((o) => o.value === code)) {
      const opt = document.createElement("option");
      opt.value = code;
      opt.textContent = label;
      sel.appendChild(opt);
    }
  },
  registerSettingsTab(id, title, renderFn) {
    if (ADDON_TABS.some((t) => t.id === id)) return;
    ADDON_TABS.push({ id, title, render: renderFn });
    const nav = $("settings-nav");
    if (nav) {
      const btn = document.createElement("button");
      btn.className = "s-tab";
      btn.dataset.stab = `addon:${id}`;
      btn.textContent = title;
      nav.appendChild(btn);
      wireSettingsTabClicks();
    }
  },
  registerWidgetType(def) {
    if (!def || !def.type || ADDON_WIDGET_TYPES.some((w) => w.type === def.type)) return;
    ADDON_WIDGET_TYPES.push({ maxInstances: 1, ...def });
  },
  registerTheme(id, label, cssVars) {
    ADDON_THEMES[id] = cssVars || {};
    const sel = $("cfg-theme-mod");
    if (sel && !Array.from(sel.options).some((o) => o.value === id)) {
      const opt = document.createElement("option");
      opt.value = id;
      opt.textContent = label;
      sel.appendChild(opt);
    }
  },
};

let installedAddons = [];
async function loadInstalledAddons() {
  try {
    installedAddons = await invoke("list_addons");
    installedAddons.forEach((a) => {
      if (a.enabled && a.script_code) {
        try {
          (new Function("TTLAddons", a.script_code))(window.TTLAddons);
        } catch (err) {
          console.error("Addon error:", a.id, err);
        }
      }
    });
    renderAddonsList();
  } catch (_) {}
}

function renderAddonsList() {
  const host = $("addons-list");
  if (!host) return;
  if (!installedAddons.length) {
    host.innerHTML = `<div class="empty-msg" style="padding:20px 8px">No addons installed yet. Click "+ Load Addon" to select addon.json + addon.js.</div>`;
    return;
  }
  host.innerHTML = "";
  installedAddons.forEach((a) => {
    const row = document.createElement("div");
    row.className = "addon-row";
    row.innerHTML = `<div class="addon-meta"><div class="addon-title">${esc(a.name || a.id)} <span style="opacity:0.6;font-weight:400">v${esc(a.version || "1.0")}</span></div><div class="addon-sub">${esc(a.description || "")}</div></div>`;
    const chk = document.createElement("input");
    chk.type = "checkbox";
    chk.checked = !!a.enabled;
    chk.onchange = async () => {
      await invoke("toggle_addon", { addonId: a.id, enabled: chk.checked });
      await loadInstalledAddons();
    };
    row.appendChild(chk);
    host.appendChild(row);
  });
}

$("btn-load-addon").onclick = () => $("addon-file-input").click();
$("addon-file-input").onchange = async () => {
  const files = Array.from($("addon-file-input").files || []);
  if (!files.length) return;
  const jsonFile = files.find((f) => f.name.endsWith(".json"));
  const jsFile = files.find((f) => f.name.endsWith(".js"));
  if (!jsonFile) {
    alert("Select addon.json (and optional addon.js).");
    $("addon-file-input").value = "";
    return;
  }
  try {
    const manifestJson = await jsonFile.text();
    const scriptCode = jsFile ? await jsFile.text() : "";
    await invoke("install_addon", { manifestJson, scriptCode });
    await loadInstalledAddons();
  } catch (e) {
    alert("Failed to load addon: " + e);
  }
  $("addon-file-input").value = "";
};

// =========================================================================
// UNIFIED 9:16 OVERLAY EDITOR
// =========================================================================
const WIDGET_LABELS = {
  music: "Music Queue",
  notify: "AlertBox",
  goal: "Goal",
  latest_follower: "Top Tier",
};

function getScale() {
  const c = $("ov-canvas");
  const w = c && c.clientWidth ? c.clientWidth : 360;
  return 1080 / w;
}

function getAllPanels(oc) {
  const list = [];
  if (!oc.music.removed) list.push({ id: "music", kind: "music", label: WIDGET_LABELS.music, box: oc.music, removable: false });
  if (!oc.notify.removed) list.push({ id: "notify", kind: "notify", label: WIDGET_LABELS.notify, box: oc.notify, removable: false });
  if (!oc.goal.removed) list.push({ id: "goal", kind: "goal", label: (snap.config.goal && snap.config.goal.goal_label) || "Goal #1", box: oc.goal, removable: false });
  if (!oc.latest_follower.removed) list.push({ id: "latest_follower", kind: "toptier", label: "Top Tier #1", box: oc.latest_follower, removable: false });
  (oc.extra_goals || []).forEach((g) => {
    list.push({ id: `eg:${g.id}`, kind: "extra_goal", label: g.goal_label || g.name || "Goal", box: g.box_style, ref: g, removable: true });
  });
  (oc.extra_top_tiers || []).forEach((tt) => {
    list.push({ id: `et:${tt.id}`, kind: "extra_toptier", label: tt.name || "Top Tier", box: tt.box_style, ref: tt, removable: true });
  });
  (oc.addon_widgets || []).forEach((aw) => {
    list.push({ id: `aw:${aw.id}`, kind: "addon", label: aw.name || aw.widget_type, box: aw.box_style, ref: aw, removable: true });
  });
  return list;
}

function getSelectedPanel(oc) {
  const panels = getAllPanels(oc);
  return panels.find((p) => p.id === selectedWidget) || panels[0];
}

async function saveOverlayCanvas() {
  if (!snap) return;
  const c = structuredClone(snap.config);
  const activeName = c.active_overlay_scene || "Default";
  c.overlay_scenes = c.overlay_scenes || [];
  const idx = c.overlay_scenes.findIndex((s) => s.name === activeName);
  if (idx >= 0) c.overlay_scenes[idx].canvas = structuredClone(c.overlay_canvas);
  else c.overlay_scenes.push({ name: activeName, canvas: structuredClone(c.overlay_canvas) });
  await invoke("save_config", { config: c, bannedWordsText: $("cfg-tts-bw") ? $("cfg-tts-bw").value : snap.banned_words_text });
}

function renderOverlayEditor() {
  if (!snap || !snap.config || !snap.config.overlay_canvas) return;
  const oc = snap.config.overlay_canvas;

  const scenes = snap.config.overlay_scenes && snap.config.overlay_scenes.length
    ? snap.config.overlay_scenes
    : [{ name: "Default", canvas: oc }];
  const activeScene = snap.config.active_overlay_scene || scenes[0].name;
  const selEl = $("ov-scene-sel");
  selEl.innerHTML = scenes.map((s) => `<option value="${esc(s.name)}">${esc(s.name)}</option>`).join("");
  selEl.value = activeScene;

  $("btn-ov-rulers").className = `icon-sq ${oc.show_rulers ? "active" : ""}`;
  $("btn-ov-bounds").className = `icon-sq ${oc.show_tiktok_bounds ? "active" : ""}`;
  $("ov-grid").classList.toggle("hidden", !oc.show_rulers);
  $("ov-bounds").classList.toggle("hidden", !oc.show_tiktok_bounds);

  const SCALE = getScale();
  const panels = getAllPanels(oc);
  if (!panels.some((p) => p.id === selectedWidget)) selectedWidget = "music";

  // PANELS (OBS Sources list)
  const layersEl = $("ov-layers");
  layersEl.innerHTML = "";
  panels.forEach((p) => {
    const row = document.createElement("div");
    row.className = `ov-layer-row ${selectedWidget === p.id ? "active" : ""}`;
    row.innerHTML = `<span style="min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${esc(p.label)}</span>`;
    const ctrls = document.createElement("div");
    ctrls.style.cssText = "display:flex;align-items:center;gap:4px;flex-shrink:0";

    const eye = document.createElement("button");
    eye.className = "icon-mini";
    eye.innerHTML = `<span class="ico">${ICONS[p.box.enabled ? "eye" : "eye-off"]}</span>`;
    eye.title = "Toggle visibility";
    eye.onclick = async (e) => {
      e.stopPropagation();
      p.box.enabled = !p.box.enabled;
      renderOverlayEditor();
      await saveOverlayCanvas();
    };
    ctrls.appendChild(eye);

    const lockBtn = document.createElement("button");
    lockBtn.className = `icon-mini ${p.box.locked ? "active-lock" : ""}`;
    lockBtn.innerHTML = `<span class="ico">${ICONS[p.box.locked ? "lock" : "unlock"]}</span>`;
    lockBtn.title = p.box.locked ? "Unlock" : "Lock";
    lockBtn.onclick = async (e) => {
      e.stopPropagation();
      p.box.locked = !p.box.locked;
      renderOverlayEditor();
      await saveOverlayCanvas();
    };
    ctrls.appendChild(lockBtn);

    const del = document.createElement("button");
    del.className = "icon-mini danger";
    del.innerHTML = `<span class="ico">${ICONS["trash-2"]}</span>`;
    del.title = p.removable ? "Delete" : "Hide / Remove from canvas";
    del.onclick = async (e) => {
      e.stopPropagation();
      if (p.kind === "extra_goal") {
        oc.extra_goals = (oc.extra_goals || []).filter((x) => `eg:${x.id}` !== p.id);
      } else if (p.kind === "extra_toptier") {
        oc.extra_top_tiers = (oc.extra_top_tiers || []).filter((x) => `et:${x.id}` !== p.id);
      } else if (p.kind === "addon") {
        oc.addon_widgets = (oc.addon_widgets || []).filter((x) => `aw:${x.id}` !== p.id);
      } else {
        p.box.removed = true;
        p.box.enabled = false;
      }
      if (selectedWidget === p.id) selectedWidget = "music";
      renderOverlayEditor();
      await saveOverlayCanvas();
    };
    ctrls.appendChild(del);

    row.appendChild(ctrls);
    row.onclick = () => {
      selectedWidget = p.id;
      renderOverlayEditor();
    };
    layersEl.appendChild(row);
  });

  // Canvas boxes
  const canvas = $("ov-canvas");
  canvas.querySelectorAll(".ov-widget-box").forEach((el) => el.remove());
  panels.forEach((p) => {
    const box = p.box;
    if (!box || !box.enabled) return;
    if (p.kind === "music") {
      const ms = Math.max(1, Math.min(10, box.max_songs || 4));
      box.h = 104 + ms * 58;
    }
    const el = document.createElement("div");
    el.className = `ov-widget-box ${selectedWidget === p.id ? "selected" : ""} ${box.locked ? "locked" : ""}`;
    el.style.left = `${box.x / SCALE}px`;
    el.style.top = `${box.y / SCALE}px`;
    el.style.width = `${box.w / SCALE}px`;
    el.style.height = `${box.h / SCALE}px`;
    el.style.borderRadius = `${Math.round((box.border_radius || 14) / SCALE)}px`;
    el.style.textAlign = box.align || "left";
    const op = Math.max(0, Math.min(1, (box.bg_opacity ?? 88) / 100));
    el.style.background = box.has_bg ? `rgba(18,20,23,${op})` : "rgba(255,255,255,0.03)";
    el.style.border = box.show_border ? `1px solid ${box.accent_color || "#fe2c55"}` : "none";

    let preview = "";
    if (p.kind === "music") {
      preview = `<div style="padding:14px 6px 4px;font-size:9px;color:#fff"><div style="color:${box.accent_color};font-weight:800">● Now Playing</div><div style="opacity:0.7">#1..#${Math.max(1, box.max_songs || 4)} Queue</div></div>`;
    } else if (p.kind === "goal" || p.kind === "extra_goal") {
      el.style.overflow = "hidden";
      const g = p.kind === "goal" ? (snap.config.goal || {}) : p.ref;
      const gl = g.goal_label || "Goal";
      const gt = g.goal_type || "followers";
      const cur = gt === "coins" ? (snap.stats?.total_coins || 0) : gt === "likes" ? (snap.stats?.likes || 0) : (p.kind === "goal" ? (g.current_followers || 0) : (g.current || 0));
      const tgt = Math.max(1, (p.kind === "goal" ? g.follower_goal : g.target) || 100);
      const pct = Math.min(100, (cur / tgt) * 100);
      const showBar = p.kind === "goal" ? g.goal_show_bar !== false : g.show_bar !== false;
      const bar = showBar
        ? `<div style="position:absolute;left:0;top:0;bottom:0;width:${pct}%;background:${box.accent_color};z-index:0"></div>`
        : "";
      preview = `${bar}<div style="position:relative;z-index:1;height:100%;padding:0 6px;display:flex;align-items:center;justify-content:space-between;font-size:8px;color:#fff;font-weight:800;text-shadow:0 1px 2px rgba(0,0,0,0.8)"><span>${esc(gl)}</span><span>${cur}/${tgt}</span></div>`;
    } else if (p.kind === "toptier" || p.kind === "extra_toptier") {
      const m = p.kind === "extra_toptier" ? (p.ref.mode || "overall") : (box.top_tier_mode || "overall");
      const mLbl = m === "latest_follower" ? `LATEST: ${esc(snap.latest_follower || "AlexVR")}` : `TOP TIER (${m.toUpperCase()})`;
      preview = `<div style="padding:14px 6px 4px;font-size:8px;color:${box.accent_color};font-weight:800">${mLbl}</div>`;
    } else if (p.kind === "addon") {
      preview = `<div style="padding:14px 6px 4px;font-size:8px;color:${box.accent_color};font-weight:800">${esc(p.label)}</div>`;
    } else {
      preview = `<div style="height:100%;display:flex;align-items:center;justify-content:center;font-size:9px;font-weight:800;color:${box.accent_color}">ALERT BOX</div>`;
    }

    const handleHtml = box.locked
      ? ""
      : p.kind === "music"
        ? `<div class="resize-handle-h"></div>`
        : `<div class="resize-handle-v"></div><div class="resize-handle"></div>`;
    el.innerHTML = `<div class="ov-widget-tag">${esc(p.label)}</div>${preview}${handleHtml}`;

    el.onmousedown = (ev) => {
      ev.stopPropagation();
      selectedWidget = p.id;
      if (box.locked) {
        renderOverlayEditor();
        return;
      }
      const isResizeH = ev.target.classList.contains("resize-handle-h");
      const isResizeV = ev.target.classList.contains("resize-handle-v");
      const isResize = ev.target.classList.contains("resize-handle");
      isDraggingCanvas = true;
      const curScale = getScale();
      const startX = ev.clientX;
      const startY = ev.clientY;
      const origX = box.x;
      const origY = box.y;
      const origW = box.w;
      const origH = box.h;

      const onMove = (m) => {
        const dx = (m.clientX - startX) * curScale;
        const dy = (m.clientY - startY) * curScale;
        if (isResizeH) {
          box.w = Math.max(180, Math.min(1080 - box.x, Math.round(origW + dx)));
          el.style.width = `${box.w / curScale}px`;
        } else if (isResizeV) {
          box.h = Math.max(40, Math.min(1920 - box.y, Math.round(origH + dy)));
          el.style.height = `${box.h / curScale}px`;
        } else if (isResize) {
          box.w = Math.max(120, Math.min(1080 - box.x, Math.round(origW + dx)));
          box.h = Math.max(40, Math.min(1920 - box.y, Math.round(origH + dy)));
          el.style.width = `${box.w / curScale}px`;
          el.style.height = `${box.h / curScale}px`;
        } else {
          box.x = Math.max(0, Math.min(1080 - box.w, Math.round(origX + dx)));
          box.y = Math.max(0, Math.min(1920 - box.h, Math.round(origY + dy)));
          el.style.left = `${box.x / curScale}px`;
          el.style.top = `${box.y / curScale}px`;
        }
      };

      const onUp = async () => {
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
        isDraggingCanvas = false;
        renderOverlayEditor();
        await saveOverlayCanvas();
      };

      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    };

    canvas.appendChild(el);
  });

  // Panel Style Inspector
  const sel = getSelectedPanel(oc);
  const w = sel.box;
  $("ov-sel-title").textContent = sel.label;
  $("ov-w-accent").value = w.accent_color || "#fe2c55";
  $("ov-w-bg").checked = !!w.has_bg;
  $("ov-w-op").value = w.bg_opacity ?? 88;
  $("ov-w-rad").value = w.border_radius ?? 14;
  $("ov-w-font").value = w.font_family || "Segoe UI";
  $("ov-w-fsize").value = w.font_size ?? 20;
  $("ov-w-border").checked = !!w.show_border;
  $("ov-w-align").value = w.align || "left";
  $("ov-w-music-opts").classList.toggle("hidden", sel.kind !== "music");
  $("ov-w-maxsongs").value = w.max_songs ?? 4;
  $("ov-w-anim").value = w.anim || "slide-in";
  $("ov-w-also-req").checked = w.show_also_requested !== false;

  const isGoal = sel.kind === "goal" || sel.kind === "extra_goal";
  $("ov-w-goal-opts").classList.toggle("hidden", !isGoal);
  if (isGoal) {
    const g = sel.kind === "goal" ? snap.config.goal : sel.ref;
    $("cfg-goal-type").value = g.goal_type || "followers";
    if (document.activeElement !== $("cfg-goal-label")) {
      $("cfg-goal-label").value = g.goal_label ?? "FOLLOWER GOAL";
    }
    $("cfg-goal-bar").checked = sel.kind === "goal" ? (g.goal_show_bar !== false) : (g.show_bar !== false);
    $("cfg-goal-curr").value = sel.kind === "goal" ? (g.current_followers ?? 0) : (g.current ?? 0);
    $("cfg-goal-target").value = sel.kind === "goal" ? (g.follower_goal ?? 100) : (g.target ?? 500);
  }

  const isTopTier = sel.kind === "toptier" || sel.kind === "extra_toptier";
  $("ov-w-toptier-opts").classList.toggle("hidden", !isTopTier);
  if (isTopTier) {
    $("ov-w-ttmode").value = sel.kind === "extra_toptier" ? (sel.ref.mode || "overall") : (w.top_tier_mode || "overall");
  }

  const addonHost = $("ov-addon-widget-opts");
  addonHost.classList.toggle("hidden", sel.kind !== "addon");
  if (sel.kind === "addon") {
    addonHost.innerHTML = "";
    const def = ADDON_WIDGET_TYPES.find((d) => d.type === sel.ref.widget_type);
    if (def && typeof def.renderSettings === "function") {
      def.renderSettings(addonHost, sel.ref, saveOverlayCanvas);
    }
  }

  // AlertBox Inspector (only shown when AlertBox widget is selected)
  $("ov-alert-panel").classList.toggle("hidden", sel.kind !== "notify");
  const rule = oc.alerts[selectedAlertKind];
  if (document.activeElement !== $("ov-a-msg")) $("ov-a-msg").value = rule.message || "";
  $("ov-a-en").checked = !!rule.enabled;
  $("ov-a-tts").checked = !!rule.tts_enabled;
  $("ov-a-img-name").textContent = rule.image_file || "No GIF/Image";
  $("ov-a-snd-name").textContent = rule.sound_file || "No Sound";
  $("ov-a-vol").value = rule.volume ?? 60;
  $("ov-a-layout").value = rule.layout || "row";
  $("ov-a-dur").value = rule.duration_sec ?? 3.5;
  $("ov-a-asec").value = rule.anim_sec ?? 0.45;
  $("ov-a-font").value = rule.font_family || "Impact";
  $("ov-a-fcol").value = rule.font_color || "#ffffff";
  $("ov-a-acol").value = rule.accent_color || "#fe2c55";
  $("ov-a-fsize").value = rule.font_size ?? 30;
  $("ov-a-shadow").checked = rule.text_shadow !== false;
  $("ov-a-enter").value = rule.enter_anim || "fade-in-right";
  $("ov-a-exit").value = rule.exit_anim || "fade-out-right";
}

$("btn-ov-rulers").onclick = async () => {
  if (!snap) return;
  snap.config.overlay_canvas.show_rulers = !snap.config.overlay_canvas.show_rulers;
  renderOverlayEditor();
  await saveOverlayCanvas();
};
$("btn-ov-bounds").onclick = async () => {
  if (!snap) return;
  snap.config.overlay_canvas.show_tiktok_bounds = !snap.config.overlay_canvas.show_tiktok_bounds;
  renderOverlayEditor();
  await saveOverlayCanvas();
};
$("btn-copy-unified").onclick = () => {
  const sname = (snap && snap.config && snap.config.active_overlay_scene) || "Default";
  navigator.clipboard.writeText(`http://127.0.0.1:8890/overlay?scene=${encodeURIComponent(sname)}`);
  const ico = $("btn-copy-unified").querySelector(".ico");
  setIcon(ico, "check");
  setTimeout(() => setIcon(ico, "link"), 1000);
};

// Scene ⋯ menu & PANELS + menu
$("btn-scene-more").onclick = (e) => {
  e.stopPropagation();
  $("ov-scene-menu").classList.toggle("hidden");
  $("ov-add-panel-menu").classList.add("hidden");
};

$("btn-add-panel").onclick = (e) => {
  e.stopPropagation();
  $("ov-scene-menu").classList.add("hidden");
  const menu = $("ov-add-panel-menu");
  menu.classList.toggle("hidden");
  if (menu.classList.contains("hidden") || !snap) return;
  const oc = snap.config.overlay_canvas;
  const goalCount = 1 + (oc.extra_goals || []).length;
  const ttCount = 1 + (oc.extra_top_tiers || []).length;

  menu.innerHTML = "";
  const addItem = (label, disabled, onClick) => {
    const b = document.createElement("button");
    b.className = "obs-menu-item";
    b.textContent = label;
    b.disabled = disabled;
    b.onclick = async () => {
      menu.classList.add("hidden");
      await onClick();
    };
    menu.appendChild(b);
  };

  if (oc.music.removed || !oc.music.enabled) addItem("+ Music Queue", false, async () => { oc.music.removed = false; oc.music.enabled = true; selectedWidget = "music"; renderOverlayEditor(); await saveOverlayCanvas(); });
  if (oc.notify.removed || !oc.notify.enabled) addItem("+ AlertBox", false, async () => { oc.notify.removed = false; oc.notify.enabled = true; selectedWidget = "notify"; renderOverlayEditor(); await saveOverlayCanvas(); });
  if (oc.goal.removed || !oc.goal.enabled) addItem("+ Goal #1", false, async () => { oc.goal.removed = false; oc.goal.enabled = true; selectedWidget = "goal"; renderOverlayEditor(); await saveOverlayCanvas(); });
  if (oc.latest_follower.removed || !oc.latest_follower.enabled) addItem("+ Top Tier #1", false, async () => { oc.latest_follower.removed = false; oc.latest_follower.enabled = true; selectedWidget = "latest_follower"; renderOverlayEditor(); await saveOverlayCanvas(); });

  addItem(`+ Goal (${goalCount}/5)`, goalCount >= 5, async () => {
    oc.extra_goals = oc.extra_goals || [];
    const id = Math.random().toString(36).slice(2, 8);
    const n = oc.extra_goals.length + 2;
    oc.extra_goals.push({
      id,
      name: `Goal #${n}`,
      goal_type: "coins",
      goal_label: `Goal #${n}`,
      current: 0,
      target: 500,
      show_bar: true,
      box_style: { ...structuredClone(oc.goal), y: Math.max(100, (oc.goal.y || 1600) - 120 * oc.extra_goals.length), enabled: true, removed: false, locked: false },
    });
    selectedWidget = `eg:${id}`;
    renderOverlayEditor();
    await saveOverlayCanvas();
  });

  addItem(`+ Top Tier (${ttCount}/4)`, ttCount >= 4, async () => {
    oc.extra_top_tiers = oc.extra_top_tiers || [];
    const id = Math.random().toString(36).slice(2, 8);
    const n = oc.extra_top_tiers.length + 2;
    oc.extra_top_tiers.push({
      id,
      name: `Top Tier #${n}`,
      mode: "gifts",
      box_style: { ...structuredClone(oc.latest_follower), y: Math.max(100, (oc.latest_follower.y || 900) + 140 * oc.extra_top_tiers.length), enabled: true, removed: false, locked: false },
    });
    selectedWidget = `et:${id}`;
    renderOverlayEditor();
    await saveOverlayCanvas();
  });

  ADDON_WIDGET_TYPES.forEach((def) => {
    const cnt = (oc.addon_widgets || []).filter((a) => a.widget_type === def.type).length;
    const max = def.maxInstances || 1;
    addItem(`+ ${def.name} (${cnt}/${max})`, cnt >= max, async () => {
      oc.addon_widgets = oc.addon_widgets || [];
      const id = Math.random().toString(36).slice(2, 8);
      oc.addon_widgets.push({
        id,
        addon_id: def.addonId || "custom",
        widget_type: def.type,
        name: def.name,
        settings: structuredClone(def.defaultSettings || {}),
        box_style: { ...structuredClone(oc.latest_follower), ...(def.defaultBox || {}), enabled: true, removed: false, locked: false },
      });
      selectedWidget = `aw:${id}`;
      renderOverlayEditor();
      await saveOverlayCanvas();
    });
  });
};

document.addEventListener("click", () => {
  $("ov-scene-menu")?.classList.add("hidden");
  $("ov-add-panel-menu")?.classList.add("hidden");
  $("cfg-preset-menu")?.classList.add("hidden");
});

// Scene Profiles
$("ov-scene-sel").onchange = async () => {
  if (!snap) return;
  const targetName = $("ov-scene-sel").value;
  const found = (snap.config.overlay_scenes || []).find((s) => s.name === targetName);
  if (!found) return;
  snap.config.active_overlay_scene = targetName;
  snap.config.overlay_canvas = structuredClone(found.canvas);
  renderOverlayEditor();
  await saveOverlayCanvas();
};

$("btn-scene-ren").onclick = async () => {
  if (!snap) return;
  const oldName = snap.config.active_overlay_scene || "Default";
  const name = prompt("Rename OBS scene layout:", oldName);
  if (!name || !name.trim()) return;
  const clean = name.trim();
  if (clean === oldName) return;
  snap.config.overlay_scenes = snap.config.overlay_scenes || [];
  if (snap.config.overlay_scenes.some((s) => s.name.toLowerCase() === clean.toLowerCase())) {
    alert("Scene name already exists.");
    return;
  }
  const idx = snap.config.overlay_scenes.findIndex((s) => s.name === oldName);
  if (idx >= 0) snap.config.overlay_scenes[idx].name = clean;
  else snap.config.overlay_scenes.push({ name: clean, canvas: structuredClone(snap.config.overlay_canvas) });
  snap.config.active_overlay_scene = clean;
  renderOverlayEditor();
  await saveOverlayCanvas();
};

$("btn-scene-dup").onclick = async () => {
  if (!snap) return;
  const base = snap.config.active_overlay_scene || "Default";
  const name = prompt("New OBS scene layout name:", `${base} 2`);
  if (!name || !name.trim()) return;
  const clean = name.trim();
  snap.config.overlay_scenes = snap.config.overlay_scenes || [];
  if (snap.config.overlay_scenes.some((s) => s.name.toLowerCase() === clean.toLowerCase())) {
    alert("Scene name already exists.");
    return;
  }
  snap.config.overlay_scenes.push({ name: clean, canvas: structuredClone(snap.config.overlay_canvas) });
  snap.config.active_overlay_scene = clean;
  renderOverlayEditor();
  await saveOverlayCanvas();
};

$("btn-scene-del").onclick = async () => {
  if (!snap || !snap.config.overlay_scenes || snap.config.overlay_scenes.length <= 1) {
    alert("Cannot delete the last remaining scene.");
    return;
  }
  const cur = snap.config.active_overlay_scene;
  snap.config.overlay_scenes = snap.config.overlay_scenes.filter((s) => s.name !== cur);
  snap.config.active_overlay_scene = snap.config.overlay_scenes[0].name;
  snap.config.overlay_canvas = structuredClone(snap.config.overlay_scenes[0].canvas);
  renderOverlayEditor();
  await saveOverlayCanvas();
};

// Widget style bindings
[
  ["ov-w-accent", "accent_color", "str"],
  ["ov-w-bg", "has_bg", "bool"],
  ["ov-w-op", "bg_opacity", "int"],
  ["ov-w-rad", "border_radius", "int"],
  ["ov-w-font", "font_family", "str"],
  ["ov-w-fsize", "font_size", "int"],
  ["ov-w-border", "show_border", "bool"],
  ["ov-w-align", "align", "str"],
  ["ov-w-maxsongs", "max_songs", "int"],
  ["ov-w-anim", "anim", "str"],
  ["ov-w-also-req", "show_also_requested", "bool"],
].forEach(([id, field, kind]) => {
  $(id).addEventListener("change", async () => {
    if (!snap) return;
    const sel = getSelectedPanel(snap.config.overlay_canvas);
    const w = sel.box;
    w[field] = kind === "bool" ? $(id).checked : kind === "int" ? parseInt($(id).value || "0", 10) : $(id).value;
    renderOverlayEditor();
    await saveOverlayCanvas();
  });
});

$("btn-ov-center-h").onclick = async () => {
  if (!snap) return;
  const w = getSelectedPanel(snap.config.overlay_canvas).box;
  if (w.locked) return;
  w.x = Math.max(0, Math.round((1080 - w.w) / 2));
  renderOverlayEditor();
  await saveOverlayCanvas();
};
$("btn-ov-center-v").onclick = async () => {
  if (!snap) return;
  const w = getSelectedPanel(snap.config.overlay_canvas).box;
  if (w.locked) return;
  w.y = Math.max(0, Math.round((1920 - w.h) / 2));
  renderOverlayEditor();
  await saveOverlayCanvas();
};

["cfg-goal-curr", "cfg-goal-target", "cfg-goal-label", "cfg-goal-bar", "cfg-goal-type"].forEach((id) => {
  $(id).addEventListener("change", async () => {
    if (!snap) return;
    const sel = getSelectedPanel(snap.config.overlay_canvas);
    if (sel.kind === "extra_goal") {
      sel.ref.goal_type = $("cfg-goal-type").value || "coins";
      sel.ref.goal_label = $("cfg-goal-label").value || "Goal";
      sel.ref.name = sel.ref.goal_label;
      sel.ref.show_bar = $("cfg-goal-bar").checked;
      sel.ref.current = parseInt($("cfg-goal-curr").value || "0", 10);
      sel.ref.target = Math.max(1, parseInt($("cfg-goal-target").value || "100", 10));
    } else {
      snap.config.goal.goal_type = $("cfg-goal-type").value || "followers";
      snap.config.goal.goal_label = $("cfg-goal-label").value || "FOLLOWER GOAL";
      snap.config.goal.goal_show_bar = $("cfg-goal-bar").checked;
      snap.config.goal.current_followers = parseInt($("cfg-goal-curr").value || "0", 10);
      snap.config.goal.follower_goal = Math.max(1, parseInt($("cfg-goal-target").value || "100", 10));
    }
    renderOverlayEditor();
    await saveOverlayCanvas();
  });
});

$("ov-w-ttmode").addEventListener("change", async () => {
  if (!snap) return;
  const sel = getSelectedPanel(snap.config.overlay_canvas);
  if (sel.kind === "extra_toptier") {
    sel.ref.mode = $("ov-w-ttmode").value || "overall";
  } else {
    sel.box.top_tier_mode = $("ov-w-ttmode").value || "overall";
  }
  renderOverlayEditor();
  await saveOverlayCanvas();
});

new ResizeObserver(() => {
  if (inSettings && settingsTab === "overlay" && !isDraggingCanvas) {
    renderOverlayEditor();
  }
}).observe($("ov-canvas"));

// Alert tabs
document.querySelectorAll(".ov-atab").forEach((b) => {
  b.onclick = () => {
    selectedAlertKind = b.dataset.akind;
    document.querySelectorAll(".ov-atab").forEach((x) => x.classList.remove("active"));
    b.classList.add("active");
    renderOverlayEditor();
  };
});

// Alert bindings
[
  ["ov-a-en", "enabled", "bool"],
  ["ov-a-tts", "tts_enabled", "bool"],
  ["ov-a-vol", "volume", "int"],
  ["ov-a-layout", "layout", "str"],
  ["ov-a-msg", "message", "str"],
  ["ov-a-dur", "duration_sec", "float"],
  ["ov-a-asec", "anim_sec", "float"],
  ["ov-a-font", "font_family", "str"],
  ["ov-a-fcol", "font_color", "str"],
  ["ov-a-acol", "accent_color", "str"],
  ["ov-a-fsize", "font_size", "int"],
  ["ov-a-shadow", "text_shadow", "bool"],
  ["ov-a-enter", "enter_anim", "str"],
  ["ov-a-exit", "exit_anim", "str"],
].forEach(([id, field, kind]) => {
  $(id).addEventListener("change", async () => {
    if (!snap) return;
    const r = snap.config.overlay_canvas.alerts[selectedAlertKind];
    r[field] = kind === "bool"
      ? $(id).checked
      : kind === "int"
        ? parseInt($(id).value || "0", 10)
        : kind === "float"
          ? parseFloat($(id).value || "1")
          : $(id).value;
    await saveOverlayCanvas();
  });
});

// File uploaders for GIF/Image and Sound
function wireAssetUpload(inputId, field) {
  $(inputId).onchange = () => {
    const f = $(inputId).files[0];
    if (!f || !snap) return;
    const reader = new FileReader();
    reader.onload = async () => {
      try {
        const savedName = await invoke("upload_overlay_asset", {
          fileName: f.name,
          bytesB64: reader.result,
        });
        snap.config.overlay_canvas.alerts[selectedAlertKind][field] = savedName;
        renderOverlayEditor();
        await saveOverlayCanvas();
      } catch (e) {
        alert("Upload failed: " + e);
      }
    };
    reader.readAsDataURL(f);
  };
}
wireAssetUpload("ov-a-img-file", "image_file");
wireAssetUpload("ov-a-snd-file", "sound_file");

$("ov-a-img-clr").onclick = async () => {
  if (!snap) return;
  snap.config.overlay_canvas.alerts[selectedAlertKind].image_file = "";
  renderOverlayEditor();
  await saveOverlayCanvas();
};
$("ov-a-snd-clr").onclick = async () => {
  if (!snap) return;
  snap.config.overlay_canvas.alerts[selectedAlertKind].sound_file = "";
  renderOverlayEditor();
  await saveOverlayCanvas();
};
let previewSndAudio = null;
let previewSndTimer = null;
$("ov-a-snd-play").onclick = () => {
  if (!snap) return;
  const r = snap.config.overlay_canvas.alerts[selectedAlertKind];
  if (!r.sound_file) return;
  clearTimeout(previewSndTimer);
  if (previewSndAudio) {
    try { previewSndAudio.pause(); previewSndAudio.muted = true; previewSndAudio.src = ""; } catch (_) {}
  }
  const a = new Audio(`http://127.0.0.1:8890/assets/${encodeURIComponent(r.sound_file)}`);
  const mv = snap.config.overlay_canvas.master_alert_volume ?? 100;
  a.volume = Math.max(0, Math.min(1, ((r.volume ?? 60) / 100) * (mv / 100)));
  previewSndAudio = a;
  a.play().catch(() => {});
  const durMs = Math.max(500, Number(r.duration_sec || 3.5) * 1000);
  previewSndTimer = setTimeout(() => {
    try { a.pause(); a.muted = true; a.src = ""; } catch (_) {}
  }, durMs);
};
