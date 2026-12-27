# Echo Dot 2 Port (`RS03QR`)

Turn a rooted **Amazon Echo Dot 2nd Gen** (`RS03QR` / `biscuit_puffin`, 2016, ARMv7 Cortex-A53, 512 MB RAM, Fire OS 5) into an open, local far-field voice node—with Amazon's cloud daemons stopped and replaced by custom C/NEON DSP and a Rust mesh bridge.

Part of [Mayphus](../../README.md), but the `native/` DSP pipeline and `edge/` audio bridge are self-contained enough to study or adapt on their own.

## What This Does

On boot, `scripts/start-mayphus.sh` stops 60 Amazon, Alexa, OTA, telemetry, and Sidewalk services listed in [config/services.disable](config/services.disable) and runs two binaries:

- **`mayphus-echo-audio`** (~116 KB) — Pure-C + ARMv7 NEON audio front-end (`native/`) handling the 7-mic ring, acoustic echo cancellation, wake-word detection, speaker output, and SNTP clock sync.
- **`mayphus-node`** — ARMv7 build of `mayphus-cli` (`--no-default-features --features edge`, pulling in [edge/](edge/)) running as a full Mayphus peer with LED ring control, buttons, and multi-room wake arbitration.

## Audio & DSP Pipeline (`native/`)

- **7-mic capture + loopback ([local_dsp.c](native/local_dsp.c)):** Unpacks 8-channel `S24_3LE` ALSA capture (34 mm circular 7-mic array + playback reference).
- **Beamforming & echo cancellation ([local_dsp.c](native/local_dsp.c), [dtln_aec.c](native/dtln_aec.c)):** Runs 9-channel PBFDAF, a 6-beam Delay-and-Sum beamformer (`330°`, `30°`, `90°`, `150°`, `210°`, `270°`), a 180 Hz 4th-order Butterworth high-pass filter on the silent path, and INT8 `DTLN-aec-256` AEC.
- **Wake-word detection (`MAYPHUS_KWS=pryon|sherpa`):**
  - Default `pryon` ([pryon_kws.c](native/pryon_kws.c)) dynamically loads the on-device `/system/lib/libpryon.so` across 6 phase-staggered beams—no stock `mixer` daemon needed.
  - `sherpa` ([sherpa_kws.c](native/sherpa_kws.c)) uses streaming `sherpa-onnx` Zipformer KWS.
  - [mixer_backend.c](native/mixer_backend.c) is kept as a stock `mixer` reference tier.
- **Playback & time ([audio_out.c](native/audio_out.c), [ntp.c](native/ntp.c)):** Direct speaker output via `tinyalsa` and SNTP sync (the Dot has no battery-backed RTC).

## Multi-Room Wake Arbitration (`edge/`)

When more than one Echo Dot hears the wake word, [wake_arb.rs](edge/src/edge_audio/wake_arb.rs) picks a single winner directly over the LAN:

- Broadcasts pre-AGC RMS energy over UDP multicast (`239.255.91.23:9124`) inside a `220 ms` election window.
- Suppresses duplicate triggers when another peer already owns an active session (`Active`/`Idle` heartbeats).
- Holds a `1500 ms` post-win preemption grace window so a closer device whose wake arrived slightly later can still take over cleanly.

## Hardware Quirks & Survival Tricks

- **Fire OS 5 ELF linker patch ([scripts/build.sh](scripts/build.sh)):** Clears `DF_1_PIE` (`0x08000000`) in `DT_FLAGS_1` so Fire OS 5's older dynamic linker loads NDK clang binaries without warnings or failures.
- **Direct 12-LED ring ([edge/src/led.rs](edge/src/led.rs)):** Writes RGB frames straight to `/sys/devices/soc/11007000.i2c/i2c-0/0-003f`.
- **Self-healing watchdog ([scripts/start-mayphus.sh](scripts/start-mayphus.sh)):** Keeps `wpa_supplicant` connected, stops `halo-regiond` whenever Sidewalk respawns it on DHCP, and optionally supervises `tailscaled` with `GOMEMLIMIT=32MiB`.

## Prerequisites, Build & Deploy

You need:
- A rooted Echo Dot 2 with USB ADB (or Wi-Fi ADB configured in gitignored `.env.local`).
- Android NDK with `armv7a-linux-androideabi24-clang` (defaults to SDK `ndk/27.0.12077973`).
- Rust with the `armv7-linux-androideabi` target (auto-added by `scripts/build.sh` if `rustup` is present).

From `ports/echo-dot/`:

```sh
make build       # compile mayphus-echo-audio + cross-compile mayphus-node
make deploy      # push binaries, configs, and restart on device
make status      # inspect running processes and logs
make wifi        # configure or check Wi-Fi
make boot-hook   # install persistent boot startup hook
make backup      # back up device state/config
make test        # run Python unit tests in test/
```

## Directory Layout

- [native/](native/) — C/NEON DSP, AEC, Pryon/Sherpa KWS, ALSA audio out, SNTP
- [edge/](edge/) — `mayphus-edge` Rust crate (LED ring, session bridge, UDP wake arbitration)
- [scripts/](scripts/) — Cross-build, ADB wrapper, boot hook, Wi-Fi, watchdog launcher
- [config/](config/) — `services.disable` list and device defaults
- [test/](test/) — Python config/script tests

## Credits

Built with [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), [DTLN-aec](https://github.com/breizhn/DTLN-aec), and [tinyalsa](https://github.com/tinyalsa/tinyalsa).
