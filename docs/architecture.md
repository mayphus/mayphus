# Architecture

Mayphus is a unified **Rust Personal Agent Core** monorepo built around a single immutable peer core shared by servers, displays, speakers, and phones.

## Workspace Layout

```text
core/                 mayphus (personal agent & peer mesh kernel)
  src/agent/          mod.rs, tools.rs, consolidation.rs
  src/llm/            mod.rs (OpenAI-compatible + Gemini + DashScope web search), memory.rs
  src/mesh/           mod.rs, routing.rs, sync.rs
  src/store/          mod.rs, memory.rs, messages.rs, timers.rs
  src/http/           mod.rs (REST & WS routes + pluggable extension), config.rs (/api/config)
  src/node.rs         AppState, DisplayHandle, UiHooks & Skill trait
  src/prompt.rs       persona, prompt builders & speaker output safety gates
  src/audio.rs        portable PCM16/WAV encoder
  src/types.rs        shared types, url_encode_component & schema normalizer

skills/               mayphus-skills (built-in pluggable skills)
  src/timers.rs       schedule parsing, LocalTimerStore, /api/timers* & scheduler
  src/weather.rs      cached Open-Meteo weather & geocoding lookup

voice/                mayphus-voice (realtime duplex voice & cached TTS)
  src/lib.rs          /voice/stream WS handler & routes()
  src/session.rs      live session lifecycle & memory synthesis
  src/turn.rs         turn state, barge-in & early visual director trigger
  src/events.rs       Gemini Live & Qwen Realtime event loop
  src/tools.rs        lean voice toolset (≤ 12 default tools)
  src/duck.rs         media ducking guard
  src/gemini_live.rs  Gemini Live setup & TTS API client
  src/qwen_realtime.rs Qwen Realtime frame encoding
  src/tts.rs          cached server TTS (/api/voice/tts)

ui/                   mayphus-ui (A2UI, Visual Director & web display)
  src/a2ui/           mod.rs, surfaces.rs (portable, --no-default-features)
  src/actions.rs      A2UI action dispatcher (feature `server`)
  src/director.rs     dual-channel async Visual Director (feature `server`)
  src/visuals.rs      photo fetcher & disk cache (feature `server`)
  src/web.rs          embedded #000000 /display, SSE & /api/a2ui/action (feature `web`)
  assets/             web_ui.html, display_ui.html

mcp/                  mayphus-mcp (symmetric MCP client & server)
  src/client.rs       McpManager, stdio & HTTP/SSE transports, /api/mcp/config & attach()
  src/server.rs       HubClient & stdio JSON-RPC server (`mayphus mcp`)

media/                mayphus-media (optional `media` feature on cli)
  src/lib.rs          mpv playback, IPC, HDMI CEC & Stage yield/auto-resume
  src/library.rs      local library scan, natural sorting & progress resume

cli/                  mayphus-cli (`mayphus` binary, lean CLI & assembly)
  src/main.rs         CLI dispatch & node daemon entry
  src/cli.rs          shared config/env loader & HTTP client
  src/inspect.rs      `ask`, `memory`, `timers` subcommands
  src/status.rs       `status`, `nodes`, `doctor` subcommands
  src/tools.rs        node I/O tools (speaker, media, display, edge LED)
  src/speaker.rs      local TTS playback & stop
  src/init.rs         interactive ~/.mayphus/ setup wizard
  src/memory_eval.rs  20-case golden memory synthesis eval (feature `eval-memory`)

ports/
  android/            Shared JNI core (`jni/`), common Java (`common/`), and 3 APK flavors (`flavors/{appliance,phone,tv}/`)
  echo-dot/           Echo Dot 2 Rust edge bridge (`edge/`), C/NEON DSP & Fire OS scripts
  esp32/              generic ESP32-S3 thin client (`/voice/stream` + `/api/display/frame`)
ops/                  parameterized deploy, backup & HIL scripts (reads gitignored .env.local) & Pi 4 kiosk
examples/             generic env & systemd templates
```

## Core Design Invariants

- **One agent core (`core/src/agent/`):** Voice `delegate`, `POST /api/agent`, and `mayphus ask` all route through `run_agent_turn` and `execute_core_tool` instead of duplicating agent loops.
- **Tiered living memory (`core/src/store/memory.rs`):** SQLite-backed memory with Ebbinghaus decay, FTS5 search, tombstone-based LWW sync across `memories`, `messages`, and `timers`, and sleep-time consolidation (`agent/consolidation.rs`).
- **Dual-channel A2UI visuals (`ui/`):** The Visual Director launches early at `tts_start` via fast JSON LLM (`gemini-2.5-flash-lite`, `thinkingBudget: 0`) so minimal `#000000` A2UI v0.8 cards and real photos render while voice is still speaking. REST/MCP pushes (`POST /api/display/card`, `/api/display/clear`) await peer receipts and report `ok`, `visible`, `localSubscribers`, `subscribers`, and `mediaPlaying`. `core/` hooks into `ui/` strictly via the `UiHooks` trait (`NoopUiHooks` default).
- **Lean voice toolset & safety gates (`core/src/voice/`, `core/src/prompt.rs`):** Default voice tools stay compact (≤ 12), and hard-coded speaker output gates (`phone_call_active`, default quiet hours `23:00–06:00`) guard audio playback without static per-user profiles.
- **OpenAI-compatible & Gemini LLM adapters (`core/src/llm/`):** Supports Gemini (including `thoughtSignature` preservation across tool steps and transient transport retry) alongside OpenAI-compatible text endpoints.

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
- `mayphus_display` — `show` a minimal A2UI card/image or `clear` back to `#000000`
- `mayphus_nodes` — inspect hub health, connected peers, and MCP tool count
- `mayphus_tool_call` — invoke a specific mesh or Home Assistant `mcp_*` tool (optional `node_id`)
