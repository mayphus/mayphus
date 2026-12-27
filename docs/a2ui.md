# Mayphus A2UI v1.0 Contract

Mayphus renders solar-themed **Swiss International Typographic Style** visual cards across web displays, Android, Pi 4 TV, Nexus 6P bare `fb0`, ESP32-S3, `mayphus.org`, and the YouTube Live overlay using a single **A2UI v1.0** `show_card` envelope.

## Swiss Visual Rules

1. **Zero decoration:** `border-radius: 0`, `box-shadow: none`, no frosted glass or filled gray cards. Circular shapes are reserved strictly for functional voice buttons and status indicators.
2. **1px hairline grids:** Separate sections, metrics, and list rows with `1px` rules instead of boxed containers.
3. **Rectilinear indicators:** Progress tracks are `2px` straight lines (`4px` in TV mode). Badges and buttons use crisp `1px` outlines or solid inverted fills.
4. **Structural typography:** Neo-grotesque sans (`Helvetica Neue`, `Helvetica`, CJK fallback) paired with uppercase tracked mono metadata and `tabular-nums` on every clock, timer, and metric.
5. **Solar Light / Dark theme:** Warm Swiss paper (`#F5F3EE`) from sunrise to sunset and deep charcoal (`#0C0D10`) at night, following Open-Meteo `sunrise`/`sunset` (`06:30–18:30` fallback). Overnight idle TV mode stays pure OLED `#000000`.
6. **Single functional accent:** One chromatic accent per surface (active persona `accent` or semantic alert red), deepened automatically in light mode for high contrast on paper.

## Envelope

```json
{
  "type": "show_card",
  "kind": "notice",
  "sticky": false,
  "ttlSecs": 30,
  "theme": "dark",
  "sun": { "sunrise": "06:54", "sunset": "17:06" },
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

Optional top-level card metadata (used by specialized renderers): `fireAtMs`, `countdown`, `fired`, `picture`, `weather`, `cardId`, `theme` (`"light" | "dark"`), `sun` (`{ sunrise, sunset }`).

## Producers & Renderers

- **Canonical builder & validator:** `ui/src/a2ui/` (`a2ui_surface`, `a2ui_components`, `build_*_surface`, `solar_theme_from_weather`, `art.rs`) — compiles with `--no-default-features` and reused by `cli`, `mcp`, `ports/android/jni`, and `ports/web` (`mayphus_core.wasm`).
- **Renderers:**
  - Web / Android / Pi 4 kiosk: `ui/assets/display_ui.html`
  - Public website (`mayphus.org`): `website/src/web/a2ui.ts` + `website/src/web/app.css`
  - Nexus 6P (bare-Linux `/dev/graphics/fb0`): `ports/nexus-6p/src/a2ui.rs`
  - ESP32-S3 (240×240 ST7789, native on-device): `ports/esp32/src/a2ui.rs`
  - YouTube Live overlay: `examples/youtube-live/overlay_feeder.py`
