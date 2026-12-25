#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/adb.sh
source "$ROOT_DIR/scripts/adb.sh"

load_device_env
ensure_adb_root

TMP_OUT="$(mktemp)"
trap 'rm -f "$TMP_OUT"' EXIT

python3 - "$ROOT_DIR" <<'PY' | adb_shell_stdin >"$TMP_OUT"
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

settings = [line.split(None, 2) for line in read_list(root / "flavors/appliance/config/settings.conf")]

print(r'''echo "__META__codename=$(getprop ro.product.device | tr -d '\r\n')"
echo "__META__model=$(getprop ro.product.model | tr -d '\r\n')"
echo "__META__build=$(getprop ro.build.display.id | tr -d '\r\n')"
echo "__META__wlan0=$(ip -4 addr show wlan0 2>/dev/null | grep -oE 'inet [0-9.]+/[0-9]+' | head -n 1 | cut -d' ' -f2)"
echo "__META__wakefulness=$(dumpsys power 2>/dev/null | grep -m1 'mWakefulness=' | cut -d= -f2 | tr -d '\r\n ')"
echo "__META__crash_lines=$(logcat -d -b crash 2>/dev/null | grep -c 'FATAL EXCEPTION' || true)"
echo "__META__home_activity=$(cmd package resolve-activity --brief -c android.intent.category.HOME -a android.intent.action.MAIN 2>/dev/null | tail -n 1 | tr -d '\r\n')"
echo "__META__dialer_role=$(cmd role get-role-holders android.app.role.DIALER 2>/dev/null | tr -d '\r\n')"
echo "__META__hw_pid=$(pidof mayphus-hw 2>/dev/null | tr -d '\r\n')"
echo "__META__node_pid=$(pidof org.mayphus.node 2>/dev/null | tr -d '\r\n')"
echo "__META__led_brightness=$(cat /sys/class/leds/white/brightness 2>/dev/null | tr -d '\r\n')"
echo "__SECTION__DPM__"
dumpsys device_policy 2>/dev/null | head -n 25
echo "__SECTION__FREE__"
free -h
echo "__SECTION__BATTERY__"
dumpsys battery 2>/dev/null
echo "__SECTION__LINEAGEHEALTH__"
dumpsys lineagehealth 2>/dev/null || true
echo "__SECTION__END__"''')

print('pm list packages | cut -d: -f2 | sed "s/^/__INSTALLED__/"')
print('pm list packages -e | cut -d: -f2 | sed "s/^/__ENABLED__/"')
print('pm list packages -s -e | cut -d: -f2 | sed "s/^/__SYS_ENABLED__/"')
print('pm list packages -d | cut -d: -f2 | sed "s/^/__DISABLED__/"')
print('pm list packages -3 | cut -d: -f2 | sed "s/^/__THIRDPARTY__/"')

print('lineage_dump=$(content query --uri content://lineagesettings/system 2>/dev/null || true)')
for ns, key, _ in settings:
    if ns == "device_config":
        dc_ns, dc_key = key.split("/", 1)
        print(f'val=$(device_config get {shlex.quote(dc_ns)} {shlex.quote(dc_key)} 2>/dev/null | tr -d "\\r\\n")')
        print(f'echo "__SETTING__{ns}:{key}=$val"')
    elif ns in ("global", "system", "secure"):
        print(f'val=$(settings get {ns} {shlex.quote(key)} 2>/dev/null | tr -d "\\r\\n")')
        print(f'echo "__SETTING__{ns}:{key}=$val"')
    elif ns == "lineage_system":
        print(f'val=$(printf "%s\\n" "$lineage_dump" | sed -n "s/.*name={key}, value=\\([^,]*\\).*/\\1/p" | head -n 1 | tr -d "\\r\\n")')
        print(f'echo "__SETTING__{ns}:{key}=$val"')
    elif ns == "lockscreen" and key == "disabled":
        print('val=$(locksettings get-disabled 2>/dev/null | tr -d "\\r\\n")')
        print(f'echo "__SETTING__{ns}:{key}=$val"')
PY

python3 - "$ROOT_DIR" "$TMP_OUT" <<'PY'
import pathlib
import sys

root = pathlib.Path(sys.argv[1])
lines = pathlib.Path(sys.argv[2]).read_text().splitlines()

def read_list(path: pathlib.Path) -> list[str]:
    out = []
    for raw in path.read_text().splitlines():
        line = raw.split("#", 1)[0].strip()
        if line:
            out.append(line)
    return out

meta = {}
installed = set()
enabled = set()
sys_enabled = set()
disabled = set()
third_party = set()
actual_settings = {}

