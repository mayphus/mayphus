#!/usr/bin/env python3
"""Real-time 9-ch Echo Dot 2 DSP server on pb62.

Dual-mode adaptive pipeline per 16 ms hop (256 frames @ 16 kHz, 9ch S24_3LE):
  * Silent listening (WAIT_WAKE or ACTIVE with speaker silent):
      HPF 80 Hz -> 7-mic 6-beam Delay-and-Sum -> Speech-Only AGC (+18..+36 dB -> -22 dBFS)
      (Zero DTLN-aec suppression on soft speech! WAIT_WAKE runs 3-beam 360 deg parallel KWS.)
  * Speaker playing (ref active + 160 ms reverb tail):
      HPF 80 Hz -> 7 independent PBFDAF AECs (128 ms tail, pre-warmed W) -> 7-mic BF
      -> DTLN-aec-512 neural residual echo suppressor -> fixed +24 dB soft limiter
      -> real-time free-speech + keyword double-talk barge-in detector.

Wire protocol:
  Client -> Server: "MPH9" + mode(u8: 1=wake-capture, 0=capture), then raw 6912-byte hops.
  Server -> Client: [u8 type][u16_le len][payload]  (0x01=PCM S16_LE, 0x02=UTF-8 event line)
"""
import argparse
import collections
import math
import os
import socket
import struct
import time
import numpy as np
from scipy.signal import butter, sosfilt
import sherpa_onnx
from ai_edge_litert.interpreter import Interpreter

FS = 16000
NUM_CH = 9
HOP = 256
HOP_BYTES = HOP * NUM_CH * 3  # 6912 bytes per 16 ms
MIC_RADIUS = 0.034
C_SOUND = 343.0
ANGLES_DEG = [330, 30, 90, 150, 210, 270]
NUM_BEAMS = 6
WAKE_BEAMS = (0, 2, 4)  # 330, 90, 210 deg -> full 360 deg coverage without DOA lag
PLAYBACK_GAIN = 16.0  # +24 dB fixed gain after DTLN-aec


def log(msg: str):
    ts = time.strftime("%Y-%m-%dT%H:%M:%S")
    print(f"[{ts}] {msg}", flush=True)


def unpack_s24_3le_9ch(buf: bytes) -> np.ndarray:
    raw = np.frombuffer(buf, dtype=np.uint8).reshape(HOP, NUM_CH, 3)
    s32 = (
        (raw[:, :, 2].astype(np.int32) << 24)
        | (raw[:, :, 1].astype(np.int32) << 16)
        | (raw[:, :, 0].astype(np.int32) << 8)
    ) >> 8
    return s32.astype(np.float32) / 8388608.0


def soft_limit_i16(x: np.ndarray, gain: float) -> np.ndarray:
    y = np.tanh(x * gain * 0.85) / 0.85
    return np.clip(y * 32767.0, -32768.0, 32767.0).astype(np.int16)


class SpeechAgc:
    """Smooth speech-only digital AGC targeting -22 dBFS (range +18..+36 dB)."""

    def __init__(self, target_rms: float = 0.08, min_gain: float = 8.0, max_gain: float = 64.0):
        self.target_rms = target_rms
        self.min_gain = min_gain
        self.max_gain = max_gain
        self.gain = 24.0
        self.noise_rms = 2e-4

    def reset(self):
        self.gain = 24.0
        self.noise_rms = 2e-4

    def process_i16(self, x: np.ndarray) -> np.ndarray:
        hop_rms = float(np.sqrt(np.mean(x.astype(np.float32) ** 2)))
        if hop_rms < self.noise_rms * 1.8:
            self.noise_rms = min(5e-3, max(1e-5, 0.96 * self.noise_rms + 0.04 * hop_rms))
        elif hop_rms > self.noise_rms * 2.2:
            desired = min(self.max_gain, max(self.min_gain, self.target_rms / max(hop_rms, 1e-6)))
            alpha = 0.25 if desired < self.gain else 0.06
            self.gain = (1.0 - alpha) * self.gain + alpha * desired
        return soft_limit_i16(x, gain=self.gain)


