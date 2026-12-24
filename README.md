# Mayphus

A calm, local-first **Personal Agent Core** written in Rust — duplex voice, synced living SQLite memory, MCP tools, and dark `#000000` A2UI displays across real home hardware.

> *Quiet by default. Voice-first. Edge-autonomous. Screens stay dark until something matters.*

## Fleet

| Device | Role |
|---|---|
| Hub (`pb62`) | Unified Personal Agent Core, Home Assistant/MCP tools, memory consolidation & mesh sync |
| TV Display (`pi4`) | `#000000` A2UI kiosk canvas, `mpv` media playback & HDMI CEC |
| Handheld (`mi8`) | Embedded Rust JNI core + headless Android shell, voice, camera & optional driving `copilot` |
| Speaker (`echo-dot`) | Echo Dot 2 with 7-mic C ALSA/AEC/wake-word DSP (Amazon daemons disabled) |
| Voice Cube (`esp32`) | Experimental ESP32-S3 hardware (planned migration to Realtime voice API) |
| External Agents (`mayphus mcp`) | Standard stdio MCP server for Antigravity, CrewAI, PyAgent & Claude Desktop |

## Quickstart

```sh
cargo run -p mayphus-cli -- init   # creates ~/.mayphus/node.env
set -a && . ~/.mayphus/node.env && set +a
cargo run -p mayphus-cli           # run node daemon (or `mayphus mcp` for stdio MCP)
```

## Docs

- [Architecture](docs/architecture.md) — workspace layout, agent core, living memory, A2UI & MCP server
- [Devices](docs/devices.md) — hardware roles, build targets & runtime notes
- [Build & Deploy](docs/deploy.md) — `make` targets, CLI commands & HIL verification

---

MIT License · [github.com/mayphus/mayphus](https://github.com/mayphus/mayphus)
