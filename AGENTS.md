# Mayphus System Instructions

Mayphus is a unified **Rust + `.scm`** personal assistant monorepo:

- `core/` (`mayphus-core`) — Shared immutable peer core (server + client, Gemini Live `models/gemini-live-1` with native `googleSearch`, `gemini-3.8-flash-tts`, `/voice/stream`, `/mesh/ws`, `/api/sync/{kind}`, embedded single-file setup `web_ui` + `/api/display/events` SSE for pure A2UI v0.8 surfaces, SQLite, optional MCP client, `.scm` evaluator + async memory synthesis, and optional feature-gated `jobs`).
- `core/life.scm` — Default Scheme brain/rules embedded into `mayphus-core`.
- `platforms/node/` (`mayphus-node` package, `mayphus` CLI/daemon binary) — Uniform CLI/daemon binary configured by `MAYPHUS_FEATURES` (`display`, `media`, `speaker`, `led`, `shell`, etc.; plus `init` wizard, CLI commands, and edge ALSA/`evdev`/LED I/O). Optional Cargo features: `media`, `eval-memory`, `jobs`, `echo-dsp`.
- `platforms/android/` — `jni/` (`mayphus-android` → `libmayphus_core.so`, `arm64-v8a` JNI with driving copilot) + `org.mayphus.node` headless Java APK + `native/mayphus-hw.c` + WebView A2UI display.
- `platforms/echo-dot/` — ARMv7 cross-build (`--no-default-features --features echo-dsp`), `native/mayphus-echo-audio.c` (ALSA/AEC/beamforming/wake word), `native/ntp.c`, models, and Fire OS runtime scripts.
- `platforms/esp32/` — ESP32-S3 firmware reusing `mayphus-core`'s shared `pipeline` + A2UI cards, with hub `/api/tools/call` RPC and `/api/sync/memories` sync.
- `profiles/` — Build-time family `.scm` overlays (`brother`, `niece`, `old-man`) selected via `MAYPHUS_PROFILE`.
- `~/.mayphus/mayphus.scm` — Living brain (prompts, rules, memory, and executable tools), synced across nodes and hot-reloaded without recompiling.

## Verification & Deploy
- `make build` — builds `mayphus-core` and `mayphus-node`.
- `make test` — runs Rust, Android, and Echo Dot tests.
- `make deploy` — builds and deploys hub node (with `--features jobs`).
- `make deploy-android` — builds `libmayphus_core.so` (with `copilot`) + `mayphus-node.apk` and deploys over USB or wireless ADB.
- `make deploy-echo-dot` — cross-compiles ARMv7 `mayphus-node` + `mayphus-echo-audio` and deploys to Echo Dot 2 (`RS03QR`).
- `make deploy-esp32` — cross-compiles and flashes ESP32-S3 firmware on `pb62` (`FLASH=0` to build only).

## Simplicity Guardrails
- **3-day hardware rule:** Live with shipped changes on real devices before stacking new subsystems.
- **`.scm` before Rust:** Prefer reusing existing primitives or adding a small `.scm` rule/tool over new Rust modules.
- **No new `/sync` protocols:** Keep new state on the hub or reuse existing synced stores instead of adding custom peer-sync endpoints.
- **Lean voice toolset:** Everyday default voice tools stay ≤ 12 (`MAYPHUS_VOICE_DEV_TOOLS=1` unlocks dev/admin tools like `scm_*`, `peer_list`, `web_fetch`).
- **Single owner per loop:** Scheme evolution runs only in overnight `rsi.rs` (not duplicated post-session).
- **File size signal:** Treat any file crossing ~1,200 LOC as a signal to simplify or split before adding more features.