class PBFDAF:
    """Partitioned-Block Frequency-Domain NLMS AEC (128 ms tail = 8 x 256)."""

    def __init__(self, hop: int = 256, n_parts: int = 8, mu: float = 0.25, reg: float = 1e-3):
        self.hop = hop
        self.nfft = hop * 2
        self.nbins = hop + 1
        self.n_parts = n_parts
        self.mu = mu
        self.reg = reg
        self.X = np.zeros((n_parts, self.nbins), dtype=np.complex64)
        self.W = np.zeros((n_parts, self.nbins), dtype=np.complex64)
        self.ref_buf = np.zeros(self.nfft, dtype=np.float32)
        self.psd = np.full(self.nbins, 1e-3, dtype=np.float32)

    def reset_buffers(self):
        self.X.fill(0)
        self.ref_buf.fill(0)
        self.psd.fill(1e-3)

    def reset(self):
        self.W.fill(0)
        self.reset_buffers()

    def process(self, mic: np.ndarray, ref: np.ndarray) -> np.ndarray:
        hop = self.hop
        self.ref_buf[:hop] = self.ref_buf[hop:]
        self.ref_buf[hop:] = ref
        X_new = np.fft.rfft(self.ref_buf).astype(np.complex64)
        self.X[1:] = self.X[:-1]
        self.X[0] = X_new

        y = np.fft.irfft(np.sum(self.W * self.X, axis=0), self.nfft)[hop:].astype(np.float32)
        e = mic - y

        inst_power = np.sum(np.abs(self.X) ** 2, axis=0).astype(np.float32)
        self.psd = 0.85 * self.psd + 0.15 * (inst_power / self.n_parts)
        if float(np.mean(ref ** 2)) > 1e-7:
            e_pad = np.zeros(self.nfft, dtype=np.float32)
            e_pad[hop:] = e
            E = np.fft.rfft(e_pad).astype(np.complex64)
            mic_e = float(np.mean(mic ** 2)) + 1e-12
            err_e = float(np.mean(e ** 2)) + 1e-12
            mu_eff = self.mu if err_e <= 2.5 * mic_e else self.mu * 0.15
            denom = np.maximum(self.psd * self.n_parts, inst_power) + self.reg
            self.W += (mu_eff * E[None, :] / denom[None, :]) * np.conj(self.X)
            w_t = np.fft.irfft(self.W, self.nfft, axis=1)
            w_t[:, hop:] = 0.0
            self.W = np.fft.rfft(w_t, axis=1).astype(np.complex64)
        return e


class StreamingBeamformer:
    """Streaming 7-mic 6-beam frequency-domain delay-and-sum with sqrt-Hann COLA window."""

    def __init__(self):
        self.nfft = 512
        self.hop = 256
        self.win = np.sqrt(np.hanning(self.nfft)).astype(np.float32)
        freqs = np.fft.rfftfreq(self.nfft, d=1.0 / FS).astype(np.float32)
        delays = np.zeros((NUM_BEAMS, 7), dtype=np.float32)
        for b, b_deg in enumerate(ANGLES_DEG):
            br = math.radians(b_deg)
            for m, m_deg in enumerate(ANGLES_DEG):
                mr = math.radians(m_deg)
                delays[b, m] = (MIC_RADIUS * math.cos(br - mr)) / C_SOUND
        self.steer = np.exp(1j * 2.0 * math.pi * delays[:, :, None] * freqs[None, None, :]).astype(np.complex64)
        self.in_buf = np.zeros((self.nfft, 7), dtype=np.float32)
        self.ola_buf = np.zeros((NUM_BEAMS, self.hop), dtype=np.float32)
        self.beam_energy = np.full(NUM_BEAMS, 1e-8, dtype=np.float32)
        self.best_beam = 0

    def reset(self):
        self.in_buf.fill(0)
        self.ola_buf.fill(0)
        self.beam_energy.fill(1e-8)
        self.best_beam = 0

    def process_all(self, mics_hop: np.ndarray) -> tuple[np.ndarray, int, int]:
        self.in_buf[: self.hop, :] = self.in_buf[self.hop :, :]
        self.in_buf[self.hop :, :] = mics_hop
        F = np.fft.rfft(self.in_buf * self.win[:, None], axis=0)
        B = np.einsum("bmf,fm->bf", self.steer, F) / 7.0
        bt = np.fft.irfft(B, self.nfft, axis=1).astype(np.float32) * self.win[None, :]
        out_beams = self.ola_buf + bt[:, : self.hop]
        self.ola_buf = bt[:, self.hop :]
        e_now = np.mean(out_beams ** 2, axis=1)
        self.beam_energy = 0.85 * self.beam_energy + 0.15 * e_now
        cand = int(np.argmax(self.beam_energy))
        if self.beam_energy[cand] > self.beam_energy[self.best_beam] * 1.25:
            self.best_beam = cand
        return out_beams, self.best_beam, ANGLES_DEG[self.best_beam]


