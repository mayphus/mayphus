# Mayphus

A personal, ambient AI OS — **one small Rust core + a living Scheme brain** running across your own hardware.

## Philosophy
- **Tiny Rust core (`core/`):** Gemini Live duplex voice, HTTP/WS mesh, SQLite memory, Home Assistant automations, and Cargo feature flags so each device only compiles what it needs.
- **Living `.scm` brain (`core/life.scm`, `~/.mayphus/mayphus.scm`):** rules, memory, prompts, and tools hot-reloaded across nodes without recompiling.
- **Quiet, voice-first hardware:** no dashboards or bloat; screens stay dark/calm until an ephemeral card (`weather`, `nav`, alerts) matters.

## Layout
```
core/                 mayphus-core + embedded life.scm ([features: copilot, jobs])
platforms/
  node/               mayphus-node binary (hub, macbook, pi-tv, echo-dot)
  android/            Mi 8: jni/ (.so) + thin Java shell + OLED cards + GPS
  echo-dot/           Echo Dot 2: ARMv7 ALSA/AEC/wake C + Fire OS scripts
ops/                  deploy, backup, systemd/avahi/nginx
```

## Fleet
| Device | Role | Features |
|---|---|---|
| Hub server | HA automations, durable queue | `jobs` |
| Echo Dot 2 | Standalone speaker (Amazon daemons disabled) | minimal |
| Xiaomi Mi 8 | Handheld voice + car copilot (Amap + GCJ-02) | `copilot` |
| Pi TV | Wayland display + media + `/card` overlay | minimal |
| MacBook | Dev/tool host (`mac_*` tools) | minimal |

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
make deploy-android   # build & deploy Mi 8 (with --features copilot)
make deploy-echo-dot  # cross-build & deploy Echo Dot 2
make deploy-tv        # cross-build & deploy Pi TV
```
