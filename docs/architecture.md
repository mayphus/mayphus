# Architecture

Mayphus is a unified **Rust Personal Agent Core** monorepo built around a single immutable peer core shared by servers, displays, speakers, and phones.

## Workspace Layout

```text
core/                 mayphus (personal agent & peer mesh kernel)
  src/agent/          mod.rs, tools.rs (shared MeshToolFilter), consolidation.rs
  src/llm/            mod.rs (OpenAI-compatible + Gemini + DashScope web search), memory.rs
  src/mesh/           mod.rs, routing.rs (peer capability helpers), sync.rs
  src/store/          mod.rs, memory.rs, messages.rs, timers.rs
  src/http/           mod.rs, auth.rs, config.rs, memory.rs, persona.rs, sync.rs
  src/client.rs       shared NodeClient (used by cli & mcp server)
  src/config.rs       NodeConfig, env_bool/env_opt, civil_date_time
  src/display.rs      DisplayHandle & peer display forwarding
  src/node.rs         AppState (with AppState::new), UiHooks & Module traits
  src/persona.rs      embedded personas/*.json catalog, param/voice helpers
  src/prompt.rs       persona, prompt builders & speaker output safety gates
  src/audio.rs        portable PCM16/WAV encoder
  src/types.rs        shared types, url_encode_component & schema normalizer

personas/             git-tracked shared fleet persona definitions (*.json)

tools/                mayphus-tools (built-in passive tool modules; no WS deps)
  src/navigation.rs   driving route planning, turn tracking & /api/navigation/*
  src/timers.rs       schedule parsing, LocalTimerStore, /api/timers* & scheduler
  src/weather.rs      cached Open-Meteo weather & geocoding lookup

sense/                mayphus-sense (proactive perception & event engine; optional `sense` feature)
  src/lib.rs          public facade, portable trigger types & attach()
  src/rules.rs        transition matching, quiet-hours & prompt builders
  src/engine.rs       L0 reflex, L1 triage, L2 attention loop & /api/triggers*, /api/events
  src/ha_ws.rs        Home Assistant WebSocket subscriber & reconnect loop

voice/                mayphus-voice (realtime duplex voice & cached TTS)
  src/lib.rs          crate facade & routes() (/voice/stream, /api/voice/tts)
  src/stream.rs       WS session coordinator, persona reload & reconnect buffering
  src/session.rs      live session setup & post-session memory synthesis
  src/turn.rs         turn state, barge-in & early visual director trigger
  src/events.rs       Gemini Live & Qwen Realtime event loop
  src/tools.rs        lean voice toolset (≤ 12 default tools) via MeshToolFilter
  src/duck.rs         media ducking guard
  src/gemini_live.rs  Gemini Live setup & TTS API client
  src/qwen_realtime.rs Qwen Realtime frame encoding
  src/tts.rs          cached server TTS (/api/voice/tts)

stage/                mayphus-stage (unified room stage: A2UI v1.0, standby, Visual Director, atmosphere, photos, web display & optional media)
  src/a2ui/           mod.rs, surfaces.rs, art.rs (portable, --no-default-features)
  src/actions.rs      A2UI action dispatcher (feature `server`)
  src/atmosphere.rs   dynamic room atmosphere & time-travel orchestration (feature `server`)
  src/director.rs     dual-channel async Visual Director (feature `server`)
  src/photos.rs       Apple Photos osxphotos peer bridge (feature `server`)
  src/standby.rs      living standby stage (`clock`/`atmosphere`/`gallery` modes, contextual focus cue, overnight TV dim)
  src/visuals.rs      photo fetcher & disk cache (feature `server`)
  src/web.rs          embedded #000000 /display, SSE & /api/a2ui/action (feature `web`)
  src/media/          mpv playback, library scan/resume, HDMI CEC & stage yield/auto-resume (optional feature `media`)
  assets/             web_ui.html, display_ui.html

mcp/                  mayphus-mcp (symmetric MCP client & server)
  src/client.rs       McpManager, /api/mcp/config & attach()
  src/transport.rs    stdio & HTTP/SSE JSON-RPC transports
  src/server.rs       stdio JSON-RPC server (`mayphus mcp`) reusing NodeClient

cli/                  mayphus-cli (`mayphus` binary, lean CLI & assembly)
  src/main.rs         CLI dispatch & node daemon entry
  src/cli.rs          shared config/env loader & NodeClient resolver
  src/cmd/            mod.rs, ask.rs, memory.rs, persona.rs, status.rs, timers.rs
  src/tools.rs        node I/O tools (speaker, media, display, edge LED)
  src/speaker.rs      local TTS playback & stop
  src/init.rs         interactive ~/.mayphus/ setup wizard
  src/memory_eval.rs  20-case golden memory synthesis eval (feature `eval-memory`)

ports/
  a2ui-parse/         shared zero-dep A2UI v1.0 surface parser for native pixel renderers (`esp32`, `nexus-6p`)
  android/            Shared JNI core (`jni/`), common Java (`common/`), and 3 APK flavors (`flavors/{appliance,phone,tv}/`)
  echo-dot/           Echo Dot 2 Rust edge bridge (`edge/`), C/NEON DSP & Fire OS scripts
  esp32/              generic ESP32-S3 thin client (`/voice/stream` + native A2UI v1.0 240×240 renderer)
  nexus-6p/           bare-Linux aarch64 Nexus 6P daemon (direct `/dev/graphics/fb0` OLED + `libtinyalsa.so`)
  sip/                zero-Asterisk LAN SIP+RTP desk phone bridge (`lib.rs`, `proto.rs`, `bridge.rs`, `codec.rs`) over `/voice/stream`
  web/                `wasm32-unknown-unknown` browser node (`core` + `tools` + `ui`, `default-features = false`)
ops/                  parameterized deploy, backup, shared adb-common.sh & HIL scripts & Pi 4 kiosk
examples/             generic env, systemd templates & YouTube Live bridge/overlay
```

