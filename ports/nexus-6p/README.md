# Nexus 6P Port (`angler`)

Turn a rooted **Huawei/Google Nexus 6P** (`angler`, 2015, `aarch64`, 2560×1440 OLED) into a bare-Linux desk or bedside display—with Android stopped and a single ~3.3 MB Rust binary driving the hardware directly.

Part of [Mayphus](../../README.md). It connects to any Mayphus mesh peer over WebSocket (`/voice/stream` + `/mesh/ws`) and has zero dependency on Android's UI, audio, or Java stack.

## What This Does

[scripts/start-mayphus.sh](scripts/start-mayphus.sh) stops 19 Android framework and HAL services listed in [config/services.disable](config/services.disable)—including `zygote`, `surfaceflinger`, `vendor.hwcomposer-2-1`, `audioserver`, `vendor.audio-hal-2-0`, `cameraserver`, and `ril-daemon`—then launches `mayphus-nexus6p`.

## Driving the Hardware Directly (`src/`)

- **Direct OLED framebuffer ([src/fb.rs](src/fb.rs), [src/a2ui.rs](src/a2ui.rs)):** Renders fixed-landscape `2560×1440` frames straight into double-buffered `/dev/graphics/fb0`. Handles native A2UI v1.0 cards, standby clock, solar light/dark auto theming, and pure-Rust `ab_glyph` typography (Roboto + CJK fallback).
- **Audio without AudioServer ([src/audio.rs](src/audio.rs)):** Threaded stereo speaker playback and microphone capture directly over `libtinyalsa.so`.
- **Inputs & breathing RGB LED ([src/hw.rs](src/hw.rs)):** Reads touch, proximity, fingerprint, and side buttons from Linux `evdev`; drives status animations (connecting, listening, thinking, speaking, muted, error) via `/sys/class/leds/{red,green,blue}`.
- **45–60% Li-Po charge cap ([src/hw.rs](src/hw.rs)):** Monitors `/sys/class/power_supply/battery` and toggles charging to stay inside 45–60% so a 2015 phone plugged in 24/7 doesn't swell.

## Build & Deploy

You need a rooted Nexus 6P reachable over ADB and the `aarch64-linux-android` Rust/NDK toolchain.

From `ports/nexus-6p/`:

```sh
make build       # cross-compile mayphus-nexus6p (~3.3 MB aarch64)
make wifi        # provision standalone Wi-Fi (wpa_supplicant + static IP)
make deploy      # push binary, configs, install boot hook, and restart
make status      # check daemon, Wi-Fi, and device state
make boot-hook   # install persistent Magisk boot startup hook
make test        # run Python unit tests in test/
```

## Directory Layout

- [src/](src/) — `main.rs`, `fb.rs`, `a2ui.rs`, `audio.rs`, `hw.rs`, `config.rs`
- [scripts/](scripts/) — `build.sh`, `adb.sh`, `wifi.sh`, `start-mayphus.sh`, `install-boot-hook.sh`, `status.sh`
- [config/](config/) — `services.disable` list and defaults
- [test/](test/) — Python config/script tests

## Credits

Built with [tinyalsa](https://github.com/tinyalsa/tinyalsa) and [ab_glyph](https://github.com/alexheretic/ab-glyph).
