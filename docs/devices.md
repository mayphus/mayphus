# Devices

Mayphus runs a single Rust core across heterogeneous home hardware with thin platform shells.

## Hub (`pb62`)
- **Role:** Always-on mesh hub running `mayphus` (`voice,memory,mesh`), Home Assistant / MCP integrations, sleep-time memory consolidation, and LWW state sync.
- **Deployment:** `make deploy` (via companion ops repo `mayphus-home`).

## TV Display & Media (`pi4`)
- **Role:** HDMI `#000000` A2UI kiosk canvas (`mayphus-kiosk.service`), fullscreen `mpv` playback with resume/next-episode tracking, HDMI CEC power control, and local speaker output (`display,media,speaker,voice,memory,mesh`).
- **Delivery visibility:** Reports `subscribers`, `mediaPlaying`, and `visible` back to `/api/display/card` so callers know whether a card is actually on screen or covered by fullscreen video.
- **Deployment:** `make deploy-pi4`.

## Handheld (`devices/android/` — Xiaomi Mi 8)
- **Role:** Embedded Rust JNI core (`libmayphus_android.so`, `arm64-v8a`) paired with a headless Java APK (`org.mayphus.node`): `AudioEngine.java`, `MayphusVoiceService.java`, `BlackHomeActivity.java`, `CameraCaptureHelper.java` (`camera_look`).
- **Logging:** Rolling Rust core log at `/data/user/0/org.mayphus.node/files/core.log` (512 KB startup cap).
- **Optional `copilot` feature:** Driving copilot (`devices/android/jni/src/copilot.rs`) is gated behind Cargo feature `copilot` (default off). When disabled, `NativeCore.isCopilotEnabled()` returns `false` and `LocationCopilotHelper` stays completely off to avoid idle GPS battery drain.
- **ADB fallback:** `devices/android/scripts/adb.sh` automatically falls back to `ADB_HOST=pb62` when local Wi-Fi ADB is blocked.
- **Deployment:** `make deploy-android`.

## Speaker (`devices/echo-dot/` — Echo Dot 2 `RS03QR`)
- **Role:** Standalone far-field speaker/mic node (Amazon daemons disabled) running ARMv7 `mayphus-cli` compiled with `--no-default-features --features echo-dsp` (WebRTC AEC3 + RNNoise) plus C ALSA/beamforming/wake-word (`native/mayphus-echo-audio.c`) and NTP helper (`native/ntp.c`).
- **Deployment:** Attach USB and run `make deploy-echo-dot`.

## Voice Cube (`devices/esp32/` — ESP32-S3)
- **Status:** Shelved experimental hardware. Retained in-tree pending migration from synchronous STT→LLM→TTS to a Realtime voice API (e.g., Qwen or Doubao Realtime).
- **Deployment:** `make deploy-esp32` (`FLASH=0` to build only).
