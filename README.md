# Mayphus

I built a self-hosted voice assistant in Rust so I could turn a pile of old hardware—a 2016 Echo Dot, a 2015 Nexus 6P, a Raspberry Pi 4, an old Android phone, and a tiny ESP32-S3 board—into one unified system that shares memory, voices, and screens.

[Watch 47s Demo](https://youtu.be/GDTcG_DKajM) · [Architecture](docs/architecture.md) · [Hardware Ports](docs/ports.md) · [Card Format](docs/a2ui.md) · [MIT License](LICENSE)

[![Watch the 47-second Mayphus demo on YouTube](https://img.youtube.com/vi/GDTcG_DKajM/maxresdefault.jpg)](https://youtu.be/GDTcG_DKajM)

*47-second unedited clip: talking to a repurposed 2016 Echo Dot 2 while an old Xiaomi Mi 8 and a 240×240 ESP32-S3 Cube update live `#000000` cards in sync (Jupiter → bedtime lullabies → Twinkle, Twinkle, Little Star), waving an SO-101 robotic arm via MCP, turning off the desk lamp through Home Assistant, and playing Twinkle, Twinkle, Little Star on the Raspberry Pi 4 living room TV with a starry Now Playing screen.*

## What It Actually Does

- **Voice from any room, with barge-in:** Talk naturally to a repurposed Echo Dot (Amazon software stopped) or tap a screen, and interrupt mid-sentence. When multiple Echo Dots hear the wake word, they arbitrate over LAN UDP so only the closest one answers.
- **Live cards across all screens while it talks:** As the assistant speaks, a fast visual director broadcasts `#000000` OLED cards (metrics, real photos, or dimmed full-bleed backdrops) to every connected screen (TV, desk phone, ESP32) at once—no "show on screen" command needed. Idle screens drop back to a calm pure-black clock (dimmed overnight on the TV).
- **Smart home, MCP devices & local TV playback:** Control lights and switches through Home Assistant or any custom local stdio/HTTP MCP server (like the SO-101 robotic arm in the demo). Play local video or music on the Raspberry Pi 4 via `mpv`, with progress resume, HDMI CEC TV power, voice ducking, and a starry Now Playing backdrop for audio.
- **Shared memory & voices across devices:** Notes live in SQLite and sync across nodes, with unused details fading out over time instead of dumping full chat history into prompts. Personas and voices (e.g., TARS, JARVIS, HAL 9000, or a plain neutral default) switch across the whole house at once.
- **MCP in both directions:** Works as an MCP client (calling Home Assistant or custom hardware servers) and optionally as a stdio MCP server (`mayphus mcp`) so Claude Desktop, Cursor, or another client can read memory, push cards to a screen, or call home tools.

## Hardware It Runs On

- **Linux Node** ([core/](core/), [cli/](cli/)) — Any always-on `x86_64` or `arm64` peer running the same Rust core, SQLite memory, peer sync, Home Assistant/MCP tools, and voice sessions.
- **Echo Dot 2 (2016, 512 MB RAM)** ([ports/echo-dot/](ports/echo-dot/)) — Full mesh peer with Amazon Fire OS daemons stopped and replaced by a `116 KB` C/NEON audio front-end (7-mic beamforming, echo cancellation, wake-word detection) plus a Rust bridge for multi-room wake arbitration.
- **Nexus 6P (2015)** ([ports/nexus-6p/](ports/nexus-6p/)) — Thin client that attaches to any peer, with Android stopped (`Zygote`, `SurfaceFlinger`, `AudioServer` off). A single `3.3 MB` Rust daemon writes straight to `/dev/graphics/fb0` (2560×1440 OLED), drives stereo speakers/mic via `tinyalsa`, reads touch/buttons via `evdev`, and caps battery charging at 45–60% so an old plugged-in phone doesn't swell.
- **Raspberry Pi 4** ([media/](media/), [ops/](ops/)) — Full mesh peer running a fullscreen HDMI display + `mpv` local media player with progress resume, HDMI CEC TV power, and voice ducking.
- **ESP32-S3 Cube** ([ports/esp32/](ports/esp32/)) — Standalone 240×240 thin client that attaches to any peer over WebSocket and renders the same JSON cards natively on-device over SPI DMA.
- **Android APKs** ([ports/android/](ports/android/)) — Full mesh peer sharing the Rust JNI core + thin Java shell built directly with `aapt2`/`javac`/`d8` (no Gradle) in 3 flavors: headless appliance (Mi 8), normal non-root phone app, and Android TV.
- **Browser WASM** ([ports/web/](ports/web/)) — The same Rust core, skills, and card builders compiled to a `643 KB` WebAssembly binary for standalone browser sandboxes.

## How It Fits Together

```text
   ┌───────────┐   ┌───────────┐   ┌───────────┐   ┌───────────┐
   │Linux Node │◄─►│  Pi 4 TV  │◄─►│Echo Dot 2 │◄─►│  Android  │
   │  (core)   │   │  (core)   │   │  (core)   │   │  (core)   │
   └─────┬─────┘   └─────┬─────┘   └─────┬─────┘   └─────┬─────┘
         └───────────────┴──── /mesh/ws ─┴───────────────┘
                   sync · tool routing · LAN UDP wake arb

   Thin clients (connect to any peer via /voice/stream + /mesh/ws):
     • Nexus 6P (bare-Linux /dev/graphics/fb0 OLED)
     • ESP32-S3 Cube (240×240 SPI display)

   Optional side doors:
     • `mayphus mcp` — stdio bridge into any peer for Claude/Cursor
```

- **Peer mesh, no single master:** Full nodes (Linux, Pi 4, Echo Dot, Android) all run the same Rust core in `core/`, sync memory peer-to-peer, and route tool calls to whichever node owns the hardware. Thin clients (`Nexus 6P`, `ESP32-S3`) just connect to any node over WebSocket.
- **One JSON card format for every screen:** Instead of building separate UIs for HTML, a Linux framebuffer, and a 240×240 microcontroller, any node sends one declarative JSON envelope ([docs/a2ui.md](docs/a2ui.md)) that each screen renders natively.

## What's Local, What's Cloud, and What's Rough

- **Runs locally:** 7-mic DSP, echo cancellation, wake-word detection, multi-room arbitration, SQLite memory and sync, screen rendering, `mpv` playback, HDMI CEC, and Home Assistant/MCP routing.
- **Uses an API:** Full-duplex realtime voice currently uses Gemini Live or Qwen Realtime, because local end-to-end speech-to-speech latency and barge-in aren't good enough yet on 512 MB–4 GB edge hardware. Text/tool turns and dynamic card generation work with Gemini or any OpenAI-compatible endpoint (including local Ollama/vLLM).
- **Still rough / experimental:** A few skills in the repo (such as timers and navigation) exist in code and pass basic tests, but I don't rely on them day-to-day yet.

## Run It Locally

No hardware required—just an OpenAI-compatible text LLM endpoint (OpenAI, DeepInfra, or local Ollama), plus an optional Gemini API key for realtime voice and dynamic visual cards:

```sh
cargo install --path cli
mayphus init                       # writes ~/.mayphus/node.env (and auth.json)
set -a && . ~/.mayphus/node.env && set +a
mayphus                            # starts node daemon on :9123
```

Open the tokenized canvas URL printed by `mayphus init` (`http://127.0.0.1:9123/display?token=$MAYPHUS_ADMIN_TOKEN`), then try a query from another terminal:

```sh
mayphus ask "What's the weather in Hangzhou?"
```

To expose the node to Claude Desktop, Cursor, or another MCP client (`mayphus mcp` reads `MAYPHUS_ADMIN_TOKEN` from `~/.mayphus/node.env`):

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

## Docs & Credits

[Architecture](docs/architecture.md) · [Hardware Ports](docs/ports.md) · [Card Format](docs/a2ui.md) · [Deploy & Security](docs/deploy.md) · [License](LICENSE)

Built with [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), [DTLN-aec](https://github.com/breizhn/DTLN-aec), [tinyalsa](https://github.com/tinyalsa/tinyalsa), and [ab_glyph](https://github.com/alexheretic/ab-glyph).
