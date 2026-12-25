#!/usr/bin/env python3
"""Subset an Apache-2.0 CJK+Latin TrueType font (DroidSansFallbackFull.ttf) for ESP32-S3."""
import argparse
import os
import subprocess
import sys
import tempfile

EXTRA_CHARS = "°·–—…‘’“”，。！？：；、（）【】《》￥℃℉%±×÷→←↑↓✓✕★☆•喵霾嗯哦嘛呗啥咱"


def collect_chars() -> str:
    chars = {chr(c) for c in range(0x20, 0x7F)}
    chars.update(EXTRA_CHARS)
    # GB2312 Level-1 Simplified Chinese (3,755 everyday characters: 0xB0..=0xD7, 0xA1..=0xFE)
    for hi in range(0xB0, 0xD8):
        for lo in range(0xA1, 0xFF):
            try:
                chars.add(bytes([hi, lo]).decode("gb2312"))
            except UnicodeDecodeError:
                pass
    return "".join(sorted(chars))


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument(
        "--src",
        default="/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        help="Path to source DroidSansFallbackFull.ttf",
    )
    ap.add_argument(
        "--out",
        default="ports/esp32/assets/font_cjk.ttf",
        help="Output subset TTF path",
    )
    args = ap.parse_args()

    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    text = collect_chars()
    with tempfile.NamedTemporaryFile("w", encoding="utf-8", suffix=".txt", delete=False) as tf:
        tf.write(text)
        txt_path = tf.name
    try:
        subprocess.check_call(
            [
                sys.executable,
                "-m",
                "fontTools.subset",
                args.src,
                f"--text-file={txt_path}",
                f"--output-file={args.out}",
                "--no-hinting",
                "--desubroutinize",
            ]
        )
    finally:
        os.unlink(txt_path)
    print(f"Wrote {args.out}: {os.path.getsize(args.out)} bytes ({len(text)} chars)")


if __name__ == "__main__":
    main()