class DtlnAecEngine:
    """Streaming DTLN-aec (256 or 512) TFLite wrapper."""

    def __init__(self, model_dir: str, variant: int = 512, num_threads: int = 2):
        m1 = os.path.join(model_dir, f"dtln_aec_{variant}_1.tflite")
        m2 = os.path.join(model_dir, f"dtln_aec_{variant}_2.tflite")
        self.it1 = Interpreter(model_path=m1, num_threads=num_threads)
        self.it2 = Interpreter(model_path=m2, num_threads=num_threads)
        self.it1.allocate_tensors()
        self.it2.allocate_tensors()
        i1, o1 = self.it1.get_input_details(), self.it1.get_output_details()
        i2, o2 = self.it2.get_input_details(), self.it2.get_output_details()

        i1_mag = sorted([(d["name"], d["index"]) for d in i1 if d["shape"].tolist() == [1, 1, 257]])
        self.i1_mic, self.i1_lpb = i1_mag[0][1], i1_mag[1][1]
        self.i1_st = [d["index"] for d in i1 if len(d["shape"]) == 4][0]
        self.st_shape = [d["shape"].tolist() for d in i1 if len(d["shape"]) == 4][0]
        self.o1_msk = [d["index"] for d in o1 if d["shape"].tolist() == [1, 1, 257]][0]
        self.o1_st = [d["index"] for d in o1 if len(d["shape"]) == 4][0]

        i2_blk = sorted([(d["name"], d["index"]) for d in i2 if d["shape"].tolist() == [1, 1, 512]])
        self.i2_mic, self.i2_lpb = i2_blk[0][1], i2_blk[1][1]
        self.i2_st = [d["index"] for d in i2 if len(d["shape"]) == 4][0]
        self.o2_out = [d["index"] for d in o2 if d["shape"].tolist() == [1, 1, 512]][0]
        self.o2_st = [d["index"] for d in o2 if len(d["shape"]) == 4][0]

        self.block_len = 512
        self.block_shift = 128
        self.states_1 = np.zeros(self.st_shape, dtype=np.float32)
        self.states_2 = np.zeros(self.st_shape, dtype=np.float32)
        self.in_buf = np.zeros(self.block_len, dtype=np.float32)
        self.lpb_buf = np.zeros(self.block_len, dtype=np.float32)
        self.out_buf = np.zeros(self.block_len, dtype=np.float32)
        self.variant = variant

    def reset(self):
        self.states_1.fill(0)
        self.states_2.fill(0)
        self.in_buf.fill(0)
        self.lpb_buf.fill(0)
        self.out_buf.fill(0)

    def process_256(self, mic_256: np.ndarray, ref_256: np.ndarray) -> np.ndarray:
        out = np.empty(256, dtype=np.float32)
        bs = self.block_shift
        for k in (0, bs):
            self.in_buf[:-bs] = self.in_buf[bs:]
            self.in_buf[-bs:] = mic_256[k : k + bs]
            self.lpb_buf[:-bs] = self.lpb_buf[bs:]
            self.lpb_buf[-bs:] = ref_256[k : k + bs]

            in_fft = np.fft.rfft(self.in_buf).astype(np.complex64)
            self.it1.set_tensor(self.i1_mic, np.abs(in_fft).reshape(1, 1, -1).astype(np.float32))
            self.it1.set_tensor(self.i1_lpb, np.abs(np.fft.rfft(self.lpb_buf)).reshape(1, 1, -1).astype(np.float32))
            self.it1.set_tensor(self.i1_st, self.states_1)
            self.it1.invoke()
            mask = self.it1.get_tensor(self.o1_msk)
            self.states_1 = self.it1.get_tensor(self.o1_st)

            est_blk = np.fft.irfft(in_fft * mask.reshape(-1)).reshape(1, 1, self.block_len).astype(np.float32)
            self.it2.set_tensor(self.i2_mic, est_blk)
            self.it2.set_tensor(self.i2_lpb, self.lpb_buf.reshape(1, 1, self.block_len).astype(np.float32))
            self.it2.set_tensor(self.i2_st, self.states_2)
            self.it2.invoke()
            out_blk = self.it2.get_tensor(self.o2_out).reshape(-1)
            self.states_2 = self.it2.get_tensor(self.o2_st)

            self.out_buf[:-bs] = self.out_buf[bs:]
            self.out_buf[-bs:] = 0.0
            self.out_buf += out_blk
            out[k : k + bs] = self.out_buf[:bs]
        return out


