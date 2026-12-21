#!/usr/bin/env bash
# Shared ADB target helper for Echo Dot 2 (prefers USB; falls back to ECHO_DOT_WIFI_ADDR).

ECHO_DOT_ADB_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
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

echo_dot_select_adb() {
  if [ -n "${ECHO_DOT_SERIAL:-}" ]; then
    return 0
  fi
  local usb
  usb="$(adb devices | awk 'NR>1 && ($2=="device" || $2=="recovery") && $1 !~ /:/ {print $1; exit}')"
  if [ -n "$usb" ]; then
    ECHO_DOT_SERIAL="$usb"
    return 0
  fi
  if [ -n "${ECHO_DOT_WIFI_ADDR:-}" ]; then
    adb connect "$ECHO_DOT_WIFI_ADDR" >/dev/null 2>&1 || true
    if adb -s "$ECHO_DOT_WIFI_ADDR" get-state >/dev/null 2>&1; then
      ECHO_DOT_SERIAL="$ECHO_DOT_WIFI_ADDR"
      return 0
    fi
  fi
  local any
  any="$(adb devices | awk 'NR>1 && ($2=="device" || $2=="recovery") {print $1; exit}')"
  if [ -n "$any" ]; then
    ECHO_DOT_SERIAL="$any"
    return 0
  fi
  echo "[echo-dot/adb] ERROR: no Echo Dot found over USB or ECHO_DOT_WIFI_ADDR (${ECHO_DOT_WIFI_ADDR:-unset})" >&2
  return 1
}

dot_adb() {
  echo_dot_select_adb || return 1
  adb -s "$ECHO_DOT_SERIAL" "$@"
}
