#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FLAVOR="${FLAVOR:-appliance}"

if [ "$FLAVOR" = "phone" ] || [ "$FLAVOR" = "tv" ]; then
  if [ "$FLAVOR" = "phone" ]; then
    LAUNCH_COMPONENT="org.mayphus.app/org.mayphus.node.PhoneMainActivity"
  else
    LAUNCH_COMPONENT="org.mayphus.tv/org.mayphus.node.TvMainActivity"
  fi
  echo "[android][$FLAVOR] running preflight config tests..."
  (cd "$ROOT_DIR" && python3 -m unittest discover -s test -p "test_*.py")
  echo "[android][$FLAVOR] building mayphus-${FLAVOR}.apk..."
  FLAVOR="$FLAVOR" bash "$ROOT_DIR/scripts/build.sh"
  ADB_ARGS=()
  if [ -n "${ADB_SERIAL:-}" ]; then
    ADB_ARGS+=(-s "$ADB_SERIAL")
  fi
  echo "[android][$FLAVOR] installing APK without root or debloat..."
  adb "${ADB_ARGS[@]}" install -r "$ROOT_DIR/build/mayphus-${FLAVOR}.apk"
  adb "${ADB_ARGS[@]}" shell am start -n "$LAUNCH_COMPONENT" >/dev/null
  echo "[android][$FLAVOR] installed and launched $LAUNCH_COMPONENT"
  exit 0
fi

if [ "$FLAVOR" != "appliance" ]; then
  echo "[android] ERROR: unknown FLAVOR='$FLAVOR' (expected: appliance | phone | tv)" >&2
  exit 1
fi

# shellcheck source=scripts/adb.sh
source "$ROOT_DIR/scripts/adb.sh"

load_device_env

echo "[android] running preflight config tests..."
(cd "$ROOT_DIR" && python3 -m unittest discover -s test -p "test_*.py")

echo "[android] building mayphus-hw and mayphus-node.apk..."
FLAVOR=appliance bash "$ROOT_DIR/scripts/build.sh"

echo "[android] connecting to ${DEVICE_NAME} (${DEVICE_SERIAL} via ${ADB_HOST:-local})..."
ensure_adb_root

ACTUAL_CODENAME="$(adb_cmd shell getprop ro.product.device | tr -d '\r\n')"
if [ "${FORCE:-0}" != "1" ] && [ "$ACTUAL_CODENAME" != "$DEVICE_CODENAME" ]; then
  echo "[android] ERROR: expected ro.product.device=$DEVICE_CODENAME, got '$ACTUAL_CODENAME' (set FORCE=1 to override)" >&2
  exit 1
fi

echo "[android] converging packages and settings on ${ACTUAL_CODENAME}..."
python3 - "$ROOT_DIR" <<'PY' | adb_shell_stdin
import pathlib
import shlex
import sys

root = pathlib.Path(sys.argv[1])

def read_list(path: pathlib.Path) -> list[str]:
    out = []
    for raw in path.read_text().splitlines():
        line = raw.split("#", 1)[0].strip()
        if line:
            out.append(line)
    return out

uninstall_pkgs = read_list(root / "flavors/appliance/config/packages.uninstall")
disable_pkgs = read_list(root / "flavors/appliance/config/packages.disable")
keep_pkgs = read_list(root / "flavors/appliance/config/packages.keep")
settings = [line.split(None, 2) for line in read_list(root / "flavors/appliance/config/settings.conf")]

print("set -e")
print('installed_all=$(pm list packages | cut -d: -f2)')
print('enabled_all=$(pm list packages -e | cut -d: -f2)')
print('disabled_all=$(pm list packages -d | cut -d: -f2)')

print("uninstall_count=0")
for pkg in uninstall_pkgs:
    q = shlex.quote(pkg)
    print(f'''if printf '%s\\n' "$installed_all" | grep -Fxq {q}; then
  if ! out=$(pm uninstall {q} 2>&1); then
    echo "[android] ERROR: failed to uninstall {pkg}: $out" >&2
    echo "[android] hint: if {pkg} is Device Owner, back up & remove /data/system/device_owner_2.xml, device_policies.xml, device_policy_state.xml and reboot first." >&2
    exit 1
  fi
  echo "[android] uninstalled {pkg}"
  uninstall_count=$((uninstall_count + 1))
fi''')

print("disabled_count=0")
for pkg in disable_pkgs:
    q = shlex.quote(pkg)
    print(f'''if printf '%s\\n' "$enabled_all" | grep -Fxq {q}; then
  pm disable-user --user 0 {q} >/dev/null
  echo "[android] disabled {pkg}"
  disabled_count=$((disabled_count + 1))
fi''')