class DspResources:
    """Pre-loaded models reused across Echo Dot connections."""

    def __init__(self, model_dir: str, dtln_variant: int = 512, dtln_threads: int = 2, kws_thr: float = 0.14):
        self.dtln = DtlnAecEngine(model_dir, variant=dtln_variant, num_threads=dtln_threads)
        self.sos = butter(2, 80.0, btype="highpass", fs=FS, output="sos")
        self.aecs = [PBFDAF(hop=HOP, n_parts=8, mu=0.25, reg=1e-3) for _ in range(7)]
        self.bf = StreamingBeamformer()

        calib_path = os.path.expanduser("~/mayphus-audio-lab/captures/doubletalk.raw")
        if os.path.exists(calib_path):
            raw_cal = open(calib_path, "rb").read()
            zi_cal = np.zeros((self.sos.shape[0], 2, 8), dtype=np.float32)
            n_avail = len(raw_cal) // HOP_BYTES
            for i in range(min(n_avail, 11 * 62)):
                arr = unpack_s24_3le_9ch(raw_cal[i * HOP_BYTES : (i + 1) * HOP_BYTES])[:, :8]
                f, zi_cal = sosfilt(self.sos, arr, axis=0, zi=zi_cal)
                f = f.astype(np.float32)
                if i >= 6 * 62:
                    for c in range(7):
                        self.aecs[c].process(f[:, c], f[:, 7])
            for a in self.aecs:
                a.reset_buffers()
            log("pre-warmed PBFDAF weights from doubletalk.raw (6-11s pure echo)")
        self.w_init = [a.W.copy() for a in self.aecs]

        en_dir = os.path.join(model_dir, "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01")
        zh_dir = os.path.join(model_dir, "sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01")
        en_kw = os.path.join(model_dir, "live_kw_en.txt")
        zh_kw = os.path.join(model_dir, "live_kw_zh.txt")
        with open(en_kw, "w") as f:
            f.write("▁A LE X A @ALEXA\n")
        with open(zh_kw, "w") as f:
            f.write("n ǐ h ǎo x iǎo m ài @你好小迈\n")

        self.kws_en = sherpa_onnx.KeywordSpotter(
            tokens=os.path.join(en_dir, "tokens.txt"),
            encoder=os.path.join(en_dir, "encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx"),
            decoder=os.path.join(en_dir, "decoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx"),
            joiner=os.path.join(en_dir, "joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx"),
            num_threads=1,
            keywords_file=en_kw,
            keywords_score=2.2,
            keywords_threshold=kws_thr,
        )
        self.kws_zh = sherpa_onnx.KeywordSpotter(
            tokens=os.path.join(zh_dir, "tokens.txt"),
            encoder=os.path.join(zh_dir, "encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx"),
            decoder=os.path.join(zh_dir, "decoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx"),
            joiner=os.path.join(zh_dir, "joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx"),
            num_threads=1,
            keywords_file=zh_kw,
            keywords_score=2.2,
            keywords_threshold=kws_thr,
        )
        self.kws_thr = kws_thr
        log(f"models loaded: DTLN-aec-{dtln_variant} (threads={dtln_threads}) + 3-beam KWS(ALEXA, 你好小迈, score=2.2, thr={kws_thr})")


def send_frame(sock: socket.socket, ftype: int, payload: bytes):
    sock.sendall(struct.pack("<BH", ftype, len(payload)) + payload)


