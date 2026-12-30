#!/system/bin/sh
# Supervises native ARM64 tailscaled on Mi 8 (LineageOS 15 root appliance):
# - Installs ip rule pref 5240 (fwmark 0x80000 -> goto 10000) so tailscaled's own
#   sockets bypass its 5250 unreachable rule and reach Android netd's wlan0/rmnet tables.
# - Keeps tailscaled always online on the tailnet (26 MB RSS).
# - Automatically enables --exit-node=router away from home Wi-Fi (4G/5G or outside Wi-Fi)
#   and clears --exit-node= on home Wi-Fi (default SSID "echo", configurable via HOME_WIFI_SSID).

TS_DIR="/data/local/mayphus/tailscale"
TS_DAEMON="$TS_DIR/tailscaled"
TS_CLI="$TS_DIR/tailscale"
TS_SOCK="$TS_DIR/tailscaled.sock"
TS_STATE="$TS_DIR/tailscaled.state"
TS_LOG="$TS_DIR/tailscaled.log"
WD_LOG="$TS_DIR/watchdog.log"
PID_FILE="$TS_DIR/watchdog.pid"
CFG_FILE="/data/user/0/org.mayphus.node/files/config.properties"
EXIT_NODE="${MAYPHUS_TAILSCALE_EXIT_NODE:-100.108.10.2}"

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

read_home_ssids() {
  local raw=""
  if [ -f "$CFG_FILE" ]; then
    raw="$(sed -n 's/^HOME_WIFI_SSID=//p' "$CFG_FILE" 2>/dev/null | head -n 1 | tr -d '\r\n')"
  fi
  if [ -z "$raw" ]; then
    raw="echo"
  fi
  echo "$raw"
}

current_wifi_ssid() {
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

log "started (pid=$$, exit_node=$EXIT_NODE)"
LAST_MODE=""

while true; do
  ensure_ip_rules
  ensure_tailscaled

  HOME_LIST="$(read_home_ssids)"
  SSID="$(current_wifi_ssid)"
  if is_home_ssid "$SSID" "$HOME_LIST"; then
    WANT_MODE="direct"
  else
    # Only engage exit node if an uplink (cellular or external Wi-Fi) has a route.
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
        log "exit-node ENABLED ($EXIT_NODE) [ssid=${SSID:-<cellular>}]"
      fi
    else
      if "$TS_CLI" --socket="$TS_SOCK" set --exit-node= >/dev/null 2>&1; then
        LAST_MODE="direct"
        log "exit-node CLEARED (on home Wi-Fi ssid=$SSID)"
      fi
    fi
  fi

  sleep 5
done
