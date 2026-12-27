#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/adb.sh
source "$ROOT_DIR/scripts/adb.sh"

n6p_load_env

echo "[nexus-6p] 1/5 running config tests..."
(cd "$ROOT_DIR" && python3 -m unittest discover -s test -p "test_*.py")

echo "[nexus-6p] 2/5 building aarch64 mayphus-nexus6p..."
bash "$ROOT_DIR/scripts/build.sh"

echo "[nexus-6p] 3/5 verifying device ${DEVICE_SERIAL} on ${ADB_HOST:-local}..."
STATE="$(n6p_adb get-state 2>/dev/null | tr -d '\r\n' || true)"
if [ "$STATE" != "device" ]; then
  echo "[nexus-6p] ERROR: device $DEVICE_SERIAL state is '${STATE:-missing}' (expected 'device')." >&2
  echo "[nexus-6p] hint: if 'unauthorized', reboot the Nexus 6P into Android and tap Allow for ${ADB_HOST:-this host}." >&2
  exit 1
fi

CODENAME="$(n6p_adb shell getprop ro.product.device | tr -d '\r\n')"
if [ "${FORCE:-0}" != "1" ] && [ "$CODENAME" != "$DEVICE_CODENAME" ]; then
  echo "[nexus-6p] ERROR: expected ro.product.device=$DEVICE_CODENAME, got '$CODENAME'" >&2
  exit 1
fi

EXISTING_TOKEN="$(n6p_su 'sed -n "s/^TOKEN=//p" /data/local/mayphus/node.env 2>/dev/null | head -n 1' 2>/dev/null | tr -d '\r\n' || true)"
if [ -z "$EXISTING_TOKEN" ]; then
  ENROLL_URL="${SERVER_URL%/}/api/auth/enroll"
  PAYLOAD="{\"nodeId\":\"${DEVICE_NAME}\",\"name\":\"Nexus 6P\",\"deviceKind\":\"nexus6p\"}"
  if [ -n "${ADB_HOST:-}" ] && [ "$ADB_HOST" != "local" ]; then
    ENROLL_JSON="$(ssh "$ADB_HOST" "curl -fsS -X POST $(printf '%q' "$ENROLL_URL") -H 'content-type: application/json' -d $(printf '%q' "$PAYLOAD")")"
  else
    ENROLL_JSON="$(curl -fsS -X POST "$ENROLL_URL" -H 'content-type: application/json' -d "$PAYLOAD")"
  fi
  EXISTING_TOKEN="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["token"])' "$ENROLL_JSON")"
  echo "[nexus-6p] enrolled nodeId=${DEVICE_NAME} with $ENROLL_URL"
fi

if [ -n "${USB_REVERSE_PORT:-}" ]; then
  echo "[nexus-6p] setting up adb reverse tcp:${USB_REVERSE_PORT} tcp:${USB_REVERSE_PORT}..."
  n6p_adb reverse "tcp:${USB_REVERSE_PORT}" "tcp:${USB_REVERSE_PORT}" >/dev/null
else
  n6p_adb reverse --remove-all >/dev/null 2>&1 || true
fi

TMP_ENV="$(mktemp "${TMPDIR:-/tmp}/n6p-node.env.XXXXXX")"
trap 'rm -f "$TMP_ENV"' EXIT
cat > "$TMP_ENV" <<EOF
NODE_ID=${DEVICE_NAME}
DISPLAY_NAME=Nexus 6P
SERVER_URL=${SERVER_URL}
TOKEN=${EXISTING_TOKEN}
SPEAKER_GAIN=12
BRIGHTNESS=180
STANDBY_BRIGHTNESS=110
TZ_OFFSET_SECS=28800
BAT_MIN=45
BAT_MAX=60
ROTATION=90
THEME=auto
EOF

UTC_NOW="$(date -u +%m%d%H%M%Y.%S)"
echo "[nexus-6p] syncing device clock to UTC ${UTC_NOW}..."
n6p_su "date -u ${UTC_NOW} >/dev/null 2>&1 || true; date -u"

echo "[nexus-6p] 4/5 pushing binary, config & scripts..."
n6p_su "mkdir -p /data/local/mayphus"
n6p_push "$ROOT_DIR/build/mayphus-nexus6p" "/data/local/tmp/mayphus-nexus6p"
n6p_push "$ROOT_DIR/scripts/start-mayphus.sh" "/data/local/tmp/start-mayphus.sh"
n6p_push "$ROOT_DIR/config/services.disable" "/data/local/tmp/services.disable"
n6p_push "$TMP_ENV" "/data/local/tmp/node.env"
n6p_su "
  mv -f /data/local/tmp/mayphus-nexus6p /data/local/mayphus/mayphus-nexus6p
  mv -f /data/local/tmp/start-mayphus.sh /data/local/mayphus/start-mayphus.sh
  mv -f /data/local/tmp/services.disable /data/local/mayphus/services.disable
  mv -f /data/local/tmp/node.env /data/local/mayphus/node.env
  chmod 755 /data/local/mayphus/mayphus-nexus6p /data/local/mayphus/start-mayphus.sh
  chmod 600 /data/local/mayphus/node.env
  chmod 644 /data/local/mayphus/services.disable
"

echo "[nexus-6p] 5/5 installing boot hook and starting mayphus-nexus6p..."
bash "$ROOT_DIR/scripts/install-boot-hook.sh"
n6p_su "/data/local/mayphus/start-mayphus.sh"
sleep 2
bash "$ROOT_DIR/scripts/status.sh"
