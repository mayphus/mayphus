#!/usr/bin/env bash
set -euo pipefail

N6P_ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=../../../ops/adb-common.sh
source "$N6P_ROOT_DIR/../../ops/adb-common.sh"

n6p_load_env() {
  local pre_name="${DEVICE_NAME-}"
  local pre_code="${DEVICE_CODENAME-}"
  local pre_serial="${DEVICE_SERIAL-}"
  local pre_host="${ADB_HOST-}"
  local pre_url="${SERVER_URL-}"
  local pre_rev="${USB_REVERSE_PORT-}"

  if [ -f "$N6P_ROOT_DIR/config/device.env" ]; then
    # shellcheck disable=SC1091
    source "$N6P_ROOT_DIR/config/device.env"
  fi
  if [ -f "$N6P_ROOT_DIR/.env.local" ]; then
    # shellcheck disable=SC1091
    source "$N6P_ROOT_DIR/.env.local"
  fi

  [ -n "$pre_name" ] && DEVICE_NAME="$pre_name" || true
  [ -n "$pre_code" ] && DEVICE_CODENAME="$pre_code" || true
  [ -n "$pre_serial" ] && DEVICE_SERIAL="$pre_serial" || true
  [ -n "$pre_host" ] && ADB_HOST="$pre_host" || true
  [ -n "$pre_url" ] && SERVER_URL="$pre_url" || true
  [ -n "$pre_rev" ] && USB_REVERSE_PORT="$pre_rev" || true
}

n6p_adb() {
  n6p_load_env
  mayphus_adb_exec "${ADB_HOST:-}" "$DEVICE_SERIAL" "$@"
}

n6p_su() {
  n6p_load_env
  local cmd="$*"
  mayphus_adb_exec "${ADB_HOST:-}" "$DEVICE_SERIAL" shell "su -c $(printf '%q' "$cmd")"
}

n6p_push() {
  n6p_load_env
  mayphus_adb_push "${ADB_HOST:-}" "$DEVICE_SERIAL" "mayphus-n6p" "$1" "$2"
}
