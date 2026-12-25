# `pb62-dsp` — Remote 9-ch DSP + Neural AEC + KWS Server for Echo Dot 2

Offloads Echo Dot 2's 7-mic beamforming, linear + neural AEC (`DTLN-aec-512`), speech-only AGC, and 3-beam `"ALEXA"` wake-word spotting (`Sherpa-ONNX Zipformer`) to a LAN host such as `pb62`.

## Echo Dot Audio Backends (`MAYPHUS_AUDIO_BACKEND`)

Switch in `/data/local/mayphus/node.env` and restart `/data/local/mayphus/start-mayphus.sh`:

- `mixer` — Local Amazon `libmixerAPI.so` + `libasp.so` + `libpryon.so` (`"Alexa"` only)
- `pb62` — Streams raw 9-ch 16 kHz `S24_3LE` (`7 mics + 2 loopback ref`) to `MAYPHUS_DSP_ADDR` (default `192.168.66.170:9125`) running Python + `DTLN-aec-512` + 3-beam Zipformer KWS (experiment/validation tier)
- `alsa` — Standalone pure-C + ARMv7 NEON port of the 9-ch dual-mode pipeline (`7-ch PBFDAF` + `6-beam BF` + `SpeechAgc` + silent bypass + INT8 `DTLN-aec` + 3-beam `microWakeWord`). Export assets with `export_local_assets.py`.

## Wire Protocol (`MPH9`)

- **Echo Dot -> DSP host (TCP, `TCP_NODELAY`)**: 5-byte header `"MPH9"` + `mode` (`u8`: `1=wake-capture`, `0=capture`), followed by continuous 6,912-byte hops (`256 frames × 9 ch × 3 bytes`, 16 ms).
- **DSP host -> Echo Dot (TCP)**: `[u8 type][u16_le len][payload]`
  - `0x01`: Clean 16 kHz mono `S16_LE` PCM (`stdout` → `mayphus-node`)
  - `0x02`: UTF-8 event line (`stderr` → `WAKE 250 beam=<b> deg=<d>`, `DOA beam=<b> deg=<d>`, `BARGE_IN voice`)

## Install / Update on `pb62`

```bash
cd devices/echo-dot/pb62-dsp
bash install.sh
```

Large model weights, virtual environment, captures (optional `doubletalk.raw` for PBFDAF pre-warming), and logs live under `~/mayphus-audio-lab/` (not committed to git).

## Custom Wake Word

The keyword file is written at startup in `dsp_server.py` (`live_kw_en.txt`, currently `"ALEXA"`). Edit `en_kw` in `DspResources.__init__` and tune `--kws-thr` (default `0.14`).
