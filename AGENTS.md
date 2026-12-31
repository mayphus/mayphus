# Mayphus System Instructions

Mayphus is a unified **Rust Personal Agent Core** monorepo:

- `core/` (`mayphus`) — Pure Personal Agent + synced peer mesh kernel:
  - `agent/` (`mod.rs`, `tools.rs`, `consolidation.rs`) — Unified Personal Agent Core (`run_agent_turn`, `execute_core_tool`, `collect_mesh_tools` / `MeshToolFilter`, `build_agent_tools`, sleep-time memory consolidation loop) powering voice `delegate`, `POST /api/agent`, and `mayphus ask`.
  - `client.rs` — Shared `NodeClient` HTTP/auth client backing both `cli` and `mayphus mcp`.
  - `config.rs` — `NodeConfig`, `env_bool`/`env_opt`, cross-cutting runtime flags (`display_peer`, `automation_leader`, `standby_display`, `weather_city`, `display_mode`, `voice_dev_tools`, `duck_media`), and `civil_date_time`.
  - `display.rs` — `DisplayHandle` and peer display forwarding (`spawn_display_forward`, `forward_display_sync`).
  - `persona.rs` — Embedded git-tracked `personas/*.json` catalog, param/voice/JSON helpers, and dynamic role lists.
  - `prompt.rs` — Default voice persona, prompt builders, `fnv1a_hex`, and hard-coded speaker output gates (`phone_call_active`, default quiet hours `23:00–06:00`). Compiles with and without `server` feature.
  - `llm/` (`mod.rs`, `memory.rs`) — OpenAI-compatible + Gemini text LLM tool-step adapter (with `thoughtSignature` preservation & 1-retry transient transport recovery), DashScope web search, and memory synthesis/consolidation.
  - `mesh/` (`mod.rs`, `routing.rs`, `sync.rs`) — HTTP/WS mesh, tool capability routing (`peer_has_feature`, `find_peers_with_feature`, `find_peers_with_tool`), and LWW sync (`memories`, `messages`, `timers`).
  - `node.rs` — `AppState` (with `AppState::new`), `UiHooks` / `NoopUiHooks`, and `Module` boundary decoupling `core/` from `ui/`, `tools/`, and `sense/`.
  - `http/` (`mod.rs`, `auth.rs`, `config.rs`, `memory.rs`, `persona.rs`, `sync.rs`) — Core REST/WS routes, Bearer/query auth middleware, `/api/config`, `/api/persona`, `/api/memory*`, `/api/sync/*`, and pluggable route extension (`build_router_with_routes`).
  - `audio.rs` — Portable PCM16/WAV encoder.
  - `store/` — SQLite living memory (tiered Ebbinghaus decay + FTS5 + tombstone sync), messages, timers, active persona watch channel.
  - `types.rs` — Portable shared types (`TimerRecord`, `url_encode_component`, `normalize_tool_schema`).
- `personas/` — Git-tracked fleet-wide shared persona JSON definitions embedded into `mayphus::persona`.
- `tools/` (`mayphus-tools`) — Built-in passive tool modules depending one-way on `mayphus` (no WebSocket deps; portable `--no-default-features` for WASM):
  - `navigation.rs` — Portable coordinate/route tracking + `NavigationModule` (`navigate` tool + `/api/navigation/{status,location,stop}` routes, Amap driving routes & reverse geocoding).
  - `timers.rs` — Portable schedule parsing + `LocalTimerStore`, `TimersModule` (`/api/timers*` routes + scheduler).
  - `weather.rs` — Cached Open-Meteo weather/geocoding + `WeatherModule`.
- `sense/` (`mayphus-sense`) — Proactive sensory trigger & attention loop crate depending one-way on `mayphus` (optional `sense` feature on `cli`, default on hub, omitted on Android, WASM, and headless `echo-dot`):
  - `lib.rs`, `rules.rs`, `engine.rs`, `ha_ws.rs` — Generic trigger rules, L0 reflex / L1 triage / L2 rolling sensory timeline attention loop via HA WebSocket & `/api/events`, configured by `{data_dir}/triggers.json`, attached via `mayphus_sense::attach(&mut opts)` (`/api/triggers*` routes).
- `voice/` (`mayphus-voice`) — Realtime duplex voice channel depending one-way on `mayphus`:
  - `lib.rs` (`routes()` for `/voice/stream` & `/api/voice/tts`), `stream.rs` (WS coordinator & reconnect buffering), `session.rs`, `turn.rs`, `events.rs`, `tools.rs` (via `MeshToolFilter`), `duck.rs`, `gemini_live.rs`, `qwen_realtime.rs`, and `tts.rs` (cached server TTS).
