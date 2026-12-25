# Mayphus

> *Quiet by default. Voice-first. Edge-autonomous.*

Systems & AI engineer building calm, local-first personal agent infrastructure in Rust, embedded C/NEON DSP, Linux, and Android. Screens stay dark until something matters.

## Currently Building — Mayphus

This repository doubles as my profile and the **Mayphus** monorepo: one immutable Rust peer core running across heterogeneous home hardware, with thin native shells for audio, displays, and smart-home control.

- **Core (`core/`, `mayphus`)** — Unified Personal Agent loop (`delegate`, REST, CLI), tiered SQLite living memory (Ebbinghaus decay + FTS5 + tombstone LWW sync), mesh routing, and text LLM adapters.
- **Skills (`skills/`, `mayphus-skills`)** — Built-in pluggable skills (`timers`, `weather`) compiled with or without `server`.
- **Voice (`voice/`, `mayphus-voice`)** — Realtime duplex voice (Gemini Live & Qwen Realtime), barge-in, media ducking, and cached server TTS.
- **UI (`ui/`, `mayphus-ui`)** — Dual-channel `#000000` A2UI v0.8 surfaces, Visual Director, photo cache, and embedded web display/setup UI (feature-gated so headless speakers skip web assets).
- **MCP (`mcp/`, `mayphus-mcp`)** — Symmetric stdio & HTTP/SSE MCP client (`client.rs`) + stdio MCP server (`server.rs`, `mayphus mcp`).
- **Media (`media/`, `mayphus-media`)** — `mpv` playback, library indexing, progress resume, HDMI CEC, and unified UI Stage yield/auto-resume.
- **CLI (`cli/`, `mayphus-cli`)** — Lean `mayphus` binary (`serve`, `ask`, `memory`, `timers`, `nodes`, `doctor`, `init`, `mcp`) assembling crates by feature.
- **Hardware Ports (`ports/`)**
  - `echo-dot/` — Echo Dot 2 (`RS03QR`) standalone pure-C + ARMv7 NEON 7-mic far-field audio (9-ch PBFDAF + 6-beam Delay-and-Sum + 180 Hz HPF + INT8 `DTLN-aec-256` + `sherpa-onnx` Zipformer KWS), plus stock `mixer` reference mode.
  - `android/` — Shared Rust JNI core + 3 lightweight APK flavors (`appliance` headless Xiaomi Mi 8, `phone` non-root app, `tv` Android TV Leanback app) built with `aapt2`/`javac`/`d8` (no Gradle).
  - `esp32/` — Generic ESP32-S3 voice/display thin client connecting to any Mayphus server URL (`ws://`/`wss://`) for Gemini Live voice + backend-rendered 240×240 RGB565 cards.

## Quickstart

```sh
cargo run -p mayphus-cli -- init   # creates ~/.mayphus/node.env
set -a && . ~/.mayphus/node.env && set +a
cargo run -p mayphus-cli           # run node daemon (or `mayphus mcp` for stdio MCP)
```

[Architecture](docs/architecture.md) · [Ports](docs/ports.md) · [Deploy & Security](docs/deploy.md) · [License](LICENSE)

## Acknowledgments

Built with gratitude for [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), [DTLN-aec](https://github.com/breizhn/DTLN-aec), and [tinyalsa](https://github.com/tinyalsa/tinyalsa).
