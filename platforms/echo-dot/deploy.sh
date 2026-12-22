#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/adb.sh
source "$ROOT_DIR/scripts/adb.sh"

echo "[echo-dot] 1/6 running config tests..."
(cd "$ROOT_DIR" && python3 -m unittest discover -s test -p "test_*.py")

echo "[echo-dot] 2/6 ensuring partition backup exists..."
bash "$ROOT_DIR/scripts/backup.sh"

echo "[echo-dot] 3/6 building ARMv7 mayphus-node and mayphus-echo-audio..."
bash "$ROOT_DIR/scripts/build.sh"

echo "[echo-dot] 4/6 verifying connected Echo Dot..."
echo_dot_select_adb
CODENAME="$(dot_adb shell getprop ro.product.device | tr -d '\r\n')"
if [ "${FORCE:-0}" != "1" ] && [ "$CODENAME" != "biscuit_puffin" ] && [ "$CODENAME" != "biscuit" ]; then
  echo "[echo-dot] ERROR: expected biscuit_puffin/biscuit, got '$CODENAME' (set FORCE=1 to override)" >&2
  exit 1
fi

TMP_ENV="$(mktemp "${TMPDIR:-/tmp}/echo-dot-node.env.XXXXXX")"
TMP_AUTH=""
TMP_SECRETS=""
TMP_SCM=""
cleanup() {
  rm -f "$TMP_ENV"
  if [ -n "$TMP_AUTH" ]; then
    rm -f "$TMP_AUTH"
  fi
  if [ -n "$TMP_SECRETS" ]; then
    rm -f "$TMP_SECRETS"
  fi
  if [ -n "$TMP_SCM" ]; then
    rm -f "$TMP_SCM"
  fi
}
trap cleanup EXIT

cat > "$TMP_ENV" <<EOF
MAYPHUS_NODE_ID=${DEVICE_NAME}
VOICE_URL=${VOICE_URL}
PEERS=${PEERS:-}
MAYPHUS_VOICE_URL=${VOICE_URL}
MAYPHUS_PEERS=${PEERS:-}
EOF

echo "[echo-dot] 5/6 syncing clock, auth/brain, wake model, binaries & config to /data/local/mayphus/..."
UTC_NOW="$(date -u +%m%d%H%M%Y.%S)"
dot_adb shell "date -u $UTC_NOW >/dev/null 2>&1 || true; echo \"[echo-dot] clock: \$(date -u)\""

dot_adb shell "mkdir -p /data/local/mayphus/data"
dot_adb push "$ROOT_DIR/build/mayphus-node" /data/local/mayphus/mayphus-node >/dev/null
dot_adb push "$ROOT_DIR/build/mayphus-echo-audio" /data/local/mayphus/mayphus-echo-audio >/dev/null
dot_adb push "$ROOT_DIR/models/alexa/alexa.tflite" /data/local/mayphus/alexa.tflite >/dev/null
if [ -f "$ROOT_DIR/models/stop/stop.tflite" ]; then
  dot_adb push "$ROOT_DIR/models/stop/stop.tflite" /data/local/mayphus/stop.tflite >/dev/null
fi
dot_adb push "$ROOT_DIR/scripts/start-mayphus.sh" /data/local/mayphus/start-mayphus.sh >/dev/null
dot_adb push "$ROOT_DIR/config/services.disable" /data/local/mayphus/services.disable >/dev/null
dot_adb push "$TMP_ENV" /data/local/mayphus/node.env >/dev/null

# Sync auth.json (Gemini / DeepInfra keys) for standalone mode.
if [ -f "$HOME/.mayphus/auth.json" ]; then
  dot_adb push "$HOME/.mayphus/auth.json" /data/local/mayphus/data/auth.json >/dev/null
  dot_adb shell "chmod 600 /data/local/mayphus/data/auth.json"
  echo "[echo-dot] synced local ~/.mayphus/auth.json"
elif [ -n "${HUB_HOST:-}" ] && ssh -o ConnectTimeout=2 "$HUB_HOST" 'test -f ~/.mayphus/auth.json' 2>/dev/null; then
  TMP_AUTH="$(mktemp "${TMPDIR:-/tmp}/echo-dot-auth.json.XXXXXX")"
  chmod 600 "$TMP_AUTH"
  scp -q "$HUB_HOST:~/.mayphus/auth.json" "$TMP_AUTH"
  dot_adb push "$TMP_AUTH" /data/local/mayphus/data/auth.json >/dev/null
  dot_adb shell "chmod 600 /data/local/mayphus/data/auth.json"
  echo "[echo-dot] synced ~/.mayphus/auth.json from $HUB_HOST"
