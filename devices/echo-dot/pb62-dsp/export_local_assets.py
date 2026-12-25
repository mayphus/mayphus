#!/usr/bin/env python3
"""Export compact INT8 DTLN-aec weights and pre-warmed PBFDAF weights for Echo Dot 2.

Outputs (in --out-dir, default ~/mayphus-audio-lab/local-assets):
  - dtln_aec_128.bin  (DTLN v1, per-row symmetric INT8 weights, FP32 scales/biases/LayerNorm)
  - dtln_aec_256.bin  (DTLN v1, per-row symmetric INT8 weights, FP32 scales/biases/LayerNorm)
  - pbfdaf_w.bin      (PBFW v1, 7x8x257 complex64 pre-warmed rigid-shell weights)

Also prints exact Butterworth 2nd-order 80 Hz HPF SOS coefficients and runs a numerical
parity check comparing the exported INT8 weights against the TFLite FP32 reference.
"""
import argparse
import os
import struct
import sys
import urllib.request
import numpy as np
from scipy.signal import butter, sosfilt
from ai_edge_litert.interpreter import Interpreter

FS = 16000
NUM_CH = 9
HOP = 256
HOP_BYTES = HOP * NUM_CH * 3
N_PARTS = 8
N_BINS = 257

DTLN_URLS = {
    128: [
        "https://github.com/breizhn/DTLN-aec/raw/main/pretrained_models/dtln_aec_128_1.tflite",
        "https://github.com/breizhn/DTLN-aec/raw/main/pretrained_models/dtln_aec_128_2.tflite",
    ],
    256: [
        "https://github.com/breizhn/DTLN-aec/raw/main/pretrained_models/dtln_aec_256_1.tflite",
        "https://github.com/breizhn/DTLN-aec/raw/main/pretrained_models/dtln_aec_256_2.tflite",
    ],
    512: [
        "https://github.com/breizhn/DTLN-aec/raw/main/pretrained_models/dtln_aec_512_1.tflite",
        "https://github.com/breizhn/DTLN-aec/raw/main/pretrained_models/dtln_aec_512_2.tflite",
    ],
}


def ensure_dtln_models(model_dir: str, variant: int) -> tuple[str, str]:
    paths = []
    for idx, url in enumerate(DTLN_URLS[variant], start=1):
        p = os.path.join(model_dir, f"dtln_aec_{variant}_{idx}.tflite")
        if not os.path.exists(p) or os.path.getsize(p) < 10000:
            print(f"[export] downloading {url} -> {p}", flush=True)
            urllib.request.urlretrieve(url, p)
        paths.append(p)
    return paths[0], paths[1]


def get_const_tensors(it: Interpreter) -> dict[int, np.ndarray]:
    consts: dict[int, np.ndarray] = {}
    for d in it.get_tensor_details():
        try:
            arr = it.get_tensor(d["index"])
        except Exception:
            continue
        if arr is not None:
            consts[int(d["index"])] = arr
    return consts


def find_ops_in_order(it: Interpreter) -> list[dict]:
    return [o for o in it._get_ops_details() if o["op_name"] != "DELEGATE"]


def extract_scalar_or_vec(it: Interpreter, consts: dict[int, np.ndarray], idx: int) -> np.ndarray:
    idx = int(idx)
    if idx in consts:
        return np.array(consts[idx], dtype=np.float32)
    return np.array(it.get_tensor(idx), dtype=np.float32)


