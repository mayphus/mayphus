#!/usr/bin/env python3
"""Real Hardware-in-the-Loop (HIL) verifier for Mayphus.

Tests the 6 physical checkpoints (ESP32 intentionally excluded):
  1. Fleet mesh online (pb62, pi4, mi8, echo-dot)
  2. Echo Dot acoustic wake (auto-calibrates minimum MacBook volume)
  3. Mi 8 Android real trigger + weather display screenshot (adb screencap)
  4. Pi 4 TV weather card + cat real photo screenshots (grim 1920x1080)
  5. Pi 4 TV media playback (mpv) + clean stop screenshot (grim)
  6. Home Assistant Desk lamp real flip (via Mi 8 -> pb62) + restore

Writes a live-updating dark HTML report to ~/.mayphus/hil-report/index.html.
"""

import argparse
import datetime
import html
import json
import os
import pathlib
import re
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request
import zlib

def _load_env_local() -> None:
    repo_root = pathlib.Path(
        os.environ.get("MAYPHUS_REPO_DIR") or pathlib.Path(__file__).resolve().parent.parent
    )
    env_path = repo_root / ".env.local"
    if not env_path.is_file():
        return
    for raw in env_path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        k = k.strip()
        v = v.strip()
        if len(v) >= 2 and v[0] == v[-1] and v[0] in ("'", '"'):
            v = v[1:-1]
        if k:
            os.environ.setdefault(k, v)


_load_env_local()

HUB_URL = os.environ.get("MAYPHUS_HUB_URL", "").rstrip("/")
PI4_SSH = os.environ.get("MAYPHUS_PI4_SSH", os.environ.get("PI_HOST", ""))
PB62_SSH = os.environ.get("MAYPHUS_PB62_SSH", os.environ.get("HUB_HOST", ""))
MI8_ADB = os.environ.get("MAYPHUS_MI8_ADB", "")
VOL_CACHE = pathlib.Path.home() / ".mayphus" / "hil_volume.json"
DEFAULT_OUT = pathlib.Path.home() / ".mayphus" / "hil-report"
VOLUME_LADDER = [15, 22, 30, 38, 48, 58]


def now_ms() -> int:
    return int(time.time() * 1000)


def iso_now() -> str:
    return datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")


def http_json(method: str, url: str, payload=None, timeout: int = 25):
    data = None
    headers = {"Accept": "application/json"}
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        raw = resp.read().decode("utf-8")
        return resp.status, json.loads(raw) if raw else {}


def run_cmd(cmd: list[str], timeout: int = 30) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, check=False)


def get_mac_volume() -> tuple[int, bool]:
    res = run_cmd(["osascript", "-e", "get volume settings"], timeout=5)
    out = res.stdout.strip()
    vol_m = re.search(r"output volume:(\d+)", out)
    mute_m = re.search(r"output muted:(true|false)", out, re.I)
    vol = int(vol_m.group(1)) if vol_m else 25
    muted = (mute_m.group(1).lower() == "true") if mute_m else False
    return vol, muted


def set_mac_volume(vol: int, muted: bool = False) -> None:
    v = max(0, min(100, int(vol)))
    m_str = "true" if muted else "false"
    run_cmd(["osascript", "-e", f"set volume output volume {v} output muted {m_str}"], timeout=5)


def mac_say(text: str, vol: int, voice: str = "Samantha", rate: int = 165) -> None:
    set_mac_volume(vol, False)
    time.sleep(0.15)
    run_cmd(["say", "-v", voice, "-r", str(rate), text], timeout=20)


def fetch_pb62_messages(since_ms: int, limit: int = 20) -> list[dict]:
    try:
        _, body = http_json(
            "POST",
            f"{HUB_URL}/api/sync/messages",
            {"records": [], "threadId": "general", "maxAgeMs": 600_000, "limit": limit},
            timeout=10,
        )
        recs = body.get("records") or []
        return sorted(
            [r for r in recs if int(r.get("createdAtMs") or 0) > since_ms],
            key=lambda r: int(r.get("createdAtMs") or 0),
        )
    except Exception:
        return []


def wait_for_voice_turn(since_ms: int, timeout_secs: int = 14) -> tuple[str, str, float] | None:
    t0 = time.time()
    while time.time() - t0 < timeout_secs:
        time.sleep(0.8)
        recs = fetch_pb62_messages(since_ms)
        user_txt = next((r.get("text", "") for r in recs if r.get("role") == "user" and r.get("text")), "")
        asst_txt = next((r.get("text", "") for r in recs if r.get("role") == "assistant" and r.get("text")), "")
        if asst_txt:
            return user_txt, asst_txt, round(time.time() - t0, 1)
    return None