else
  echo "[echo-dot] WARNING: no auth.json found locally or on HUB_HOST (Gemini Live needs it for standalone voice)"
fi

# Sync living brain mayphus.scm if present locally or on HUB_HOST.
if [ -f "$HOME/.mayphus/mayphus.scm" ]; then
  dot_adb push "$HOME/.mayphus/mayphus.scm" /data/local/mayphus/data/mayphus.scm >/dev/null
  dot_adb shell "chmod 644 /data/local/mayphus/data/mayphus.scm"
  echo "[echo-dot] synced local ~/.mayphus/mayphus.scm"
elif [ -n "${HUB_HOST:-}" ] && ssh -o ConnectTimeout=2 "$HUB_HOST" 'test -f ~/.mayphus/mayphus.scm' 2>/dev/null; then
  TMP_SCM="$(mktemp "${TMPDIR:-/tmp}/echo-dot-mayphus.scm.XXXXXX")"
  scp -q "$HUB_HOST:~/.mayphus/mayphus.scm" "$TMP_SCM"
  dot_adb push "$TMP_SCM" /data/local/mayphus/data/mayphus.scm >/dev/null
  dot_adb shell "chmod 644 /data/local/mayphus/data/mayphus.scm"
  echo "[echo-dot] synced ~/.mayphus/mayphus.scm from $HUB_HOST"
fi

# Sync Home Assistant / TV secrets without printing secret values.
TMP_SECRETS="$(mktemp "${TMPDIR:-/tmp}/echo-dot-secrets.env.XXXXXX")"
chmod 600 "$TMP_SECRETS"
if [ -n "${MAYPHUS_HA_URL:-}" ] && [ -n "${MAYPHUS_HA_TOKEN:-}" ]; then
  {
    printf 'MAYPHUS_HA_URL=%s\n' "$MAYPHUS_HA_URL"
    printf 'MAYPHUS_HA_TOKEN=%s\n' "$MAYPHUS_HA_TOKEN"
    if [ -n "${MAYPHUS_TV_URL:-}" ]; then
      printf 'MAYPHUS_TV_URL=%s\n' "$MAYPHUS_TV_URL"
    fi
  } > "$TMP_SECRETS"
elif [ -f "$HOME/.mayphus/server.env" ]; then
  grep -E '^(MAYPHUS_HA_URL|MAYPHUS_HA_TOKEN|MAYPHUS_TV_URL)=' "$HOME/.mayphus/server.env" > "$TMP_SECRETS" || true
elif [ -n "${HUB_HOST:-}" ] && ssh -o ConnectTimeout=2 "$HUB_HOST" 'test -f ~/.mayphus/server.env' 2>/dev/null; then
  ssh -o ConnectTimeout=2 "$HUB_HOST" "grep -E '^(MAYPHUS_HA_URL|MAYPHUS_HA_TOKEN|MAYPHUS_TV_URL)=' ~/.mayphus/server.env" > "$TMP_SECRETS" || true
fi
if [ -s "$TMP_SECRETS" ]; then
  dot_adb push "$TMP_SECRETS" /data/local/mayphus/secrets.env >/dev/null
  dot_adb shell "chmod 600 /data/local/mayphus/secrets.env"
  echo "[echo-dot] synced HA/TV secrets to /data/local/mayphus/secrets.env"
fi

dot_adb shell "chmod 755 /data/local/mayphus/mayphus-node /data/local/mayphus/mayphus-echo-audio /data/local/mayphus/start-mayphus.sh && chmod 644 /data/local/mayphus/services.disable /data/local/mayphus/node.env /data/local/mayphus/alexa.tflite && ([ -f /data/local/mayphus/stop.tflite ] && chmod 644 /data/local/mayphus/stop.tflite || true)"

if [ -n "${WIFI_SSID:-}" ] && [[ "${ECHO_DOT_SERIAL:-}" != *:* ]]; then
  bash "$ROOT_DIR/scripts/wifi.sh"
fi

echo "[echo-dot] 6/6 starting Mayphus node and verifying hardware..."
dot_adb shell "/system/bin/sh /data/local/mayphus/start-mayphus.sh"
sleep 2

dot_adb shell '
  echo "--- audio chime test ---"
  /data/local/mayphus/mayphus-echo-audio earcon wake 45
  echo "earcon_exit=$?"
  echo "--- LED pulse test ---"
  LED=/sys/devices/soc/11007000.i2c/i2c-0/0-003f/frame
  printf "%s" "005577005577005577005577005577005577005577005577005577005577005577005577" > "$LED"
  sleep 0.4
  printf "%s" "000000000000000000000000000000000000000000000000000000000000000000000000" > "$LED"
'

bash "$ROOT_DIR/scripts/status.sh"
echo "[echo-dot] deploy complete."