def extract_part1_params(path: str) -> dict:
    it = Interpreter(model_path=path)
    it.allocate_tensors()
    td = {int(d["index"]): d for d in it.get_tensor_details()}
    consts = get_const_tensors(it)
    ops = find_ops_in_order(it)

    # Identify eps1_log (first ADD after SQUARE) and eps1_ln (ADD after MEAN_1)
    add_eps_log = None
    add_eps_ln = None
    ln_gamma_beta = []
    fc_weights = []
    lstm_biases = []
    out_bias = None

    for i, o in enumerate(ops):
        op = o["op_name"]
        ins = [int(x) for x in o["inputs"] if int(x) >= 0]
        if op == "ADD":
            # Scalar constant eps?
            for idx in ins:
                arr = consts.get(idx)
                if arr is not None and arr.ndim == 0 and float(arr) > 0.0 and float(arr) < 1e-2:
                    val = float(arr)
                    prev_op = ops[i - 1]["op_name"] if i > 0 else ""
                    if prev_op == "SQUARE" and add_eps_log is None:
                        add_eps_log = val
                    elif prev_op == "MEAN" and add_eps_ln is None:
                        add_eps_ln = val
            # Check for 1D bias vectors of length 4*H
            if i > 0 and ops[i - 1]["op_name"] == "ADD":
                for idx in ins:
                    arr = consts.get(idx)
                    if arr is not None and arr.ndim == 1 and arr.size >= 512:
                        lstm_biases.append(arr.astype(np.float32))
        elif op == "MUL":
            # LayerNorm gamma follows RSQRT->MUL
            if i > 0 and ops[i - 1]["op_name"] == "MUL":
                for idx in ins:
                    arr = consts.get(idx)
                    if arr is not None and arr.ndim == 1 and arr.size == 257:
                        gamma = arr.astype(np.float32)
                        # Next op should be ADD with beta
                        next_ins = [int(x) for x in ops[i + 1]["inputs"] if int(x) >= 0]
                        beta = None
                        for nidx in next_ins:
                            narr = consts.get(nidx)
                            if narr is not None and narr.ndim == 1 and narr.size == 257:
                                beta = narr.astype(np.float32)
                                break
                        assert beta is not None, "Missing LayerNorm beta in part 1"
                        ln_gamma_beta.append((gamma, beta))
        elif op == "FULLY_CONNECTED":
            w = consts[ins[1]].astype(np.float32)
            fc_weights.append(w)
            if len(ins) >= 3:
                out_bias = consts[ins[2]].astype(np.float32)

    assert len(ln_gamma_beta) == 2, f"Expected 2 LN blocks in part 1, got {len(ln_gamma_beta)}"
    assert len(fc_weights) == 5, f"Expected 5 FC weights in part 1, got {len(fc_weights)}"
    assert len(lstm_biases) == 2, f"Expected 2 LSTM biases in part 1, got {len(lstm_biases)}"
    assert out_bias is not None, "Missing part 1 output bias"

    # Determine which input is mic vs lpb based on sorted tensor names (same as dsp_server.py)
    i1_mag = sorted([(d["name"], int(d["index"])) for d in it.get_input_details() if d["shape"].tolist() == [1, 1, 257]])
    mic_idx, lpb_idx = i1_mag[0][1], i1_mag[1][1]
    # Check order in CONCATENATION op
    concat_op = [o for o in ops if o["op_name"] == "CONCATENATION"][0]
    first_square_in = int(ops[0]["inputs"][0])
    # In dsp_server.py: i1_mic = sorted_names[0], i1_lpb = sorted_names[1]
    # Verify whether first LN branch in graph processes mic or lpb
    if first_square_in == mic_idx:
        ln1_mic, ln1_lpb = ln_gamma_beta[0], ln_gamma_beta[1]
    elif first_square_in == lpb_idx:
        ln1_mic, ln1_lpb = ln_gamma_beta[1], ln_gamma_beta[0]
        # Swap the two input halves of p1_l1_wx so C code always concatenates [mic, lpb]
        w = fc_weights[0]
        fc_weights[0] = np.concatenate([w[:, 257:], w[:, :257]], axis=1)
        print("[export] swapped part1 concat order to [mic, lpb]", flush=True)
    else:
        raise AssertionError(f"Unexpected first_square_in={first_square_in} vs mic={mic_idx}, lpb={lpb_idx}")

    H = int(out_bias.size if out_bias.size != 257 else fc_weights[4].shape[1])
    print(
        f"[export] part1 H={H} eps_log={add_eps_log} eps_ln={add_eps_ln} "
        f"first_in={'mic' if first_square_in == mic_idx else 'lpb'} "
        f"fc_shapes={[w.shape for w in fc_weights]}",
        flush=True,
    )
    return {
        "H": H,
        "eps1_log": float(add_eps_log),
        "eps1_ln": float(add_eps_ln),
        "ln1_mic_g": ln1_mic[0],
        "ln1_mic_b": ln1_mic[1],
        "ln1_lpb_g": ln1_lpb[0],
        "ln1_lpb_b": ln1_lpb[1],
        "p1_l1_wx": fc_weights[0],
        "p1_l1_wh": fc_weights[1],
        "p1_l1_b": lstm_biases[0],
        "p1_l2_wx": fc_weights[2],
        "p1_l2_wh": fc_weights[3],
        "p1_l2_b": lstm_biases[1],
        "p1_out_w": fc_weights[4],
        "p1_out_b": out_bias,
    }


