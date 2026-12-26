#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=adb.sh
source "$ROOT_DIR/scripts/adb.sh"

n6p_su '
echo "=== PID ==="
pidof mayphus-nexus6p || echo "not running"
echo "=== MEMORY ==="
free -h
echo "=== BATTERY ==="
for f in status capacity voltage_now temp charging_enabled; do
  printf "%s=%s " "$f" "$(cat /sys/class/power_supply/battery/$f 2>/dev/null || echo ?)"
done
echo
echo "=== LOG TAIL ==="
tail -n 25 /data/local/mayphus/mayphus-nexus6p.log 2>/dev/null || echo "(no log yet)"
'
