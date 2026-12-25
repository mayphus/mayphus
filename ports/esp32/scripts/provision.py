#!/usr/bin/env python3
"""Safe USB-Serial/JTAG provisioning & test helper for Mayphus ESP32-S3.

Keeps DTR=False and RTS=False before opening /dev/ttyACM* so ESP32-S3 does NOT
enter ROM download mode on open.
"""
import argparse
import json
import os
import time
import serial


def open_port(port: str, baud: int = 115200) -> serial.Serial:
    ser = serial.Serial()
    ser.port = port
    ser.baudrate = baud
    ser.timeout = 0.2
    ser.dtr = False
    ser.rts = False
    ser.open()
    return ser


def wait_for_ready(ser: serial.Serial, wait_secs: float = 12.0):
    deadline = time.time() + wait_secs
    while time.time() < deadline:
        raw = ser.readline()
        if not raw:
            continue
        line = raw.decode("utf-8", "replace").strip()
        if not line:
            continue
        print(line, flush=True)
        if line.startswith("MAYPHUS_ESP32;"):
            return line
    return ""


def send_and_wait(ser: serial.Serial, cmd: str, wait_secs: float = 2.5, prefix=None):
    ser.write((cmd + "\n").encode("utf-8"))
    ser.flush()
    deadline = time.time() + wait_secs
    lines = []
    while time.time() < deadline:
        raw = ser.readline()
        if not raw:
            continue
        line = raw.decode("utf-8", "replace").strip()
        if not line:
            continue
        print(line, flush=True)
        lines.append(line)
        if prefix and any(line.startswith(p) for p in prefix):
            break
    return lines


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", default="/dev/ttyACM2")
    ap.add_argument("--status", action="store_true")
    ap.add_argument("--from-auth-json", action="store_true", help="Read dashscope.key from ~/.mayphus/auth.json")
    ap.add_argument("--set", nargs=2, metavar=("KEY", "VALUE"), action="append", default=[])
    ap.add_argument("--mic", action="store_true")
    ap.add_argument("--tts", metavar="TEXT")
    ap.add_argument("--say", metavar="TEXT", action="append", default=[])
    ap.add_argument("--card", metavar="TEXT")
    ap.add_argument("--reboot", action="store_true")
    ap.add_argument("--timeout", type=float, default=35.0)
    args = ap.parse_args()

    ser = open_port(args.port)
    try:
        # Wait for boot heartbeat if port open triggered USB-Serial/JTAG reset.
        wait_for_ready(ser, wait_secs=10.0)
        if args.from_auth_json:
            auth_path = os.path.expanduser("~/.mayphus/auth.json")
            with open(auth_path, "r", encoding="utf-8") as f:
                key = json.load(f)["dashscope"]["key"].strip()
            send_and_wait(ser, f"SET api_key {key}", wait_secs=2.0, prefix=("OK;set=api_key", "ERR;"))
        for k, v in args.set:
            send_and_wait(ser, f"SET {k} {v}", wait_secs=2.0, prefix=(f"OK;set={k}", "ERR;"))
        if args.mic:
            send_and_wait(ser, "MIC", wait_secs=5.0, prefix=("OK;mic_", "ERR;"))
        if args.card:
            send_and_wait(ser, f"CARD {args.card}", wait_secs=3.0, prefix=("OK;card=", "ERR;"))
        if args.tts:
            send_and_wait(ser, f"TTS {args.tts}", wait_secs=args.timeout, prefix=("OK;tts=", "ERR;"))
        for say_text in args.say:
            send_and_wait(ser, f"SAY {say_text}", wait_secs=args.timeout, prefix=("OK;say_ms=", "ERR;"))
        if args.status:
            send_and_wait(ser, "STATUS", wait_secs=3.0, prefix=("MAYPHUS_ESP32;",))
        if args.reboot:
            send_and_wait(ser, "REBOOT", wait_secs=4.0, prefix=("OK;rebooting",))
    finally:
        ser.close()


if __name__ == "__main__":
    main()
