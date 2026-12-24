# Architecture

Mayphus is a unified **Rust Personal Agent Core** monorepo built around a single immutable peer core shared by servers, displays, speakers, and phones.

## Workspace Layout

```text
core/                 mayphus-core (shared peer core)
  src/agent/          mod.rs, tools.rs, consolidation.rs
  src/llm/            mod.rs (OpenAI-compatible + Gemini), gemini_live.rs, memory.rs
  src/voice/          mod.rs (TurnState, barge-in), session.rs, duck.rs, tools.rs
  src/display/        mod.rs, director.rs, visuals.rs
  src/a2ui/           mod.rs, surfaces.rs, actions.rs
  src/mesh/           mod.rs, routing.rs, sync.rs
  src/store/          mod.rs, memory.rs, messages.rs, timers.rs
  src/http.rs         REST & WebSocket routes
  src/mcp.rs          MCP client (stdio & HTTP/SSE) + schema normalization
  src/web_ui.rs       embedded #000000 /display canvas & onboarding UI
  src/prompt.rs       persona, prompt builders & speaker output safety gates
  src/audio.rs        portable PCM16/WAV encoder + cached server TTS
  src/timers.rs       schedule parsing & timer A2UI cards
  src/weather.rs      cached weather & geocoding lookup

cli/                  mayphus-cli (`mayphus` binary)
  src/main.rs         CLI dispatch & node daemon entry
  src/cli.rs          shared config/env loader & HTTP client
  src/inspect.rs      `ask`, `memory`, `timers` subcommands
  src/status.rs       `status`, `nodes`, `doctor` subcommands
  src/mcp_server.rs   standard stdio MCP server (`mayphus mcp`)
  src/tools.rs        node I/O tools (speaker, media, display, edge LED)
  src/speaker.rs      local TTS playback & stop
  src/media/          mpv playback, progress resume & HDMI CEC (feature `media`)
  src/edge_audio/     VAD, wake capture & barge-in (feature `edge`)
  src/echo_dsp.rs     WebRTC AEC3 + RNNoise DSP (feature `echo-dsp`)
  src/led.rs          LED ring animations (feature `edge`)
  src/init.rs         interactive ~/.mayphus/ setup wizard
  src/memory_eval.rs  20-case golden memory synthesis eval (feature `eval-memory`)

devices/
  android/            Mi 8 JNI core + headless Java APK + native helper
  echo-dot/           Echo Dot 2 ARMv7 C ALSA/AEC/wake-word + Fire OS scripts
  esp32/              experimental ESP32-S3 firmware
examples/             generic env & systemd templates
```

## Core Design Invariants

- **One agent core (`core/src/agent/`):** Voice `delegate`, `POST /api/agent`, and `mayphus ask` all route through `run_agent_turn` and `execute_core_tool` instead of duplicating agent loops.
- **Tiered living memory (`core/src/store/memory.rs`):** SQLite-backed memory with Ebbinghaus decay, FTS5 search, tombstone-based LWW sync across `memories`, `messages`, and `timers`, and sleep-time consolidation (`agent/consolidation.rs`).
- **Dual-channel A2UI visuals (`core/src/display/`, `core/src/a2ui/`):** The Visual Director launches early at `tts_start` via fast JSON LLM (`gemini-2.5-flash-lite`, `thinkingBudget: 0`) so minimal `#000000` A2UI v0.8 cards and real photos render while voice is still speaking. REST/MCP pushes (`POST /api/display/card`, `/api/display/clear`) await peer receipts and report `ok`, `visible`, `localSubscribers`, `subscribers`, and `mediaPlaying`.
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
