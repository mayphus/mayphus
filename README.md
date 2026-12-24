# Mayphus

A calm, local-first **Personal Agent Core** written in Rust — running across real hardware with voice, text, living SQLite memory, MCP tools, and A2UI cards.

> *Quiet by default. Voice-first. Edge-autonomous. Screens stay dark until something matters.*

## What lives here
- **Personal Agent Core (`core/src/agent.rs`):** Unified tool-calling loop behind voice `delegate`, `POST /api/agent`, and `mayphus ask`, with active memory recall (`memory_search`, `memory_write`, `memory_forget`), MCP + peer routing, and sleep-time memory consolidation.
- **Simple JSON profiles (`core/src/profile.rs`, `profiles/*.json`):** Build-time family overlays (`brother`, `niece`, `old-man`) + runtime `~/.mayphus/profile.json`, with hard-coded speaker output safety gates (`phone_call_active`, `quiet_hours`).
- **Thin hardware shells (`devices/`):** plain C DSP/ALSA on Echo Dot 2, raw `javac` + `d8` headless APK on Android, ESP32-S3 voice cube, and a single `mayphus` binary everywhere else.

## Layout
```
core/                 mayphus-core (agent, voice, llm, pipeline, profile, memory, mesh, a2ui, mcp)
cli/                  mayphus-cli (`mayphus` binary for hub, macbook, pi4, echo-dot)
devices/
  android/            Mi 8: jni/ (libmayphus_android.so) + headless Java shell + OLED cards + GPS
  echo-dot/           Echo Dot 2: ARMv7 ALSA/AEC/wake C + Fire OS scripts
  esp32/              ESP32-S3: unified core ASR+LLM+TTS + A2UI OLED cube
profiles/             build-time family JSON overlays (brother, niece, old-man)
examples/             generic env & systemd templates
```

## Fleet
| Device | Role |
|---|---|
| Hub server | Personal agent (`POST /api/agent`), HA/MCP tools, memory consolidation & mesh sync |
| Echo Dot 2 | Standalone speaker (Amazon daemons disabled, 7-mic wake/AEC) |
| ESP32-S3 cube | Standalone voice cube (shared ASR+LLM+TTS pipeline, A2UI cards, hub RPC) |
| Xiaomi Mi 8 | Handheld voice + car copilot (Amap + GCJ-02 + sticky nav card) |
| Pi 4 (`pi4`) | HDMI display + media + speaker (`display,media,speaker`) |
| MacBook | Workstation (`shell` tools + `mayphus ask` CLI) |

## Quickstart
```sh
cargo run -p mayphus-cli -- init   # creates ~/.mayphus/{node.env,auth.json,profile.json}
set -a && . ~/.mayphus/node.env && set +a
cargo run -p mayphus-cli
```

## Commands
```sh
make build            # build core + cli
make check            # clippy (-D warnings) + ESP32/Echo Dot feature checks
make test             # Rust, Android, and Echo Dot tests
make deploy           # deploy hub node
make deploy-android   # build & deploy Android
make deploy-echo-dot  # cross-build & deploy Echo Dot 2
make deploy-esp32     # cross-build & flash ESP32-S3 cube (FLASH=0 to build only)
make deploy-pi4       # cross-build & deploy pi4 (HDMI display + media node)
```

---

MIT License · [github.com/mayphus/os](https://github.com/mayphus/os)
