(function () {
  const DEFAULTS = {
    orientation: "horizontal",
    staySec: 25,
    speed: 140,
    gifW: 72,
    gifH: 72,
    textSize: 16,
    maxBuddies: 20,
    onGift: true,
    onFollow: true,
    onGoal: true,
    goalId: "goal",
    pinTop3: true,
    chatCmds: true,
    t1Coins: 1, t1Sprite: "knight", t1Assets: [], t1Font: "Segoe UI", t1Color: "#ffffff",
    t2Coins: 50, t2Sprite: "cat", t2Asset: "", t2Font: "Segoe UI", t2Color: "#1ed760",
    t3Coins: 500, t3Sprite: "slime", t3Asset: "", t3Font: "Impact", t3Color: "#f5c451",
    summonSeq: 0,
  };

  function pixelSvg(kind) {
    if (kind === "cat") return "data:image/svg+xml;utf8," + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" shape-rendering="crispEdges"><rect x="3" y="2" width="2" height="2" fill="#ff9f43"/><rect x="11" y="2" width="2" height="2" fill="#ff9f43"/><rect x="3" y="4" width="10" height="7" fill="#ffbe76"/><rect x="5" y="6" width="2" height="2" fill="#1e272e"/><rect x="9" y="6" width="2" height="2" fill="#1e272e"/><rect x="7" y="8" width="2" height="1" fill="#ff6b81"/><rect x="4" y="11" width="8" height="3" fill="#ff9f43"/><rect x="4" y="14" width="2" height="2" fill="#e67e22"/><rect x="10" y="14" width="2" height="2" fill="#e67e22"/></svg>');
    if (kind === "slime") return "data:image/svg+xml;utf8," + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" shape-rendering="crispEdges"><rect x="4" y="4" width="8" height="2" fill="#1ed760"/><rect x="2" y="6" width="12" height="6" fill="#1ed760"/><rect x="3" y="12" width="10" height="2" fill="#16a34a"/><rect x="5" y="8" width="2" height="2" fill="#0f172a"/><rect x="9" y="8" width="2" height="2" fill="#0f172a"/><rect x="5" y="5" width="2" height="1" fill="#86efac"/></svg>');
    return "data:image/svg+xml;utf8," + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" shape-rendering="crispEdges"><rect x="5" y="1" width="6" height="2" fill="#fe2c55"/><rect x="4" y="3" width="8" height="5" fill="#cbd5e1"/><rect x="5" y="5" width="6" height="2" fill="#0f172a"/><rect x="6" y="5" width="1" height="2" fill="#38bdf8"/><rect x="9" y="5" width="1" height="2" fill="#38bdf8"/><rect x="4" y="8" width="8" height="5" fill="#64748b"/><rect x="5" y="13" width="2" height="3" fill="#334155"/><rect x="9" y="13" width="2" height="3" fill="#334155"/></svg>');
  }

  function tierInfo(cfg, coins, pinned) {
    if (coins >= (cfg.t3Coins || 500) || pinned) {
      return {
        url: cfg.t3Asset ? `/assets/${encodeURIComponent(cfg.t3Asset)}` : pixelSvg(cfg.t3Sprite || "slime"),
        font: cfg.t3Font || "Impact",
        color: cfg.t3Color || "#f5c451",
      };
    }
    if (coins >= (cfg.t2Coins || 50)) {
      return {
        url: cfg.t2Asset ? `/assets/${encodeURIComponent(cfg.t2Asset)}` : pixelSvg(cfg.t2Sprite || "cat"),
        font: cfg.t2Font || "Segoe UI",
        color: cfg.t2Color || "#1ed760",
      };
    }
    const pool = Array.isArray(cfg.t1Assets) ? cfg.t1Assets.filter(Boolean) : [];
    let url;
    if (pool.length) {
      url = `/assets/${encodeURIComponent(pool[Math.floor(Math.random() * pool.length)])}`;
    } else {
      const builtins = ["knight", "cat", "slime"];
      url = pixelSvg(cfg.t1Sprite === "random" ? builtins[Math.floor(Math.random() * builtins.length)] : (cfg.t1Sprite || "knight"));
    }
    return {
      url,
      font: cfg.t1Font || "Segoe UI",
      color: cfg.t1Color || "#ffffff",
    };
  }

  TTLAddons.registerSettingsTab("live-buddies", "Live Buddies", (host, currentSnap) => {
    if (!currentSnap || !currentSnap.config) return;
    const oc = currentSnap.config.overlay_canvas;
    const inst = (oc.addon_widgets || []).find((w) => w.widget_type === "live_buddies");
    if (!inst) {
      host.innerHTML = `<div class="s-card"><h3>Live Buddies</h3><p class="muted-hint">Add <strong>Live Buddies</strong> from <strong>Overlay → PANELS → +</strong> first.</p></div>`;
      return;
    }
    const cfg = { ...DEFAULTS, ...(inst.settings || {}) };
    if (!Array.isArray(cfg.t1Assets)) cfg.t1Assets = [];
    inst.settings = cfg;

    const goalOpts = [
      `<option value="goal">${(currentSnap.config.goal?.goal_label || "Goal #1")}</option>`,
      ...(oc.extra_goals || []).map((g) => `<option value="eg:${g.id}">${g.goal_label || g.name}</option>`),
    ].join("");

    const fontOpts = `<option value="Segoe UI">Segoe UI</option><option value="Impact">Impact</option><option value="Arial Black">Arial Black</option><option value="Consolas">Consolas</option>`;

    host.innerHTML = `
      <div class="general-grid">
        <div class="s-card s-col-scroll">
          <h3>Live Buddies — Behavior</h3>
          <div class="ov-grid-2">
            <div class="field"><label>Orientation</label><select id="lb-orient" class="compact-sel"><option value="horizontal">Horizontal</option><option value="vertical">Vertical (Left)</option></select></div>
            <div class="field"><label>Dance Goal</label><select id="lb-goal" class="compact-sel">${goalOpts}</select></div>
          </div>
          <div class="row-inline">
            <span>Text Size <input id="lb-tsize" type="number" min="10" max="42" class="small-num" /></span>
            <span>Stay(s) <input id="lb-stay" type="number" min="5" max="300" class="small-num" /></span>
            <span>Speed <input id="lb-speed" type="number" min="20" max="2000" step="10" class="small-num" /></span>
            <span>Max <input id="lb-max" type="number" min="1" max="40" class="small-num" /></span>
          </div>
          <div class="row-inline">
            <span>GIF W(px) <input id="lb-gw" type="number" min="28" max="200" class="small-num" /></span>
            <span>GIF H(px) <input id="lb-gh" type="number" min="28" max="200" class="small-num" /></span>
          </div>
          <h3>Triggers</h3>
          <div class="row-inline">
            <label><input id="lb-ongift" type="checkbox" /> Jump All on Gift</label>
            <label><input id="lb-onfollow" type="checkbox" /> Jump All on Follow</label>
            <label><input id="lb-ongoal" type="checkbox" /> Dance on Goal</label>
            <label><input id="lb-pintop3" type="checkbox" /> Keep Top 3 (Gold)</label>
            <label><input id="lb-cmds" type="checkbox" /> !jump / !sit / !dance</label>
          </div>
          <div class="row-inline" style="margin-top:auto;padding-top:8px;border-top:1px solid var(--border-hairline)">
            <button id="lb-summon" class="pill-btn active-ttl">Summon Buddy</button>
            <button id="lb-save" class="pill-btn active-green">Save</button>
          </div>
        </div>

        <div class="s-card s-col-scroll">
          <h3>Gift Tiers (Sprite + Text Style)</h3>
          <div style="display:flex;flex-direction:column;gap:6px;padding:8px;background:var(--bg-inset);border-radius:7px;border:1px solid var(--border-hairline)">
            <div class="ov-asset-row">
              <strong style="font-size:11px;min-width:42px">Tier 1</strong>
              <input id="lb-t1c" type="number" min="0" class="small-num" title="Min Coins" />
              <select id="lb-t1s" class="compact-sel"><option value="random">Random</option><option value="knight">Knight</option><option value="cat">Cat</option><option value="slime">Slime</option></select>
              <span id="lb-t1n" class="ov-asset-lbl">Built-in</span>
              <label class="pill-btn ov-file-btn">+ GIFs<input id="lb-t1f" type="file" accept="image/*,.gif" multiple hidden /></label>
              <button id="lb-t1x" class="icon-sq" title="Clear">×</button>
            </div>
            <div class="row-inline">
              <span>Font <select id="lb-t1font" class="compact-sel">${fontOpts}</select></span>
              <span>Color <input id="lb-t1col" type="color" /></span>
            </div>
          </div>
          ${[2, 3].map((n) => `
            <div style="display:flex;flex-direction:column;gap:6px;padding:8px;background:var(--bg-inset);border-radius:7px;border:1px solid var(--border-hairline)">
              <div class="ov-asset-row">
                <strong style="font-size:11px;min-width:42px">Tier ${n}</strong>
                <input id="lb-t${n}c" type="number" min="0" class="small-num" title="Min Coins" />
                <select id="lb-t${n}s" class="compact-sel"><option value="knight">Knight</option><option value="cat">Cat</option><option value="slime">Slime</option></select>
                <span id="lb-t${n}n" class="ov-asset-lbl">Built-in</span>
                <label class="pill-btn ov-file-btn">GIF/PNG<input id="lb-t${n}f" type="file" accept="image/*,.gif" hidden /></label>
                <button id="lb-t${n}x" class="icon-sq" title="Clear">×</button>
              </div>
              <div class="row-inline">
                <span>Font <select id="lb-t${n}font" class="compact-sel">${fontOpts}</select></span>
                <span>Color <input id="lb-t${n}col" type="color" /></span>
              </div>
            </div>
          `).join("")}
        </div>
      </div>
    `;

    host.querySelector("#lb-orient").value = cfg.orientation;
    host.querySelector("#lb-goal").value = cfg.goalId || "goal";
    host.querySelector("#lb-tsize").value = cfg.textSize || 16;
    host.querySelector("#lb-stay").value = cfg.staySec;
    host.querySelector("#lb-speed").value = cfg.speed;
    host.querySelector("#lb-max").value = cfg.maxBuddies;
    host.querySelector("#lb-gw").value = cfg.gifW || 72;
    host.querySelector("#lb-gh").value = cfg.gifH || 72;
    host.querySelector("#lb-ongift").checked = cfg.onGift !== false;
    host.querySelector("#lb-onfollow").checked = cfg.onFollow !== false;
    host.querySelector("#lb-ongoal").checked = cfg.onGoal !== false;
    host.querySelector("#lb-pintop3").checked = cfg.pinTop3 !== false;
    host.querySelector("#lb-cmds").checked = cfg.chatCmds !== false;

    host.querySelector("#lb-t1c").value = cfg.t1Coins;
    host.querySelector("#lb-t1s").value = cfg.t1Sprite || "knight";
    host.querySelector("#lb-t1font").value = cfg.t1Font || "Segoe UI";
    host.querySelector("#lb-t1col").value = cfg.t1Color || "#ffffff";
    host.querySelector("#lb-t1n").textContent = cfg.t1Assets.length ? `${cfg.t1Assets.length} GIFs` : "Built-in";
    host.querySelector("#lb-t1f").onchange = async () => {
      const files = Array.from(host.querySelector("#lb-t1f").files || []);
      for (const f of files) {
        const b64 = await new Promise((res) => { const r = new FileReader(); r.onload = () => res(r.result); r.readAsDataURL(f); });
        const saved = await window.__TAURI__.core.invoke("upload_overlay_asset", { fileName: f.name, bytesB64: b64 });
        if (!cfg.t1Assets.includes(saved)) cfg.t1Assets.push(saved);
      }
      host.querySelector("#lb-t1n").textContent = cfg.t1Assets.length ? `${cfg.t1Assets.length} GIFs` : "Built-in";
      await persist(false);
    };
    host.querySelector("#lb-t1x").onclick = async () => {
      cfg.t1Assets = [];
      host.querySelector("#lb-t1n").textContent = "Built-in";
      await persist(false);
    };

    [2, 3].forEach((n) => {
      host.querySelector(`#lb-t${n}c`).value = cfg[`t${n}Coins`];
      host.querySelector(`#lb-t${n}s`).value = cfg[`t${n}Sprite`];
      host.querySelector(`#lb-t${n}font`).value = cfg[`t${n}Font`] || "Segoe UI";
      host.querySelector(`#lb-t${n}col`).value = cfg[`t${n}Color`] || "#ffffff";
      host.querySelector(`#lb-t${n}n`).textContent = cfg[`t${n}Asset`] || "Built-in";
      host.querySelector(`#lb-t${n}f`).onchange = () => {
        const f = host.querySelector(`#lb-t${n}f`).files[0];
        if (!f) return;
        const r = new FileReader();
        r.onload = async () => {
          const saved = await window.__TAURI__.core.invoke("upload_overlay_asset", { fileName: f.name, bytesB64: r.result });
          cfg[`t${n}Asset`] = saved;
          host.querySelector(`#lb-t${n}n`).textContent = saved;
          await persist(false);
        };
        r.readAsDataURL(f);
      };
      host.querySelector(`#lb-t${n}x`).onclick = async () => {
        cfg[`t${n}Asset`] = "";
        host.querySelector(`#lb-t${n}n`).textContent = "Built-in";
        await persist(false);
      };
    });

    async function persist(bumpSummon) {
      cfg.orientation = host.querySelector("#lb-orient").value;
      cfg.goalId = host.querySelector("#lb-goal").value;
      cfg.textSize = Math.max(10, parseInt(host.querySelector("#lb-tsize").value || "16", 10));
      cfg.staySec = Math.max(5, parseInt(host.querySelector("#lb-stay").value || "25", 10));
      cfg.speed = Math.max(20, parseInt(host.querySelector("#lb-speed").value || "140", 10));
      cfg.maxBuddies = Math.max(1, parseInt(host.querySelector("#lb-max").value || "20", 10));
      cfg.gifW = Math.max(28, parseInt(host.querySelector("#lb-gw").value || "72", 10));
      cfg.gifH = Math.max(28, parseInt(host.querySelector("#lb-gh").value || "72", 10));
      cfg.onGift = host.querySelector("#lb-ongift").checked;
      cfg.onFollow = host.querySelector("#lb-onfollow").checked;
      cfg.onGoal = host.querySelector("#lb-ongoal").checked;
      cfg.pinTop3 = host.querySelector("#lb-pintop3").checked;
      cfg.chatCmds = host.querySelector("#lb-cmds").checked;
      cfg.t1Coins = Math.max(0, parseInt(host.querySelector("#lb-t1c").value || "1", 10));
      cfg.t1Sprite = host.querySelector("#lb-t1s").value;
      cfg.t1Font = host.querySelector("#lb-t1font").value;
      cfg.t1Color = host.querySelector("#lb-t1col").value;
      [2, 3].forEach((n) => {
        cfg[`t${n}Coins`] = Math.max(0, parseInt(host.querySelector(`#lb-t${n}c`).value || "0", 10));
        cfg[`t${n}Sprite`] = host.querySelector(`#lb-t${n}s`).value;
        cfg[`t${n}Font`] = host.querySelector(`#lb-t${n}font`).value;
        cfg[`t${n}Color`] = host.querySelector(`#lb-t${n}col`).value;
      });
      if (bumpSummon) cfg.summonSeq = (cfg.summonSeq || 0) + 1;

      inst.settings = cfg;
      const c = structuredClone(currentSnap.config);
      const target = (c.overlay_canvas.addon_widgets || []).find((w) => w.id === inst.id);
      if (target) target.settings = structuredClone(cfg);
      const sc = (c.overlay_scenes || []).find((s) => s.name === c.active_overlay_scene);
      if (sc) {
        const sw = (sc.canvas.addon_widgets || []).find((w) => w.id === inst.id);
        if (sw) sw.settings = structuredClone(cfg);
      }
      await window.__TAURI__.core.invoke("save_config", { config: c, bannedWordsText: null });
    }

    host.querySelector("#lb-save").onclick = async () => {
      await persist(false);
      const b = host.querySelector("#lb-save");
      b.textContent = "Saved!";
      setTimeout(() => { b.textContent = "Save"; }, 1000);
    };
    host.querySelector("#lb-summon").onclick = async () => {
      await persist(true);
      const b = host.querySelector("#lb-summon");
      b.textContent = "Summoned!";
      setTimeout(() => { b.textContent = "Summon Buddy"; }, 1000);
    };
  });

  const buddies = new Map();
  const seenIds = new Set();
  let initialized = false;
  let lastSummon = null;
  let lastGoalDone = false;
  let rafOn = false;
  let liveCfg = { ...DEFAULTS };
  let liveStage = null;

  TTLAddons.registerWidgetType({
    type: "live_buddies",
    addonId: "live-buddies",
    name: "Live Buddies",
    maxInstances: 1,
    defaultSettings: { ...DEFAULTS },
    defaultBox: { x: 0, y: 1420, w: 1080, h: 240, has_bg: false, show_border: false, font_size: 16 },
    renderSettings(host) {
      host.innerHTML = `<div class="muted-hint">Configure triggers, tiers, and sprites in the <strong>Live Buddies</strong> Settings tab.</div>`;
    },
    renderOverlay(el, instance, data) {
      const cfg = { ...DEFAULTS, ...(instance.settings || {}) };
      liveCfg = cfg;
      el.style.background = "transparent";
      el.style.border = "none";
      el.style.zIndex = "50";
      el.style.overflow = "visible";
      let stage = el.querySelector(".lb-stage");
      if (!stage) {
        stage = document.createElement("div");
        stage.className = "lb-stage";
        stage.style.cssText = "position:relative;width:100%;height:100%;overflow:visible;";
        el.innerHTML = "";
        el.appendChild(stage);
      }
      liveStage = stage;
      const W = el.clientWidth || 1080;
      const H = el.clientHeight || 240;
      const gw = cfg.gifW || 72;
      const gh = cfg.gifH || 72;

      // Apply live style updates (textSize, gifW, gifH, tier font/color) to all existing buddies immediately
      buddies.forEach((b) => {
        const ti = tierInfo(cfg, b.coins || 1, b.pinned);
        b.lbl.style.fontSize = `${cfg.textSize || 16}px`;
        b.lbl.style.fontFamily = ti.font;
        b.lbl.style.color = ti.color;
        b.img.style.width = `${gw}px`;
        b.img.style.height = `${gh}px`;
        if (cfg.orientation !== "vertical" && !b.leaving) {
          const totalH = (b.node && b.node.offsetHeight) || (gh + (cfg.textSize || 16) + 10);
          b.y = Math.max(0, H - totalH - (b.yJitter || 0));
        }
      });

      function jumpAll() {
        const base = performance.now();
        let idx = 0;
        buddies.forEach((b) => {
          b.jumping = true;
          b.jumpAt = base + idx * 90;
          idx++;
        });
      }

      function spawnOrAct(user, coins, action, pinned) {
        const key = String(user || "Viewer").toLowerCase();
        const now = performance.now();
        let b = buddies.get(key);
        const ti = tierInfo(cfg, coins || 1, pinned);
        if (b) {
          b.expiresAt = now + cfg.staySec * 1000;
          b.leaving = false;
          if (pinned) b.pinned = true;
          b.lbl.style.color = ti.color;
          b.lbl.style.fontSize = `${cfg.textSize || 16}px`;
          b.lbl.style.fontFamily = ti.font;
          if (coins > b.coins) { b.coins = coins; b.img.src = ti.url; }
          if (action === "jump") { b.jumping = true; b.jumpAt = now; }
          if (action === "sit") { b.sitUntil = now + 5000; }
          if (action === "dance") { b.danceUntil = now + 6000; }
          return;
        }
        if (buddies.size >= (cfg.maxBuddies || 20)) return;
        const fromLeft = Math.random() < 0.5;
        const vert = cfg.orientation === "vertical";
        const node = document.createElement("div");
        node.style.cssText = "position:absolute;display:flex;flex-direction:column;align-items:center;pointer-events:none;will-change:transform;";
        const lbl = document.createElement("div");
        lbl.textContent = `@${user}`;
        lbl.style.cssText = `font-family:${ti.font};font-size:${cfg.textSize || 16}px;font-weight:800;color:${ti.color};text-shadow:0 2px 6px rgba(0,0,0,0.95);white-space:nowrap;margin-bottom:2px;`;
        const img = document.createElement("img");
        img.src = ti.url;
        img.style.cssText = `width:${gw}px;height:${gh}px;image-rendering:pixelated;object-fit:contain;`;
        node.appendChild(lbl);
        node.appendChild(img);
        stage.appendChild(node);

        const yJitter = Math.floor(Math.random() * 8);
        const estH = gh + (cfg.textSize || 16) + 10;
        const x = vert ? (Math.random() * Math.max(20, W - gw)) : (fromLeft ? 8 : Math.max(8, W - gw - 8));
        const y = vert ? (fromLeft ? 8 : Math.max(0, H - estH)) : Math.max(0, H - estH - yJitter);
        const target = vert ? (H * (0.15 + Math.random() * 0.7)) : (W * (0.12 + Math.random() * 0.76));
        buddies.set(key, {
          node, lbl, img, x, y, yJitter, target, exitSide: fromLeft ? 1 : -1,
          coins: coins || 1, pinned: !!pinned, expiresAt: now + cfg.staySec * 1000,
          leaving: false, jumping: action === "jump", jumpAt: now, sitUntil: 0,
          danceUntil: action === "dance" ? now + 6000 : 0, idleUntil: 0,
        });
      }

      if (lastSummon === null) lastSummon = Math.max(0, (cfg.summonSeq || 0) - 1);
      if ((cfg.summonSeq || 0) > lastSummon) {
        lastSummon = cfg.summonSeq;
        spawnOrAct(`TestBuddy_${cfg.summonSeq}`, cfg.t1Coins || 1, "jump", false);
      }

      const gifts = (data.stats && data.stats.pinned_gifts) || [];
      const chats = data.chat_feed || [];
      if (!initialized) {
        initialized = true;
        gifts.forEach((g) => seenIds.add(`g:${g.id}`));
        chats.forEach((c) => seenIds.add(`c:${c.id}`));
      } else {
        gifts.forEach((g) => {
          const k = `g:${g.id}`;
          if (!seenIds.has(k)) {
            seenIds.add(k);
            if (cfg.onGift) jumpAll();
            spawnOrAct(g.nickname, g.coins || 1, cfg.onGift ? "jump" : "", false);
          }
        });
        chats.forEach((c) => {
          const k = `c:${c.id}`;
          if (seenIds.has(k)) return;
          seenIds.add(k);
          if (c.kind === "follow") {
            if (cfg.onFollow) jumpAll();
            spawnOrAct(c.nickname, 1, cfg.onFollow ? "jump" : "", false);
          }
          if (c.kind === "chat" && cfg.chatCmds) {
            const txt = String(c.text || "").trim().toLowerCase();
            if (txt === "!jump") spawnOrAct(c.nickname, 1, "jump", false);
            else if (txt === "!sit") spawnOrAct(c.nickname, 1, "sit", false);
            else if (txt === "!dance") spawnOrAct(c.nickname, 1, "dance", false);
          }
        });
      }

      const notif = data.active_notification;
      if (notif && !seenIds.has(`n:${notif.id}`)) {
        seenIds.add(`n:${notif.id}`);
        if (notif.kind === "gift") {
          if (cfg.onGift) jumpAll();
          spawnOrAct(notif.name || "Donor", notif.coins || 1, cfg.onGift ? "jump" : "", false);
        } else if (notif.kind === "follow") {
          if (cfg.onFollow) jumpAll();
          spawnOrAct(notif.name || "Follower", 1, cfg.onFollow ? "jump" : "", false);
        } else if (notif.kind === "goal_reached" && cfg.onGoal) {
          buddies.forEach((b) => { b.danceUntil = performance.now() + 7000; });
        }
      }

      if (cfg.pinTop3 && data.stats && Array.isArray(data.stats.top_overall)) {
        const topKeys = new Set(data.stats.top_overall.slice(0, 3).map((u) => String(u.nickname || "").toLowerCase()));
        buddies.forEach((b, k) => { if (b.pinned && !topKeys.has(k)) b.pinned = false; });
        data.stats.top_overall.slice(0, 3).forEach((u) => { if (u.nickname) spawnOrAct(u.nickname, u.coins || 1, "", true); });
      }

      if (cfg.onGoal) {
        let cur = 0, tgt = 100;
        if (cfg.goalId === "goal" || !cfg.goalId) {
          const gt = data.goal?.goal_type || "followers";
          cur = gt === "coins" ? (data.stats?.total_coins || 0) : gt === "likes" ? (data.stats?.likes || 0) : (data.goal?.current_followers || 0);
          tgt = Math.max(1, data.goal?.follower_goal || 100);
        } else {
          const eg = ((data.overlay_canvas && data.overlay_canvas.extra_goals) || []).find((x) => `eg:${x.id}` === cfg.goalId);
          if (eg) {
            const gt = eg.goal_type || "coins";
            cur = gt === "coins" ? (data.stats?.total_coins || 0) : gt === "likes" ? (data.stats?.likes || 0) : gt === "followers" ? (data.goal?.current_followers || 0) : (eg.current || 0);
            tgt = Math.max(1, eg.target || 100);
          }
        }
        const done = cur >= tgt;
        if (done && !lastGoalDone) buddies.forEach((b) => { b.danceUntil = performance.now() + 7000; });
        lastGoalDone = done;
      }

      if (!rafOn) {
        rafOn = true;
        let prev = performance.now();
        function frame(now) {
          const dt = Math.min(0.05, (now - prev) / 1000);
          prev = now;
          const c = liveCfg;
          const vert = c.orientation === "vertical";
          const curW = (liveStage && liveStage.clientWidth) || 1080;
          const curH = (liveStage && liveStage.clientHeight) || 240;
          const curGw = c.gifW || 72;
          const curGh = c.gifH || 72;
          const spd = c.speed || 140;
          buddies.forEach((b, key) => {
            if (!b.pinned && !b.leaving && now > b.expiresAt) {
              b.leaving = true;
              b.idleUntil = 0;
              b.target = vert ? (b.exitSide > 0 ? curH + curGh + 20 : -curGh - 20) : (b.exitSide > 0 ? curW + curGw + 20 : -curGw - 20);
            }
            const sitting = now < b.sitUntil;
            const dancing = now < b.danceUntil;
            const idling = now < b.idleUntil;
            if (!sitting && (!idling || b.leaving)) {
              const pos = vert ? b.y : b.x;
              const diff = b.target - pos;
              if (Math.abs(diff) > 4) {
                const step = Math.sign(diff) * spd * dt;
                if (vert) b.y += step; else b.x += step;
                b.img.style.transform = `${diff < 0 ? "scaleX(-1)" : "scaleX(1)"} ${dancing ? `rotate(${Math.sin(now / 90) * 12}deg)` : ""}`;
              } else if (b.leaving) {
                b.node.remove();
                buddies.delete(key);
                return;
              } else {
                b.idleUntil = now + 1000 + Math.random() * 1800;
                b.target = vert ? (curH * (0.12 + Math.random() * 0.72)) : (curW * (0.1 + Math.random() * 0.78));
              }
            } else if (dancing) {
              b.img.style.transform = `rotate(${Math.sin(now / 90) * 12}deg)`;
            }
            let jy = dancing ? -Math.abs(Math.sin(now / 130)) * 16 : 0;
            if (b.jumping && now >= b.jumpAt) {
              const p = (now - b.jumpAt) / 480;
              if (p >= 1) b.jumping = false;
              else jy = -Math.sin(p * Math.PI) * Math.max(38, curGh * 0.6);
            }
            b.node.style.transform = `translate3d(${Math.round(b.x)}px, ${Math.round(b.y + jy)}px, 0)`;
          });
          requestAnimationFrame(frame);
        }
        requestAnimationFrame(frame);
      }
    },
  });
})();
