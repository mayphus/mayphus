#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=adb.sh
source "$ROOT_DIR/scripts/adb.sh"

UNINSTALL=0
if [ "${1:-}" = "--uninstall" ]; then
  UNINSTALL=1
fi

echo "[echo-dot/boot-hook] ensuring partition backup exists..."
bash "$ROOT_DIR/scripts/backup.sh"

echo_dot_select_adb
STATE="$(adb -s "$ECHO_DOT_SERIAL" get-state 2>/dev/null || true)"

# magiskpolicy32 is dynamically linked against Fire OS bionic, so patch /sepolicy
# while booted in Fire OS (before rebooting into TWRP).
if [ "$UNINSTALL" = "0" ]; then
  if [ "$STATE" != "device" ]; then
    echo "[echo-dot/boot-hook] ERROR: device must be booted in Fire OS to patch /sepolicy" >&2
    exit 1
  fi

  TMP_MP=""
  cleanup_mp() {
    if [ -n "$TMP_MP" ]; then
      rm -f "$TMP_MP"
    fi
  }
  trap cleanup_mp EXIT

  MP_BIN="${MAGISKPOLICY_BIN:-}"
  if [ -z "$MP_BIN" ]; then
    BOOT_ROOT_ZIP="$HOME/.cache/firebreak/boot-root.zip"
    if [ ! -f "$BOOT_ROOT_ZIP" ]; then
      echo "[echo-dot/boot-hook] ERROR: set MAGISKPOLICY_BIN or ensure $BOOT_ROOT_ZIP exists" >&2
      exit 1
    fi
    TMP_MP="$(mktemp "${TMPDIR:-/tmp}/magiskpolicy32.XXXXXX")"
    unzip -p "$BOOT_ROOT_ZIP" patch/magiskpolicy32 > "$TMP_MP"
    MP_BIN="$TMP_MP"
  fi

  echo "[echo-dot/boot-hook] patching /sepolicy using magiskpolicy32 (allowing init -> su -> shell_exec)..."
  adb -s "$ECHO_DOT_SERIAL" push "$MP_BIN" /data/local/tmp/magiskpolicy32 >/dev/null
  adb -s "$ECHO_DOT_SERIAL" shell '
    set -e
    chmod 755 /data/local/tmp/magiskpolicy32
    BASE=/sepolicy
    if [ -f /sepolicy.pre-mayphus ]; then
      BASE=/sepolicy.pre-mayphus
    fi
    /data/local/tmp/magiskpolicy32 --load "$BASE" --save /data/local/tmp/sepolicy.patched \
      "allow init su process transition" \
      "allow init shell_exec file { execute open read }" \
      "allow su shell_exec file { entrypoint execute execute_no_trans read open }"
    SZ=$(wc -c < /data/local/tmp/sepolicy.patched | tr -d " ")
    echo "patched sepolicy size=$SZ (base=$BASE)"
    if [ "$SZ" -lt 400000 ]; then
      echo "ERROR: patched sepolicy unexpectedly small ($SZ bytes)" >&2
      exit 1
    fi
    rm -f /data/local/tmp/magiskpolicy32
  '
fi

if [ "$STATE" != "recovery" ]; then
  echo "[echo-dot/boot-hook] rebooting $ECHO_DOT_SERIAL into TWRP recovery..."
  adb -s "$ECHO_DOT_SERIAL" reboot recovery
  for _ in $(seq 1 60); do
    if adb devices | awk 'NR>1 && $2=="recovery" {print $1}' | grep -q .; then
      ECHO_DOT_SERIAL="$(adb devices | awk 'NR>1 && $2=="recovery" {print $1; exit}')"
      break
    fi
    sleep 1
  done
fi

if [ "$(adb -s "$ECHO_DOT_SERIAL" get-state 2>/dev/null || true)" != "recovery" ]; then
  echo "[echo-dot/boot-hook] ERROR: device did not enter TWRP recovery" >&2
  exit 1
fi

echo "[echo-dot/boot-hook] updating /sepolicy and /system/etc/init/mayphus.rc on system_a and system_b..."
adb -s "$ECHO_DOT_SERIAL" shell "UNINSTALL=$UNINSTALL sh -s" <<'SH'
set -e
M=/tmp/mayphus-sys
mkdir -p "$M"

