# Mayphus

> *Quiet by default. Voice-first. Edge-autonomous.*

Mayphus is a local-first personal AI agent core written in Rust that unifies repurposed home hardware into a single mesh — from an x86 Linux hub and Raspberry Pi 4 TV kiosk to a rooted Echo Dot 2 running custom C/NEON 7-mic far-field DSP, a bare-Linux Nexus 6P driving `/dev/graphics/fb0` directly with Android stopped, an ESP32-S3 voice cube, and lightweight Android APKs.

## Why Mayphus?

- **Screens stay `#000000` black until something matters.** No cluttered dashboards, ads, or notification chrome — just calm typography, live timers, photos, and minimal status indicators.
- **One agent core, thin hardware shells.** Voice `delegate`, REST, CLI, and MCP all route through `core/src/agent/`. No duplicated agent loops across devices.
- **Repurpose hardware you already own.** A 2016 Echo Dot 2 (512 MB RAM), a 2015 Nexus 6P OLED phone, a Raspberry Pi 4, and a $15 ESP32-S3 all speak the same WebSocket and A2UI v1.0 contracts.
- **Local-first & interoperable.** SQLite living memory, tombstone LWW peer sync, symmetric MCP client/server, and support for Gemini Live, Qwen Realtime, and OpenAI-compatible LLMs.

## Architecture

```text
                    External Agents (Claude Desktop / Cursor / CrewAI)
                                       │ stdio JSON-RPC (`mayphus mcp`)
                                       ▼
┌────────────────────────────────────────────────────────────────────────────┐
│                      Hub Node (`mayphus`, core/ + cli/)                    │
│  Unified Agent Core · SQLite Living Memory (Ebbinghaus + FTS5) · LWW Sync  │
│  Realtime Voice (Gemini Live / Qwen) · Visual Director · MCP Client/Server │
└───────┬─────────────┬─────────────┬──────────────┬─────────────┬───────────┘
        │ /voice/stream & /mesh/ws  │              │             │
        ▼             ▼             ▼              ▼             ▼
   Echo Dot 2     Nexus 6P       Pi 4 TV      ESP32-S3       Android APKs
   (C/NEON DSP)   (bare fb0)    (HDMI + mpv)  (240×240 SPI)  (Mi 8 / Phone / TV)
```

## Hardware Fleet

| Device | Stack | What Runs on It | Port |
| :--- | :--- | :--- | :--- |
| **Linux Hub** | `x86_64` / `arm64`, Rust (`mayphus-cli`) | Unified agent loop, tiered SQLite memory & sleep-time consolidation, LWW sync, Home Assistant & MCP client/server | [core/](core/) · [cli/](cli/) |
| **Echo Dot 2 (`RS03QR`)** | ARMv7, 512 MB RAM, Fire OS daemons killed | Pure-C + ARMv7 NEON 7-mic far-field DSP (`9-ch PBFDAF` + `6-beam Delay-and-Sum` + `180 Hz HPF` + INT8 `DTLN-aec-256` + switchable 6-beam parallel `pryon` / `sherpa` KWS), LED ring, buttons | [ports/echo-dot/](ports/echo-dot/) |
| **Nexus 6P (`angler`)** | Bare-Linux `aarch64`, Zygote/SurfaceFlinger/AudioServer/Telephony stopped | Single ~3.2 MB Rust daemon driving double-buffered `/dev/graphics/fb0` (`1440×2560` `#000000` OLED, `Roboto` + CJK fallback), threaded `libtinyalsa.so` stereo speakers + mic, `evdev` touch/proximity/fingerprint/buttons, RGB LED, 45–60% Li-Po charge-cap guard | [ports/nexus-6p/](ports/nexus-6p/) |
| **Raspberry Pi 4** | Linux HDMI kiosk + `mpv` | Fullscreen `#000000` A2UI display, `mpv` playback with progress resume & next-episode tracking, HDMI CEC power control, automatic media ducking | [media/](media/) · [ops/](ops/) |
| **ESP32-S3 Cube** | 16 MB Flash / 8 MB PSRAM, `240×240` ST7789 | Standalone thin client over `ws://`/`wss://`, native on-device A2UI v1.0 rendering (CJK+Latin font, JPEG/PNG decoding, local countdowns) over 40 MHz SPI DMA | [ports/esp32/](ports/esp32/) |
| **Android (`appliance` / `phone` / `tv`)** | Shared Rust JNI (`libmayphus_android.so`) + Java, `aapt2`/`javac`/`d8` (no Gradle) | 3 APK flavors: headless Xiaomi Mi 8 appliance, non-root phone app, and Android TV Leanback app | [ports/android/](ports/android/) |

