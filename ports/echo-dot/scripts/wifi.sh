#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [ -f "$ROOT_DIR/.env.local" ]; then
  set -a
  # shellcheck disable=SC1091
  source "$ROOT_DIR/.env.local"
  set +a
fi

if [ -z "${WIFI_SSID:-}" ]; then
  echo "[echo-dot/wifi] ERROR: set WIFI_SSID (and WIFI_PSK) in env or echo-dot/.env.local" >&2
  exit 1
fi

TMP_CONF="$(mktemp "${TMPDIR:-/tmp}/wpa_supplicant.XXXXXX")"
trap 'rm -f "$TMP_CONF"' EXIT

python3 - "$TMP_CONF" <<'PY'
import os, sys

out = sys.argv[1]
ssid = os.environ["WIFI_SSID"]
psk = os.environ.get("WIFI_PSK", "")

def esc(val: str) -> str:
    return val.replace("\\", "\\\\").replace('"', '\\"')

lines = [
    "ctrl_interface=/data/misc/wifi/sockets",
    "disable_scan_offload=1",
    "update_config=1",
    "p2p_no_group_iface=1",
    "wowlan_triggers=any",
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

echo "[echo-dot/wifi] pushing wpa_supplicant.conf for SSID '${WIFI_SSID}'..."
adb push "$TMP_CONF" /data/local/tmp/wpa_supplicant.conf >/dev/null
adb shell '
  wpa_wlan() {
    wpa_cli -g@android:wpa_wlan0 IFNAME=wlan0 "$@" 2>/dev/null || \
      wpa_cli -p /data/misc/wifi/sockets -i wlan0 "$@" 2>/dev/null || true
  }
  ifconfig p2p0 down >/dev/null 2>&1 || true
  cp /data/local/tmp/wpa_supplicant.conf /data/misc/wifi/wpa_supplicant.conf
  rm -f /data/local/tmp/wpa_supplicant.conf
  chown wifi:wifi /data/misc/wifi/wpa_supplicant.conf
  chmod 660 /data/misc/wifi/wpa_supplicant.conf
  ifconfig wlan0 up >/dev/null 2>&1 || true
  wpa_wlan reconfigure >/dev/null 2>&1 || true
  wpa_wlan enable_network all >/dev/null 2>&1 || true
  wpa_wlan reassociate >/dev/null 2>&1 || true
'

echo "[echo-dot/wifi] waiting for wlan0 IPv4 address..."
DHCP_TRIED=0
for i in $(seq 1 20); do
  IP="$(adb shell "ifconfig wlan0 2>/dev/null" | tr -d '\r' | sed -n 's/.*inet addr:\([0-9.]*\).*/\1/p' | head -n 1 || true)"
  if [ -n "$IP" ]; then
    echo "[echo-dot/wifi] connected: wlan0=$IP"
    adb shell '
      echo "gateway: $(getprop dhcp.wlan0.gateway)"
      echo "dns1:    $(getprop dhcp.wlan0.dns1)"
      echo "dns2:    $(getprop dhcp.wlan0.dns2)"
      route -n 2>/dev/null || ip route 2>/dev/null || true
    '
    exit 0
  fi
  if [ "$i" -eq 5 ] && [ "$DHCP_TRIED" -eq 0 ]; then
    STATE="$(adb shell 'wpa_cli -g@android:wpa_wlan0 IFNAME=wlan0 status 2>/dev/null || wpa_cli -p /data/misc/wifi/sockets -i wlan0 status 2>/dev/null' | tr -d '\r' | sed -n 's/^wpa_state=//p' | head -n 1 || true)"
    if [ "$STATE" = "COMPLETED" ]; then
      echo "[echo-dot/wifi] associated (COMPLETED); requesting DHCP on wlan0..."
      adb shell 'start dhcpcd-wlan0 >/dev/null 2>&1 || dhcpcd -n wlan0 >/dev/null 2>&1 || dhcpcd wlan0 >/dev/null 2>&1 &' || true
      DHCP_TRIED=1
    fi
  fi
  sleep 1
done

echo "[echo-dot/wifi] WARNING: no IPv4 yet on wlan0 (check SSID/PSK or DHCP)"
adb shell "wpa_cli -g@android:wpa_wlan0 IFNAME=wlan0 status 2>/dev/null || wpa_cli -p /data/misc/wifi/sockets -i wlan0 status 2>/dev/null || true"
