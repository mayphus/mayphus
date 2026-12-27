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

# Bring up standalone Wi-Fi (wpa_supplicant + static IP/route) when provisioned.
WPA_CONF="$BASE/wpa_supplicant.conf"
WIFI_ENV="$BASE/wifi.env"
if [ -f "$WPA_CONF" ]; then
  stop wpa_supplicant >/dev/null 2>&1 || true
  for p in $(pidof wpa_supplicant 2>/dev/null || true); do
    kill -TERM "$p" >/dev/null 2>&1 || true
  done
  sleep 0.5
  for p in $(pidof wpa_supplicant 2>/dev/null || true); do
    kill -KILL "$p" >/dev/null 2>&1 || true
  done
  cp -f "$WPA_CONF" /data/vendor/wifi/wpa/wpa_supplicant.conf
  chown wifi:wifi /data/vendor/wifi/wpa/wpa_supplicant.conf
  chmod 660 /data/vendor/wifi/wpa/wpa_supplicant.conf
  restorecon /data/vendor/wifi/wpa/wpa_supplicant.conf 2>/dev/null || true
  rm -f /data/vendor/wifi/wpa/sockets/wlan0
  ip link set wlan0 up >/dev/null 2>&1 || true
  /vendor/bin/hw/wpa_supplicant -B -i wlan0 -D nl80211 -c /data/vendor/wifi/wpa/wpa_supplicant.conf >> "$BASE/wpa.log" 2>&1 || true
  if [ -f "$WIFI_ENV" ]; then
    # shellcheck disable=SC1090
    . "$WIFI_ENV"
    if [ -n "${WIFI_IP:-}" ]; then
      ip addr replace "$WIFI_IP" dev wlan0 >/dev/null 2>&1 || true
    fi
    if [ -n "${WIFI_GW:-}" ]; then
      ip route replace default via "$WIFI_GW" dev wlan0 >/dev/null 2>&1 || true
    fi
    ip rule del pref 100 from all lookup main >/dev/null 2>&1 || true
    ip rule add pref 100 from all lookup main >/dev/null 2>&1 || true
    if [ -n "${WIFI_DNS:-${WIFI_GW:-}}" ]; then
      setprop net.dns1 "${WIFI_DNS:-$WIFI_GW}" >/dev/null 2>&1 || true
    fi
  fi
  # Wait briefly for wpa_supplicant ctrl_interface socket so mayphus-nexus6p can kick it on startup.
  i=0
  while [ ! -S /data/vendor/wifi/wpa/sockets/wlan0 ] && [ "$i" -lt 6 ]; do
    sleep 0.5
    i=$((i + 1))
  done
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
