# Mayphus

Building a calm, personal, ambient AI OS — **one small Rust core + a living Scheme brain** running across real hardware.

> *Quiet by default. Voice-first. Edge-autonomous. Screens stay dark until something matters.*

## What lives here
- **Tiny Rust core (`core/`):** Gemini Live duplex voice, HTTP/WS mesh, SQLite memory, Home Assistant automations, and Cargo feature flags so each device only compiles what it uses.
- **Living `.scm` brain (`core/life.scm`, `~/.mayphus/mayphus.scm`):** rules, memory, prompts, and tools hot-reloaded across nodes without recompiling.
- **Thin hardware shells (`platforms/`):** plain C DSP/ALSA on Echo Dot 2, raw `javac` + `d8` headless APK on Android, and a single `mayphus` binary everywhere else.

## Layout
```
core/                 mayphus-core + embedded life.scm ([features: copilot, jobs])
platforms/
  node/               mayphus binary (hub, macbook, pi-tv, echo-dot)
  android/            Mi 8: jni/ (.so) + headless Java shell + OLED cards + GPS
  echo-dot/           Echo Dot 2: ARMv7 ALSA/AEC/wake C + Fire OS scripts
  esp32/              ESP32-S3: unified core ASR+LLM+TTS + A2UI OLED cube
profiles/             build-time family .scm overlays (brother, niece, old-man)
examples/             generic env & systemd templates
```

## Fleet
| Device | Role | Features |
|---|---|---|
| Hub server | HA/MCP automations, dual-brain `delegate`, durable job queue & decisions | `jobs` |
| Echo Dot 2 | Standalone speaker (Amazon daemons disabled, 7-mic wake/AEC) | minimal |
| ESP32-S3 cube | Standalone voice cube (shared ASR+LLM+TTS pipeline, A2UI cards, hub RPC) | `esp32` |
| Xiaomi Mi 8 | Handheld voice + car copilot (Amap + GCJ-02 + sticky nav card) | `copilot` |
| Pi TV | Native Wayland display + media + local `/card` overlay | minimal |
| MacBook | Workstation (`shell` tools) | minimal |

## Quickstart
```sh
cargo run -p mayphus-node -- init   # creates ~/.mayphus/{node.env,auth.json,mayphus.scm}
set -a && . ~/.mayphus/node.env && set +a
cargo run -p mayphus-node
```

## Commands
```sh
make build            # build core + node
make test             # Rust, Android, and Echo Dot tests
make deploy           # deploy hub node (with --features jobs)
make deploy-android   # build & deploy Android (with --features copilot)
make deploy-echo-dot  # cross-build & deploy Echo Dot 2
make deploy-esp32     # cross-build & flash ESP32-S3 cube (FLASH=0 to build only)
make deploy-tv        # cross-build & deploy Pi TV
```

---

MIT License · [github.com/mayphus/os](https://github.com/mayphus/os)
