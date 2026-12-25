#!/usr/bin/env bash
# Shared ADB target helper for Echo Dot 2 (prefers USB; falls back to ECHO_DOT_WIFI_ADDR, then HUB_HOST/pb62).

ECHO_DOT_ADB_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
_pre_adb_host="${ADB_HOST-}"
_pre_echo_serial="${ECHO_DOT_SERIAL-}"
_pre_echo_wifi="${ECHO_DOT_WIFI_ADDR-}"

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
    adb connect "$ECHO_DOT_WIFI_ADDR" >/dev/null 2>&1 || true
    if adb -s "$ECHO_DOT_WIFI_ADDR" get-state >/dev/null 2>&1; then
      ADB_HOST="local"
      ECHO_DOT_SERIAL="$ECHO_DOT_WIFI_ADDR"
      export ADB_HOST ECHO_DOT_SERIAL
      return 0
    fi

    # macOS Local Network privacy can block local Wi-Fi ADB; fall back via hub host.
    local fallback_host="${HUB_HOST:-pb62}"
    if ssh -o ConnectTimeout=3 "$fallback_host" "adb connect $(printf '%q' "$ECHO_DOT_WIFI_ADDR") >/dev/null 2>&1 || true; adb -s $(printf '%q' "$ECHO_DOT_WIFI_ADDR") get-state >/dev/null 2>&1" 2>/dev/null; then
      echo "[echo-dot/adb] local ADB unreachable; falling back to ADB_HOST=$fallback_host" >&2
      ADB_HOST="$fallback_host"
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
  if [ -z "${ADB_HOST:-}" ] || [ "$ADB_HOST" = "local" ]; then
    adb -s "$ECHO_DOT_SERIAL" "$@"
    return $?
  fi

  if [ "${1:-}" = "push" ] && [ "$#" -ge 3 ]; then
    local local_src="$2"
    local remote_dest="$3"
    local stage="/tmp/mayphus-echo-dot-$$-stage"
    ssh "$ADB_HOST" "rm -rf $(printf '%q' "$stage") && mkdir -p $(printf '%q' "$stage")"
    if [ -d "$local_src" ]; then
      scp -rq "$local_src" "${ADB_HOST}:${stage}/"
      ssh "$ADB_HOST" "adb -s $(printf '%q' "$ECHO_DOT_SERIAL") push $(printf '%q' "${stage}/.") $(printf '%q' "$remote_dest") >/dev/null && rm -rf $(printf '%q' "$stage")"
    else
      scp -q "$local_src" "${ADB_HOST}:${stage}/file"
      ssh "$ADB_HOST" "adb -s $(printf '%q' "$ECHO_DOT_SERIAL") push $(printf '%q' "${stage}/file") $(printf '%q' "$remote_dest") >/dev/null && rm -rf $(printf '%q' "$stage")"
    fi
    return $?
  fi

  local remote_cmd
  remote_cmd=$(printf '%q ' adb -s "$ECHO_DOT_SERIAL" "$@")
  ssh "$ADB_HOST" "$remote_cmd"
}
