#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=adb.sh
source "$ROOT_DIR/scripts/adb.sh"

HOOK_PATH="/data/adb/service.d/99-mayphus.sh"

if [ "${1:-}" = "--uninstall" ]; then
  n6p_su "rm -f $HOOK_PATH"
  echo "[nexus-6p/boot-hook] removed $HOOK_PATH"
  exit 0
fi

TMP_HOOK="$(mktemp "${TMPDIR:-/tmp}/99-mayphus.XXXXXX")"
trap 'rm -f "$TMP_HOOK"' EXIT
cat > "$TMP_HOOK" <<'SH'
#!/system/bin/sh
i=0
while [ "$(getprop sys.boot_completed 2>/dev/null)" != "1" ] && [ "$i" -lt 60 ]; do
  sleep 1
  i=$((i + 1))
done
sleep 2
if [ -x /data/local/mayphus/start-mayphus.sh ]; then
  /data/local/mayphus/start-mayphus.sh &
fi
SH

n6p_push "$TMP_HOOK" "/data/local/tmp/99-mayphus.sh"
n6p_su "mkdir -p /data/adb/service.d && mv -f /data/local/tmp/99-mayphus.sh $HOOK_PATH && chmod 755 $HOOK_PATH"
echo "[nexus-6p/boot-hook] installed $HOOK_PATH"