## Key Technical Highlights

- **Realtime Duplex Voice ([voice/](voice/))** — Gemini Live and Qwen Realtime streaming with barge-in, automatic media ducking, a lean ≤ 12-tool default voice surface, cached server TTS, and hard-coded quiet-hours (`23:00–06:00`) / active-call speaker safety gates.
- **Tiered Living Memory ([core/src/store/](core/src/store/))** — SQLite-backed memory with Ebbinghaus decay, FTS5 full-text search, tombstone LWW sync across `memories`, `messages`, and `timers`, and sleep-time consolidation.
- **Dual-Channel A2UI v1.0 ([ui/](ui/), [docs/a2ui.md](docs/a2ui.md))** — An async Visual Director launches early at `tts_start` so `#000000` cards, diagrams, and real photos appear *while* speech is still streaming. One declarative JSON envelope renders across web, Pi 4, Android, Nexus 6P `fb0`, and ESP32-S3.
- **Fleet-Wide Personas ([personas/](personas/))** — 9 git-tracked JSON personas (`default`, `jarvis`, `tars`, `baymax`, `her`, `glados`, `hal9000`, `moss`, `shaniu`) with live voice switching, mood/parameter tuning, and procedural standby art synced across every node.
- **Symmetric MCP ([mcp/](mcp/))** — Connects outbound to MCP servers (stdio & HTTP/SSE) and exposes the whole home fleet (`mayphus_ask`, `mayphus_memory`, `mayphus_timers`, `mayphus_display`, `mayphus_persona`, `mayphus_nodes`, `mayphus_tool_call`) to any MCP client via `mayphus mcp`.

## Quickstart

Run a local hub node in under a minute:

```sh
cargo run -p mayphus-cli -- init   # creates ~/.mayphus/node.env
set -a && . ~/.mayphus/node.env && set +a
cargo run -p mayphus-cli           # starts node daemon on :9123
```

Then:

- Open `http://127.0.0.1:9123/display` for the `#000000` A2UI canvas.
- Run a task from the CLI: `cargo run -p mayphus-cli -- ask "Set a 5 minute tea timer"`
- Connect Claude Desktop, Cursor, CrewAI, or Antigravity via stdio MCP:

```json
{
  "mcpServers": {
    "mayphus": {
      "command": "mayphus",
      "args": ["mcp"],
      "env": {
        "MAYPHUS_STATUS_URL": "http://127.0.0.1:9123"
      }
    }
  }
}
```

## Workspace Layout

- `core/` (`mayphus`) — Personal agent loop, living memory, peer mesh & LWW sync, shared `NodeClient`, config, personas, safety gates
- `skills/` (`mayphus-skills`) — Built-in pluggable skills (`timers`, `weather`, `navigation`)
- `voice/` (`mayphus-voice`) — Realtime duplex voice (Gemini Live / Qwen Realtime), barge-in, ducking, cached TTS
- `ui/` (`mayphus-ui`) — A2UI v1.0 builders/art, async Visual Director, standby clock, photo cache, embedded `/display` web UI (feature-gated)
- `mcp/` (`mayphus-mcp`) — Symmetric MCP client (stdio + HTTP/SSE) and stdio MCP server (`mayphus mcp`)
- `media/` (`mayphus-media`) — `mpv` playback, library indexing, progress resume, HDMI CEC, Stage yield/auto-resume
- `cli/` (`mayphus-cli`) — Lean `mayphus` binary assembling crates by feature (`web-ui`, `mcp`, `media`, `edge`)
- `personas/` — Shared fleet-wide persona JSON catalog
- `ports/` — Hardware ports (`echo-dot/`, `nexus-6p/`, `esp32/`, `android/`)
- `ops/` — Parameterized deploy, backup, shared ADB helpers, Pi 4 kiosk, and hardware-in-the-loop verification

## Docs & Acknowledgments

[Architecture](docs/architecture.md) · [A2UI v1.0](docs/a2ui.md) · [Ports](docs/ports.md) · [Deploy & Security](docs/deploy.md) · [License](LICENSE)

Built with gratitude for [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), [DTLN-aec](https://github.com/breizhn/DTLN-aec), [tinyalsa](https://github.com/tinyalsa/tinyalsa), and [ab_glyph](https://github.com/alexheretic/ab-glyph).
