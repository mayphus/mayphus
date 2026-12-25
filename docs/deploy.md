# Build & Deploy

## Quickstart

```sh
cargo run -p mayphus-cli -- init   # creates ~/.mayphus/node.env
set -a && . ~/.mayphus/node.env && set +a
cargo run -p mayphus-cli           # run node daemon (or `mayphus mcp` for stdio MCP)
```

## Make Targets

```sh
make build            # build mayphus-core and mayphus-cli
make check            # clippy (-D warnings) + --no-default-features + --features edge checks
make test             # core, cli (media,edge), Android config, and Echo Dot config tests
make install          # build release `mayphus`, codesign on macOS, symlink to ~/.local/bin/mayphus
make hil              # physical Hardware-in-the-Loop verification (HIL_ARGS="--no-acoustic" for quiet mode)
make deploy           # deploy hub node (pb62)
make deploy-pi4       # cross-compile & deploy Pi 4 HDMI display/media node
make deploy-android   # build libmayphus_android.so + APK and deploy to Mi 8 (auto ADB_HOST=pb62 fallback)
make deploy-echo-dot  # cross-compile ARMv7 mayphus-cli + mayphus-echo-audio and deploy via USB
make deploy-esp32     # cross-compile & flash ESP32-S3 cube (FLASH=0 to build only)
make deploy-all       # deploy pb62, pi4, mi8, and USB-attached echo-dot (skips echo-dot if unplugged)
```

> Private host configs, systemd units, backups, and the HIL verification runner live in the companion `mayphus-home` repository (`MAYPHUS_HOME`, default `../mayphus-home`).

## Security & Local Overrides

- Always set `MAYPHUS_ADMIN_TOKEN` whenever exposing any Mayphus node beyond a trusted LAN (REST/WS routes require Bearer auth when configured; SSE accepts `?token=` for `EventSource`).
- Keep personal LAN IPs, API keys, and tokens out of Git: use gitignored `devices/*/.env.local`, `~/.mayphus/node.env`, and `~/.mayphus/auth.json` (mode `0600`), and keep your companion ops repo private.

## CLI Commands

```sh
mayphus serve              # start the Mayphus node daemon (default)
mayphus init               # interactive setup wizard for ~/.mayphus/
mayphus ask <task...>      # run a task or question through the Personal Agent
mayphus status [URL]       # show live fleet status
mayphus nodes [URL]        # list self + connected peers
mayphus memory [list|search|add|forget]   # inspect or update synced living memories
mayphus timers [list|set|cancel|snooze]   # manage synced timers, alarms & reminders
mayphus doctor [--e2e]     # check local config and daemon health
mayphus mcp [--url URL]    # run standard stdio MCP server (reads MAYPHUS_ADMIN_TOKEN from env/node.env)
```