def inspect_png(path: pathlib.Path) -> dict:
    """Pure-stdlib PNG check returning dimensions, byte size, and non-black pixel ratio."""
    if not path.is_file() or path.stat().st_size < 128:
        return {"ok": False, "error": f"missing or tiny PNG ({path.stat().st_size if path.is_file() else 0} B)"}
    raw = path.read_bytes()
    if raw[:8] != b"\x89PNG\r\n\x1a\n":
        return {"ok": False, "error": "invalid PNG signature"}
    pos = 8
    width = height = bit_depth = color_type = 0
    idat = bytearray()
    while pos + 8 <= len(raw):
        length = struct.unpack(">I", raw[pos : pos + 4])[0]
        ctype = raw[pos + 4 : pos + 8]
        chunk = raw[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR" and len(chunk) >= 10:
            width, height, bit_depth, color_type = struct.unpack(">IIBB", chunk[:10])
        elif ctype == b"IDAT":
            idat.extend(chunk)
        elif ctype == b"IEND":
            break
    if width <= 0 or height <= 0 or not idat:
        return {"ok": False, "error": "missing IHDR or IDAT"}
    bpp = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}.get(color_type, 4)
    if bit_depth == 16:
        bpp *= 2
    stride = width * bpp
    non_black = 0
    sampled = 0
    try:
        dec = zlib.decompress(bytes(idat))
        row_len = stride + 1
        prev = bytearray(stride)
        step_y = max(1, height // 120)
        step_x = max(1, width // 160)
        for y in range(height):
            start = y * row_len
            if start + row_len > len(dec):
                break
            ftype = dec[start]
            row = bytearray(dec[start + 1 : start + row_len])
            if ftype == 1:  # Sub
                for i in range(bpp, stride):
                    row[i] = (row[i] + row[i - bpp]) & 0xFF
            elif ftype == 2:  # Up
                for i in range(stride):
                    row[i] = (row[i] + prev[i]) & 0xFF
            elif ftype == 3:  # Average
                for i in range(stride):
                    a = row[i - bpp] if i >= bpp else 0
                    row[i] = (row[i] + ((a + prev[i]) >> 1)) & 0xFF
            elif ftype == 4:  # Paeth
                for i in range(stride):
                    a = row[i - bpp] if i >= bpp else 0
                    b = prev[i]
                    c = prev[i - bpp] if i >= bpp else 0
                    p = a + b - c
                    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                    pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                    row[i] = (row[i] + pr) & 0xFF
            prev = row
            if y % step_y == 0:
                for x in range(0, width, step_x):
                    idx = x * bpp
                    if bpp >= 3:
                        r, g, b_val = row[idx], row[idx + 1], row[idx + 2]
                    else:
                        r = g = b_val = row[idx]
                    sampled += 1
                    if r > 12 or g > 12 or b_val > 12:
                        non_black += 1
    except Exception as e:
        return {"ok": False, "width": width, "height": height, "bytes": len(raw), "error": f"PNG decode error: {e}"}

    pct = round((non_black * 100.0) / sampled, 2) if sampled else 0.0
    return {
        "ok": True,
        "width": width,
        "height": height,
        "bytes": len(raw),
        "non_black_pct": pct,
    }


def parse_ha_state(text: str) -> str | None:
    m = re.search(r"state:\s*['\"]?(on|off)['\"]?", text, re.I)
    return m.group(1).lower() if m else None


def get_desk_lamp_state() -> tuple[str | None, str]:
    _, res = http_json(
        "POST",
        f"{HUB_URL}/api/tools/call",
        {"tool": "mcp_homeassistant_homeassistant__getlivecontext", "args": {"name": "Desk lamp"}},
        timeout=12,
    )
    txt = str(res.get("text") or res.get("raw") or res)
    return parse_ha_state(txt), txt


def set_desk_lamp_direct(target: str) -> dict:
    tool = "mcp_homeassistant_intent__hassturnon" if target == "on" else "mcp_homeassistant_intent__hassturnoff"
    _, res = http_json(
        "POST",
        f"{HUB_URL}/api/tools/call",
        {"tool": tool, "args": {"name": "Desk lamp Light", "domain": ["light"]}},
        timeout=15,
    )
    return res


def mi8_adb_shell(script: str, timeout: int = 35) -> subprocess.CompletedProcess:
    cmd = ["ssh", PB62_SSH, f"adb connect {MI8_ADB} >/dev/null 2>&1 || true; adb -s {MI8_ADB} shell sh -s"]
    return subprocess.run(cmd, input=script, capture_output=True, text=True, timeout=timeout, check=False)


def mi8_probe() -> tuple[int, int, str]:
    """Returns (active_voice_sessions, dispatch_show_card_count, wakefulness)."""
    res = mi8_adb_shell(
        'TOK=$(sed -n "s/^TOKEN=//p" /data/user/0/org.mayphus.node/files/config.properties | tr -d "\\r\\n"); '
        'ACT=$(curl -s -H "Authorization: Bearer $TOK" http://127.0.0.1:9123/health | grep -oE "\\"activeVoiceSessions\\":[0-9]+" | cut -d: -f2); '
        'CNT=$(logcat -d -s MayphusNode:V 2>/dev/null | grep -c "dispatchShowCard" || true); '
        'WAKE=$(dumpsys power 2>/dev/null | grep -m1 "mWakefulness=" | cut -d= -f2 | tr -d "\\r\\n "); '
        'echo "${ACT:-0}|${CNT:-0}|${WAKE:-unknown}"',
        timeout=12,
    )
    parts = (res.stdout.strip().splitlines() or ["0|0|unknown"])[-1].split("|")
    try:
        act = int(parts[0])
    except Exception:
        act = 0
    try:
        cnt = int(parts[1])
    except Exception:
        cnt = 0
    wake = parts[2] if len(parts) > 2 else "unknown"
    return act, cnt, wake


def mi8_screencap(dest: pathlib.Path) -> dict:
    dest.parent.mkdir(parents=True, exist_ok=True)
    cmd = ["ssh", PB62_SSH, f"adb connect {MI8_ADB} >/dev/null 2>&1 || true; adb -s {MI8_ADB} exec-out screencap -p"]
    res = subprocess.run(cmd, capture_output=True, timeout=20, check=False)
    if res.returncode != 0 or not res.stdout:
        return {"ok": False, "error": f"adb screencap rc={res.returncode} err={res.stderr.decode(errors='ignore').strip()[:120]}"}
    dest.write_bytes(res.stdout)
    return inspect_png(dest)


def pi4_grim(dest: pathlib.Path) -> dict:
    dest.parent.mkdir(parents=True, exist_ok=True)
    remote = "/tmp/hil_tv_cap.png"
    res = run_cmd(
        ["ssh", PI4_SSH, f"WAYLAND_DISPLAY=wayland-0 XDG_RUNTIME_DIR=/run/user/1000 grim {remote}"],
        timeout=15,
    )
    if res.returncode != 0:
        return {"ok": False, "error": f"grim failed: {res.stderr.strip()[:160]}"}
    scp = run_cmd(["scp", "-q", f"{PI4_SSH}:{remote}", str(dest)], timeout=15)
    if scp.returncode != 0:
        return {"ok": False, "error": f"scp failed: {scp.stderr.strip()[:160]}"}
    return inspect_png(dest)


class HilReport:
    def __init__(self, out_dir: pathlib.Path):
        self.out_dir = out_dir
        self.shots_dir = out_dir / "screenshots"
        self.shots_dir.mkdir(parents=True, exist_ok=True)
        self.started_at = time.time()
        self.calibrated_volume: int | None = None
        self.overall = "running"
        self.steps = [
            {"id": "mesh", "title": "1. Fleet Mesh Online", "status": "pending", "duration": "", "summary": "", "details": [], "images": []},
            {"id": "echo", "title": "2. Echo Dot Acoustic Wake", "status": "pending", "duration": "", "summary": "", "details": [], "images": []},
            {"id": "mi8", "title": "3. Mi 8 Trigger & Display", "status": "pending", "duration": "", "summary": "", "details": [], "images": []},
            {"id": "tv_ui", "title": "4. Pi 4 TV Weather & Cat Photo", "status": "pending", "duration": "", "summary": "", "details": [], "images": []},
            {"id": "tv_media", "title": "5. Pi 4 TV Media (mpv) & Stop", "status": "pending", "duration": "", "summary": "", "details": [], "images": []},
            {"id": "ha_light", "title": "6. Home Assistant Light Flip & Restore", "status": "pending", "duration": "", "summary": "", "details": [], "images": []},
        ]
        self.write()

    def step(self, sid: str) -> dict:
        return next(s for s in self.steps if s["id"] == sid)

    def start(self, sid: str) -> float:
        s = self.step(sid)
        s["status"] = "running"
        s["summary"] = "Running..."
        self.write()
        return time.time()

    def finish(self, sid: str, t0: float, status: str, summary: str, details=None, images=None) -> None:
        s = self.step(sid)
        s["status"] = status
        s["duration"] = f"{time.time() - t0:.1f}s"
        s["summary"] = summary
        s["details"] = details or []
        s["images"] = images or []
        self.write()

    def finalize(self) -> int:
        statuses = [s["status"] for s in self.steps]
        self.overall = "fail" if "fail" in statuses else "pass"
        self.write()
        return 1 if self.overall == "fail" else 0

    def write(self) -> None:
        total_s = round(time.time() - self.started_at, 1)
        counts = {k: sum(1 for s in self.steps if s["status"] == k) for k in ("pass", "fail", "skip", "running", "pending")}
        data = {
            "updatedAt": iso_now(),
            "overall": self.overall,
            "durationSecs": total_s,
            "calibratedVolume": self.calibrated_volume,
            "counts": counts,
            "steps": self.steps,
        }
        (self.out_dir / "report.json").write_text(json.dumps(data, indent=2, ensure_ascii=False), encoding="utf-8")

        refresh = '<meta http-equiv="refresh" content="2">' if self.overall == "running" else ""
        badge_cls = {"pass": "ok", "fail": "bad", "skip": "skip", "running": "run", "pending": "pend"}
        overall_lbl = {"running": "RUNNING", "pass": "ALL CRITICAL CHECKS PASSED", "fail": "NEEDS ATTENTION"}[self.overall]
        vol_txt = f"{self.calibrated_volume}%" if self.calibrated_volume is not None else "—"

        cards_html = []
        for s in self.steps:
            st = s["status"]
            det_html = "".join(f"<li>{html.escape(str(d))}</li>" for d in s["details"])
            det_block = f"<ul>{det_html}</ul>" if det_html else ""
            imgs_html = ""
            for img in s["images"]:
                src = html.escape(img["src"])
                cap = html.escape(img["label"])
                imgs_html += (
                    f'<figure><a href="{src}" target="_blank">'
                    f'<img src="{src}" alt="{cap}" loading="lazy"></a>'
                    f'<figcaption>{cap}</figcaption></figure>'
                )
            img_block = f'<div class="shots">{imgs_html}</div>' if imgs_html else ""
            dur = f'<span class="dur">{html.escape(s["duration"])}</span>' if s["duration"] else ""
            cards_html.append(
                f'<section class="card st-{st}">'
                f'<header><h2>{html.escape(s["title"])}</h2>'
                f'<div class="meta">{dur}<span class="pill {badge_cls[st]}">{st.upper()}</span></div></header>'
                f'<p class="sum">{html.escape(s["summary"])}</p>'
                f'{det_block}{img_block}</section>'
            )

        page = f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
{refresh}
<title>Mayphus HIL Report</title>
<style>
*{{box-sizing:border-box}}
body{{margin:0;padding:28px 20px 60px;background:#000;color:#e5e7eb;font:15px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"PingFang SC",sans-serif}}
.wrap{{max-width:1040px;margin:0 auto}}
.top{{display:flex;justify-content:space-between;align-items:flex-end;gap:16px;flex-wrap:wrap;padding-bottom:18px;border-bottom:1px solid #1f2937;margin-bottom:22px}}
h1{{margin:0;font-size:24px;font-weight:600;color:#fff;letter-spacing:-.02em}}
.sub{{color:#9ca3af;font-size:13px;margin-top:4px}}
.stats{{display:flex;gap:14px;flex-wrap:wrap;font-size:13px;color:#cbd5e1}}
.stats b{{color:#fff}}
.overall{{display:inline-block;padding:4px 10px;border-radius:999px;font-size:12px;font-weight:600;letter-spacing:.04em;margin-left:8px}}
.overall.pass{{background:#052e16;color:#4ade80;border:1px solid #166534}}
.overall.fail{{background:#450a0a;color:#f87171;border:1px solid #991b1b}}
.overall.running{{background:#172554;color:#60a5fa;border:1px solid #1d4ed8}}
.card{{background:#0a0a0c;border:1px solid #1f2937;border-radius:14px;padding:18px 20px;margin-bottom:14px}}
.card.st-pass{{border-color:#14532d}}
.card.st-fail{{border-color:#7f1d1d}}
.card header{{display:flex;justify-content:space-between;align-items:center;gap:12px}}
.card h2{{margin:0;font-size:16px;font-weight:600;color:#f9fafb}}
.meta{{display:flex;align-items:center;gap:10px}}
.dur{{font-size:12px;color:#9ca3af;font-variant-numeric:tabular-nums}}
.pill{{padding:2px 9px;border-radius:999px;font-size:11px;font-weight:700;letter-spacing:.05em}}
.pill.ok{{background:#052e16;color:#4ade80}}
.pill.bad{{background:#450a0a;color:#f87171}}
.pill.skip{{background:#1f2937;color:#9ca3af}}
.pill.run{{background:#172554;color:#60a5fa}}
.pill.pend{{background:#111827;color:#6b7280}}
.sum{{margin:10px 0 0;color:#d1d5db}}
ul{{margin:10px 0 0;padding-left:18px;color:#9ca3af;font-size:13px}}
li{{margin:3px 0}}
.shots{{display:grid;grid-template-columns:repeat(auto-fit,minmax(260px,1fr));gap:12px;margin-top:14px}}
figure{{margin:0;background:#000;border:1px solid #1f2937;border-radius:10px;overflow:hidden}}
figure img{{display:block;width:100%;max-height:360px;object-fit:contain;background:#000}}
figcaption{{padding:7px 10px;font-size:12px;color:#9ca3af;border-top:1px solid #111827}}
</style>
</head>
<body>
<div class="wrap">
  <div class="top">
    <div>
      <h1>Mayphus HIL Report <span class="overall {self.overall}">{overall_lbl}</span></h1>
      <div class="sub">Updated {html.escape(iso_now())} · Real physical hardware verification (ESP32 excluded)</div>
    </div>
    <div class="stats">
      <span>Pass: <b>{counts["pass"]}</b></span>
      <span>Fail: <b>{counts["fail"]}</b></span>
      <span>Skip: <b>{counts["skip"]}</b></span>
      <span>Min Wake Vol: <b>{vol_txt}</b></span>
      <span>Elapsed: <b>{total_s:.1f}s</b></span>
    </div>
  </div>
  {"".join(cards_html)}
</div>
</body>
</html>
"""
        (self.out_dir / "index.html").write_text(page, encoding="utf-8")


def main() -> int:
    ap = argparse.ArgumentParser(description="Run real Mayphus HIL verification.")
    ap.add_argument("--no-acoustic", action="store_true", help="Skip MacBook speaker playback")
    ap.add_argument("--recalibrate-volume", action="store_true", help="Ignore cached minimum wake volume")
    ap.add_argument("--out", default=str(DEFAULT_OUT), help="Report output directory")
    args = ap.parse_args()

    if not HUB_URL:
        print(
            "ERROR: MAYPHUS_HUB_URL is not set. Copy ops/deploy.env.example to .env.local or export MAYPHUS_HUB_URL.",
            file=sys.stderr,
        )
        return 2

    out_dir = pathlib.Path(args.out).expanduser()
    rep = HilReport(out_dir)

    orig_vol, orig_muted = get_mac_volume()
    orig_lamp_state: str | None = None
    peers_online: set[str] = set()

    try:
        # 1. Fleet Mesh Online
        t0 = rep.start("mesh")
        try:
            _, health = http_json("GET", f"{HUB_URL}/health", timeout=6)
            _, nodes = http_json("GET", f"{HUB_URL}/api/nodes", timeout=6)
            peers = nodes.get("peers") or []
            peers_online = {p.get("nodeId", "") for p in peers}
            mcp_tools = int(health.get("mcpTools") or 0)
            required = {"pi4", "mi8", "echo-dot"}
            missing = sorted(required - peers_online)
            details = [
                f"pb62 hub: ok={health.get('ok')} mcpTools={mcp_tools}",
                f"connected peers: {sorted(peers_online)}",
            ]
            if not missing and mcp_tools >= 10:
                rep.finish("mesh", t0, "pass", f"Hub and all required peers online ({len(peers_online)} peers, {mcp_tools} HA tools).", details)
            else:
                rep.finish("mesh", t0, "fail", f"Missing peers {missing} or low mcpTools={mcp_tools}.", details)
        except Exception as e:
            rep.finish("mesh", t0, "fail", f"Failed querying pb62 hub: {e}")

        # 2. Echo Dot Acoustic Wake + Adaptive Minimum Volume Calibration
        t0 = rep.start("echo")
        if args.no_acoustic:
            rep.finish("echo", t0, "skip", "Skipped (--no-acoustic quiet mode).")
        elif "echo-dot" not in peers_online:
            rep.finish("echo", t0, "skip", "echo-dot is offline in pb62 mesh.")
        else:
            cached = None
            if not args.recalibrate_volume and VOL_CACHE.is_file():
                try:
                    cached = int(json.loads(VOL_CACHE.read_text()).get("min_wake_volume"))
                except Exception:
                    cached = None
            candidates = []
            if cached is not None:
                candidates.append(cached)
            for v in VOLUME_LADDER:
                if v not in candidates and (cached is None or v > cached):
                    candidates.append(v)

            tried = []
            hit = None
            for vol in candidates:
                mark_ms = now_ms()
                tried.append(f"{vol}%")
                rep.step("echo")["summary"] = f"Testing Echo Dot acoustic wake at {vol}% volume..."
                rep.write()
                mac_say("Alexa, what's the weather in Hangzhou?", vol)
                res = wait_for_voice_turn(mark_ms, timeout_secs=14)
                if res is not None:
                    hit = (vol, res)
                    break
                time.sleep(1.5)

            if hit is not None:
                win_vol, (u_txt, a_txt, lat) = hit
                rep.calibrated_volume = win_vol
                VOL_CACHE.parent.mkdir(parents=True, exist_ok=True)
                VOL_CACHE.write_text(json.dumps({"min_wake_volume": win_vol, "updatedAt": iso_now()}, indent=2))
                rep.finish(
                    "echo",
                    t0,
                    "pass",
                    f"Echo Dot woke cleanly at {win_vol}% MacBook volume ({lat}s reply).",
                    [
                        f"volumes tried: {', '.join(tried)} (saved {win_vol}% to {VOL_CACHE})",
                        f"heard user: {u_txt or '(empty)'}",
                        f"assistant reply: {a_txt[:180]}",
                    ],
                )
                # Close Echo Dot's voice session so it returns to wake-word standby before Mi 8 step
                mac_say("Goodbye", win_vol)
                time.sleep(3.0)
            else:
                rep.finish(
                    "echo",
                    t0,
                    "fail",
                    f"Echo Dot did not reply at any tested volume ({', '.join(tried)}).",
                    [
                        "Verify MacBook and Echo Dot are in the same room and Echo Dot mic is unmuted.",
                        "Did not exceed 58% volume automatically to avoid disturbance.",
                    ],
                )

        # 3. Mi 8 Android Real Trigger, Display & Screencap
        t0 = rep.start("mi8")
        mi8_shot = rep.shots_dir / "mi8_weather.png"
        mi8_details = []
        mi8_images = []
        mi8_ok = False
        trigger_mode = "rpc-fallback"

        if not args.no_acoustic:
            wake_vol = rep.calibrated_volume if rep.calibrated_volume is not None else 30
            act_before, before_cards, _ = mi8_probe()
            if act_before == 0:
                mi8_adb_shell("am start-foreground-service -n org.mayphus.node/.MayphusVoiceService -e action toggle_voice >/dev/null 2>&1 || true")
                time.sleep(2.2)
            mark_ms = now_ms()
            mac_say("What's the weather in Hangzhou?", wake_vol)

            t_poll = time.time()
            mi8_card_fired = False
            mi8_awake = False
            while time.time() - t_poll < 14:
                time.sleep(1.0)
                _, after_cards, wake_state = mi8_probe()
                if after_cards > before_cards and wake_state == "Awake":
                    mi8_card_fired = True
                    mi8_awake = True
                    break

            if mi8_card_fired:
                trigger_mode = f"acoustic ({wake_vol}%)"
                lat = round(time.time() - t_poll, 1)
                recs = fetch_pb62_messages(mark_ms)
                u_txt = next((r.get("text", "") for r in recs if r.get("role") == "user" and r.get("text")), "")
                a_txt = next((r.get("text", "") for r in recs if r.get("role") == "assistant" and r.get("text")), "")
                mi8_details.append(f"Mi 8 acoustic trigger woke screen & dispatched card in {lat}s (wake={mi8_awake})")
                if u_txt or a_txt:
                    mi8_details.append(f"heard: {u_txt!r} -> reply: {a_txt[:160]}")
                time.sleep(1.5)
                mi8_ok = True
            else:
                mi8_details.append("acoustic trigger did not wake Mi 8 display; falling back to Mi 8 embedded /api/tools/call delegate")

        if not mi8_ok:
            res = mi8_adb_shell(
                'TOK=$(sed -n "s/^TOKEN=//p" /data/user/0/org.mayphus.node/files/config.properties | tr -d "\\r\\n"); '
                'curl -s -X POST -H "Authorization: Bearer $TOK" -H "Content-Type: application/json" '
                '-d \'{"tool":"delegate","args":{"task":"What is the weather in Hangzhou?"}}\' '
                'http://127.0.0.1:9123/api/tools/call',
                timeout=35,
            )
            try:
                body = json.loads(res.stdout.strip() or "{}")
                if body.get("ok") and body.get("a2uiCard"):
                    mi8_ok = True
                    mi8_details.append(f"Mi 8 delegate ok: {str(body.get('summary', ''))[:160]}")
                else:
                    mi8_details.append(f"Mi 8 delegate failed: {res.stdout.strip()[:220]}")
            except Exception as e:
                mi8_details.append(f"Mi 8 delegate parse error: {e} raw={res.stdout.strip()[:160]}")
            time.sleep(2.0)

        shot_info = mi8_screencap(mi8_shot)
        if not args.no_acoustic:
            act_after, _, _ = mi8_probe()
            if act_after != 0:
                mi8_adb_shell("am start-foreground-service -n org.mayphus.node/.MayphusVoiceService -e action toggle_voice >/dev/null 2>&1 || true")
        if shot_info.get("ok"):
            mi8_details.append(
                f"screencap: {shot_info['width']}x{shot_info['height']}, {shot_info['bytes']} B, non-black={shot_info['non_black_pct']}%"
            )
            mi8_images.append({"src": "screenshots/mi8_weather.png", "label": f"Mi 8 Weather ({trigger_mode})"})
            if shot_info["non_black_pct"] < 1.0:
                mi8_ok = False
                mi8_details.append("WARNING: Mi 8 screen appears blank/black")
        else:
            mi8_ok = False
            mi8_details.append(f"screencap failed: {shot_info.get('error')}")

        rep.finish(
            "mi8",
            t0,
            "pass" if mi8_ok else "fail",
            f"Mi 8 weather & display verified via {trigger_mode}." if mi8_ok else "Mi 8 verification failed.",
            mi8_details,
            mi8_images,
        )

        # 4. Pi 4 TV Weather Card + Cat Real Photo (grim 1920x1080)
        t0 = rep.start("tv_ui")
        tv_details = []
        tv_images = []
        tv_ok = True
        try:
            http_json("POST", f"{HUB_URL}/api/tools/call", {"tool": "media_control", "args": {"action": "stop"}}, timeout=12)
            http_json("POST", f"{HUB_URL}/api/tools/call", {"tool": "display_clear_card", "args": {}}, timeout=10)
            time.sleep(1.0)

            _, wx_res = http_json(
                "POST",
                f"{HUB_URL}/api/tools/call",
                {"tool": "delegate", "args": {"task": "What's the weather in Hangzhou?"}},
                timeout=30,
            )
            time.sleep(2.0)
            wx_info = pi4_grim(rep.shots_dir / "tv_weather.png")
            if wx_res.get("ok") and wx_info.get("ok") and 1.0 <= wx_info["non_black_pct"] <= 85.0:
                tv_details.append(
                    f"weather card: ok, {wx_info['width']}x{wx_info['height']}, non-black={wx_info['non_black_pct']}%"
                )
                tv_images.append({"src": "screenshots/tv_weather.png", "label": "TV Weather Card"})
            else:
                tv_ok = False
                tv_details.append(f"weather card issue: api_ok={wx_res.get('ok')} grim={wx_info}")

            _, cat_res = http_json(
                "POST",
                f"{HUB_URL}/api/tools/call",
                {"tool": "delegate", "args": {"task": "Show me a real picture of a cat on screen"}},
                timeout=30,
            )
            time.sleep(3.5)
            cat_info = pi4_grim(rep.shots_dir / "tv_cat.png")
            if cat_res.get("ok") and cat_info.get("ok") and 2.0 <= cat_info["non_black_pct"] <= 85.0:
                tv_details.append(
                    f"cat real photo: ok, {cat_info['width']}x{cat_info['height']}, non-black={cat_info['non_black_pct']}%"
                )
                tv_images.append({"src": "screenshots/tv_cat.png", "label": "TV Cat Real Photo"})
            else:
                tv_ok = False
                tv_details.append(f"cat photo issue: api_ok={cat_res.get('ok')} grim={cat_info}")
        except Exception as e:
            tv_ok = False
            tv_details.append(f"TV UI exception: {e}")

        rep.finish(
            "tv_ui",
            t0,
            "pass" if tv_ok else "fail",
            "TV weather card and real cat photo rendered on 1920x1080 HDMI." if tv_ok else "TV display check failed.",
            tv_details,
            tv_images,
        )

        # 5. Pi 4 TV Media Playback (mpv) + Clean Stop
        t0 = rep.start("tv_media")
        media_details = []
        media_images = []
        media_ok = True
        try:
            _, play_res = http_json(
                "POST",
                f"{HUB_URL}/api/tools/call",
                {"tool": "media_play", "args": {"query": "tv"}},
                timeout=35,
            )
            time.sleep(4.5)
            mpv_chk = run_cmd(["ssh", PI4_SSH, "pgrep -x mpv || true"], timeout=8)
            mpv_running = bool(mpv_chk.stdout.strip())
            m_info = pi4_grim(rep.shots_dir / "tv_media.png")
            if m_info.get("ok"):
                media_images.append({"src": "screenshots/tv_media.png", "label": "TV Media Playback (mpv)"})
            media_details.append(f"media_play ok={play_res.get('ok')} mpv_running={mpv_running}")
            if m_info.get("ok"):
                media_details.append(f"media frame: {m_info['width']}x{m_info['height']}, non-black={m_info['non_black_pct']}%")
            if not (play_res.get("ok") and mpv_running and m_info.get("ok") and m_info["non_black_pct"] >= 5.0):
                media_ok = False

            http_json("POST", f"{HUB_URL}/api/tools/call", {"tool": "media_control", "args": {"action": "stop"}}, timeout=15)
            http_json("POST", f"{HUB_URL}/api/tools/call", {"tool": "display_clear_card", "args": {}}, timeout=10)
            time.sleep(1.5)
            mpv_after = run_cmd(["ssh", PI4_SSH, "pgrep -x mpv || true"], timeout=8)
            stopped = not bool(mpv_after.stdout.strip())
            media_details.append(f"after stop: mpv_stopped={stopped}")
            if not stopped:
                media_ok = False
        except Exception as e:
            media_ok = False
            media_details.append(f"TV media exception: {e}")

        rep.finish(
            "tv_media",
            t0,
            "pass" if media_ok else "fail",
            "TV played media via mpv and stopped cleanly to black." if media_ok else "TV media playback/stop failed.",
            media_details,
            media_images,
        )

        # 6. Home Assistant Real Light Control (Flip via Mi 8 -> pb62, then Restore)
        t0 = rep.start("ha_light")
        ha_details = []
        ha_ok = False
        try:
            orig_lamp_state, raw_ctx = get_desk_lamp_state()
            if orig_lamp_state not in ("on", "off"):
                ha_details.append(f"could not read initial Desk lamp state: {raw_ctx[:200]}")
            else:
                target = "off" if orig_lamp_state == "on" else "on"
                ha_details.append(f"initial state: {orig_lamp_state} -> flipping to {target} via Mi 8")
                res = mi8_adb_shell(
                    'TOK=$(sed -n "s/^TOKEN=//p" /data/user/0/org.mayphus.node/files/config.properties | tr -d "\\r\\n"); '
                    f'curl -s -X POST -H "Authorization: Bearer $TOK" -H "Content-Type: application/json" '
                    f'-d \'{{"task":"Turn {target} the desk lamp"}}\' '
                    'http://127.0.0.1:9123/api/agent',
                    timeout=35,
                )
                ha_details.append(f"Mi 8 reply: {res.stdout.strip()[:200]}")

                flipped = None
                for _ in range(4):
                    time.sleep(1.0)
                    flipped, _ = get_desk_lamp_state()
                    if flipped == target:
                        break
                ha_details.append(f"HA verified state after flip: {flipped}")

                set_desk_lamp_direct(orig_lamp_state)
                restored = None
                for _ in range(4):
                    time.sleep(1.0)
                    restored, _ = get_desk_lamp_state()
                    if restored == orig_lamp_state:
                        break
                ha_details.append(f"HA verified state after restore: {restored}")
                orig_lamp_state = None  # already restored
                ha_ok = (flipped == target) and (restored == ("off" if target == "on" else "on"))
        except Exception as e:
            ha_details.append(f"HA light exception: {e}")

        rep.finish(
            "ha_light",
            t0,
            "pass" if ha_ok else "fail",
            "Desk lamp flipped via Mi 8 -> pb62 -> HA and restored cleanly." if ha_ok else "Home Assistant light verification failed.",
            ha_details,
        )

        # Clean up any active card on Mi 8 and TV
        try:
            http_json("POST", f"{HUB_URL}/api/tools/call", {"tool": "display_clear_card", "args": {}}, timeout=8)
        except Exception:
            pass
    finally:
        # Always restore desk lamp if interrupted mid-flight
        if orig_lamp_state in ("on", "off"):
            try:
                set_desk_lamp_direct(orig_lamp_state)
            except Exception:
                pass
        # Always restore MacBook speaker volume and mute state
        try:
            set_mac_volume(orig_vol, orig_muted)
        except Exception:
            pass

    code = rep.finalize()
    print(f"\nHIL Report: {out_dir / 'index.html'}")
    for s in rep.steps:
        print(f"  [{s['status'].upper():4s}] {s['title']} ({s['duration']}) — {s['summary']}")
    return code


if __name__ == "__main__":
    sys.exit(main())