print("restored_count=0")
for pkg in keep_pkgs:
    q = shlex.quote(pkg)
    print(f'''if printf '%s\\n' "$disabled_all" | grep -Fxq {q}; then
  pm enable {q} >/dev/null
  echo "[android] re-enabled keep package {pkg}"
  restored_count=$((restored_count + 1))
fi''')

if any(ns == "device_config" for ns, _, _ in settings):
    print("device_config set_sync_disabled_for_tests persistent")

for ns, key, val in settings:
    qv = shlex.quote(val)
    if ns == "device_config":
        dc_ns, dc_key = key.split("/", 1)
        print(f"device_config put {shlex.quote(dc_ns)} {shlex.quote(dc_key)} {qv}")
    elif ns in ("global", "system", "secure"):
        print(f"settings put {ns} {shlex.quote(key)} {qv}")
    elif ns == "lineage_system":
        print(
            f"content insert --uri content://lineagesettings/system "
            f"--bind name:s:{shlex.quote(key)} --bind value:i:{qv} >/dev/null"
        )
    elif ns == "lockscreen" and key == "disabled":
        print(f"locksettings set-disabled {qv} >/dev/null")

print('echo "[android] converged: uninstalled=$uninstall_count disabled=$disabled_count restored=$restored_count"')
PY

echo "[android] installing org.mayphus.node APK..."
adb_install_apk "$ROOT_DIR/build/mayphus-node.apk"

echo "[android] configuring permissions, black HOME, and enrollment..."
CORE_URL="${MAYPHUS_ANDROID_BASE_URL:-${PEERS:-http://127.0.0.1:9123}}"
EXISTING_TOKEN="$(adb_cmd shell 'cat /data/user/0/org.mayphus.node/files/config.properties 2>/dev/null || true' | sed -n 's/^TOKEN=//p' | tr -d '\r\n')"
EXISTING_LLM_KEY="$(adb_cmd shell 'cat /data/user/0/org.mayphus.node/files/config.properties 2>/dev/null || true' | sed -n 's/^LLM_API_KEY=//p' | tr -d '\r\n')"
EXISTING_AMAP_KEY="$(adb_cmd shell 'cat /data/user/0/org.mayphus.node/files/config.properties 2>/dev/null || true' | sed -n 's/^AMAP_KEY=//p' | tr -d '\r\n')"
EXISTING_WHITELIST="$(adb_cmd shell 'cat /data/user/0/org.mayphus.node/files/config.properties 2>/dev/null || true' | sed -n 's/^PHONE_WHITELIST=//p' | tr -d '\r\n')"
EXISTING_HOME_SSID="$(adb_cmd shell 'cat /data/user/0/org.mayphus.node/files/config.properties 2>/dev/null || true' | sed -n 's/^HOME_WIFI_SSID=//p' | tr -d '\r\n')"
EXISTING_TS_EXIT_NODE="$(adb_cmd shell 'cat /data/user/0/org.mayphus.node/files/config.properties 2>/dev/null || true' | sed -n 's/^TAILSCALE_EXIT_NODE=//p' | tr -d '\r\n')"
AMAP_VAL="${MAYPHUS_AMAP_KEY:-${AMAP_KEY:-$EXISTING_AMAP_KEY}}"
WHITELIST_VAL="${MAYPHUS_PHONE_WHITELIST:-${PHONE_WHITELIST:-$EXISTING_WHITELIST}}"
HOME_SSID_VAL="${MAYPHUS_HOME_WIFI_SSID:-${HOME_WIFI_SSID:-$EXISTING_HOME_SSID}}"
TS_EXIT_NODE_VAL="${MAYPHUS_TAILSCALE_EXIT_NODE:-${TAILSCALE_EXIT_NODE:-$EXISTING_TS_EXIT_NODE}}"
if [ -z "$EXISTING_TOKEN" ]; then
  PRIMARY_CORE_URL="${CORE_URL%%|*}"
  ENROLL_URL="${PRIMARY_CORE_URL%/}/api/auth/enroll"
  if [ -n "${ADB_HOST:-}" ] && [ "$ADB_HOST" != "local" ]; then
    ENROLL_JSON="$(ssh "$ADB_HOST" "curl -fsS -X POST $(printf '%q' "$ENROLL_URL") -H \"content-type: application/json\" -d '{\"nodeId\":\"mi8\",\"name\":\"Mi 8\",\"deviceKind\":\"android\"}'")"
  else
    ENROLL_JSON="$(curl -fsS -X POST "$ENROLL_URL" -H "content-type: application/json" -d '{"nodeId":"mi8","name":"Mi 8","deviceKind":"android"}' 2>/dev/null || true)"
    if [ -z "$ENROLL_JSON" ] && [[ "$CORE_URL" == *"127.0.0.1"* || "$CORE_URL" == *"localhost"* ]]; then
      ENROLL_JSON="$(curl -fsS -X POST http://127.0.0.1:9123/api/auth/enroll -H "content-type: application/json" -d '{"nodeId":"mi8","name":"Mi 8","deviceKind":"android"}')"
    fi
  fi
  if [ -n "$ENROLL_JSON" ]; then
    EXISTING_TOKEN="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["token"])' "$ENROLL_JSON")"
  else
    echo "[android] ERROR: failed to enroll mi8 against $ENROLL_URL" >&2
    exit 1
  fi
