# Mayphus

> *Quiet by default. Voice-first. Edge-autonomous.*

Systems & AI engineer building calm, local-first personal agent infrastructure in Rust, embedded C/NEON DSP, Linux, and Android. Screens stay dark until something matters.

## Currently Building — Mayphus

This repository doubles as my profile and the **Mayphus** monorepo: one immutable Rust peer core running across heterogeneous home hardware, with thin native shells for audio, displays, and smart-home control.

- **Core (`core/`)** — Unified Personal Agent loop (`delegate`, REST, CLI), realtime duplex voice (Gemini Live & Qwen Realtime), tiered SQLite living memory (Ebbinghaus decay + FTS5 + tombstone LWW sync), dual-channel `#000000` A2UI v0.8 visuals, and MCP client.
- **CLI & Node Daemon (`cli/`)** — `mayphus` binary (`serve`, `ask`, `memory`, `timers`, `nodes`, `doctor`, `init`, `mcp`) with optional `media`, `edge`, and `eval-memory` features.
- **Edge Devices (`devices/`)**
  - `echo-dot/` — Echo Dot 2 (`RS03QR`) standalone pure-C + ARMv7 NEON 7-mic far-field audio (9-ch PBFDAF + 6-beam Delay-and-Sum + 180 Hz HPF + INT8 `DTLN-aec-256` + `sherpa-onnx` Zipformer KWS), plus stock `mixer` reference mode.
  - `android/` — Headless Xiaomi Mi 8 (`dipper`) JNI core + Java APK (voice, camera, telephony/SMS state integration, black HOME launcher).
  - `esp32/` — Experimental ESP32-S3 voice cube firmware (shelved pending Realtime API migration).

## Quickstart

```sh
cargo run -p mayphus-cli -- init   # creates ~/.mayphus/node.env
set -a && . ~/.mayphus/node.env && set +a
cargo run -p mayphus-cli           # run node daemon (or `mayphus mcp` for stdio MCP)
```

[Architecture](docs/architecture.md) · [Devices](docs/devices.md) · [Deploy & Security](docs/deploy.md) · [License](LICENSE)

## Acknowledgments

Built with gratitude for [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), [DTLN-aec](https://github.com/breizhn/DTLN-aec), and [tinyalsa](https://github.com/tinyalsa/tinyalsa).
