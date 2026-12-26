#!/system/bin/sh
# Runs as root on Nexus 6P (angler). Stops Android UI/Java/Audio services and starts mayphus-nexus6p.
set -u

BASE=/data/local/mayphus
BIN="$BASE/mayphus-nexus6p"
DISABLE_LIST="$BASE/services.disable"
LOG_FILE="$BASE/mayphus-nexus6p.log"
PID_FILE="$BASE/mayphus-nexus6p.pid"

if [ -f "$DISABLE_LIST" ]; then
  while IFS= read -r line || [ -n "$line" ]; do
    svc=$(printf '%s' "$line" | sed 's/#.*//; s/^[[:space:]]*//; s/[[:space:]]*$//')
    [ -z "$svc" ] && continue
    stop "$svc" >/dev/null 2>&1 || true
  done < "$DISABLE_LIST"
fi

if [ -f "$PID_FILE" ]; then
  OLD_PID=$(cat "$PID_FILE" 2>/dev/null || true)
  if [ -n "$OLD_PID" ] && kill -0 "$OLD_PID" 2>/dev/null; then
    kill -TERM "$OLD_PID" >/dev/null 2>&1 || true
    sleep 1
    kill -KILL "$OLD_PID" >/dev/null 2>&1 || true
  fi
fi

for p in $(pidof mayphus-nexus6p 2>/dev/null || true); do
  kill -TERM "$p" >/dev/null 2>&1 || true
done
sleep 0.3

if [ ! -x "$BIN" ]; then
  echo "[mayphus-n6p] ERROR: missing executable $BIN" >> "$LOG_FILE"
  exit 1
fi

export MAYPHUS_ENV_FILE="$BASE/node.env"
nohup "$BIN" >> "$LOG_FILE" 2>&1 < /dev/null &
NEW_PID=$!
echo "$NEW_PID" > "$PID_FILE"
echo "[mayphus-n6p] started pid=$NEW_PID" >> "$LOG_FILE"
