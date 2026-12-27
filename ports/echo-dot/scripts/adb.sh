#!/usr/bin/env bash
# Shared ADB target helper for Echo Dot 2 (prefers USB; falls back to ECHO_DOT_WIFI_ADDR, then HUB_HOST/pb62).

ECHO_DOT_ADB_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=../../../ops/adb-common.sh
source "$ECHO_DOT_ADB_ROOT/../../ops/adb-common.sh"

_pre_adb_host="${ADB_HOST-}"
_pre_echo_serial="${ECHO_DOT_SERIAL-}"
_pre_echo_wifi="${ECHO_DOT_WIFI_ADDR-}"
_pre_device_name="${DEVICE_NAME-}"

if [ -f "$ECHO_DOT_ADB_ROOT/config/device.env" ]; then
  # shellcheck disable=SC1091
  source "$ECHO_DOT_ADB_ROOT/config/device.env"
fi
if [ -f "$ECHO_DOT_ADB_ROOT/.env.local" ]; then
  set -a
  # shellcheck disable=SC1091
  source "$ECHO_DOT_ADB_ROOT/.env.local"
  set +a
fi

[ -n "$_pre_adb_host" ] && ADB_HOST="$_pre_adb_host" || true
[ -n "$_pre_echo_serial" ] && ECHO_DOT_SERIAL="$_pre_echo_serial" || true
[ -n "$_pre_echo_wifi" ] && ECHO_DOT_WIFI_ADDR="$_pre_echo_wifi" || true
if [ -n "$_pre_device_name" ]; then
  DEVICE_NAME="$_pre_device_name"
  export ECHO_DOT_EXPLICIT_DEVICE_NAME=1
fi

echo_dot_select_adb() {
  if [ -n "${ECHO_DOT_SERIAL:-}" ]; then
    export ADB_HOST ECHO_DOT_SERIAL
    return 0
  fi

  local remote_host="${ADB_HOST:-}"
  if [ -n "$remote_host" ] && [ "$remote_host" != "local" ]; then
    if [ -n "${ECHO_DOT_WIFI_ADDR:-}" ]; then
      ssh "$remote_host" "adb connect $(printf '%q' "$ECHO_DOT_WIFI_ADDR") >/dev/null 2>&1 || true"
      if ssh "$remote_host" "adb -s $(printf '%q' "$ECHO_DOT_WIFI_ADDR") get-state >/dev/null 2>&1"; then
        ECHO_DOT_SERIAL="$ECHO_DOT_WIFI_ADDR"
        export ADB_HOST ECHO_DOT_SERIAL
        return 0
      fi
    fi
    local remote_any
    remote_any="$(ssh "$remote_host" "adb devices 2>/dev/null | awk 'NR>1 && (\$2==\"device\" || \$2==\"recovery\") {print \$1; exit}'" 2>/dev/null || true)"
    if [ -n "$remote_any" ]; then
      ECHO_DOT_SERIAL="$remote_any"
      export ADB_HOST ECHO_DOT_SERIAL
      return 0
    fi
    echo "[echo-dot/adb] ERROR: no Echo Dot found on ADB_HOST=$remote_host (ECHO_DOT_WIFI_ADDR=${ECHO_DOT_WIFI_ADDR:-unset})" >&2
    return 1
  fi

  local usb
  usb="$(adb devices 2>/dev/null | awk 'NR>1 && ($2=="device" || $2=="recovery") && $1 !~ /:/ {print $1; exit}')"
  if [ -n "$usb" ]; then
    ADB_HOST="local"
    ECHO_DOT_SERIAL="$usb"
    export ADB_HOST ECHO_DOT_SERIAL
    return 0
  fi

  if [ -n "${ECHO_DOT_WIFI_ADDR:-}" ]; then
    local resolved_host=""
    if resolved_host="$(mayphus_adb_try_wifi_or_hub "$ECHO_DOT_WIFI_ADDR" "${HUB_HOST:-pb62}" "echo-dot/adb")"; then
      ADB_HOST="$resolved_host"
      ECHO_DOT_SERIAL="$ECHO_DOT_WIFI_ADDR"
      export ADB_HOST ECHO_DOT_SERIAL
      return 0
    fi
  fi

  local any
  any="$(adb devices 2>/dev/null | awk 'NR>1 && ($2=="device" || $2=="recovery") {print $1; exit}')"
  if [ -n "$any" ]; then
    ADB_HOST="local"
    ECHO_DOT_SERIAL="$any"
    export ADB_HOST ECHO_DOT_SERIAL
    return 0
  fi

  echo "[echo-dot/adb] ERROR: no Echo Dot found over USB or ECHO_DOT_WIFI_ADDR (${ECHO_DOT_WIFI_ADDR:-unset})" >&2
  return 1
}

dot_adb() {
  echo_dot_select_adb || return 1
  if [ "${1:-}" = "push" ] && [ "$#" -ge 3 ]; then
    mayphus_adb_push "${ADB_HOST:-}" "$ECHO_DOT_SERIAL" "mayphus-echo-dot" "$2" "$3"
    return $?
  fi
  mayphus_adb_exec "${ADB_HOST:-}" "$ECHO_DOT_SERIAL" "$@"
}