def extract_part2_params(path: str) -> dict:
    it = Interpreter(model_path=path)
    it.allocate_tensors()
    consts = get_const_tensors(it)
    ops = find_ops_in_order(it)

    add_eps_ln = None
    conv_w = []
    conv_b = []
    ln_gamma_beta = []
    fc_weights = []
    lstm_biases = []
    mask_bias = None

    for i, o in enumerate(ops):
        op = o["op_name"]
        ins = [int(x) for x in o["inputs"] if int(x) >= 0]
        if op == "CONV_2D":
            w = consts[ins[1]].astype(np.float32)  # [out_ch, 1, 1, in_ch]
            b = consts[ins[2]].astype(np.float32) if len(ins) >= 3 else np.zeros(w.shape[0], dtype=np.float32)
            conv_w.append(w.reshape(w.shape[0], w.shape[3]))
            conv_b.append(b)
        elif op == "ADD":
            for idx in ins:
                arr = consts.get(idx)
                if arr is not None and arr.ndim == 0 and float(arr) > 0.0 and float(arr) < 1e-2:
                    if i > 0 and ops[i - 1]["op_name"] == "MEAN" and add_eps_ln is None:
                        add_eps_ln = float(arr)
            if i > 0 and ops[i - 1]["op_name"] == "ADD":
                for idx in ins:
                    arr = consts.get(idx)
                    if arr is not None and arr.ndim == 1 and arr.size >= 512:
                        lstm_biases.append(arr.astype(np.float32))
        elif op == "MUL":
            if i > 0 and ops[i - 1]["op_name"] == "MUL":
                for idx in ins:
                    arr = consts.get(idx)
                    if arr is not None and arr.ndim == 1 and arr.size == 512:
                        gamma = arr.astype(np.float32)
                        next_ins = [int(x) for x in ops[i + 1]["inputs"] if int(x) >= 0]
                        beta = None
                        for nidx in next_ins:
                            narr = consts.get(nidx)
                            if narr is not None and narr.ndim == 1 and narr.size == 512:
                                beta = narr.astype(np.float32)
                                break
                        assert beta is not None, "Missing LayerNorm beta in part 2"
                        ln_gamma_beta.append((gamma, beta))
        elif op == "FULLY_CONNECTED":
            w = consts[ins[1]].astype(np.float32)
            fc_weights.append(w)
            if len(ins) >= 3:
                mask_bias = consts[ins[2]].astype(np.float32)

    assert len(conv_w) == 3, f"Expected 3 CONV_2D in part 2 (enc, enc, dec), got {len(conv_w)}"
    assert np.allclose(conv_w[0], conv_w[1]), "Expected shared conv1d encoder weights"
    assert len(ln_gamma_beta) == 2, f"Expected 2 LN blocks in part 2, got {len(ln_gamma_beta)}"
    assert len(fc_weights) == 5, f"Expected 5 FC weights in part 2, got {len(fc_weights)}"
    assert len(lstm_biases) == 2, f"Expected 2 LSTM biases in part 2, got {len(lstm_biases)}"
    assert mask_bias is not None, "Missing part 2 mask bias"

    i2_blk = sorted([(d["name"], int(d["index"])) for d in it.get_input_details() if d["shape"].tolist() == [1, 1, 512]])
    mic_idx, lpb_idx = i2_blk[0][1], i2_blk[1][1]
    first_conv_in = int(ops[0]["inputs"][0])
    E = int(conv_w[0].shape[0])
    if first_conv_in == mic_idx:
        ln2_mic, ln2_lpb = ln_gamma_beta[0], ln_gamma_beta[1]
    elif first_conv_in == lpb_idx:
        ln2_mic, ln2_lpb = ln_gamma_beta[1], ln_gamma_beta[0]
        w = fc_weights[0]
        fc_weights[0] = np.concatenate([w[:, E:], w[:, :E]], axis=1)
        print("[export] swapped part2 concat order to [mic, lpb]", flush=True)
    else:
        raise AssertionError(f"Unexpected first_conv_in={first_conv_in} vs mic={mic_idx}, lpb={lpb_idx}")

    H = int(fc_weights[4].shape[1])
    print(
        f"[export] part2 H={H} E={E} eps_ln={add_eps_ln} "
        f"first_in={'mic' if first_conv_in == mic_idx else 'lpb'} "
        f"fc_shapes={[w.shape for w in fc_weights]} dec_shape={conv_w[2].shape}",
        flush=True,
    )
    return {
        "H": H,
        "E": E,
        "eps2_ln": float(add_eps_ln),
        "p2_enc_w": conv_w[0],
        "p2_enc_b": conv_b[0],
        "ln2_mic_g": ln2_mic[0],
        "ln2_mic_b": ln2_mic[1],
        "ln2_lpb_g": ln2_lpb[0],
        "ln2_lpb_b": ln2_lpb[1],
        "p2_l1_wx": fc_weights[0],
        "p2_l1_wh": fc_weights[1],
        "p2_l1_b": lstm_biases[0],
        "p2_l2_wx": fc_weights[2],
        "p2_l2_wh": fc_weights[3],
        "p2_l2_b": lstm_biases[1],
        "p2_mask_w": fc_weights[4],
        "p2_mask_b": mask_bias,
        "p2_dec_w": conv_w[2],
        "p2_dec_b": conv_b[2],
    }


