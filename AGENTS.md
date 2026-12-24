# Mayphus System Instructions

Mayphus is a unified **Rust Personal Agent Core** monorepo:

- `core/` (`mayphus-core`) — Shared immutable peer core:
  - `agent.rs` — Unified Personal Agent Core (`run_agent_turn`, `execute_core_tool`, `build_agent_tools`, sleep-time memory consolidation loop) powering voice `delegate`, `POST /api/agent`, and `mayphus ask`.
  - `profile.rs` — JSON `AgentProfile` (build-time embedded profile + `~/.mayphus/profile.json`), tool allow/deny policy (with build-time safety floor), speaker output gates (`phone_call_active`, `quiet_hours`), and prompt builders. Compiles with and without `server` feature.
  - `llm/` — OpenAI-compatible text LLM + tool-step adapter, Gemini Live setup/TTS (`gemini_live.rs`), and memory synthesis/consolidation (`memory.rs`).
  - `voice/` — Gemini Live duplex voice + DashScope streaming pipeline, barge-in, media ducking, lean voice toolset (≤ 12 default tools).
  - `pipeline/` — Shared synchronous ASR → LLM → TTS loop for standalone devices (ESP32-S3).
  - `store/` — SQLite living memory (tiered Ebbinghaus decay + FTS5 + tombstone sync), messages, timers.
  - `mesh.rs` / `http.rs` / `mcp.rs` / `a2ui.rs` / `web_ui.rs` — HTTP/WS mesh, `/api/sync/{memories,messages,timers}`, `/api/agent`, `/api/tools/call`, MCP client, and embedded onboarding UI + SSE display events.
- `cli/` (`mayphus-cli`, `mayphus` CLI/daemon) — Uniform CLI/daemon (`ask`, `status`, `memory`, `timers`, `nodes`, `doctor`, `init`, `eval-memory`) and local speaker playback (`speaker.rs`). Optional Cargo features: `media`, `edge`, `eval-memory`, `echo-dsp`.
- `devices/android/` — `jni/` (`mayphus-android` → `libmayphus_android.so`, `arm64-v8a` JNI with driving copilot) + `org.mayphus.node` headless Java APK + `native/mayphus-hw.c` + WebView A2UI display.
- `devices/echo-dot/` — ARMv7 cross-build (`--no-default-features --features echo-dsp`), `native/mayphus-echo-audio.c` (ALSA/AEC/beamforming/wake word), `native/ntp.c`, models, and Fire OS runtime scripts.
- `devices/esp32/` — ESP32-S3 firmware reusing `mayphus-core`'s shared `pipeline`, `profile`, `timers`, and A2UI cards, with hub `/api/tools/call` RPC and `/api/sync/memories` sync.
- `profiles/` — Build-time family JSON overlays (`brother.json`, `niece.json`, `old-man.json`) selected via `MAYPHUS_PROFILE`.
- `~/.mayphus/profile.json` — Local runtime profile override (owner, city, language, quietHours, persona, toolsAllow/toolsDeny).

## Verification & Deploy
- `make build` — builds `mayphus-core` and `mayphus-cli`.
- `make check` — runs clippy (`-D warnings`) and feature checks (`--no-default-features`, `--features echo-dsp`).
- `make test` — runs Rust, Android, and Echo Dot tests.
- `make deploy` — builds and deploys hub node.
- `make deploy-android` — builds `libmayphus_android.so` + `mayphus-node.apk` and deploys over USB or wireless ADB.
- `make deploy-echo-dot` — cross-compiles ARMv7 `mayphus-cli` + `mayphus-echo-audio` and deploys to Echo Dot 2 (`RS03QR`).
- `make deploy-esp32` — cross-compiles and flashes ESP32-S3 firmware on `pb62` (`FLASH=0` to build only).

## Simplicity Guardrails
- **One agent core:** All multi-step tool execution routes through `core/src/agent.rs` — never duplicate agent loops in `voice/`, `http.rs`, or platform shells.
- **No dead ceremony:** Avoid custom DSLs, speculative fallback layers, or unused feature flags; prefer plain typed Rust structs and JSON config.
- **No new `/sync` protocols:** Reuse `memories`, `messages`, and `timers`.
- **Lean voice toolset:** Everyday default voice tools stay ≤ 10–12 (`MAYPHUS_VOICE_DEV_TOOLS=1` unlocks `peer_list`).
- **3-day hardware rule:** Live with shipped changes on real devices before stacking new subsystems.
