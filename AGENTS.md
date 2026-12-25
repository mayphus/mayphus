# Mayphus System Instructions

Mayphus is a unified **Rust Personal Agent Core** monorepo:

- `core/` (`mayphus-core`) — Shared immutable peer core:
  - `agent/` (`mod.rs`, `tools.rs`, `consolidation.rs`) — Unified Personal Agent Core (`run_agent_turn`, `execute_core_tool`, `build_agent_tools`, sleep-time memory consolidation loop) powering voice `delegate`, `POST /api/agent`, and `mayphus ask`.
  - `prompt.rs` — Default voice persona, prompt builders, `fnv1a_hex`, and hard-coded speaker output gates (`phone_call_active`, default quiet hours `23:00–06:00`). Compiles with and without `server` feature.
  - `llm/` — OpenAI-compatible + Gemini text LLM tool-step adapter (with `thoughtSignature` preservation & 1-retry transient transport recovery), Gemini Live setup/TTS (`gemini_live.rs`), and memory synthesis/consolidation (`memory.rs`).
  - `voice/` — Realtime duplex voice (`TurnState`), barge-in, media ducking, lean voice toolset (≤ 12 default tools).
  - `display/` (`mod.rs`, `director.rs`, `visuals.rs`) — Dual-channel async Visual Director (early `tts_start` launch via fast Flash-Lite JSON) and real photo fetcher/cache (`display_director` / `visuals` re-exported at crate root).
  - `a2ui/` (`mod.rs`, `surfaces.rs`, `actions.rs`) — Pure A2UI v0.8 component builders, weather/picture/dynamic/timer/notice surfaces, SVG sanitization, and UI actions.
  - `mesh/` (`mod.rs`, `routing.rs`, `sync.rs`) — HTTP/WS mesh, tool capability routing, and LWW sync (`memories`, `messages`, `timers`).
  - `audio.rs` — Portable PCM16/WAV encoder + server-side cached TTS.
  - `store/` — SQLite living memory (tiered Ebbinghaus decay + FTS5 + tombstone sync), messages, timers.
  - `http.rs` / `mcp.rs` / `web_ui.rs` — REST/WS routes, MCP client, and embedded `#000000` `/display` + onboarding UI.
- `cli/` (`mayphus-cli`, `mayphus` CLI/daemon) — Uniform CLI/daemon (`ask`, `status`, `memory`, `timers`, `nodes`, `doctor`, `init`, `mcp`) and local speaker playback (`speaker.rs`). Optional Cargo features: `media`, `edge`, `eval-memory`.
- `devices/android/` — `jni/` (`mayphus-android` → `libmayphus_android.so`, `arm64-v8a` JNI with rolling `{data_dir}/core.log` and optional `copilot` feature) + `org.mayphus.node` headless Java APK (`AudioEngine.java` + `MayphusVoiceService.java` + `BlackHomeActivity.java`) + `native/mayphus-hw.c`.
- `devices/echo-dot/` — ARMv7 cross-build (`--no-default-features --features edge`), `native/mayphus-echo-audio.c` + `native/audio_out.c` + `native/local_dsp.c` + `native/dtln_aec.c` + `native/sherpa_kws.c` (9-ch PBFDAF + 6-beam BF + SpeechAgc + NEON INT8 `DTLN-aec-256` + `sherpa-onnx` KWS), `native/mixer_backend.c` (stock reference), `native/ntp.c`, and Fire OS runtime scripts.
- `devices/esp32/` — Shelved experimental ESP32-S3 firmware (planned migration from synchronous STT→LLM→TTS to Realtime voice API such as Qwen/Doubao).

## Verification & Deploy
- `make build` — builds `mayphus-core` and `mayphus-cli`.
- `make check` — runs clippy (`-D warnings`) and feature checks (`--no-default-features`, `--features edge`).
- `make test` — runs lean Rust core/CLI invariants plus Android & Echo Dot config tests.
- `make hil` — runs real physical Hardware-in-the-Loop verification (`HIL_ARGS="--no-acoustic"` for quiet mode) with live dark HTML report at `~/.mayphus/hil-report/index.html`.
- `make deploy` — builds and deploys hub node (`pb62`).
- `make deploy-pi4` — cross-compiles and deploys Pi 4 TV display/media node.
- `make deploy-android` — builds `libmayphus_android.so` + `mayphus-node.apk` and deploys (auto-falls back to `ADB_HOST=pb62` if local Wi-Fi ADB is unreachable).
- `make deploy-echo-dot` — cross-compiles ARMv7 `mayphus-cli` + `mayphus-echo-audio` and deploys to Echo Dot 2 (`RS03QR`).
- `make deploy-all` — deploys `pb62`, `pi4`, `android`, and USB-attached `echo-dot`.

## Simplicity Guardrails
- **One agent core:** All multi-step tool execution routes through `core/src/agent.rs` — never duplicate agent loops in `voice/`, `http.rs`, or platform shells.
- **No dead ceremony:** Avoid custom DSLs, speculative fallback layers, or unused feature flags; prefer plain typed Rust structs and JSON config.
- **No new `/sync` protocols:** Reuse `memories`, `messages`, and `timers`.
- **Lean voice toolset:** Everyday default voice tools stay ≤ 10–12 (`MAYPHUS_VOICE_DEV_TOOLS=1` unlocks `peer_list`).
- **3-day hardware rule:** Live with shipped changes on real devices before stacking new subsystems.
