#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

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
        adb connect "$DEVICE_WIFI_ADDR" >/dev/null 2>&1 || true
        devs="$(adb devices 2>/dev/null || true)"
        if printf '%s\n' "$devs" | grep -q "^${DEVICE_WIFI_ADDR}[[:space:]]*device"; then
          DEVICE_SERIAL="$DEVICE_WIFI_ADDR"
        else
          # macOS Local Network privacy can block local adb; fall back automatically via pb62.
          pb_devs="$(ssh pb62 "adb connect $(printf '%q' "$DEVICE_WIFI_ADDR") >/dev/null 2>&1 || true; adb devices 2>/dev/null" 2>/dev/null || true)"
          if printf '%s\n' "$pb_devs" | grep -q "^${DEVICE_WIFI_ADDR}[[:space:]]*device"; then
            echo "[android] local Wi-Fi ADB unreachable; falling back to ADB_HOST=pb62" >&2
            ADB_HOST="pb62"
            DEVICE_SERIAL="$DEVICE_WIFI_ADDR"
          else
            DEVICE_SERIAL="$DEVICE_WIFI_ADDR"
          fi
        fi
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
  if [ -z "${ADB_HOST:-}" ] || [ "$ADB_HOST" = "local" ]; then
    adb -s "$DEVICE_SERIAL" "$@"
  else
    local remote_cmd
    remote_cmd=$(printf '%q ' adb -s "$DEVICE_SERIAL" "$@")
    ssh "$ADB_HOST" "$remote_cmd"
  fi
}

adb_shell_stdin() {
  load_device_env
  if [ -z "${ADB_HOST:-}" ] || [ "$ADB_HOST" = "local" ]; then
    adb -s "$DEVICE_SERIAL" shell sh -s
  else
    local remote_cmd
    remote_cmd=$(printf '%q ' adb -s "$DEVICE_SERIAL" shell sh -s)
    ssh "$ADB_HOST" "$remote_cmd"
  fi
}

ensure_adb_root() {
  adb_cmd root >/dev/null
  adb_cmd wait-for-device
}

adb_push() {
  local local_file="$1"
  local remote_dest="$2"
  load_device_env
  if [ -z "${ADB_HOST:-}" ] || [ "$ADB_HOST" = "local" ]; then
    adb -s "$DEVICE_SERIAL" push "$local_file" "$remote_dest" >/dev/null
  else
    local stage="/tmp/mayphus-android-$$-$(basename "$local_file")"
    scp -q "$local_file" "${ADB_HOST}:${stage}"
    ssh "$ADB_HOST" "adb -s $(printf '%q' "$DEVICE_SERIAL") push $(printf '%q' "$stage") $(printf '%q' "$remote_dest") >/dev/null && rm -f $(printf '%q' "$stage")"
  fi
}

adb_install_apk() {
  local local_apk="$1"
  load_device_env
  if [ -z "${ADB_HOST:-}" ] || [ "$ADB_HOST" = "local" ]; then
    adb -s "$DEVICE_SERIAL" install -r -g "$local_apk"
  else
    local stage="/tmp/mayphus-android-$$-$(basename "$local_apk")"
    scp -q "$local_apk" "${ADB_HOST}:${stage}"
    ssh "$ADB_HOST" "adb -s $(printf '%q' "$DEVICE_SERIAL") install -r -g $(printf '%q' "$stage") && rm -f $(printf '%q' "$stage")"
  fi
}

read_list() {
  sed 's/#.*$//' "$1" | awk 'NF { gsub(/^[[:space:]]+|[[:space:]]+$/, "", $0); if (length($0) > 0) print $0 }'
}
