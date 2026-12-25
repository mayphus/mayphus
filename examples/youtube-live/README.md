# YouTube Live Chat -> Mayphus Bridge

Minimal standalone Python bridge (zero third-party packages) that reads YouTube live chat via the official **YouTube Data API v3**, runs an LLM safety/relevance filter (strict JSON, fails closed), and forwards approved natural-language requests to Mayphus `POST /api/agent`.

Replies are **silent by default**; set `SPEAK_REPLIES=1` (e.g. with `SPEAK_NODE_ID=echo-dot` and optional `SPEAK_QUIET_HOURS=23:00-06:00`) to speak short replies through a Mayphus speaker via `POST /api/tools/call` (`speaker_speak`).

## Quick Local Test (`--stdin --dry-run`)

```bash
export GEMINI_API_KEY="your-key"   # or MAYPHUS_LLM_API_KEY / ~/.mayphus/auth.json
printf "alice: set the desk lamp to 100%% cool white\nbob: lol hi everyone\n" \
  | python3 examples/youtube-live/bridge.py --stdin --dry-run
```

## Run with Official YouTube Data API v3

1. Enable **YouTube Data API v3** in Google Cloud Console and create an API key.
2. Copy the env template and fill in your values (`.env` is gitignored):

```bash
cp examples/youtube-live/env.example examples/youtube-live/.env
chmod 600 examples/youtube-live/.env
```

3. Run the bridge directly with standard Python 3 (no venv or pip install required):

```bash
python3 examples/youtube-live/bridge.py --env-file examples/youtube-live/.env
```

*(Existing shell environment variables override values from `--env-file`. If no LLM API key env var is set, `bridge.py` automatically falls back to keys in `{MAYPHUS_DATA_DIR or ~/.mayphus}/auth.json` — matching Mayphus core. Adaptive polling defaults to 10s when active and 45s when idle to stay under YouTube's free daily API quota.)*

## RTMP Stream Launcher (`stream.sh`)

`stream.sh` pushes an RTSP camera stream to YouTube RTMP with `ffmpeg` and supports live-reloading English overlay text files (`OVERLAY_HEADER_FILE` and `OVERLAY_STATUS_FILE`).

## Unit Tests

```bash
python3 -m unittest discover -s examples/youtube-live -v
```
