# Cómo crear Addons para TTL Smart Companion

Los addons viven en `addons/<id-del-addon>/` con dos archivos: `addon.json` y `addon.js`.
Gracias a la Excepción de Addons en `LICENSE`, puedes publicar o cobrar tus addons bajo cualquier licencia.

## 1. Manifiesto `addon.json`

```json
{
  "id": "mi-addon",
  "name": "Mi Addon",
  "version": "1.0.0",
  "description": "Descripción corta",
  "author": "Tu Nombre",
  "script": "addon.js",
  "max_instances": 1
}
```

## 2. API `window.TTLAddons`

### Agregar un idioma (`registerLocale`)
```js
TTLAddons.registerLocale("pt-BR", "Português (BR)", {
  now_playing: "Tocando agora",
  start_live: "INICIAR LIVE",
});
```

### Agregar una pestaña en Opciones (`registerSettingsTab`)
```js
TTLAddons.registerSettingsTab("mi-tab", "Mi Pestaña", (hostEl, snap) => {
  hostEl.innerHTML = `<div class="s-card"><h3>Ajustes propios</h3></div>`;
});
```

### Agregar un widget al Overlay (`registerWidgetType`)
```js
TTLAddons.registerWidgetType({
  type: "mi_widget",
  addonId: "mi-addon",
  name: "Mi Widget",
  maxInstances: 1,
  defaultSettings: { texto: "Hola" },
  defaultBox: { x: 40, y: 1200, w: 400, h: 120, has_bg: true, show_border: false },
  renderSettings(hostEl, instance, saveOverlayCanvas) {
    hostEl.innerHTML = `<div class="muted-hint">Opciones en su propia pestaña</div>`;
  },
  renderOverlay(el, instance, stateData) {
    el.innerHTML = `<div class="card-inner">${instance.settings.texto}</div>`;
  },
});
```

### Agregar un tema de colores (`registerTheme`)
```js
TTLAddons.registerTheme("neon", "Tema Neón", {
  "--bg-app": "#0c0f16",
  "--accent-live": "#ff2a6d",
});
```
