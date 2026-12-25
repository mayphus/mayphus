#!/usr/bin/env python3
"""Continuously emit paced 24 kHz mono s16le PCM to stdout for ffmpeg.

Plays queued WAV files from --queue-dir in FIFO order (deleting each after
playback) and outputs pure silence when idle so the YouTube RTMP audio track
never stalls and the room microphone stays completely muted.
"""

from __future__ import annotations

import argparse
from array import array
import os
import signal
import sys
import time
import wave


def _resample_linear(samples: array, src_rate: int, dst_rate: int) -> array:
    if src_rate == dst_rate or not samples:
        return samples
    n_src = len(samples)
    n_dst = max(1, int(round(n_src * (dst_rate / float(src_rate)))))
    out = array("h", [0] * n_dst)
    ratio = src_rate / float(dst_rate)
    for i in range(n_dst):
        pos = i * ratio
        idx = int(pos)
        if idx >= n_src - 1:
            out[i] = samples[-1]
        else:
            frac = pos - idx
            val = samples[idx] * (1.0 - frac) + samples[idx + 1] * frac
            out[i] = max(-32768, min(32767, int(round(val))))
    return out


def read_wav_pcm_mono(path: str, target_rate: int = 24000) -> bytes:
    """Read a 16-bit PCM WAV file and return mono s16le bytes at target_rate."""
    try:
        with wave.open(path, "rb") as wf:
            channels = wf.getnchannels()
            sampwidth = wf.getsampwidth()
            src_rate = wf.getframerate()
            raw = wf.readframes(wf.getnframes())
    except (OSError, wave.Error, EOFError):
        return b""

    if sampwidth != 2 or channels not in (1, 2) or src_rate <= 0 or not raw:
        return b""

    usable = len(raw) - (len(raw) % (2 * channels))
    if usable <= 0:
        return b""
    samples = array("h")
    samples.frombytes(raw[:usable])
    if sys.byteorder != "little":
        samples.byteswap()

    if channels == 2:
        mono = array("h", ((samples[i] + samples[i + 1]) // 2 for i in range(0, len(samples), 2)))
    else:
        mono = samples

    resampled = _resample_linear(mono, src_rate, target_rate)
    if sys.byteorder != "little":
        resampled.byteswap()
    return resampled.tobytes()


def _pop_oldest_wav(queue_dir: str) -> str | None:
    try:
        entries = [
            name
            for name in os.listdir(queue_dir)
            if name.endswith(".wav") and not name.startswith(".")
        ]
    except OSError:
        return None
    if not entries:
        return None
    entries.sort()
    return os.path.join(queue_dir, entries[0])


def run_feeder(queue_dir: str, rate: int = 24000, chunk_ms: int = 20) -> int:
    os.makedirs(queue_dir, exist_ok=True)
    chunk_samples = max(1, (rate * chunk_ms) // 1000)
    chunk_bytes = chunk_samples * 2
    chunk_secs = chunk_samples / float(rate)
    silence = b"\x00" * chunk_bytes

    stop = {"flag": False}

    def _on_signal(_signum: int, _frame: object) -> None:
        stop["flag"] = True

    signal.signal(signal.SIGINT, _on_signal)
    signal.signal(signal.SIGTERM, _on_signal)

    pending = bytearray()
    out = sys.stdout.buffer
    next_deadline = time.monotonic()

    try:
        while not stop["flag"]:
            if not pending:
                wav_path = _pop_oldest_wav(queue_dir)
                if wav_path is not None:
                    pcm = read_wav_pcm_mono(wav_path, target_rate=rate)
                    try:
                        os.unlink(wav_path)
                    except OSError:
                        pass
                    if pcm:
                        pending.extend(pcm)

            if pending:
                if len(pending) >= chunk_bytes:
                    frame = bytes(pending[:chunk_bytes])
                    del pending[:chunk_bytes]
                else:
                    frame = bytes(pending) + b"\x00" * (chunk_bytes - len(pending))
                    pending.clear()
            else:
                frame = silence

            out.write(frame)
            out.flush()

            next_deadline += chunk_secs
            delay = next_deadline - time.monotonic()
            if delay > 0:
                time.sleep(delay)
            elif delay < -0.5:
                next_deadline = time.monotonic()
    except (BrokenPipeError, OSError):
        return 0
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Emit paced mono s16le PCM from a WAV queue.")
    parser.add_argument("--queue-dir", required=True, help="Directory holding queued .wav files")
    parser.add_argument("--rate", type=int, default=24000, help="Output sample rate in Hz")
    parser.add_argument("--chunk-ms", type=int, default=20, help="Chunk duration in ms")
    args = parser.parse_args()
    return run_feeder(args.queue_dir, rate=args.rate, chunk_ms=args.chunk_ms)


if __name__ == "__main__":
    raise SystemExit(main())