- `stage/` (`mayphus-stage`) — Unified room stage & media presentation layer depending one-way on `mayphus`:
  - `a2ui/` (`mod.rs`, `surfaces.rs`, `art.rs`) — Portable A2UI v1.0 component builders (`a2ui_surface`, `createSurface` + flat components), weather/picture/dynamic/timer/notice/standby surfaces, procedural persona art, and SVG sanitization (compiles with `--no-default-features`). Contract: `docs/a2ui.md`.
  - `actions.rs` / `atmosphere.rs` / `director.rs` / `photos.rs` / `standby.rs` / `visuals.rs` (`server` feature) — UI action dispatcher, room atmosphere orchestration, dual-channel async Visual Director, Apple Photos peer bridge, living standby stage (`clock` / `atmosphere` / `gallery` modes + contextual focus cue + TV overnight dim + `StandbyModule`), real photo fetcher/cache, and `DefaultUi` (`mayphus_stage::hooks()`).
  - `web.rs` + `assets/` (`web` feature, omitted on headless `echo-dot`) — Embedded `#000000` `/display` canvas, setup UI, SSE display events, and `/api/display/*` + `/api/a2ui/action` routes.
  - `media/` (`media` optional feature, off by default, enabled on `pi4`) — Reusable `mpv` media playback (`mod.rs`), library scanning & progress resume (`library.rs`), HDMI CEC (`cec.rs`), and stage yield/auto-resume (`yield_ctrl.rs`).
- `mcp/` (`mayphus-mcp`) — Symmetric MCP client & server depending one-way on `mayphus` (plus `mayphus-stage` without `server` for `mayphus_display`):
  - `client.rs` (`McpManager`, `/api/mcp/config`, `attach(&mut NodeRunOptions)`) + `transport.rs` (stdio + HTTP/SSE transports) — optional feature on `cli`, omitted on headless `echo-dot` and Android.
  - `server.rs` (`HubClient` alias to `NodeClient`, `run_stdio_server`) — standard stdio JSON-RPC MCP server backing `mayphus mcp` (includes `mayphus_persona`).
- `cli/` (`mayphus-cli`, `mayphus` binary) — Lean CLI/daemon (`cmd/{ask,memory,persona,status,timers}.rs`, `init`, `doctor`, `mcp`) and local speaker playback (`speaker.rs`). Features: `web-ui` + `mcp` (default), `media`, `edge`, `eval-memory`.
- `ops/` — Parameterized deploy/backup/HIL scripts plus shared `ops/adb-common.sh` transport/hub-fallback helpers used by `ports/{android,echo-dot}/scripts/adb.sh`.
- `ports/a2ui-parse/` — `mayphus-a2ui-parse` (shared zero-dep A2UI v1.0 surface parser & formatting helpers reused by `ports/esp32` and `ports/nexus-6p`).
- `ports/android/` — Shared Rust JNI (`jni/`, `mayphus-android` → `libmayphus_android.so`, `arm64-v8a` with rolling `{data_dir}/core.log` and unified single-node JNI tool bridge `NativeCore.invokeJavaTool`) + shared Java core (`common/`) + 3 APK flavors (`flavors/appliance/` for Mi 8 headless `org.mayphus.node` + `native/mayphus-hw.c`, `flavors/phone/` for non-root `org.mayphus.app`, `flavors/tv/` for Android TV `org.mayphus.tv` with `LEANBACK_LAUNCHER` and D-pad controls).
- `ports/echo-dot/` — `edge/` (`mayphus-edge`, Rust audio/evdev/LED-ring bridge for `cli --features edge`), ARMv7 cross-build (`--no-default-features --features edge`), `native/mayphus-echo-audio.c` + `native/audio_out.c` + `native/local_dsp.c` + `native/dtln_aec.c` + `native/pryon_kws.c` + `native/sherpa_kws.c` (9-ch PBFDAF + 6-beam BF + SpeechAgc + NEON INT8 `DTLN-aec-256` + `MAYPHUS_KWS=pryon|sherpa` KWS, 6-beam parallel Pryon default), `native/mixer_backend.c` (stock reference), `native/ntp.c`, and Fire OS runtime scripts.
- `ports/sip/` — `mayphus-sip` (optional zero-Asterisk LAN SIP+RTP desk phone bridge split into `lib.rs`, `proto.rs`, `bridge.rs`, `codec.rs`, enabled via `MAYPHUS_SIP_BIND` and connecting to local `/voice/stream`; included by `cli`'s default `sip` feature and omitted on Android & headless `echo-dot`).
- `ports/esp32/` — Generic ESP32-S3 thin client (`ws://`/`wss://` to any `server_url` for `/voice/stream` Gemini Live + `/mesh/ws`, native device-side A2UI v1.0 240×240 renderer with embedded CJK+Latin font, JPEG/PNG decoding, and local countdowns; zero dependency on server crates or `pb62`).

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