def recv_exact(sock: socket.socket, n: int) -> bytes | None:
    chunks = []
    got = 0
    while got < n:
        part = sock.recv(n - got)
        if not part:
            return None
        chunks.append(part)
        got += len(part)
    return b"".join(chunks)


def feed_kws_pair(kws_en, st_en, kws_zh, st_zh, chunk_f32: np.ndarray) -> str | None:
    hit = None
    st_en.accept_waveform(FS, chunk_f32)
    while kws_en.is_ready(st_en):
        kws_en.decode_stream(st_en)
    r_en = kws_en.get_result(st_en)
    if r_en:
        hit = r_en
        kws_en.reset_stream(st_en)
    st_zh.accept_waveform(FS, chunk_f32)
    while kws_zh.is_ready(st_zh):
        kws_zh.decode_stream(st_zh)
    r_zh = kws_zh.get_result(st_zh)
    if r_zh and not hit:
        hit = r_zh
        kws_zh.reset_stream(st_zh)
    elif r_zh:
        kws_zh.reset_stream(st_zh)
    return hit


def handle_client(conn: socket.socket, addr, res: DspResources, dump_barge: bool = False):
    conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    hello = recv_exact(conn, 5)
    if not hello or hello[:4] != b"MPH9":
        log(f"bad handshake from {addr}: {hello!r}")
        conn.close()
        return
    wake_mode = hello[4] == 1
    state = "WAIT_WAKE" if wake_mode else "ACTIVE"
    log(f"client connected {addr} mode={'wake-capture' if wake_mode else 'capture'}")

    zi = np.zeros((res.sos.shape[0], 2, 8), dtype=np.float32)
    for idx, aec in enumerate(res.aecs):
        if not np.all(np.isfinite(aec.W)):
            aec.W = res.w_init[idx].copy()
        aec.reset_buffers()
    res.bf.reset()
    res.dtln.reset()

    # 3 fixed 120-deg beams for 360-deg zero-lag WAIT_WAKE KWS
    wake_agcs = {b: SpeechAgc() for b in WAKE_BEAMS}
    wake_st_en = {b: res.kws_en.create_stream() for b in WAKE_BEAMS}
    wake_st_zh = {b: res.kws_zh.create_stream() for b in WAKE_BEAMS}
    wake_acc = {b: [] for b in WAKE_BEAMS}
    wake_preroll = {b: collections.deque(maxlen=20) for b in WAKE_BEAMS}

    # Single active AGC + KWS stream for ACTIVE state
    active_agc = SpeechAgc()
    st_en = res.kws_en.create_stream()
    st_zh = res.kws_zh.create_stream()
    kws_acc = []
    kws_acc_len = 0
    wake_acc_len = 0

    clean_7 = np.empty((HOP, 7), dtype=np.float32)
    hops = 0
    total_ms = 0.0
    max_ms = 0.0
    last_beam = -1
    ref_hold_hops = 0
    ref_active_hops = 0
    echo_floor = 80.0
    barge_streak = 0
    last_barge_hop = -1000
    last_log_hop = 0
    last_pb_log_hop = -100
    aec_bypassed = True
    xray_buf: collections.deque = collections.deque(maxlen=312)
    is_live_client = dump_barge and addr[0] != "127.0.0.1"

    def dump_xray(tag: str):
        if not is_live_client or not xray_buf:
            return
        try:
            items = list(xray_buf)
            filt_arr = np.concatenate([x[0] for x in items], axis=0)
            bf_arr = np.concatenate([x[1] for x in items], axis=0)
            dtln_arr = np.concatenate([x[2] for x in items], axis=0)
            out_path = os.path.expanduser("~/mayphus-audio-lab/captures/last_barge.npz")
            np.savez(out_path, filt=filt_arr, bf=bf_arr, dtln=dtln_arr, tag=tag)
            log(f"saved xray dump ({len(items)} hops) -> {out_path}")
        except Exception as exc:
            log(f"xray dump failed: {exc}")

    try:
        while True:
            raw = recv_exact(conn, HOP_BYTES)
            if raw is None:
                break
            t0 = time.perf_counter()

            data = unpack_s24_3le_9ch(raw)[:, :8]
            filt, zi = sosfilt(res.sos, data, axis=0, zi=zi)
            filt = filt.astype(np.float32)
            ref = filt[:, 7]
            ref_rms = float(np.sqrt(np.mean(ref ** 2)))
            ref_dbfs = 20.0 * math.log10(max(ref_rms, 1e-9))

            if ref_dbfs > -48.0:
                ref_hold_hops = 10  # 160 ms reverb tail
            elif ref_hold_hops > 0:
                ref_hold_hops -= 1
            ref_playing = ref_hold_hops > 0

            if state == "WAIT_WAKE" and not ref_playing:
                aec_bypassed = True
                beams, best_beam, best_deg = res.bf.process_all(filt[:, :7])
                wake_acc_len += HOP
                hit_beam = None
                hit_word = None
                out_rms = 0.0
                for b in WAKE_BEAMS:
                    pi16 = wake_agcs[b].process_i16(beams[b])
                    wake_preroll[b].append(pi16.tobytes())
                    wake_acc[b].append(pi16.astype(np.float32) * (1.0 / 32768.0))
                    if b == best_beam or (best_beam not in WAKE_BEAMS and b == 0):
                        out_rms = float(np.sqrt(np.mean(pi16.astype(np.float32) ** 2)))
                if wake_acc_len >= 1024:
                    wake_acc_len = 0
                    for b in WAKE_BEAMS:
                        chunk = np.concatenate(wake_acc[b])
                        wake_acc[b].clear()
                        h = feed_kws_pair(res.kws_en, wake_st_en[b], res.kws_zh, wake_st_zh[b], chunk)
                        if h and hit_word is None:
                            hit_word = h
                            hit_beam = b
                if hit_word is not None and hit_beam is not None:
                    active_agc.gain = wake_agcs[hit_beam].gain
                    active_agc.noise_rms = wake_agcs[hit_beam].noise_rms
                    log(f"WAKE '{hit_word}' beam={hit_beam} deg={ANGLES_DEG[hit_beam]} gain={active_agc.gain:.1f}x out_rms={out_rms:.0f}")
                    send_frame(conn, 0x02, f"WAKE 250 beam={hit_beam} deg={ANGLES_DEG[hit_beam]}".encode())
                    for p in wake_preroll[hit_beam]:
                        send_frame(conn, 0x01, p)
                    for b in WAKE_BEAMS:
                        wake_preroll[b].clear()
                    state = "ACTIVE"
                    last_beam = hit_beam
            else:
                if not ref_playing:
                    # Silent ACTIVE listening: bypass DTLN-aec so soft/far-field voices come through cleanly!
                    aec_bypassed = True
                    beams, best_beam, best_deg = res.bf.process_all(filt[:, :7])
                    pcm_i16 = active_agc.process_i16(beams[best_beam])
                    pcm_bytes = pcm_i16.tobytes()
                else:
                    if aec_bypassed:
                        aec_bypassed = False
                        for idx, aec in enumerate(res.aecs):
                            if not np.all(np.isfinite(aec.W)):
                                aec.W = res.w_init[idx].copy()
                            aec.reset_buffers()
                        res.dtln.reset()
                    for c in range(7):
                        clean_7[:, c] = res.aecs[c].process(filt[:, c], ref)
                    beams, best_beam, best_deg = res.bf.process_all(clean_7)
                    dtln_hop = res.dtln.process_256(beams[best_beam], ref)
                    pcm_i16 = soft_limit_i16(dtln_hop, gain=PLAYBACK_GAIN)
                    pcm_bytes = pcm_i16.tobytes()
                    if is_live_client and state == "ACTIVE":
                        xray_buf.append((filt.copy(), beams[best_beam].copy(), dtln_hop.copy()))

                out_rms = float(np.sqrt(np.mean(pcm_i16.astype(np.float32) ** 2)))

                kws_hit = None
                if ref_playing or state == "WAIT_WAKE":
                    kws_acc.append(pcm_i16.astype(np.float32) * (1.0 / 32768.0))
                    kws_acc_len += HOP
                    if kws_acc_len >= 1024:
                        chunk = np.concatenate(kws_acc)
                        kws_acc.clear()
                        kws_acc_len = 0
                        kws_hit = feed_kws_pair(res.kws_en, st_en, res.kws_zh, st_zh, chunk)

                if state == "WAIT_WAKE":
                    if kws_hit:
                        log(f"WAKE '{kws_hit}' beam={best_beam} deg={best_deg} out_rms={out_rms:.0f} ref={ref_dbfs:.1f}dBFS")
                        send_frame(conn, 0x02, f"WAKE 250 beam={best_beam} deg={best_deg}".encode())
                        send_frame(conn, 0x01, pcm_bytes)
                        state = "ACTIVE"
                        last_beam = best_beam
                else:
                    send_frame(conn, 0x01, pcm_bytes)
                    if best_beam != last_beam and out_rms > 250.0:
                        last_beam = best_beam
                        send_frame(conn, 0x02, f"DOA beam={best_beam} deg={best_deg}".encode())

                    if ref_playing:
                        ref_active_hops += 1
                        if hops - last_pb_log_hop >= 125:
                            last_pb_log_hop = hops
                            log(f"pb_telem t={hops*0.016:.2f}s out_rms={out_rms:.0f} floor={echo_floor:.0f} ref={ref_dbfs:.1f}dBFS streak={barge_streak}")
                        if kws_hit and (hops - last_barge_hop) >= 94:
                            log(f"BARGE_IN wake='{kws_hit}' out_rms={out_rms:.0f} ref={ref_dbfs:.1f}dBFS hop={hops}")
                            dump_xray(f"wake:{kws_hit}")
                            send_frame(conn, 0x02, b"BARGE_IN voice")
                            last_barge_hop = hops
                            barge_streak = 0
                        elif ref_active_hops > 22:
                            thr = max(550.0, echo_floor * 4.0)
                            if out_rms > thr:
                                barge_streak += 1
                                if barge_streak >= 8 and (hops - last_barge_hop) >= 94:
                                    log(f"BARGE_IN voice out_rms={out_rms:.0f} floor={echo_floor:.0f} thr={thr:.0f} ref={ref_dbfs:.1f}dBFS t={hops*0.016:.2f}s")
                                    dump_xray("voice")
                                    send_frame(conn, 0x02, b"BARGE_IN voice")
                                    last_barge_hop = hops
                                    barge_streak = 0
                            else:
                                barge_streak = 0
                                echo_floor = min(250.0, max(40.0, 0.97 * echo_floor + 0.03 * out_rms))
                    else:
                        ref_active_hops = 0
                        barge_streak = 0

            dt_ms = (time.perf_counter() - t0) * 1000.0
            hops += 1
            total_ms += dt_ms
            if dt_ms > max_ms:
                max_ms = dt_ms
            if hops - last_log_hop >= 1875:
                last_log_hop = hops
                log(f"stats state={state} hops={hops} avg_ms={total_ms/hops:.2f} max_ms={max_ms:.2f} gain={active_agc.gain:.1f}x out_rms={out_rms:.0f} ref={ref_dbfs:.1f}dBFS")
    except (BrokenPipeError, ConnectionResetError, OSError) as exc:
        log(f"client {addr} disconnected: {exc}")
    finally:
        avg = (total_ms / hops) if hops else 0.0
        log(f"session closed {addr} state={state} hops={hops} ({hops*0.016:.2f}s) avg_ms={avg:.2f} max_ms={max_ms:.2f}")
        conn.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="0.0.0.0")
    ap.add_argument("--port", type=int, default=9125)
    ap.add_argument("--dtln", type=int, choices=[256, 512], default=512)
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--kws-thr", type=float, default=0.14)
    ap.add_argument("--models", default=os.path.expanduser("~/mayphus-audio-lab/models"))
    ap.add_argument("--dump-barge", action="store_true")
    args = ap.parse_args()

    res = DspResources(args.models, dtln_variant=args.dtln, dtln_threads=args.threads, kws_thr=args.kws_thr)
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind((args.host, args.port))
    srv.listen(2)
    log(f"pb62 DSP server listening on {args.host}:{args.port} (dtln={args.dtln})")
    while True:
        conn, addr = srv.accept()
        handle_client(conn, addr, res, dump_barge=args.dump_barge)


if __name__ == "__main__":
    main()
