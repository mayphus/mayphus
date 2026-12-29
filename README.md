# Mayphus

Self-hosted Rust voice assistant turning old hardware into one peer mesh with shared memory, voices, and `#000000` screens.

[47s Demo](https://youtu.be/GDTcG_DKajM) · [Live Sandbox](https://mayphus.org) · [Architecture](docs/architecture.md) · [Hardware Ports](docs/ports.md) · [Card Format](docs/a2ui.md) · [Deploy](docs/deploy.md) · [MIT License](LICENSE)

[![Watch the 47-second Mayphus demo on YouTube](https://img.youtube.com/vi/GDTcG_DKajM/maxresdefault.jpg)](https://youtu.be/GDTcG_DKajM)

*Unedited 47s clip: Echo Dot 2 + Mi 8 + ESP32-S3 syncing live cards → SO-101 arm wave (MCP) → desk lamp off (Home Assistant) → Twinkle, Twinkle, Little Star on the Pi 4 TV.*

## Highlights

- **Room voice with barge-in:** Interrupt mid-sentence; multiple Echo Dots elect the closest speaker over LAN UDP.
- **Broadcast `#000000` cards:** Fast visual director broadcasts live cards, photos, and backdrops to every connected screen while talking (dimmed clock when idle).
- **Devices, triggers & TV:** Home Assistant, custom local MCP servers (e.g., SO-101 arm), layered sensory triggers (L0 reflexes + rolling timeline agent attention loop), and Pi 4 `mpv` playback (resume, HDMI CEC, voice ducking, starry Now Playing screen).
- **Shared memory & voices:** SQLite notes sync peer-to-peer with time decay; switch personas/voices house-wide (TARS, JARVIS, HAL 9000, or neutral default).
- **Bidirectional MCP:** Calls external MCP servers and exposes `mayphus mcp` for Claude Desktop, Cursor, and other clients.

## Hardware Targets

| Target | Role | How It Runs |
| --- | --- | --- |
| **Linux Node** ([core/](core/), [cli/](cli/)) | Full peer | Rust daemon, SQLite memory, sync, MCP tools (`x86_64` / `arm64`) |
| **Echo Dot 2** ([ports/echo-dot/](ports/echo-dot/)) | Full peer | Fire OS stopped; `116 KB` C/NEON 7-mic DSP + AEC + KWS + Rust wake arb (`512 MB RAM`) |
| **Raspberry Pi 4** ([media/](media/), [ops/](ops/)) | Full peer | Fullscreen HDMI canvas + `mpv` + HDMI CEC + voice ducking |
| **Android** ([ports/android/](ports/android/)) | Full peer | Rust JNI + Java shell (no Gradle): Mi 8 headless (incl. cellular calls/SMS), phone, and Android TV |
| **SIP Desk Phone** ([ports/sip/](ports/sip/)) | Bridge | Zero-Asterisk pure-Rust LAN SIP+RTP server connecting VoIP handsets over `/voice/stream` |
| **Nexus 6P** ([ports/nexus-6p/](ports/nexus-6p/)) | Thin client | Android stopped; `3.3 MB` Rust daemon on `/dev/graphics/fb0` (2560×1440 OLED), `tinyalsa`, 45–60% charge cap |
| **ESP32-S3 Cube** ([ports/esp32/](ports/esp32/)) | Thin client | WebSocket + native on-device 240×240 SPI DMA card renderer |
| **Browser WASM** ([ports/web/](ports/web/)) | Sandbox | `652 KB` Rust core, tool modules, and card builders compiled to `wasm32` ([mayphus.org](https://mayphus.org)) |

## Architecture

```text
   ┌───────────┐   ┌───────────┐   ┌───────────┐   ┌───────────┐
   │Linux Node │◄─►│  Pi 4 TV  │◄─►│Echo Dot 2 │◄─►│  Android  │
   │  (core)   │   │  (core)   │   │  (core)   │   │  (core)   │
   └─────┬─────┘   └─────┬─────┘   └─────┬─────┘   └─────┬─────┘
         └───────────────┴──── /mesh/ws ─┴───────────────┘
                   sync · tool routing · LAN UDP wake arb

   Thin clients (/voice/stream + /mesh/ws): Nexus 6P · ESP32-S3
   Optional MCP side door: `mayphus mcp`
```

No central master: full peers run the same Rust core, and every screen renders the same declarative JSON card format ([docs/a2ui.md](docs/a2ui.md)).

## Local, Cloud, and Rough Edges

- **Local:** 7-mic DSP, AEC, wake word, UDP arbitration, SQLite memory/sync, rendering, `mpv`, HDMI CEC, and Home Assistant/MCP routing.
- **API:** Realtime voice uses Gemini Live or Qwen Realtime; text/tool turns and dynamic cards use Gemini or any OpenAI-compatible endpoint (incl. local Ollama/vLLM).
- **Rough / experimental:** Timers and navigation exist in code and pass basic tests, but aren't relied on day-to-day yet.

## Credits

Built with [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), [DTLN-aec](https://github.com/breizhn/DTLN-aec), [tinyalsa](https://github.com/tinyalsa/tinyalsa), and [ab_glyph](https://github.com/alexheretic/ab-glyph).
