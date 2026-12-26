# Mayphus A2UI v1.0 Contract

Mayphus renders `#000000` visual cards across web displays, Android, ESP32-S3, and the YouTube Live overlay using a single **A2UI v1.0** `show_card` envelope.

## Envelope

```json
{
  "type": "show_card",
  "kind": "notice",
  "sticky": false,
  "ttlSecs": 30,
  "a2ui": {
    "version": "1.0",
    "createSurface": {
      "surfaceId": "main",
      "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
      "dataModel": {
        "accent": "#3B82F6"
      },
      "components": [
        { "id": "root", "component": "Column", "gap": "md", "children": ["title"] },
        { "id": "title", "component": "Text", "variant": "h1", "text": "Hello" }
      ]
    }
  }
}
```

Dismissal frame:

```json
{ "type": "clear_card" }
```

## Supported Components

- **Layout:** `Column` (`children`, `gap`, optional `align`: `"center" | "end"`), `Row` (`children`, `gap`, `wrap`, optional `align`)
- **Typography:** `Text` (`text`, `variant`: `"hero" | "h1" | "h2" | "body" | "caption"`, optional `color`)
- **Data & status:** `Badge` (`text`, `color`), `Metric` (`value`, `label`, optional `color`), `ListItem` (`title`, optional `subtitle`, `trailing`, `badge`, `color`), `Progress` (`label`, `value` 0–100, optional `color`), `Divider`
- **Media:** `Image` (`url`, optional `alt`), `Svg` (sanitized inline `<svg>`)
- **Interaction:** `Button` (`label`, `variant`, `action`: `{ name, context }`)

Optional top-level card metadata (used by specialized renderers): `fireAtMs`, `countdown`, `fired`, `picture`, `weather`, `cardId`.

## Producers & Renderers

- **Canonical builder & validator:** `ui/src/a2ui/` (`a2ui_surface`, `a2ui_components`, `build_*_surface`, `art.rs`) — compiles with `--no-default-features` and reused by `cli`, `mcp`, and `ports/android/jni`.
- **Renderers:**
  - Web / Android / Pi 4 kiosk: `ui/assets/display_ui.html`
  - ESP32-S3 (240×240 ST7789, native on-device): `ports/esp32/src/a2ui.rs`
  - YouTube Live overlay: `examples/youtube-live/overlay_feeder.py`
