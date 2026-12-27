#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=adb.sh
source "$ROOT_DIR/scripts/adb.sh"

n6p_load_env

if [ -z "${WIFI_SSID:-}" ] || [ -z "${WIFI_IP:-}" ] || [ -z "${WIFI_GW:-}" ]; then
  echo "[nexus-6p/wifi] ERROR: set WIFI_SSID, WIFI_IP (CIDR, e.g. 192.168.66.168/24), and WIFI_GW in env or ports/nexus-6p/.env.local" >&2
  exit 1
fi

WIFI_DNS="${WIFI_DNS:-$WIFI_GW}"

TMP_CONF="$(mktemp "${TMPDIR:-/tmp}/n6p-wpa.XXXXXX")"
TMP_ENV="$(mktemp "${TMPDIR:-/tmp}/n6p-wifi.env.XXXXXX")"
trap 'rm -f "$TMP_CONF" "$TMP_ENV"' EXIT

python3 - "$TMP_CONF" <<'PY'
import os, sys

out = sys.argv[1]
ssid = os.environ["WIFI_SSID"]
psk = os.environ.get("WIFI_PSK", "")

def esc(val: str) -> str:
    return val.replace("\\", "\\\\").replace('"', '\\"')

lines = [
    "ctrl_interface=/data/vendor/wifi/wpa/sockets",
    "update_config=1",
    "",
    "network={",
    f'    ssid="{esc(ssid)}"',
]
if psk:
    lines.append(f'    psk="{esc(psk)}"')
else:
    lines.append("    key_mgmt=NONE")
lines.append("}")
lines.append("")

with open(out, "w", encoding="utf-8") as f:
    f.write("\n".join(lines))
PY

cat > "$TMP_ENV" <<EOF
WIFI_IP=${WIFI_IP}
WIFI_GW=${WIFI_GW}
WIFI_DNS=${WIFI_DNS}
EOF

echo "[nexus-6p/wifi] pushing Wi-Fi config for SSID '${WIFI_SSID}' (${WIFI_IP}, gw ${WIFI_GW})..."
n6p_su "mkdir -p /data/local/mayphus"
n6p_push "$TMP_CONF" "/data/local/tmp/n6p-wpa.conf"
n6p_push "$TMP_ENV" "/data/local/tmp/n6p-wifi.env"
n6p_su "
  mv -f /data/local/tmp/n6p-wpa.conf /data/local/mayphus/wpa_supplicant.conf
  mv -f /data/local/tmp/n6p-wifi.env /data/local/mayphus/wifi.env
  chmod 600 /data/local/mayphus/wpa_supplicant.conf /data/local/mayphus/wifi.env
  if [ -x /data/local/mayphus/start-mayphus.sh ]; then
    /data/local/mayphus/start-mayphus.sh
  else
    stop wpa_supplicant >/dev/null 2>&1 || true
    for p in \$(pidof wpa_supplicant 2>/dev/null || true); do kill -TERM \"\$p\" 2>/dev/null || true; done
    sleep 0.5
    cp -f /data/local/mayphus/wpa_supplicant.conf /data/vendor/wifi/wpa/wpa_supplicant.conf
    chown wifi:wifi /data/vendor/wifi/wpa/wpa_supplicant.conf
    chmod 660 /data/vendor/wifi/wpa/wpa_supplicant.conf
    restorecon /data/vendor/wifi/wpa/wpa_supplicant.conf 2>/dev/null || true
    rm -f /data/vendor/wifi/wpa/sockets/wlan0
    ip link set wlan0 up 2>/dev/null || true
    /vendor/bin/hw/wpa_supplicant -B -i wlan0 -D nl80211 -c /data/vendor/wifi/wpa/wpa_supplicant.conf >/data/local/mayphus/wpa.log 2>&1 || true
    ip addr replace ${WIFI_IP} dev wlan0 2>/dev/null || true
    ip route replace default via ${WIFI_GW} dev wlan0 2>/dev/null || true
    ip rule del pref 100 from all lookup main 2>/dev/null || true
    ip rule add pref 100 from all lookup main 2>/dev/null || true
    setprop net.dns1 ${WIFI_DNS} 2>/dev/null || true
  fi
"

echo "[nexus-6p/wifi] waiting for gateway ${WIFI_GW}..."
for _ in $(seq 1 20); do
  if n6p_su "ping -c 1 -W 1 ${WIFI_GW} >/dev/null 2>&1"; then
    echo "[nexus-6p/wifi] connected: ${WIFI_IP} via ${WIFI_GW}"
    n6p_su "ip -4 addr show wlan0"
    exit 0
  fi
  sleep 1
done

echo "[nexus-6p/wifi] WARNING: gateway ${WIFI_GW} not reachable yet"
n6p_su "ip -4 addr show wlan0; tail -n 20 /data/local/mayphus/wpa.log 2>/dev/null || true"
exit 1
