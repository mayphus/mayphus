#!/usr/bin/env python3
"""Safe USB-Serial/JTAG provisioning & test helper for Mayphus ESP32-S3 thin client.

Keeps DTR=False and RTS=False before opening /dev/ttyACM* so ESP32-S3 does NOT
enter ROM download mode on open.
"""
import argparse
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
    ap.add_argument("--set", nargs=2, metavar=("KEY", "VALUE"), action="append", default=[])
    ap.add_argument("--mic", action="store_true")
    ap.add_argument("--frame", action="store_true")
    ap.add_argument("--voice", action="store_true")
    ap.add_argument("--clear", action="store_true")
    ap.add_argument("--reboot", action="store_true")
    args = ap.parse_args()

    ser = open_port(args.port)
    try:
        wait_for_ready(ser, wait_secs=10.0)
        for k, v in args.set:
            send_and_wait(ser, f"SET {k} {v}", wait_secs=2.0, prefix=(f"OK;set={k}", "ERR;"))
        if args.mic:
            send_and_wait(ser, "MIC", wait_secs=5.0, prefix=("OK;mic_", "ERR;"))
        if args.frame:
            send_and_wait(ser, "FRAME", wait_secs=10.0, prefix=("OK;frame=", "ERR;"))
        if args.voice:
            send_and_wait(ser, "VOICE", wait_secs=30.0, prefix=("EVT;voice=ended", "ERR;"))
        if args.clear:
            send_and_wait(ser, "CLEAR", wait_secs=3.0, prefix=("OK;cleared", "ERR;"))
        if args.status:
            send_and_wait(ser, "STATUS", wait_secs=3.0, prefix=("MAYPHUS_ESP32;",))
        if args.reboot:
            send_and_wait(ser, "REBOOT", wait_secs=4.0, prefix=("OK;rebooting",))
    finally:
        ser.close()


if __name__ == "__main__":
    main()
