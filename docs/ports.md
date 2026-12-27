# Devices

Mayphus runs a single Rust core across heterogeneous home hardware with thin platform shells.

## Hub (`pb62`)
- **Role:** Always-on mesh hub running `mayphus` (`voice,memory,mesh`), Home Assistant / MCP integrations, sleep-time memory consolidation, and LWW state sync.
- **Deployment:** `make deploy`.

## TV Display & Media (`pi4`)
- **Role:** HDMI `#000000` A2UI kiosk canvas (`mayphus-kiosk.service`), fullscreen `mpv` playback with resume/next-episode tracking, HDMI CEC power control, and local speaker output (`display,media,speaker,voice,memory,mesh`).
- **Delivery visibility:** Reports `subscribers`, `mediaPlaying`, and `visible` back to `/api/display/card` so callers know whether a card is actually on screen or covered by fullscreen video.
- **Deployment:** `make deploy-pi4`.

## Android (`ports/android/` — `appliance`, `phone`, `tv`)
- **Shared core:** One embedded Rust JNI core (`jni/`, `libmayphus_android.so`, `arm64-v8a`) and one common Java/WebView layer (`common/`), built via fast `aapt2 + javac + d8 + apksigner` (no Gradle).
- **Three APK flavors** (wired at compile time via per-flavor `FlavorBridge.java`, zero reflection):
  - `appliance` (default, `org.mayphus.node`, `build/mayphus-appliance.apk` + `build/mayphus-node.apk`) — Headless Xiaomi Mi 8 (`dipper`): `BlackHomeActivity` (`HOME`), `BootReceiver`, `SmsReceiver`, `TelephonyHelper`, `CameraCaptureHelper` (`camera_look`), `mayphus-hw.c`, and package/settings convergence under `flavors/appliance/config/`.
  - `phone` (`org.mayphus.app`, `build/mayphus-phone.apk`) — Normal non-root Android phone app: standard `LAUNCHER` (no `HOME`, no telephony/SMS/camera/location permissions), full-screen `#000000` `/display?mode=touch` stage, minimal voice pill, and built-in Settings dialog.
  - `tv` (`org.mayphus.tv`, `build/mayphus-tv.apk`) — Non-root Android TV app: `LEANBACK_LAUNCHER` + `LAUNCHER`, `tv_banner`, `touchscreen required="false"`, `/display?mode=tv` stage, `FLAG_KEEP_SCREEN_ON`, and D-pad/remote controls (`OK`/`Enter`/`PlayPause`/`Search` toggle voice, `Menu`/`Settings`/`Info` open setup, `Back` dismisses active card or exits).
- **Logging:** Rolling Rust core log at `{files_dir}/core.log` (512 KB startup cap).
- **GPS location feed:** Navigation lives in the shared `NavigationSkill` (`skills/src/navigation.rs`, available on every node). On the `appliance` flavor, `LocationCopilotHelper` stays off unless `AMAP_KEY` (`MAYPHUS_AMAP_KEY`) is configured (`NativeCore.isNavigationConfigured()`) to avoid idle GPS battery drain, and any other device can push GPS fixes to `POST /api/navigation/location`.
- **Local overrides:** Put real device/hub LAN IPs in gitignored `ports/android/.env.local`. `ports/android/scripts/adb.sh` automatically falls back to `ADB_HOST=pb62` when local Wi-Fi ADB is blocked.
- **Build & deploy:** `make -C ports/android build-all` builds all 3 APKs; `make deploy-android` deploys `appliance` to Mi 8; `make -C ports/android install-phone` / `install-tv` installs the non-root flavors via `adb install -r`.

## Speaker (`ports/echo-dot/` — Echo Dot 2 `RS03QR`)
- **Role:** Standalone far-field speaker/mic node (Amazon daemons disabled) running ARMv7 `mayphus-cli` compiled with `--no-default-features --features edge` (pulling in `ports/echo-dot/edge/`, `mayphus-edge`) plus pure-C + ARMv7 NEON audio (`native/mayphus-echo-audio.c`, `native/audio_out.c`, `native/local_dsp.c`, `native/dtln_aec.c`, `native/pryon_kws.c`, `native/sherpa_kws.c`, `native/ntp.c`): 9-ch PBFDAF, 6-beam Delay-and-Sum beamformer, silent-path 180 Hz 4th-order HPF + speech-band DOA, INT8 `DTLN-aec-256`, and switchable `MAYPHUS_KWS=pryon|sherpa` KWS (default `pryon` dynamically loads on-device `/system/lib/libpryon.so` with `MAYPHUS_PRYON_STREAMS=6` parallel phase-staggered decoders across all 6 beams behind `local_dsp` — no `mixer` daemon; `sherpa` uses `sherpa-onnx` Zipformer KWS; `native/mixer_backend.c` is kept as a stock `mixer` reference tier).
- **Local overrides:** Put real device/hub LAN IPs in gitignored `ports/echo-dot/.env.local`.
- **Deployment:** Attach USB (or configure `ECHO_DOT_WIFI_ADDR`) and run `make deploy-echo-dot`.

## Voice Cube (`ports/esp32/` — ESP32-S3)
- **Role:** Generic thin client for ESP32-S3 (Xingzhi Cube 1.54" 240×240 ST7789, 16 MB Flash / 8 MB PSRAM) with zero coupling to server crates or `pb62`. Connects to any configured `server_url` (`http://`/`https://` → `ws://`/`wss://`) for standard `/voice/stream` (Gemini Live) and `/mesh/ws` (`display_show_card`/`display_clear_card`).
- **Display:** Renders A2UI v1.0 `show_card` surfaces natively on-device (`ports/esp32/src/a2ui.rs`) at 240×240 RGB565 with embedded CJK+Latin typography, JPEG/PNG decoding, and local countdowns, then blits straight to ST7789 over 40 MHz SPI DMA.
- **Audio & buttons:** Half-duplex single-mic guard (pauses RX during TTS; PTT starts/interrupts voice; MUTE cancels/mutes).
- **Build & flash:** `make deploy-esp32` (runs locally if `espflash` is installed, or set `ESP_HOST=<ssh-host>` and `ESP_PORT=/dev/ttyACM2` in gitignored `ports/esp32/.env.local`; `FLASH=0` to build only).

## Acknowledgments
- [`sherpa-onnx`](https://github.com/k2-fsa/sherpa-onnx) (streaming Zipformer KWS)
- [`DTLN-aec`](https://github.com/breizhn/DTLN-aec) (real-time dual-signal AEC architecture)
- [`tinyalsa`](https://github.com/tinyalsa/tinyalsa) (Android ALSA interface)
