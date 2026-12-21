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
examples/             generic env & systemd templates
```

## Fleet
| Device | Role | Features |
|---|---|---|
| Hub server | HA automations, durable job queue & decisions | `jobs` |
| Echo Dot 2 | Standalone speaker (Amazon daemons disabled, 7-mic wake/AEC) | minimal |
| Xiaomi Mi 8 | Handheld voice + car copilot (Amap + GCJ-02 + sticky nav card) | `copilot` |
| Pi TV | Native Wayland display + media + local `/card` overlay | minimal |
| MacBook | Workstation (`shell` + optional `browser` via `agent-browser` & persistent `~/.mayphus/browser-profile/`) | `browser` |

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
make deploy-tv        # cross-build & deploy Pi TV
```

---

MIT License · [github.com/mayphus/os](https://github.com/mayphus/os)
