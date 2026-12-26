#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=../../../ops/adb-common.sh
source "$ROOT_DIR/../../ops/adb-common.sh"

load_device_env() {
  local env_file="$ROOT_DIR/flavors/appliance/config/device.env"
  local pre_name="${DEVICE_NAME-}"
  local pre_codename="${DEVICE_CODENAME-}"
  local pre_serial="${DEVICE_SERIAL-}"
  local pre_wifi="${DEVICE_WIFI_ADDR-}"
  local pre_host="${ADB_HOST-}"
  local pre_limit="${CHARGING_LIMIT-}"
  local pre_mode="${CHARGING_MODE-}"

  if [ -f "$env_file" ]; then
    # shellcheck disable=SC1090
    source "$env_file"
  fi
  if [ -f "$ROOT_DIR/.env.local" ]; then
    # shellcheck disable=SC1091
    source "$ROOT_DIR/.env.local"
  fi

  [ -n "$pre_name" ] && DEVICE_NAME="$pre_name" || true
  [ -n "$pre_codename" ] && DEVICE_CODENAME="$pre_codename" || true
  [ -n "$pre_serial" ] && DEVICE_SERIAL="$pre_serial" || true
  [ -n "$pre_wifi" ] && DEVICE_WIFI_ADDR="$pre_wifi" || true
  [ -n "$pre_host" ] && ADB_HOST="$pre_host" || true
  [ -n "$pre_limit" ] && CHARGING_LIMIT="$pre_limit" || true
  [ -n "$pre_mode" ] && CHARGING_MODE="$pre_mode" || true

  if [ -z "${_ADB_SERIAL_RESOLVED-}" ] && [ -n "${DEVICE_WIFI_ADDR:-}" ]; then
    _ADB_SERIAL_RESOLVED=1
    local devs=""
    if [ -z "${ADB_HOST:-}" ] || [ "$ADB_HOST" = "local" ]; then
      devs="$(adb devices 2>/dev/null || true)"
      if ! printf '%s\n' "$devs" | grep -q "^${DEVICE_SERIAL}[[:space:]]"; then
        local resolved_host=""
        if resolved_host="$(mayphus_adb_try_wifi_or_hub "$DEVICE_WIFI_ADDR" "${HUB_HOST:-pb62}" "android")"; then
          ADB_HOST="$resolved_host"
        fi
        DEVICE_SERIAL="$DEVICE_WIFI_ADDR"
      fi
    else
      devs="$(ssh "$ADB_HOST" 'adb devices 2>/dev/null' || true)"
      if ! printf '%s\n' "$devs" | grep -q "^${DEVICE_SERIAL}[[:space:]]"; then
        ssh "$ADB_HOST" "adb connect $(printf '%q' "$DEVICE_WIFI_ADDR") >/dev/null 2>&1 || true"
        DEVICE_SERIAL="$DEVICE_WIFI_ADDR"
      fi
    fi
  fi
}

adb_cmd() {
  load_device_env
  mayphus_adb_exec "${ADB_HOST:-}" "$DEVICE_SERIAL" "$@"
}

adb_shell_stdin() {
  load_device_env
  mayphus_adb_shell_stdin "${ADB_HOST:-}" "$DEVICE_SERIAL"
}

ensure_adb_root() {
  adb_cmd root >/dev/null
  adb_cmd wait-for-device
}

adb_push() {
  load_device_env
  mayphus_adb_push "${ADB_HOST:-}" "$DEVICE_SERIAL" "mayphus-android" "$1" "$2"
}

adb_install_apk() {
  load_device_env
  mayphus_adb_install_apk "${ADB_HOST:-}" "$DEVICE_SERIAL" "mayphus-android" "$1"
}

read_list() {
  mayphus_read_list "$1"
}
