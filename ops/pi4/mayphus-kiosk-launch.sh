#!/usr/bin/env bash
set -euo pipefail

MAYPHUS_SCREEN_URL="${MAYPHUS_SCREEN_URL:-http://127.0.0.1:9130}"
DISPLAY_URL="${MAYPHUS_SCREEN_URL%/}/display?mode=tv"
PROFILE_DIR="${MAYPHUS_KIOSK_PROFILE:-/tmp/mayphus-kiosk-profile}"

# Wait briefly for local mayphus node on cold boot
for _ in $(seq 1 20); do
  if curl -fsS --max-time 2 "${MAYPHUS_SCREEN_URL%/}/health" >/dev/null 2>&1; then
    break
  fi
  sleep 1
done

# Prefer native 16:9 1080p @ 60 Hz on TV displays instead of 4K @ 30 Hz
if command -v wlr-randr >/dev/null 2>&1; then
  wlr-randr --output HDMI-A-1 --mode 1920x1080@60Hz >/dev/null 2>&1 || true
fi

# Prefer TV HDMI digital stereo sink over 3.5mm analog jack in PipeWire
if command -v wpctl >/dev/null 2>&1; then
  HDMI_SINK="$(wpctl status 2>/dev/null | awk '
    /Sinks:/ { in_sinks=1; next }
    in_sinks && /(Sources:|Filters:|Streams:|Video|Settings)/ { in_sinks=0 }
    in_sinks && /HDMI/ {
      if (match($0, /[0-9]+\./)) {
        print substr($0, RSTART, RLENGTH-1)
        exit
      }
    }
  ')"
  if [ -n "$HDMI_SINK" ]; then
    wpctl set-default "$HDMI_SINK" >/dev/null 2>&1 || true
    wpctl set-mute "$HDMI_SINK" 0 >/dev/null 2>&1 || true
  fi
fi

mkdir -p "$PROFILE_DIR"
rm -f "${PROFILE_DIR}/SingletonLock" "${PROFILE_DIR}/SingletonCookie" "${PROFILE_DIR}/SingletonSocket"

exec /usr/bin/chromium \
  --kiosk \
  --ozone-platform=wayland \
  --no-first-run \
  --no-default-browser-check \
  --disable-infobars \
  --disable-session-crashed-bubble \
  --disable-features=TranslateUI,MediaRouter \
  --disable-component-update \
  --disable-background-networking \
  --autoplay-policy=no-user-gesture-required \
  --check-for-update-interval=31536000 \
  --password-store=basic \
  --user-data-dir="$PROFILE_DIR" \
  "$DISPLAY_URL"
