# Mayphus A2UI v1.0 Contract

Mayphus renders pure `#000000` OLED **Swiss International Typographic Style** visual cards across web displays, Android, Pi 4 TV, Nexus 6P bare `fb0`, ESP32-S3, `mayphus.org`, and the YouTube Live overlay using a single **A2UI v1.0** `show_card` envelope.

## Swiss Visual Rules

1. **Zero decoration:** `border-radius: 0`, `box-shadow: none`, no frosted glass or filled gray cards. Circular shapes are reserved strictly for functional voice buttons and status indicators.
2. **1px hairline grids:** Separate sections, metrics, and list rows with `1px` rules instead of boxed containers.
3. **Rectilinear indicators:** Progress tracks are `2px` straight lines (`4px` in TV mode). Badges and buttons use crisp `1px` outlines or solid inverted fills.
4. **Structural typography:** Neo-grotesque sans (`Helvetica Neue`, `Helvetica`, CJK fallback) paired with uppercase tracked mono metadata and `tabular-nums` on every clock, timer, and metric.
5. **Pure OLED black (`#000000`):** Every display uses pure `#000000` background with crisp high-contrast ink; idle TV mode dims overnight.
6. **Single functional accent:** One chromatic accent per surface (active persona `accent` or semantic alert red).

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

Optional top-level card metadata (used by specialized renderers): `fireAtMs`, `countdown`, `fired`, `picture`, `weather`, `cardId` (for in-place updates), `layout` (`"split" | "backdrop"`), and `backdrop` (full-bleed dimmed background URL or SVG data URI rendered behind an OLED scrim on web/TV/Android and gracefully ignored on 240×240 ESP32).

## Producers & Renderers

- **Canonical builder & validator:** `stage/src/a2ui/` (`a2ui_surface`, `a2ui_components`, `build_*_surface`, `art.rs`) + zero-dep parser `stage/a2ui-parse/` — compiles with `--no-default-features` and reused by `cli`, `mcp`, `ports/android/jni`, `ports/esp32`, and `ports/web` (`mayphus_core.wasm`).
- **Renderers:**
  - Web / Android / Pi 4 kiosk: `stage/assets/display_ui.html`
  - Public website (`mayphus.org`): `website/src/web/a2ui.ts` + `website/src/web/app.css`
  - ESP32-S3 (240×240 ST7789, native on-device): `ports/esp32/src/a2ui.rs` (using `stage/a2ui-parse/`)
  - YouTube Live overlay: `examples/youtube-live/overlay_feeder.py`