def quantize_per_row_i8(w: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    assert w.ndim == 2
    max_abs = np.max(np.abs(w), axis=1)
    scale = np.where(max_abs > 1e-12, max_abs / 127.0, 1.0).astype(np.float32)
    q = np.clip(np.rint(w / scale[:, None]), -127, 127).astype(np.int8)
    return scale, q


def sigmoid(x: np.ndarray) -> np.ndarray:
    return 1.0 / (1.0 + np.exp(-np.clip(x, -40.0, 40.0)))


def layer_norm(x: np.ndarray, gamma: np.ndarray, beta: np.ndarray, eps: float) -> np.ndarray:
    m = np.mean(x)
    v = np.mean((x - m) ** 2)
    return (x - m) / np.sqrt(v + eps) * gamma + beta


def lstm_step(x, h, c, wx, wh, b):
    H = h.size
    g = wx @ x + wh @ h + b
    i = sigmoid(g[:H])
    f = sigmoid(g[H : 2 * H])
    cc = np.tanh(g[2 * H : 3 * H])
    o = sigmoid(g[3 * H : 4 * H])
    c_new = f * c + i * cc
    h_new = o * np.tanh(c_new)
    return h_new, c_new


def dequant_row_i8(scale: np.ndarray, q: np.ndarray) -> np.ndarray:
    return q.astype(np.float32) * scale[:, None]


def verify_dtln_parity(m1_path: str, m2_path: str, p1: dict, p2: dict, use_int8: bool = True) -> None:
    rng = np.random.default_rng(42)
    H = p1["H"]
    E = p2["E"]

    def mat(w):
        if not use_int8:
            return w
        s, q = quantize_per_row_i8(w)
        return dequant_row_i8(s, q)

    p1_l1_wx, p1_l1_wh = mat(p1["p1_l1_wx"]), mat(p1["p1_l1_wh"])
    p1_l2_wx, p1_l2_wh = mat(p1["p1_l2_wx"]), mat(p1["p1_l2_wh"])
    p1_out_w = mat(p1["p1_out_w"])

    p2_enc_w = mat(p2["p2_enc_w"])
    p2_l1_wx, p2_l1_wh = mat(p2["p2_l1_wx"]), mat(p2["p2_l1_wh"])
    p2_l2_wx, p2_l2_wh = mat(p2["p2_l2_wx"]), mat(p2["p2_l2_wh"])
    p2_mask_w = mat(p2["p2_mask_w"])
    p2_dec_w = mat(p2["p2_dec_w"])

    it1 = Interpreter(model_path=m1_path)
    it1.allocate_tensors()
    it2 = Interpreter(model_path=m2_path)
    it2.allocate_tensors()

    i1_mag = sorted([(d["name"], d["index"]) for d in it1.get_input_details() if d["shape"].tolist() == [1, 1, 257]])
    i1_mic, i1_lpb = i1_mag[0][1], i1_mag[1][1]
    i1_st = [d["index"] for d in it1.get_input_details() if len(d["shape"]) == 4][0]
    o1_msk = [d["index"] for d in it1.get_output_details() if d["shape"].tolist() == [1, 1, 257]][0]
    o1_st = [d["index"] for d in it1.get_output_details() if len(d["shape"]) == 4][0]

    i2_blk = sorted([(d["name"], d["index"]) for d in it2.get_input_details() if d["shape"].tolist() == [1, 1, 512]])
    i2_mic, i2_lpb = i2_blk[0][1], i2_blk[1][1]
    i2_st = [d["index"] for d in it2.get_input_details() if len(d["shape"]) == 4][0]
    o2_out = [d["index"] for d in it2.get_output_details() if d["shape"].tolist() == [1, 1, 512]][0]
    o2_st = [d["index"] for d in it2.get_output_details() if len(d["shape"]) == 4][0]

    st1_tf = np.zeros((1, 2, H, 2), dtype=np.float32)
    st2_tf = np.zeros((1, 2, H, 2), dtype=np.float32)
    h11 = np.zeros(H, dtype=np.float32)
    c11 = np.zeros(H, dtype=np.float32)
    h12 = np.zeros(H, dtype=np.float32)
    c12 = np.zeros(H, dtype=np.float32)
    h21 = np.zeros(H, dtype=np.float32)
    c21 = np.zeros(H, dtype=np.float32)
    h22 = np.zeros(H, dtype=np.float32)
    c22 = np.zeros(H, dtype=np.float32)

    cos1_list = []
    cos2_list = []
    for _ in range(12):
        mic_t = (rng.standard_normal(512) * 0.05).astype(np.float32)
        lpb_t = (rng.standard_normal(512) * 0.08).astype(np.float32)
        mic_mag = np.abs(np.fft.rfft(mic_t)).astype(np.float32)
        lpb_mag = np.abs(np.fft.rfft(lpb_t)).astype(np.float32)

        it1.set_tensor(i1_mic, mic_mag.reshape(1, 1, 257))
        it1.set_tensor(i1_lpb, lpb_mag.reshape(1, 1, 257))
        it1.set_tensor(i1_st, st1_tf)
        it1.invoke()
        m_tf = it1.get_tensor(o1_msk).reshape(-1)
        st1_tf = it1.get_tensor(o1_st)

        lm = np.log(mic_mag ** 2 + p1["eps1_log"])
        ll = np.log(lpb_mag ** 2 + p1["eps1_log"])
        nm = layer_norm(lm, p1["ln1_mic_g"], p1["ln1_mic_b"], p1["eps1_ln"])
        nl = layer_norm(ll, p1["ln1_lpb_g"], p1["ln1_lpb_b"], p1["eps1_ln"])
        x1 = np.concatenate([nm, nl])
        h11, c11 = lstm_step(x1, h11, c11, p1_l1_wx, p1_l1_wh, p1["p1_l1_b"])
        h12, c12 = lstm_step(h11, h12, c12, p1_l2_wx, p1_l2_wh, p1["p1_l2_b"])
        m_py = sigmoid(p1_out_w @ h12 + p1["p1_out_b"])
        cos1 = float(np.dot(m_tf, m_py) / (np.linalg.norm(m_tf) * np.linalg.norm(m_py) + 1e-12))
        cos1_list.append(cos1)

        est_blk = np.fft.irfft(np.fft.rfft(mic_t) * m_tf).astype(np.float32)
        it2.set_tensor(i2_mic, est_blk.reshape(1, 1, 512))
        it2.set_tensor(i2_lpb, lpb_t.reshape(1, 1, 512))
        it2.set_tensor(i2_st, st2_tf)
        it2.invoke()
        y_tf = it2.get_tensor(o2_out).reshape(-1)
        st2_tf = it2.get_tensor(o2_st)

        em_raw = p2_enc_w @ est_blk + p2["p2_enc_b"]
        el_raw = p2_enc_w @ lpb_t + p2["p2_enc_b"]
        em_ln = layer_norm(em_raw, p2["ln2_mic_g"], p2["ln2_mic_b"], p2["eps2_ln"])
        el_ln = layer_norm(el_raw, p2["ln2_lpb_g"], p2["ln2_lpb_b"], p2["eps2_ln"])
        x2 = np.concatenate([em_ln, el_ln])
        h21, c21 = lstm_step(x2, h21, c21, p2_l1_wx, p2_l1_wh, p2["p2_l1_b"])
        h22, c22 = lstm_step(h21, h22, c22, p2_l2_wx, p2_l2_wh, p2["p2_l2_b"])
        msk2 = sigmoid(p2_mask_w @ h22 + p2["p2_mask_b"])
        y_py = p2_dec_w @ (em_raw * msk2) + p2["p2_dec_b"]
        cos2 = float(np.dot(y_tf, y_py) / (np.linalg.norm(y_tf) * np.linalg.norm(y_py) + 1e-12))
        cos2_list.append(cos2)

    min_c1, min_c2 = min(cos1_list), min(cos2_list)
    mode = "INT8" if use_int8 else "FP32"
    print(f"[export] parity ({mode}): part1 min_cos={min_c1:.6f} mean={np.mean(cos1_list):.6f} | part2 min_cos={min_c2:.6f} mean={np.mean(cos2_list):.6f}", flush=True)
    assert min_c1 > 0.995 and min_c2 > 0.995, f"Parity check failed: min_c1={min_c1}, min_c2={min_c2}"


def write_dtln_bin(out_path: str, p1: dict, p2: dict) -> None:
    H = p1["H"]
    E = p2["E"]
    assert H == p2["H"], f"Mismatch H: {H} vs {p2['H']}"
    with open(out_path, "wb") as f:
        # Header: magic(4), version(u32), hidden_h(u32), enc_dim(u32), fft_bins(u32),
        #         eps1_log(f32), eps1_ln(f32), eps2_ln(f32)
        f.write(struct.pack("<4sIIIIfff", b"DTLN", 1, H, E, N_BINS, p1["eps1_log"], p1["eps1_ln"], p2["eps2_ln"]))
        vecs = [
            p1["ln1_mic_g"], p1["ln1_mic_b"], p1["ln1_lpb_g"], p1["ln1_lpb_b"],
            p1["p1_l1_b"], p1["p1_l2_b"], p1["p1_out_b"],
            p2["p2_enc_b"], p2["ln2_mic_g"], p2["ln2_mic_b"], p2["ln2_lpb_g"], p2["ln2_lpb_b"],
            p2["p2_l1_b"], p2["p2_l2_b"], p2["p2_mask_b"], p2["p2_dec_b"],
        ]
        for v in vecs:
            f.write(np.ascontiguousarray(v, dtype=np.float32).tobytes())
        mats = [
            (p1["p1_l1_wx"], 4 * H, 2 * N_BINS),
            (p1["p1_l1_wh"], 4 * H, H),
            (p1["p1_l2_wx"], 4 * H, H),
            (p1["p1_l2_wh"], 4 * H, H),
            (p1["p1_out_w"], N_BINS, H),
            (p2["p2_enc_w"], E, 512),
            (p2["p2_l1_wx"], 4 * H, 2 * E),
            (p2["p2_l1_wh"], 4 * H, H),
            (p2["p2_l2_wx"], 4 * H, H),
            (p2["p2_l2_wh"], 4 * H, H),
            (p2["p2_mask_w"], E, H),
            (p2["p2_dec_w"], 512, E),
        ]
        for w, rows, cols in mats:
            assert w.shape == (rows, cols), f"Expected {(rows, cols)}, got {w.shape}"
            scale, q = quantize_per_row_i8(w)
            f.write(np.ascontiguousarray(scale, dtype=np.float32).tobytes())
            f.write(np.ascontiguousarray(q, dtype=np.int8).tobytes())
    sz = os.path.getsize(out_path)
    print(f"[export] wrote {out_path} ({sz} bytes, {sz / 1024:.1f} KB)", flush=True)


def unpack_s24_3le_9ch(buf: bytes) -> np.ndarray:
    raw = np.frombuffer(buf, dtype=np.uint8).reshape(HOP, NUM_CH, 3)
    s32 = (
        (raw[:, :, 2].astype(np.int32) << 24)
        | (raw[:, :, 1].astype(np.int32) << 16)
        | (raw[:, :, 0].astype(np.int32) << 8)
    ) >> 8
    return s32.astype(np.float32) / 8388608.0


def export_pbfdaf_weights(raw_path: str, out_path: str) -> None:
    sos = butter(2, 80.0, btype="highpass", fs=FS, output="sos")
    print("[export] SOS 80Hz 2nd-order Butterworth highpass:")
    for row in sos:
        print(f"  {{{', '.join(f'{v:.12e}f' for v in row)}}},")

    # Exact same PBFDAF loop as dsp_server.py
    nfft = HOP * 2
    n_ch = 7
    mu = 0.25
    reg = 1e-3
    X = [np.zeros((N_PARTS, N_BINS), dtype=np.complex64) for _ in range(n_ch)]
    W = [np.zeros((N_PARTS, N_BINS), dtype=np.complex64) for _ in range(n_ch)]
    ref_buf = [np.zeros(nfft, dtype=np.float32) for _ in range(n_ch)]
    psd = [np.full(N_BINS, 1e-3, dtype=np.float32) for _ in range(n_ch)]

    raw_cal = open(raw_path, "rb").read()
    zi_cal = np.zeros((sos.shape[0], 2, 8), dtype=np.float32)
    n_avail = len(raw_cal) // HOP_BYTES
    n_hops = min(n_avail, 11 * 62)
    for i in range(n_hops):
        arr = unpack_s24_3le_9ch(raw_cal[i * HOP_BYTES : (i + 1) * HOP_BYTES])[:, :8]
        f, zi_cal = sosfilt(sos, arr, axis=0, zi=zi_cal)
        f = f.astype(np.float32)
        if i >= 6 * 62:
            ref = f[:, 7]
            ref_pow = float(np.mean(ref ** 2))
            for c in range(n_ch):
                mic = f[:, c]
                ref_buf[c][:HOP] = ref_buf[c][HOP:]
                ref_buf[c][HOP:] = ref
                X_new = np.fft.rfft(ref_buf[c]).astype(np.complex64)
                X[c][1:] = X[c][:-1]
                X[c][0] = X_new
                y = np.fft.irfft(np.sum(W[c] * X[c], axis=0), nfft)[HOP:].astype(np.float32)
                e = mic - y
                inst_power = np.sum(np.abs(X[c]) ** 2, axis=0).astype(np.float32)
                psd[c] = 0.85 * psd[c] + 0.15 * (inst_power / N_PARTS)
                if ref_pow > 1e-7:
                    e_pad = np.zeros(nfft, dtype=np.float32)
                    e_pad[HOP:] = e
                    E = np.fft.rfft(e_pad).astype(np.complex64)
                    mic_e = float(np.mean(mic ** 2)) + 1e-12
                    err_e = float(np.mean(e ** 2)) + 1e-12
                    mu_eff = mu if err_e <= 2.5 * mic_e else mu * 0.15
                    denom = np.maximum(psd[c] * N_PARTS, inst_power) + reg
                    W[c] += (mu_eff * E[None, :] / denom[None, :]) * np.conj(X[c])
                    w_t = np.fft.irfft(W[c], nfft, axis=1)
                    w_t[:, HOP:] = 0.0
                    W[c] = np.fft.rfft(w_t, axis=1).astype(np.complex64)

    w_all = np.stack(W, axis=0)  # [7, 8, 257] complex64
    assert np.all(np.isfinite(w_all)), "Non-finite PBFDAF weights!"
    re_im = np.stack([w_all.real, w_all.imag], axis=-1).astype(np.float32)
    with open(out_path, "wb") as f:
        f.write(struct.pack("<4sIIII", b"PBFW", 1, n_ch, N_PARTS, N_BINS))
        f.write(re_im.tobytes())
    sz = os.path.getsize(out_path)
    print(f"[export] wrote {out_path} ({sz} bytes, max|W|={float(np.max(np.abs(w_all))):.4f})", flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--models", default=os.path.expanduser("~/mayphus-audio-lab/models"))
    ap.add_argument("--raw", default=os.path.expanduser("~/mayphus-audio-lab/captures/doubletalk.raw"))
    ap.add_argument("--out-dir", default=os.path.expanduser("~/mayphus-audio-lab/local-assets"))
    ap.add_argument("--variants", nargs="+", type=int, default=[128, 256])
    args = ap.parse_args()

    os.makedirs(args.out_dir, exist_ok=True)
    for v in args.variants:
        print(f"=== Exporting DTLN-aec-{v} ===", flush=True)
        m1, m2 = ensure_dtln_models(args.models, v)
        p1 = extract_part1_params(m1)
        p2 = extract_part2_params(m2)
        verify_dtln_parity(m1, m2, p1, p2, use_int8=False)
        verify_dtln_parity(m1, m2, p1, p2, use_int8=True)
        write_dtln_bin(os.path.join(args.out_dir, f"dtln_aec_{v}.bin"), p1, p2)

    if os.path.exists(args.raw):
        print("=== Exporting PBFDAF pre-warmed weights ===", flush=True)
        export_pbfdaf_weights(args.raw, os.path.join(args.out_dir, "pbfdaf_w.bin"))
    else:
        print(f"[export] WARNING: {args.raw} not found; skipping pbfdaf_w.bin", file=sys.stderr)


if __name__ == "__main__":
    main()
