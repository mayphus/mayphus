#!/usr/bin/env bash
# Shared ADB transport & macOS hub-fallback helpers for ports/{android,echo-dot}.

mayphus_adb_exec() {
  local host="$1"
  local serial="$2"
  shift 2
  if [ -z "$host" ] || [ "$host" = "local" ]; then
    adb -s "$serial" "$@"
  else
    local remote_cmd
    remote_cmd=$(printf '%q ' adb -s "$serial" "$@")
    ssh "$host" "$remote_cmd"
  fi
}

mayphus_adb_shell_stdin() {
  local host="$1"
  local serial="$2"
  if [ -z "$host" ] || [ "$host" = "local" ]; then
    adb -s "$serial" shell sh -s
  else
    local remote_cmd
    remote_cmd=$(printf '%q ' adb -s "$serial" shell sh -s)
    ssh "$host" "$remote_cmd"
  fi
}

mayphus_adb_push() {
  local host="$1"
  local serial="$2"
  local stage_prefix="$3"
  local local_src="$4"
  local remote_dest="$5"
  if [ -z "$host" ] || [ "$host" = "local" ]; then
    adb -s "$serial" push "$local_src" "$remote_dest" >/dev/null
    return $?
  fi
  local stage="/tmp/${stage_prefix}-$$-stage"
  if [ -d "$local_src" ]; then
    ssh "$host" "rm -rf $(printf '%q' "$stage") && mkdir -p $(printf '%q' "$stage")"
    scp -rq "$local_src" "${host}:${stage}/"
    ssh "$host" "adb -s $(printf '%q' "$serial") push $(printf '%q' "${stage}/.") $(printf '%q' "$remote_dest") >/dev/null && rm -rf $(printf '%q' "$stage")"
  else
    scp -q "$local_src" "${host}:${stage}"
    ssh "$host" "adb -s $(printf '%q' "$serial") push $(printf '%q' "$stage") $(printf '%q' "$remote_dest") >/dev/null && rm -f $(printf '%q' "$stage")"
  fi
}

mayphus_adb_install_apk() {
  local host="$1"
  local serial="$2"
  local stage_prefix="$3"
  local local_apk="$4"
  if [ -z "$host" ] || [ "$host" = "local" ]; then
    adb -s "$serial" install -r -g "$local_apk"
  else
    local stage="/tmp/${stage_prefix}-$$-$(basename "$local_apk")"
    scp -q "$local_apk" "${host}:${stage}"
    ssh "$host" "adb -s $(printf '%q' "$serial") install -r -g $(printf '%q' "$stage") && rm -f $(printf '%q' "$stage")"
  fi
}

# Tries local Wi-Fi adb connect first; falls back via SSH to fallback_hub (e.g. pb62)
# when macOS Local Network privacy blocks direct adb.
# Prints "local" or "<fallback_hub>" on stdout and returns 0 when reachable.
mayphus_adb_try_wifi_or_hub() {
  local wifi_addr="$1"
  local fallback_hub="${2:-pb62}"
  local label="${3:-mayphus}"

  local wifi_q
  wifi_q=$(printf '%q' "$wifi_addr")
  adb connect "$wifi_addr" >/dev/null 2>&1 || true
  if [ "$(adb -s "$wifi_addr" get-state 2>/dev/null || true)" = "offline" ]; then
    adb disconnect "$wifi_addr" >/dev/null 2>&1 || true
    adb connect "$wifi_addr" >/dev/null 2>&1 || true
  fi
  if adb -s "$wifi_addr" get-state >/dev/null 2>&1; then
    printf 'local\n'
    return 0
  fi

  if ssh -o ConnectTimeout=3 "$fallback_hub" "adb connect $wifi_q >/dev/null 2>&1 || true; if [ \"\$(adb -s $wifi_q get-state 2>/dev/null || true)\" = \"offline\" ]; then adb disconnect $wifi_q >/dev/null 2>&1 || true; adb connect $wifi_q >/dev/null 2>&1 || true; fi; adb -s $wifi_q get-state >/dev/null 2>&1" 2>/dev/null; then
    echo "[$label] local Wi-Fi ADB unreachable; falling back to ADB_HOST=$fallback_hub" >&2
    printf '%s\n' "$fallback_hub"
    return 0
  fi
  return 1
}

mayphus_read_list() {
  sed 's/#.*$//' "$1" | awk 'NF { gsub(/^[[:space:]]+|[[:space:]]+$/, "", $0); if (length($0) > 0) print $0 }'
}
