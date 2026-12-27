# Mayphus

> *A local-first Rust personal AI agent core that turns repurposed home hardware into one quiet, voice-first mesh.*

[Live Browser Demo (643 KB Rust → WASM)](https://mayphus.org) · [Architecture](docs/architecture.md) · [A2UI v1.0](docs/a2ui.md) · [Hardware Ports](docs/ports.md) · [MIT License](LICENSE)

Smart speakers are locked-down ad boxes, old OLED phones sit in drawers, voice assistants forget context across rooms, and home dashboards accumulate notification chrome. Mayphus replaces them with one Rust agent core, one declarative UI contract (`A2UI v1.0`), and thin hardware shells — from a 2016 Echo Dot 2 running `116 KB` of custom C/NEON 7-mic far-field DSP with Fire OS daemons killed to a 2015 Nexus 6P driving `/dev/graphics/fb0` directly with Android stopped.

<!-- Media slot: add real fleet photo or demo clip here before posting to HN -->

## System Topology

```text
                External MCP Clients (Claude Desktop / Cursor / CrewAI)
                                    │ stdio JSON-RPC (`mayphus mcp`)
                                    ▼
┌────────────────────────────────────────────────────────────────────────────┐
│                   Hub Node (`mayphus`, core/ + cli/)                       │
│  Unified Agent Core · SQLite Living Memory (Ebbinghaus + FTS5) · LWW Sync  │
│  Realtime Voice (Gemini Live / Qwen) · Visual Director · MCP Client/Server │
└───────┬──────────────┬──────────────┬──────────────┬──────────────┬────────┘
        │ /voice/stream & /mesh/ws · A2UI v1.0 · UDP 239.255.91.23:9124 wake arb
        ▼              ▼              ▼              ▼              ▼
   Echo Dot 2      Nexus 6P        Pi 4 TV       ESP32-S3      Android APKs
   (C/NEON DSP)    (bare fb0)    (HDMI + mpv)   (240×240 SPI)  (Mi 8/Phone/TV)

   [Isolated public sandbox]  Browser WASM on https://mayphus.org
                              643 KB `core` + `skills` + `ui` (no home mesh link)
```

## Hardware Fleet

Every target compiles from or speaks the same WebSocket (`/voice/stream`, `/mesh/ws`) and `A2UI v1.0` contracts.

| Device | Stack | What Runs on It | Port |
| :--- | :--- | :--- | :--- |
| **Linux Hub (`pb62`)** | `x86_64` / `arm64`, Rust (`mayphus-cli`) | Unified agent loop, SQLite living memory + FTS5 + sleep-time consolidation, tombstone LWW sync, Home Assistant & symmetric MCP | [core/](core/) · [cli/](cli/) |
| **Echo Dot 2 (`RS03QR`, 2016)** | ARMv7, 512 MB RAM, Fire OS daemons killed | `116 KB` pure-C + ARMv7 NEON 7-mic far-field DSP (`9-ch PBFDAF`, 6-beam Delay-and-Sum on 34 mm ring, 180 Hz 4th-order HPF, INT8 `DTLN-aec-256`, switchable 6-beam parallel Pryon / `sherpa-onnx` Zipformer KWS) + Rust edge bridge with UDP multicast wake arbitration | [ports/echo-dot/](ports/echo-dot/) |
| **Nexus 6P (`angler`, 2015)** | Bare-Linux `aarch64`, Android stopped (`Zygote`, `SurfaceFlinger`, `AudioServer`, `Telephony`) | Single `3.3 MB` Rust daemon driving double-buffered landscape `2560×1440` `/dev/graphics/fb0` OLED with solar auto theme, threaded `libtinyalsa.so` stereo speakers + mic, `evdev` touch/proximity/fingerprint/buttons, breathing RGB LED, 45–60% Li-Po charge-cap guard | [ports/nexus-6p/](ports/nexus-6p/) |
| **Raspberry Pi 4** | Linux HDMI kiosk + `mpv` | Fullscreen solar/OLED A2UI display (`#000000` overnight idle), `mpv` library playback with progress resume & next-episode tracking, HDMI CEC power control, Stage yield/auto-resume, automatic voice ducking | [media/](media/) · [ops/](ops/) |
| **ESP32-S3 Cube** | 16 MB Flash / 8 MB PSRAM, `240×240` ST7789 | Standalone thin client over `ws://`/`wss://`, native on-device A2UI v1.0 RGB565 renderer streaming 8-row internal-SRAM DMA bands over 40 MHz SPI, 10 KB dedicated Latin TTF + CJK bitmap font, JPEG/PNG decode, solar theme, local countdowns | [ports/esp32/](ports/esp32/) |
| **Android (`appliance` / `phone` / `tv`)** | Shared Rust JNI (`libmayphus_android.so`, `arm64-v8a`) + Java, `aapt2`/`javac`/`d8`/`apksigner` (no Gradle) | 3 APK flavors: headless Xiaomi Mi 8 appliance, non-root phone app, and Android TV Leanback app | [ports/android/](ports/android/) |
| **Browser WASM (`mayphus.org`)** | `643 KB` `wasm32-unknown-unknown` release build | Exact same `core`, `skills`, and `ui` Rust crates (`default-features = false`) running as an isolated public sandbox with zero connection to private home hardware | [ports/web/](ports/web/) |

## How It Works

### One Agent Core, Lean Voice Surface
Voice `delegate`, `POST /api/agent`, `mayphus ask`, and MCP `mayphus_ask` all execute through `core/src/agent/`. There are no duplicated agent loops in platform shells or voice handlers. Default realtime voice sessions keep the tool surface lean (≤ 12 tools) and delegate multi-step or smart-home operations to the unified agent loop.

### 7-Mic Far-Field DSP & Multi-Room Wake Arbitration
On the Echo Dot 2, Amazon daemons are stopped and replaced by `mayphus-echo-audio` (`116 KB` C/NEON binary): `9-ch PBFDAF`, 6-beam Delay-and-Sum beamforming across the 34 mm mic array, a 180 Hz 4th-order high-pass filter on the silent path, INT8 `DTLN-aec-256` acoustic echo cancellation, and switchable 6-beam parallel `libpryon.so` or `sherpa-onnx` Zipformer wake-word detection. Multiple speakers arbitrate wakes over LAN UDP multicast (`239.255.91.23:9124`) using a `220 ms` pre-AGC RMS election, active-session suppression, and a `1500 ms` post-win preemption grace window so two rooms do not answer the same utterance.

### Tiered Ebbinghaus Living Memory & Tombstone LWW Sync
Memory lives in SQLite across three tiers (`working`, `profile`, `preference`) with exponential decay `strength * exp(-dt / tau)` where `tau` scales `10 → 30 → 90 → 180 → 730 days` with recall hits. Retrieval uses SQLite FTS5 BM25 ranking with `LIKE` fallback. Peers sync only three primitives — `memories`, `messages`, and `timers` — using tombstone-based LWW merge. Sleep-time consolidation runs during quiet hours (`23:00–06:00`).

### Dual-Channel Solar Swiss A2UI v1.0
One declarative JSON envelope (`createSurface` + flat component list, [docs/a2ui.md](docs/a2ui.md)) drives five renderers: Web/Kiosk HTML, `mayphus.org`, Nexus 6P bare `fb0`, ESP32-S3 `240×240` ST7789, and the YouTube Live overlay. The layout follows Swiss International Typographic Style (`0px` radius, `1px` hairline grids, `tabular-nums`, single functional accent) with solar auto light/dark theming tied to Open-Meteo sunrise/sunset and `#000000` overnight OLED idle. An async Visual Director launches early at `tts_start` via a fast JSON LLM call so cards and photos appear *while* speech is still streaming.

### Hard-Coded Output Safety Gates & Fleet Personas
Speaker safety gates live in Rust (`core/src/prompt.rs`), not just system prompts: non-urgent audio redirects to the display during quiet hours (`23:00–06:00`) and whenever a phone call is active. Nine git-tracked JSON personas (`default`, `jarvis`, `tars`, `baymax`, `her`, `glados`, `hal9000`, `moss`, `shaniu`) sync live voice, tunable traits, and procedural standby art across every node.

### Symmetric MCP
The hub connects outbound to external MCP servers over stdio and HTTP/SSE while `mayphus mcp` exposes the home fleet over stdio JSON-RPC (`mayphus_ask`, `mayphus_memory`, `mayphus_timers`, `mayphus_display`, `mayphus_persona`, `mayphus_nodes`, `mayphus_tool_call`) to Claude Desktop, Cursor, CrewAI, or Antigravity.

## What Runs Locally vs. What Uses an API

| Runs 100% Locally | Uses a Pluggable API |
| :--- | :--- |
| Agent loop, tool routing, `NodeStore` SQLite + FTS5 living memory, Ebbinghaus decay, timers & alarms | Full-duplex realtime voice audio (Gemini Live or Qwen Realtime) |
| Peer mesh WebSocket sync (LWW across `memories`, `messages`, `timers`) | Text/tool LLM turns (Gemini or any OpenAI-compatible endpoint, including local Ollama/vLLM) |
| Echo Dot 2 7-mic C/NEON DSP, AEC, wake-word, and UDP multicast wake arbitration | Optional web search & real photo lookup (Wikipedia / DashScope) |
| Nexus 6P `fb0` OLED, `tinyalsa` audio, `evdev` input, RGB LED, charge-cap guard | Open-Meteo weather & sunrise/sunset geocoding (cached locally) |
| ESP32-S3 A2UI v1.0 renderer, Pi 4 `mpv` + HDMI CEC, safety gates, quiet hours | `mayphus.org` public demo uses free-tier Workers AI or client-side BYOK in `localStorage` |

We keep duplex voice on Gemini Live / Qwen Realtime today because local end-to-end speech-to-speech latency and barge-in quality are not yet competitive on 512 MB–4 GB edge boxes.

## Quickstart

No special hardware required. You can try the compiled `core` + `skills` + `ui` crates right now in your browser at **[mayphus.org](https://mayphus.org)**, or run a local hub node in under a minute:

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
- `ports/` — Hardware & web ports (`echo-dot/`, `nexus-6p/`, `esp32/`, `android/`, `web/`)
- `ops/` — Parameterized deploy, backup, shared ADB helpers, Pi 4 kiosk, and hardware-in-the-loop verification

## Docs & Acknowledgments

[Architecture](docs/architecture.md) · [A2UI v1.0](docs/a2ui.md) · [Ports](docs/ports.md) · [Deploy & Security](docs/deploy.md) · [License](LICENSE)

Built with gratitude for [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), [DTLN-aec](https://github.com/breizhn/DTLN-aec), [tinyalsa](https://github.com/tinyalsa/tinyalsa), and [ab_glyph](https://github.com/alexheretic/ab-glyph).