section = None
dpm_lines = []
for line in lines:
    if line.startswith("__SECTION__"):
        section = line
        continue
    if section == "__SECTION__DPM__":
        dpm_lines.append(line)
    elif section == "__SECTION__FREE__":
        if line.startswith("Mem:"):
            parts = line.split()
            if len(parts) >= 4:
                meta["mem_total"] = parts[1]
                meta["mem_used"] = parts[2]
                meta["mem_free"] = parts[3]
    elif section == "__SECTION__BATTERY__":
        if ":" in line:
            k, _, v = line.strip().partition(":")
            if k == "level":
                meta["bat_level"] = v.strip()
            elif k == "USB powered":
                meta["usb_powered"] = v.strip()
            elif k == "AC powered":
                meta["ac_powered"] = v.strip()
    elif section == "__SECTION__LINEAGEHEALTH__":
        if ":" in line:
            k, _, v = line.strip().partition(":")
            if k == "Enabled":
                meta["cc_enabled"] = v.strip()
            elif k == "Mode":
                meta["cc_mode"] = v.strip()
            elif k == "Limit":
                meta["cc_limit"] = v.strip()
    elif line.startswith("__META__"):
        k, _, v = line[len("__META__"):].partition("=")
        meta[k] = v.strip()
    elif line.startswith("__INSTALLED__"):
        installed.add(line[len("__INSTALLED__"):].strip())
    elif line.startswith("__ENABLED__"):
        enabled.add(line[len("__ENABLED__"):].strip())
    elif line.startswith("__SYS_ENABLED__"):
        sys_enabled.add(line[len("__SYS_ENABLED__"):].strip())
    elif line.startswith("__DISABLED__"):
        disabled.add(line[len("__DISABLED__"):].strip())
    elif line.startswith("__THIRDPARTY__"):
        pkg = line[len("__THIRDPARTY__"):].strip()
        if pkg:
            third_party.add(pkg)
    elif line.startswith("__SETTING__"):
        k, _, v = line[len("__SETTING__"):].partition("=")
        actual_settings[k] = v.strip()

in_owner = False
for dline in dpm_lines:
    if "Device Owner:" in dline:
        in_owner = True
    elif in_owner and "package=" in dline:
        meta["device_owner"] = dline.strip()
        break

keep_pkgs = read_list(root / "flavors/appliance/config/packages.keep")
disable_pkgs = read_list(root / "flavors/appliance/config/packages.disable")
uninstall_pkgs = read_list(root / "flavors/appliance/config/packages.uninstall")
desired_settings = [line.split(None, 2) for line in read_list(root / "flavors/appliance/config/settings.conf")]

drift = []

for pkg in keep_pkgs:
    if pkg not in enabled:
        drift.append(f"keep package not enabled: {pkg}")

for pkg in disable_pkgs:
    if pkg in enabled:
        drift.append(f"disable package still enabled: {pkg}")

for pkg in uninstall_pkgs:
    if pkg in installed:
        drift.append(f"uninstall package still installed: {pkg}")

for ns, key, expected in desired_settings:
    actual = actual_settings.get(f"{ns}:{key}", "<missing>")
    if actual != expected:
        drift.append(f"setting {ns}:{key} expected={expected!r} actual={actual!r}")

if meta.get("device_owner"):
    drift.append(f"device owner still set: {meta['device_owner']}")

if int(meta.get("crash_lines") or "0") > 0:
    drift.append(f"crash log has {meta['crash_lines']} FATAL EXCEPTION entries")

if meta.get("home_activity") != "org.mayphus.node/.BlackHomeActivity":
    drift.append(f"HOME activity expected org.mayphus.node/.BlackHomeActivity, got {meta.get('home_activity')!r}")

if "com.android.dialer" not in (meta.get("dialer_role") or ""):
    drift.append(f"DIALER role expected com.android.dialer, got {meta.get('dialer_role')!r}")

if not meta.get("hw_pid"):
    drift.append("mayphus-hw daemon is not running")

if not meta.get("node_pid"):
    drift.append("org.mayphus.node service is not running")

unclassified = sorted(sys_enabled - set(keep_pkgs))

print(f"Device:   {meta.get('model', '?')} ({meta.get('codename', '?')}) · {meta.get('build', '?')}")
print(f"Network:  wlan0={meta.get('wlan0') or 'down'}")
print(f"Memory:   total={meta.get('mem_total', '?')} used={meta.get('mem_used', '?')} free={meta.get('mem_free', '?')}")
print(f"Power:    wakefulness={meta.get('wakefulness', '?')} battery={meta.get('bat_level', '?')}% usb={meta.get('usb_powered', '?')} ac={meta.get('ac_powered', '?')}")
print(f"Charging: enabled={meta.get('cc_enabled', '?')} mode={meta.get('cc_mode', '?')} limit={meta.get('cc_limit', '?')}%")
print(f"Headless: home={meta.get('home_activity', '?')} hw_pid={meta.get('hw_pid') or 'down'} node_pid={meta.get('node_pid') or 'down'} led={meta.get('led_brightness', '?')}")
print(f"Dialer:   {meta.get('dialer_role') or '<none>'}")
print(f"Packages: sys_enabled={len(sys_enabled)} disabled={len(disabled)} third_party={len(third_party)} keep_ok={len(keep_pkgs)}")
print(f"Crashes:  {meta.get('crash_lines', '0')} FATAL EXCEPTION")
if unclassified:
    print(f"Unclassified enabled system packages ({len(unclassified)}):")
    for pkg in unclassified:
        print(f"  ? {pkg}")

if drift:
    print("Status:   DRIFT DETECTED")
    for item in drift:
        print(f"  - {item}")
    sys.exit(1)

print("Status:   PASS (zero drift)")
PY
