# Creating Addons for TTL Smart Companion

Addons live in `addons/<addon-id>/` and consist of `addon.json` + `addon.js`.
Under the project's GPLv3 Addon Exception, third-party addons using `window.TTLAddons` can be distributed under any license (including commercial/paid).

## 1. `addon.json` Manifest

```json
{
  "id": "my-addon",
  "name": "My Addon",
  "version": "1.0.0",
  "description": "What it does",
  "author": "Your Name",
  "script": "addon.js",
  "max_instances": 1
}
```

## 2. `window.TTLAddons` JavaScript API

### Add a Language (`registerLocale`)
```js
TTLAddons.registerLocale("fr", "Français", {
  now_playing: "Lecture en cours",
  start_live: "DÉMARRER",
});
```

### Add a Settings Tab (`registerSettingsTab`)
```js
TTLAddons.registerSettingsTab("my-tab", "My Tab", (hostEl, snap) => {
  hostEl.innerHTML = `<div class="s-card"><h3>My Settings</h3></div>`;
});
```

### Add an Overlay Widget (`registerWidgetType`)
```js
TTLAddons.registerWidgetType({
  type: "my_widget",
  addonId: "my-addon",
  name: "My Widget",
  maxInstances: 1,
  defaultSettings: { text: "Hello" },
  defaultBox: { x: 40, y: 1200, w: 400, h: 120, has_bg: true, show_border: false },
  renderSettings(hostEl, instance, saveOverlayCanvas) {
    hostEl.innerHTML = `<div class="muted-hint">Custom panel settings</div>`;
  },
  renderOverlay(el, instance, stateData) {
    el.innerHTML = `<div class="card-inner">${instance.settings.text}</div>`;
  },
});
```

### Add a Theme Mod (`registerTheme`)
```js
TTLAddons.registerTheme("cyber", "Cyber Theme", {
  "--bg-app": "#0c0f16",
  "--accent-live": "#ff2a6d",
});
```