resolve_part() {
  slot="$1"
  num="$2"
  for p in \
    "/dev/block/platform/mtk-msdc.0/by-name/system_${slot}" \
    "/dev/block/platform/bootdevice/by-name/system_${slot}" \
    "/dev/block/platform/soc/11230000.mmc/by-name/system_${slot}" \
    "/dev/block/mmcblk0p${num}"; do
    if [ -e "$p" ]; then
      echo "$p"
      return 0
    fi
  done
  return 1
}

# TWRP mounts /data as /data; verify patched sepolicy exists on install.
if [ "$UNINSTALL" = "0" ] && [ ! -f /data/local/tmp/sepolicy.patched ]; then
  mount /data >/dev/null 2>&1 || true
fi
if [ "$UNINSTALL" = "0" ] && [ ! -f /data/local/tmp/sepolicy.patched ]; then
  echo "ERROR: /data/local/tmp/sepolicy.patched not found in recovery" >&2
  exit 1
fi

for pair in "a 13" "b 14"; do
  set -- $pair
  slot="$1"
  num="$2"
  dev="$(resolve_part "$slot" "$num" || true)"
  if [ -z "$dev" ]; then
    echo "skip system_${slot}: block device not found"
    continue
  fi
  umount "$M" >/dev/null 2>&1 || true
  mount -t ext4 "$dev" "$M"
  RC="$M/system/etc/init/mayphus.rc"
  SP="$M/sepolicy"
  SP_BAK="$M/sepolicy.pre-mayphus"
  if [ "$UNINSTALL" = "1" ]; then
    rm -f "$RC"
    if [ -f "$SP_BAK" ]; then
      cp "$SP_BAK" "$SP"
      chmod 0644 "$SP"
      chcon u:object_r:rootfs:s0 "$SP" >/dev/null 2>&1 || true
      rm -f "$SP_BAK"
      echo "restored $SP (system_${slot})"
    fi
    echo "removed $RC (system_${slot})"
  else
    if [ ! -f "$SP_BAK" ] && [ -f "$SP" ]; then
      cp "$SP" "$SP_BAK"
      chmod 0644 "$SP_BAK"
      chcon u:object_r:rootfs:s0 "$SP_BAK" >/dev/null 2>&1 || true
    fi
    cp /data/local/tmp/sepolicy.patched "$SP"
    chmod 0644 "$SP"
    chcon u:object_r:rootfs:s0 "$SP" >/dev/null 2>&1 || true
    echo "patched $SP (system_${slot})"

    mkdir -p "$M/system/etc/init"
    cat > "$RC" <<'EOF'
service mayphus_start /system/bin/sh /data/local/mayphus/start-mayphus.sh
    class late_start
    user root
    group root audio input inet net_raw net_admin
    seclabel u:r:su:s0
    oneshot
    disabled

on property:sys.boot_completed=1
    start mayphus_start
EOF
    chmod 0644 "$RC"
    chcon u:object_r:system_file:s0 "$RC" >/dev/null 2>&1 || true
    echo "installed $RC (system_${slot})"
  fi
  sync
  umount "$M"
done

if [ "$UNINSTALL" = "0" ]; then
  rm -f /data/local/tmp/sepolicy.patched
fi
SH

echo "[echo-dot/boot-hook] rebooting Echo Dot..."
adb -s "$ECHO_DOT_SERIAL" reboot

echo "[echo-dot/boot-hook] waiting for Echo Dot to boot back up..."
for _ in $(seq 1 60); do
  USB="$(adb devices | awk 'NR>1 && $2=="device" && $1 !~ /:/ {print $1; exit}')"
  if [ -n "$USB" ]; then
    ECHO_DOT_SERIAL="$USB"
    echo "[echo-dot/boot-hook] booted: $ECHO_DOT_SERIAL"
    exit 0
  fi
  sleep 1
done

echo "[echo-dot/boot-hook] WARNING: device not yet back on USB adb (check Wi-Fi or wait a few seconds)"
