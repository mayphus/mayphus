# `pb62-dsp` — Remote 9-ch DSP + Neural AEC + KWS Server for Echo Dot 2

Offloads Echo Dot 2's 7-mic beamforming, linear + neural AEC (`DTLN-aec-512`), speech-only AGC, and bilingual custom wake-word spotting (`Sherpa-ONNX Zipformer`) to a LAN host such as `pb62`.

## Echo Dot Audio Backends (`MAYPHUS_AUDIO_BACKEND`)

Switch in `/data/local/mayphus/node.env` and restart `/data/local/mayphus/start-mayphus.sh`:

- `alsa` — Local open-source WebRTC AEC3 + RNNoise + microWakeWord
- `mixer` — Local Amazon `libmixerAPI.so` + `libasp.so` + `libpryon.so` (`"Alexa"` only)
- `pb62` — Streams raw 9-ch 16 kHz `S24_3LE` (`7 mics + 2 loopback ref`) to `MAYPHUS_DSP_ADDR` (default `192.168.66.170:9125`)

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

## Custom Wake Words

Keywords are written at startup in `dsp_server.py` (currently `"ALEXA"` and `"你好小迈"`). Edit `en_kw` / `zh_kw` in `DspResources.__init__` and tune `--kws-thr` (default `0.14`).
