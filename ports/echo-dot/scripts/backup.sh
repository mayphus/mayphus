#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=adb.sh
source "$ROOT_DIR/scripts/adb.sh"

EXPECTED_BYTES=16777216 # 16 MiB (16384 * 1024) for boot_a, boot_b, recovery on RS03QR

if ! command -v adb >/dev/null 2>&1; then
  echo "[echo-dot/backup] ERROR: adb not found" >&2
  exit 1
fi

echo_dot_select_adb

SERIAL="$(dot_adb shell getprop ro.serialno 2>/dev/null | tr -d '\r\n' || true)"
if [ -z "$SERIAL" ]; then
  SERIAL="$(dot_adb get-serialno 2>/dev/null | tr -d '\r\n' || true)"
fi
if [ -z "$SERIAL" ] || [ "$SERIAL" = "unknown" ]; then
  echo "[echo-dot/backup] ERROR: no adb device connected" >&2
  exit 1
fi

CODENAME="$(dot_adb shell getprop ro.product.device 2>/dev/null | tr -d '\r\n' || true)"
if [ "${FORCE:-0}" != "1" ] && [ "$CODENAME" != "biscuit_puffin" ] && [ "$CODENAME" != "biscuit" ]; then
  echo "[echo-dot/backup] ERROR: expected ro.product.device=biscuit_puffin or biscuit, got '$CODENAME' (set FORCE=1 to override)" >&2
  exit 1
fi

BACKUP_DIR="${BACKUP_DIR:-$HOME/.mayphus/backups/echo-dot-$SERIAL}"

if [ "${FORCE:-0}" != "1" ] && \
   [ -f "$BACKUP_DIR/boot_a.img" ] && \
   [ -f "$BACKUP_DIR/boot_b.img" ] && \
   [ -f "$BACKUP_DIR/recovery.img" ] && \
   [ -f "$BACKUP_DIR/SHA256SUMS" ]; then
  echo "[echo-dot/backup] existing backup verified at $BACKUP_DIR"
  exit 0
fi

mkdir -p "$BACKUP_DIR"

dump_part() {
  local name="$1"
  local dev="/dev/block/platform/bootdevice/by-name/$name"
  local out="$BACKUP_DIR/${name}.img"
  echo "[echo-dot/backup] dumping $name ($dev) -> $out"
  dot_adb exec-out "dd if=$dev bs=1048576 2>/dev/null" > "$out"
  local size
  size="$(wc -c < "$out" | tr -d ' ')"
  if [ "$size" != "$EXPECTED_BYTES" ]; then
    echo "[echo-dot/backup] ERROR: $name size mismatch: got $size bytes, expected $EXPECTED_BYTES" >&2
    exit 1
  fi
}

dump_part boot_a
dump_part boot_b
dump_part recovery

echo "[echo-dot/backup] saving device-info.txt"
{
  echo "=== serial ==="
  echo "$SERIAL"
  echo "=== uname ==="
  dot_adb shell uname -a
  echo "=== device_type_id ==="
  dot_adb shell cat /proc/idme/device_type_id 2>/dev/null || true
  echo ""
  echo "=== getprop ==="
  dot_adb shell getprop
  echo "=== partitions ==="
  dot_adb shell cat /proc/partitions
  echo "=== asound/pcm ==="
  dot_adb shell cat /proc/asound/pcm
  echo "=== tinymix ==="
  dot_adb shell tinymix 2>/dev/null || true
} > "$BACKUP_DIR/device-info.txt"

(
  cd "$BACKUP_DIR"
  shasum -a 256 boot_a.img boot_b.img recovery.img device-info.txt > SHA256SUMS
)

echo "[echo-dot/backup] backup complete at $BACKUP_DIR"
cat "$BACKUP_DIR/SHA256SUMS"
