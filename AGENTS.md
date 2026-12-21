# Mayphus System Instructions

Mayphus is a unified **Rust + `.scm`** personal assistant monorepo:

- `core/` (`mayphus-core`) — Shared immutable peer core (server + client, Gemini Live `models/gemini-live-1`, `gemini-3.8-flash-tts`, `/voice/stream`, `/mesh/ws`, `/ws`, SQLite, Home Assistant/TV, lightweight `web_search`/`web_fetch`, `.scm` evaluator + async memory synthesis, and optional feature-gated `copilot`, `jobs`, & `browser` backend powered by `agent-browser` + persistent `~/.mayphus/browser-profile/`).
- `core/life.scm` — Default Scheme brain/rules embedded into `mayphus-core`.
- `platforms/node/` (`mayphus-node` package, `mayphus` CLI/daemon binary) — Uniform CLI/daemon binary configured by `MAYPHUS_FEATURES` (`display`, `media`, `speaker`, `led`, `shell`, `browser`, etc.; plus `init` wizard, `browser-login [URL]` for persistent sign-in profiles, and edge ALSA/`evdev`/LED I/O).
- `platforms/android/` — `jni/` (`mayphus-android` → `libmayphus_core.so`, `arm64-v8a` JNI) + `org.mayphus.node` headless Java APK + `native/mayphus-hw.c`.
- `platforms/echo-dot/` — ARMv7 cross-build, `native/mayphus-echo-audio.c` (ALSA/AEC/beamforming/wake word), `native/ntp.c`, models, and Fire OS runtime scripts.
- `~/.mayphus/mayphus.scm` — Living brain (prompts, rules, memory, and executable tools), synced across nodes and hot-reloaded without recompiling.

## Verification & Deploy
- `make build` — builds `mayphus-core` and `mayphus-node`.
- `make test` — runs Rust, Android, and Echo Dot tests.
- `make deploy` — builds and deploys hub node (with `--features jobs`).
- `make deploy-android` — builds `libmayphus_core.so` (with `copilot`) + `mayphus-node.apk` and deploys over USB or wireless ADB.
- `make deploy-echo-dot` — cross-compiles ARMv7 `mayphus-node` + `mayphus-echo-audio` and deploys to Echo Dot 2 (`RS03QR`).