fi

GEMINI_KEY="${GEMINI_API_KEY:-}"
if [ -z "$GEMINI_KEY" ] && [ -f "$HOME/.mayphus/auth.json" ]; then
  GEMINI_KEY="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print((d.get("google") or d.get("gemini") or {}).get("key",""))' "$HOME/.mayphus/auth.json" 2>/dev/null || true)"
fi
if [ -z "$GEMINI_KEY" ] && [ -n "${ADB_HOST:-}" ] && [ "$ADB_HOST" != "local" ]; then
  GEMINI_KEY="$(ssh "$ADB_HOST" 'python3 -c "import json,os; d=json.load(open(os.path.expanduser(\"~/.mayphus/auth.json\"))); print((d.get(\"google\") or d.get(\"gemini\") or {}).get(\"key\",\"\"))" 2>/dev/null || true')"
fi
LLM_KEY="${MAYPHUS_LLM_API_KEY:-}"
if [ -z "$LLM_KEY" ] && [ -f "$HOME/.mayphus/auth.json" ]; then
  LLM_KEY="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print((d.get("llm") or d.get("deepinfra") or {}).get("key",""))' "$HOME/.mayphus/auth.json" 2>/dev/null || true)"
fi
if [ -z "$LLM_KEY" ] && [ -n "${ADB_HOST:-}" ] && [ "$ADB_HOST" != "local" ]; then
  LLM_KEY="$(ssh "$ADB_HOST" 'python3 -c "import json,os; d=json.load(open(os.path.expanduser(\"~/.mayphus/auth.json\"))); print((d.get(\"llm\") or d.get(\"deepinfra\") or {}).get(\"key\",\"\"))" 2>/dev/null || true')"
fi
if [ -z "$LLM_KEY" ]; then
  LLM_KEY="$EXISTING_LLM_KEY"
fi
CFG_B64="$(printf 'BASE_URL=%s\nTOKEN=%s\nNODE_ID=%s\nGEMINI_API_KEY=%s\nLLM_API_KEY=%s\nAMAP_KEY=%s\nPHONE_WHITELIST=%s\nHOME_WIFI_SSID=%s\nTAILSCALE_EXIT_NODE=%s\n' "$CORE_URL" "$EXISTING_TOKEN" "$DEVICE_NAME" "$GEMINI_KEY" "$LLM_KEY" "$AMAP_VAL" "$WHITELIST_VAL" "$HOME_SSID_VAL" "$TS_EXIT_NODE_VAL" | base64 | tr -d '\r\n')"

adb_shell_stdin <<EOF
set -e
pm grant org.mayphus.node android.permission.RECORD_AUDIO 2>/dev/null || true
pm grant org.mayphus.node android.permission.POST_NOTIFICATIONS 2>/dev/null || true
pm grant org.mayphus.node android.permission.ACCESS_COARSE_LOCATION 2>/dev/null || true
pm grant org.mayphus.node android.permission.ACCESS_FINE_LOCATION 2>/dev/null || true
pm grant org.mayphus.node android.permission.CAMERA 2>/dev/null || true
pm grant org.mayphus.node android.permission.READ_PHONE_STATE 2>/dev/null || true
pm grant org.mayphus.node android.permission.CALL_PHONE 2>/dev/null || true
pm grant org.mayphus.node android.permission.ANSWER_PHONE_CALLS 2>/dev/null || true
pm grant org.mayphus.node android.permission.RECEIVE_SMS 2>/dev/null || true
pm grant org.mayphus.node android.permission.READ_SMS 2>/dev/null || true
pm grant org.mayphus.node android.permission.SEND_SMS 2>/dev/null || true
pm grant org.mayphus.node android.permission.READ_CONTACTS 2>/dev/null || true
dumpsys deviceidle whitelist +org.mayphus.node >/dev/null 2>&1 || true
appops set org.mayphus.node RUN_IN_BACKGROUND allow 2>/dev/null || true
appops set org.mayphus.node RUN_ANY_IN_BACKGROUND allow 2>/dev/null || true
appops set org.mayphus.node SYSTEM_EXEMPT_FROM_POWER_RESTRICTIONS allow 2>/dev/null || true
appops set org.mayphus.node SYSTEM_EXEMPT_FROM_ACTIVITY_BG_START_RESTRICTION allow 2>/dev/null || true

cmd role add-role-holder android.app.role.HOME org.mayphus.node >/dev/null 2>&1 || true
cmd role add-role-holder android.app.role.DIALER org.mayphus.node >/dev/null 2>&1 || true
cmd package set-home-activity org.mayphus.node/.BlackHomeActivity >/dev/null 2>&1 || true
cmd statusbar send-disable-flag statusbar-expansion quick-settings system-icons clock notification-icons >/dev/null 2>&1 || true

APP_UID=\$(stat -c '%u' /data/user/0/org.mayphus.node 2>/dev/null || dumpsys package org.mayphus.node | sed -n 's/.*userId=\([0-9]*\).*/\1/p' | head -n 1)
for dir in /data/user/0/org.mayphus.node/files /data/user_de/0/org.mayphus.node/files; do
  mkdir -p "\$dir"
  printf '%s' '$CFG_B64' | base64 -d > "\$dir/config.properties"
  if [ -n "\$APP_UID" ]; then
    chown -R "\$APP_UID:\$APP_UID" "\$(dirname "\$dir")"
  fi
  chmod 600 "\$dir/config.properties"
done
setprop persist.adb.tcp.port 5555 2>/dev/null || true
EOF

echo "[android] deploying native mayphus-hw daemon..."
VISION_MODEL="${MAYPHUS_VISION_ONNX:-$HOME/.mayphus/models/yolo11n-320.onnx}"
if [ -f "$VISION_MODEL" ]; then
  echo "[android] syncing on-device YOLO11n vision model ($(du -h "$VISION_MODEL" | awk '{print $1}'))..."
  adb_push "$VISION_MODEL" "/data/local/tmp/detector.onnx"
  adb_shell_stdin <<'EOF'
set -e
APP_UID=$(stat -c '%u' /data/user/0/org.mayphus.node 2>/dev/null || dumpsys package org.mayphus.node | sed -n 's/.*userId=\([0-9]*\).*/\1/p' | head -n 1)
mkdir -p /data/user/0/org.mayphus.node/files/vision
mv -f /data/local/tmp/detector.onnx /data/user/0/org.mayphus.node/files/vision/detector.onnx
if [ -n "$APP_UID" ]; then
  chown -R "$APP_UID:$APP_UID" /data/user/0/org.mayphus.node/files/vision
fi
chmod 644 /data/user/0/org.mayphus.node/files/vision/detector.onnx
EOF
fi
adb_push "$ROOT_DIR/build/mayphus-hw" "/data/local/tmp/mayphus-hw.new"
if [ -f "$ROOT_DIR/flavors/appliance/scripts/tailscale-watchdog.sh" ]; then
  adb_cmd shell 'mkdir -p /data/local/mayphus/tailscale'
  adb_push "$ROOT_DIR/flavors/appliance/scripts/tailscale-watchdog.sh" "/data/local/mayphus/tailscale/watchdog.sh"
  adb_cmd shell 'chmod 755 /data/local/mayphus/tailscale/watchdog.sh'
fi
adb_shell_stdin <<'EOF'
set -e
chmod 755 /data/local/tmp/mayphus-hw.new
mv -f /data/local/tmp/mayphus-hw.new /data/local/tmp/mayphus-hw
for p in $(pidof mayphus-hw 2>/dev/null || true); do
  kill -TERM "$p" 2>/dev/null || true
done
sleep 0.3
for p in $(pidof mayphus-hw 2>/dev/null || true); do
  kill -KILL "$p" 2>/dev/null || true
done
nohup /data/local/tmp/mayphus-hw >/data/local/tmp/mayphus-hw.log 2>&1 </dev/null &
sleep 0.3

if [ -x /data/local/mayphus/tailscale/tailscaled ] && [ -x /data/local/mayphus/tailscale/watchdog.sh ]; then
  nohup /data/local/mayphus/tailscale/watchdog.sh >/dev/null 2>&1 </dev/null &
fi

am force-stop com.android.settings >/dev/null 2>&1 || true
am force-stop org.mayphus.node >/dev/null 2>&1 || true
am start -W -a android.intent.action.MAIN -c android.intent.category.HOME >/dev/null 2>&1 || true
am start-foreground-service -n org.mayphus.node/.MayphusVoiceService >/dev/null 2>&1 || true
cmd media_session volume --stream 3 --set 21 >/dev/null 2>&1 || true
input keyevent KEYCODE_SLEEP
EOF

echo "[android] running post-deploy status verification..."
bash "$ROOT_DIR/scripts/status.sh"
