#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=adb.sh
source "$ROOT_DIR/scripts/adb.sh"

echo_dot_select_adb

dot_adb shell '
echo "=== Echo Dot Status ==="
echo "model:   $(getprop ro.product.model) ($(getprop ro.product.device))"
echo "os:      $(getprop ro.build.version.name)"
echo "clock:   $(date -u)"
echo "uptime:  $(uptime)"
echo "=== Memory ==="
free -m 2>/dev/null || head -n 5 /proc/meminfo
echo "=== Wi-Fi ==="
ifconfig wlan0 2>/dev/null | grep -E "HWaddr|inet addr" || echo "wlan0 not configured"
echo "=== Volume & Jack ==="
echo "volume:  $(cat /data/local/mayphus/volume 2>/dev/null || echo 70)%"
echo "jack:    $(cat /sys/class/switch/h2w/state 2>/dev/null || echo 0)"
echo "=== Mayphus Processes ==="
ps | grep -E "mayphus-node|mayphus-echo-audio" | grep -v grep || echo "mayphus-node NOT running"
'
if dot_adb forward tcp:19123 tcp:9123 >/dev/null 2>&1; then
  if [ -n "${ADB_HOST:-}" ] && [ "$ADB_HOST" != "local" ]; then
    ssh "$ADB_HOST" 'curl -fsS http://127.0.0.1:19123/health 2>/dev/null || true'
  else
    curl -fsS http://127.0.0.1:19123/health 2>/dev/null || true
  fi
  dot_adb forward --remove tcp:19123 >/dev/null 2>&1 || true
fi
echo ""
dot_adb shell '
echo "=== Amazon Bloat Count ==="
ps | grep -E "PuffinApp|SmartHomed|puffinmrmd|AlexaHybrid|SkillContainer|oobed|uxeventd|ledcontroller|/system/bin/mixer" | grep -v grep | wc -l
echo "=== Speaker Amp ==="
tinymix "Ext_Speaker_Amp_Switch" 2>/dev/null || true
tinymix "HP DAC Playback Switch" 2>/dev/null || true
echo "=== LED Ring ==="
cat /sys/devices/soc/11007000.i2c/i2c-0/0-003f/frame 2>/dev/null || true
echo ""
echo "=== Recent Log ==="
tail -n 12 /data/local/mayphus/mayphus-node.log 2>/dev/null || true
'
