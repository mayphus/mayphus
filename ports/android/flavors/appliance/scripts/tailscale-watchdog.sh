#!/system/bin/sh
# Supervises native ARM64 tailscaled on Android root appliances:
# - Installs ip rule pref 5240 (fwmark 0x80000 -> goto 10000) so tailscaled's own
#   sockets bypass its 5250 unreachable rule and reach Android netd's wlan0/rmnet tables.
# - Keeps tailscaled always online on the tailnet (~30 MB RSS).
# - Reads TAILSCALE_EXIT_NODE and HOME_WIFI_SSID from config.properties (or env vars);
#   enables --exit-node away from home Wi-Fi and clears it when back on home Wi-Fi.
# - Minimizes battery wakeups (checks wlan0 IP before calling dumpsys wifi) and caps logs.

TS_DIR="/data/local/mayphus/tailscale"
TS_DAEMON="$TS_DIR/tailscaled"
TS_CLI="$TS_DIR/tailscale"
TS_SOCK="$TS_DIR/tailscaled.sock"
TS_STATE="$TS_DIR/tailscaled.state"
TS_LOG="$TS_DIR/tailscaled.log"
WD_LOG="$TS_DIR/watchdog.log"
PID_FILE="$TS_DIR/watchdog.pid"
CFG_FILE="/data/user/0/org.mayphus.node/files/config.properties"
POLL_SECS=10
MAX_LOG_BYTES=524288

if [ ! -x "$TS_DAEMON" ] || [ ! -x "$TS_CLI" ]; then
  exit 0
fi

# Singleton guard: stop any older watchdog instance.
if [ -f "$PID_FILE" ]; then
  OLD_PID="$(cat "$PID_FILE" 2>/dev/null || true)"
  if [ -n "$OLD_PID" ] && [ "$OLD_PID" != "$$" ] && kill -0 "$OLD_PID" 2>/dev/null; then
    kill -TERM "$OLD_PID" 2>/dev/null || true
    sleep 0.3
    kill -KILL "$OLD_PID" 2>/dev/null || true
  fi
fi
echo "$$" > "$PID_FILE"

log() {
  echo "$(date '+%Y-%m-%d %H:%M:%S') [ts-watchdog] $*" >> "$WD_LOG"
}

cap_log() {
  local path="$1"
  [ -f "$path" ] || return 0
  local sz
  sz="$(wc -c < "$path" 2>/dev/null | tr -d ' ')"
  if [ -n "$sz" ] && [ "$sz" -gt "$MAX_LOG_BYTES" ] 2>/dev/null; then
    tail -c 65536 "$path" > "${path}.1" 2>/dev/null || true
    : > "$path" 2>/dev/null || true
  fi
}

read_cfg_key() {
  local key="$1"
  if [ -f "$CFG_FILE" ]; then
    sed -n "s/^${key}=//p" "$CFG_FILE" 2>/dev/null | head -n 1 | tr -d '\r\n'
  fi
}

ensure_ip_rules() {
  if ! ip rule list 2>/dev/null | grep -q '^5240:'; then
    ip rule add pref 5240 fwmark 0x80000/0xff0000 goto 10000 2>/dev/null || true
  fi
  if ! ip -6 rule list 2>/dev/null | grep -q '^5240:'; then
    ip -6 rule add pref 5240 fwmark 0x80000/0xff0000 goto 10000 2>/dev/null || true
  fi
}

ensure_tailscaled() {
  if ! pidof tailscaled >/dev/null 2>&1; then
    log "starting tailscaled (GOMEMLIMIT=48MiB)..."
    GOMEMLIMIT=48MiB nohup "$TS_DAEMON" \
      --tun=tailscale0 \
      --state="$TS_STATE" \
      --socket="$TS_SOCK" \
      >> "$TS_LOG" 2>&1 </dev/null &
    sleep 2
  fi
}

current_wlan_ip() {
  ip -4 addr show dev wlan0 2>/dev/null | sed -n 's/.*inet \([0-9.]*\).*/\1/p' | head -n 1
}

query_wifi_ssid() {
  local line
  line="$(dumpsys wifi 2>/dev/null | grep -m1 'mWifiInfo SSID:' || true)"
  case "$line" in
    *"Supplicant state: COMPLETED"*)
      echo "$line" | sed -n 's/.*mWifiInfo SSID: "\([^"]*\)".*/\1/p'
      ;;
    *)
      echo ""
      ;;
  esac
}

is_home_ssid() {
  local ssid="$1"
  local list="$2"
  [ -z "$ssid" ] && return 1
  [ -z "$list" ] && return 1
  local old_ifs="$IFS"
  IFS=','
  for item in $list; do
    if [ "$ssid" = "$item" ]; then
      IFS="$old_ifs"
      return 0
    fi
  done
  IFS="$old_ifs"
  return 1
}

log "started (pid=$$, poll=${POLL_SECS}s)"
LAST_MODE=""
LAST_WLAN_IP="__init__"
CACHED_SSID=""
TICK=0

while true; do
  ensure_ip_rules
  ensure_tailscaled
  cap_log "$TS_LOG"
  cap_log "$WD_LOG"

  EXIT_NODE="$(read_cfg_key TAILSCALE_EXIT_NODE)"
  [ -z "$EXIT_NODE" ] && EXIT_NODE="${MAYPHUS_TAILSCALE_EXIT_NODE:-}"
  HOME_LIST="$(read_cfg_key HOME_WIFI_SSID)"
  [ -z "$HOME_LIST" ] && HOME_LIST="${HOME_WIFI_SSID:-}"

  if [ -n "$EXIT_NODE" ]; then
    WLAN_IP="$(current_wlan_ip)"
    if [ -z "$WLAN_IP" ]; then
      CACHED_SSID=""
      LAST_WLAN_IP=""
    elif [ "$WLAN_IP" != "$LAST_WLAN_IP" ] || [ $((TICK % 6)) -eq 0 ]; then
      CACHED_SSID="$(query_wifi_ssid)"
      LAST_WLAN_IP="$WLAN_IP"
    fi

    if is_home_ssid "$CACHED_SSID" "$HOME_LIST"; then
      WANT_MODE="direct"
    else
      if ip -4 addr show 2>/dev/null | grep -qE 'inet .*(wlan0|rmnet_data)'; then
        WANT_MODE="exit"
      else
        WANT_MODE=""
      fi
    fi

    if [ -n "$WANT_MODE" ] && [ "$WANT_MODE" != "$LAST_MODE" ]; then
      if [ "$WANT_MODE" = "exit" ]; then
        if "$TS_CLI" --socket="$TS_SOCK" set --exit-node="$EXIT_NODE" --exit-node-allow-lan-access=true >/dev/null 2>&1; then
          LAST_MODE="exit"
          log "exit-node ENABLED ($EXIT_NODE) [ssid=${CACHED_SSID:-<cellular>}]"
        fi
      else
        if "$TS_CLI" --socket="$TS_SOCK" set --exit-node= >/dev/null 2>&1; then
          LAST_MODE="direct"
          log "exit-node CLEARED (on home Wi-Fi ssid=$CACHED_SSID)"
        fi
      fi
    fi
  fi

  TICK=$((TICK + 1))
  sleep "$POLL_SECS"
done