## Core Design Invariants

- **One agent core (`core/src/agent/`):** Voice `delegate`, `POST /api/agent`, and `mayphus ask` all route through `run_agent_turn` and `execute_core_tool` instead of duplicating agent loops.
- **Tiered living memory (`core/src/store/memory.rs`):** SQLite-backed memory with Ebbinghaus decay, FTS5 search, tombstone-based LWW sync across `memories`, `messages`, and `timers`, and sleep-time consolidation (`agent/consolidation.rs`).
- **Dual-channel A2UI v1.0 visuals (`ui/`, [docs/a2ui.md](a2ui.md)):** The Visual Director launches early at `tts_start` via fast JSON LLM so minimal `#000000` A2UI v1.0 cards and real photos render while voice is still speaking. REST/MCP pushes (`POST /api/display/card`, `/api/display/clear`) await peer receipts and report `ok`, `visible`, `localSubscribers`, `subscribers`, and `mediaPlaying`. `core/` hooks into `ui/` strictly via the `UiHooks` trait (`NoopUiHooks` default).
- **Lean voice toolset & safety gates (`voice/`, `core/src/prompt.rs`):** Default voice tools stay compact (≤ 12), shared tool assembly uses `core/src/agent/tools.rs::collect_mesh_tools`, and hard-coded speaker output gates (`phone_call_active`, default quiet hours `23:00–06:00`) guard audio playback without static per-user profiles.
- **Proactive sensory triggers (`sense/`):** Combines zero-LLM L0 reflexes (debounce, cooldown, state preconditions), L1 rule-scoped agent triage, and an L2 coalesced/periodic rolling sensory timeline attention loop driven by Home Assistant WebSocket events and `/api/events`. Guarded by quiet hours, per-hour call/SMS budgets, and `NOOP` bias, while adding zero voice tools.
- **OpenAI-compatible & Gemini LLM adapters (`core/src/llm/`):** Supports Gemini (including `thoughtSignature` preservation across tool steps and transient transport retry) alongside OpenAI-compatible text endpoints.
- **Single HTTP client & config surface (`core/src/client.rs`, `core/src/config.rs`):** `NodeClient` backs both `cli` and `mcp` server; cross-cutting env flags (`display_peer`, `automation_leader`, `standby_display`, `weather_city`, `display_mode`, `voice_dev_tools`, `duck_media`) are parsed once into `NodeConfig`.

## External Agents (`mayphus mcp`)

Any MCP-compatible agent framework (Antigravity, CrewAI, Python `mcp` SDK / PyAgent, Claude Desktop, Cursor) can talk to the Mayphus fleet over stdio JSON-RPC 2.0:

```json
{
  "mcpServers": {
    "mayphus": {
      "command": "mayphus",
      "args": ["mcp"],
      "env": {
        "MAYPHUS_STATUS_URL": "http://<hub-ip>:9123"
      }
    }
  }
}
```

Exposed tools:
- `mayphus_ask` — run natural-language tasks through the hub Personal Agent
- `mayphus_memory` — `list`, `search`, `add`, or `forget` synced living memories
- `mayphus_timers` — `list`, `set`, `cancel`, or `snooze` synced timers/alarms/reminders
- `mayphus_display` — `show` a minimal A2UI v1.0 card/image or `clear` back to `#000000`
- `mayphus_persona` — `list`, `get`, `set`, `tune`, or `reset` the shared fleet-wide AI persona
- `mayphus_nodes` — inspect hub health, connected peers, and MCP tool count
- `mayphus_tool_call` — invoke a specific mesh or Home Assistant `mcp_*` tool (optional `node_id`)
