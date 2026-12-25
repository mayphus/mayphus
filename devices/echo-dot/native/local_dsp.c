#define _GNU_SOURCE
#include "local_dsp.h"

#include <errno.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include "dtln_aec.h"
#include "mww.h"
#include "sherpa_kws.h"

#if defined(__ARM_NEON)
#include <arm_neon.h>
#endif

#ifndef M_PI
#define M_PI 3.14159265358979323846
#endif

#define LD_MIC_RADIUS      0.034f
#define LD_C_SOUND         343.0f
#define LD_PLAYBACK_GAIN   16.0f  /* +24 dB fixed gain after DTLN-aec */
#define LD_PREROLL_HOPS    20u    /* 20 * 16 ms = 320 ms per wake beam */
#define LD_HOLD_INFERENCES 33     /* ~1s warmup matching ESPHome microWakeWord */

static const int g_beam_deg[LOCAL_DSP_NUM_BEAMS] = {330, 30, 90, 150, 210, 270};
static const int g_wake_beams[3] = {0, 2, 4}; /* 330, 90, 210 deg -> full 360 deg coverage */

/* Exact scipy.signal.butter(2, 80.0, btype="highpass", fs=16000, output="sos") */
static const float g_sos_b0 = 9.780304792066e-01f;
static const float g_sos_b1 = -1.956060958413e+00f;
static const float g_sos_b2 = 9.780304792066e-01f;
static const float g_sos_a1 = -1.955578240315e+00f;
static const float g_sos_a2 = 9.565436765112e-01f;

/* Exact butter(4, 180.0, btype="highpass", fs=16000, output="sos") for silent path */
static const float g_hpf4_b0[2] = {9.724677561717e-01f, 9.375739245002e-01f};
static const float g_hpf4_b1[2] = {-1.944935512343e+00f, -1.875147849000e+00f};
static const float g_hpf4_b2[2] = {9.724677561717e-01f, 9.375739245002e-01f};
static const float g_hpf4_a1[2] = {-1.942504026420e+00f, -1.872803609014e+00f};
static const float g_hpf4_a2[2] = {9.473669982669e-01f, 8.774920889868e-01f};

struct ld_hpf4 {
    float z1[2];
    float z2[2];
};

static void ld_hpf4_process(struct ld_hpf4 *h, const float in[LOCAL_DSP_HOP],
                            float out[LOCAL_DSP_HOP]) {
    for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) {
        float x = in[i];
        for (int s = 0; s < 2; s++) {
            float y = g_hpf4_b0[s] * x + h->z1[s];
            h->z1[s] = g_hpf4_b1[s] * x - g_hpf4_a1[s] * y + h->z2[s];
            h->z2[s] = g_hpf4_b2[s] * x - g_hpf4_a2[s] * y;
            x = y;
        }
        out[i] = x;
    }
}

/* ============================================================================
 * Utilities
 * ============================================================================ */

static double now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec * 1000.0 + (double)ts.tv_nsec * 1e-6;
}

static int fd_write_all(int fd, const void *buf, size_t n) {
    if (fd < 0) return 0;
    const uint8_t *p = buf;
    size_t left = n;
    while (left > 0) {
        ssize_t w = write(fd, p, left);
        if (w < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        p += (size_t)w;
        left -= (size_t)w;
    }
    return 0;
}

static void unpack_s24_3le_8ch(const uint8_t raw[LOCAL_DSP_HOP_BYTES],
                               float out[LOCAL_DSP_HOP][8]) {
    const float inv = 1.0f / 8388608.0f;
    for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) {
        const uint8_t *frame = raw + (size_t)i * (LOCAL_DSP_NUM_CH * 3u);
        for (uint32_t c = 0; c < 8u; c++) {
            const uint8_t *s = frame + (size_t)c * 3u;
            int32_t v = ((int32_t)s[2] << 24) | ((int32_t)s[1] << 16) | ((int32_t)s[0] << 8);
            v >>= 8;
            out[i][c] = (float)v * inv;
        }
    }
}

static inline int16_t soft_limit_sample(float x, float gain) {
    float y = tanhf(x * gain * 0.85f) / 0.85f;
    float s = y * 32767.0f;
    if (s > 32767.0f) s = 32767.0f;
    if (s < -32768.0f) s = -32768.0f;
    return (int16_t)s;
}

static void soft_limit_i16(const float *in, int16_t *out, uint32_t n, float gain) {
    for (uint32_t i = 0; i < n; i++) {
        out[i] = soft_limit_sample(in[i], gain);
    }
}

static float rms_i16(const int16_t *x, uint32_t n) {
    double sq = 0.0;
    for (uint32_t i = 0; i < n; i++) {
        double v = (double)x[i];
        sq += v * v;
    }
    return (float)sqrt(sq / (double)n);
}

static float rms_f32(const float *x, uint32_t n) {
    double sq = 0.0;
    for (uint32_t i = 0; i < n; i++) {
        double v = (double)x[i];
        sq += v * v;
    }
    return (float)sqrt(sq / (double)n);
}

/* ============================================================================
 * Speech-Only AGC (exact port of SpeechAgc in dsp_server.py)
 * ============================================================================ */

struct ld_agc {
    float target_rms;
    float min_gain;
    float max_gain;
    float gain;
    float noise_rms;
};

static void ld_agc_init(struct ld_agc *a) {
    a->target_rms = 0.14f;
    a->min_gain = 14.0f;
    a->max_gain = 100.0f;
    a->gain = 48.0f;
    a->noise_rms = 1.2e-4f;
}

static void ld_agc_process_i16(struct ld_agc *a, const float in[LOCAL_DSP_HOP],
                               int16_t out[LOCAL_DSP_HOP]) {
    float hop_rms = rms_f32(in, LOCAL_DSP_HOP);
    if (hop_rms < a->noise_rms * 1.45f) {
        float n = 0.96f * a->noise_rms + 0.04f * hop_rms;
        if (n < 1e-5f) n = 1e-5f;
        if (n > 1.5e-3f) n = 1.5e-3f;
        a->noise_rms = n;
    } else if (hop_rms > a->noise_rms * 1.65f) {
        float d = a->target_rms / (hop_rms > 1e-6f ? hop_rms : 1e-6f);
        if (d < a->min_gain) d = a->min_gain;
        if (d > a->max_gain) d = a->max_gain;
        float alpha = (d < a->gain) ? 0.25f : 0.16f;
        a->gain = (1.0f - alpha) * a->gain + alpha * d;
    }
    soft_limit_i16(in, out, LOCAL_DSP_HOP, a->gain);
}

/* ============================================================================
 * 7-ch PBFDAF Linear AEC (8 partitions x 256 = 128 ms tail)
 * ============================================================================ */

struct ld_pbfdaf {
    float X_re[LOCAL_DSP_N_PARTS][LOCAL_DSP_N_BINS];
    float X_im[LOCAL_DSP_N_PARTS][LOCAL_DSP_N_BINS];
    float W_re[LOCAL_DSP_N_PARTS][LOCAL_DSP_N_BINS];
    float W_im[LOCAL_DSP_N_PARTS][LOCAL_DSP_N_BINS];
    float ref_buf[DTLN_BLOCK_LEN];
    float psd[LOCAL_DSP_N_BINS];
    float mu;
    float reg;
    uint32_t head;
    uint32_t constrain_pt;
};

static void ld_pbfdaf_reset_buffers(struct ld_pbfdaf *p) {
    memset(p->X_re, 0, sizeof(p->X_re));
    memset(p->X_im, 0, sizeof(p->X_im));
    memset(p->ref_buf, 0, sizeof(p->ref_buf));
    for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k++) {
        p->psd[k] = 1e-3f;
    }
    p->head = 0;
}

static void ld_pbfdaf_init(struct ld_pbfdaf *p) {
    memset(p, 0, sizeof(*p));
    p->mu = 0.25f;
    p->reg = 1e-3f;
    ld_pbfdaf_reset_buffers(p);
}

static int ld_pbfdaf_is_finite(const struct ld_pbfdaf *p) {
    for (uint32_t pt = 0; pt < LOCAL_DSP_N_PARTS; pt++) {
        for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k++) {
            if (!isfinite(p->W_re[pt][k]) || !isfinite(p->W_im[pt][k])) return 0;
        }
    }
    return 1;
}

/* Process all 7 mics sharing one reference hop (computes ref FFT only once!). */
static void ld_pbfdaf_process_7ch(struct ld_pbfdaf aecs[7],
                                  const float filt[LOCAL_DSP_HOP][8],
                                  float clean_7[LOCAL_DSP_HOP][7]) {
    float ref[LOCAL_DSP_HOP];
    double ref_sq = 0.0;
    for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) {
        ref[i] = filt[i][7];
        ref_sq += (double)ref[i] * (double)ref[i];
    }
    float ref_pow = (float)(ref_sq / (double)LOCAL_DSP_HOP);

    /* Shared ref shift + FFT (all 7 channels see identical ref). */
    float *rb0 = aecs[0].ref_buf;
    memmove(rb0, rb0 + LOCAL_DSP_HOP, LOCAL_DSP_HOP * sizeof(float));
    memcpy(rb0 + LOCAL_DSP_HOP, ref, LOCAL_DSP_HOP * sizeof(float));
    float x_re_new[LOCAL_DSP_N_BINS];
    float x_im_new[LOCAL_DSP_N_BINS];
    dtln_rfft512(rb0, x_re_new, x_im_new);

    uint32_t head = (aecs[0].head + LOCAL_DSP_N_PARTS - 1u) & (LOCAL_DSP_N_PARTS - 1u);
    aecs[0].head = head;
    memcpy(aecs[0].X_re[head], x_re_new, sizeof(x_re_new));
    memcpy(aecs[0].X_im[head], x_im_new, sizeof(x_im_new));

    float inst_power[LOCAL_DSP_N_BINS];
    memset(inst_power, 0, sizeof(inst_power));
    for (uint32_t pt = 0; pt < LOCAL_DSP_N_PARTS; pt++) {
        uint32_t idx = (head + pt) & (LOCAL_DSP_N_PARTS - 1u);
        for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k++) {
            float xr = aecs[0].X_re[idx][k];
            float xi = aecs[0].X_im[idx][k];
            inst_power[k] += xr * xr + xi * xi;
        }
    }

    const float inv_parts = 1.0f / (float)LOCAL_DSP_N_PARTS;
    for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k++) {
        aecs[0].psd[k] = 0.85f * aecs[0].psd[k] + 0.15f * (inst_power[k] * inv_parts);
    }

    float y_re[LOCAL_DSP_N_BINS], y_im[LOCAL_DSP_N_BINS];
    float y_time[DTLN_BLOCK_LEN];
    float e_pad[DTLN_BLOCK_LEN];
    float e_re[LOCAL_DSP_N_BINS], e_im[LOCAL_DSP_N_BINS];
    float w_t[DTLN_BLOCK_LEN];
    float inv_denom[LOCAL_DSP_N_BINS];
    for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k++) {
        float d = aecs[0].psd[k] * (float)LOCAL_DSP_N_PARTS;
        if (inst_power[k] > d) d = inst_power[k];
        inv_denom[k] = 1.0f / (d + aecs[0].reg);
    }

    for (uint32_t c = 0; c < 7u; c++) {
        struct ld_pbfdaf *a = &aecs[c];
        memset(y_re, 0, sizeof(y_re));
        memset(y_im, 0, sizeof(y_im));
        for (uint32_t pt = 0; pt < LOCAL_DSP_N_PARTS; pt++) {
            uint32_t idx = (head + pt) & (LOCAL_DSP_N_PARTS - 1u);
            const float *xr = aecs[0].X_re[idx];
            const float *xi = aecs[0].X_im[idx];
            const float *wr = a->W_re[pt];
            const float *wi = a->W_im[pt];
#if defined(__ARM_NEON)
            for (uint32_t k = 0; k < 256u; k += 4u) {
                float32x4_t xrv = vld1q_f32(xr + k);
                float32x4_t xiv = vld1q_f32(xi + k);
                float32x4_t wrv = vld1q_f32(wr + k);
                float32x4_t wiv = vld1q_f32(wi + k);
                float32x4_t yrv = vld1q_f32(y_re + k);
                float32x4_t yiv = vld1q_f32(y_im + k);
                yrv = vmlaq_f32(yrv, wrv, xrv);
                yrv = vmlsq_f32(yrv, wiv, xiv);
                yiv = vmlaq_f32(yiv, wrv, xiv);
                yiv = vmlaq_f32(yiv, wiv, xrv);
                vst1q_f32(y_re + k, yrv);
                vst1q_f32(y_im + k, yiv);
            }
            y_re[256] += wr[256] * xr[256] - wi[256] * xi[256];
            y_im[256] += wr[256] * xi[256] + wi[256] * xr[256];
#else
            for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k++) {
                y_re[k] += wr[k] * xr[k] - wi[k] * xi[k];
                y_im[k] += wr[k] * xi[k] + wi[k] * xr[k];
            }
#endif
        }
        dtln_irfft512(y_re, y_im, y_time);

        double mic_sq = 0.0, err_sq = 0.0;
        for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) {
            float m = filt[i][c];
            float e = m - y_time[LOCAL_DSP_HOP + i];
            clean_7[i][c] = e;
            e_pad[LOCAL_DSP_HOP + i] = e;
            mic_sq += (double)m * (double)m;
            err_sq += (double)e * (double)e;
        }

        if (ref_pow > 1e-7f) {
            memset(e_pad, 0, LOCAL_DSP_HOP * sizeof(float));
            dtln_rfft512(e_pad, e_re, e_im);
            float mic_e = (float)(mic_sq / (double)LOCAL_DSP_HOP) + 1e-12f;
            float err_e = (float)(err_sq / (double)LOCAL_DSP_HOP) + 1e-12f;
            float mu_eff = (err_e <= 2.5f * mic_e) ? a->mu : (a->mu * 0.15f);
            uint32_t c_pt = aecs[0].constrain_pt & (LOCAL_DSP_N_PARTS - 1u);

            for (uint32_t pt = 0; pt < LOCAL_DSP_N_PARTS; pt++) {
                uint32_t idx = (head + pt) & (LOCAL_DSP_N_PARTS - 1u);
                const float *xr = aecs[0].X_re[idx];
                const float *xi = aecs[0].X_im[idx];
                float *wr = a->W_re[pt];
                float *wi = a->W_im[pt];
                for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k += 4u) {
#if defined(__ARM_NEON)
                    if (k < 256u) {
                        float32x4_t sv = vmulq_n_f32(vld1q_f32(inv_denom + k), mu_eff);
                        float32x4_t erv = vmulq_f32(vld1q_f32(e_re + k), sv);
                        float32x4_t eiv = vmulq_f32(vld1q_f32(e_im + k), sv);
                        float32x4_t xrv = vld1q_f32(xr + k);
                        float32x4_t xiv = vld1q_f32(xi + k);
                        float32x4_t wrv = vld1q_f32(wr + k);
                        float32x4_t wiv = vld1q_f32(wi + k);
                        wrv = vmlaq_f32(wrv, erv, xrv);
                        wrv = vmlaq_f32(wrv, eiv, xiv);
                        wiv = vmlaq_f32(wiv, eiv, xrv);
                        wiv = vmlsq_f32(wiv, erv, xiv);
                        vst1q_f32(wr + k, wrv);
                        vst1q_f32(wi + k, wiv);
                        continue;
                    }
#endif
                    for (uint32_t j = k; j < k + 4u && j < LOCAL_DSP_N_BINS; j++) {
                        float s = mu_eff * inv_denom[j];
                        float er = e_re[j] * s;
                        float ei = e_im[j] * s;
                        wr[j] += er * xr[j] + ei * xi[j];
                        wi[j] += ei * xr[j] - er * xi[j];
                    }
                }
                /* Alternate-partition constraint: cuts 112 FFTs/hop down to 14 FFTs/hop. */
                if (pt == c_pt) {
                    dtln_irfft512(wr, wi, w_t);
                    memset(w_t + LOCAL_DSP_HOP, 0, LOCAL_DSP_HOP * sizeof(float));
                    dtln_rfft512(w_t, wr, wi);
                }
            }
        }
    }
    if (ref_pow > 1e-7f) {
        aecs[0].constrain_pt++;
    }
}

static int load_pbfdaf_weights(const char *path,
                               float w_init_re[7][LOCAL_DSP_N_PARTS][LOCAL_DSP_N_BINS],
                               float w_init_im[7][LOCAL_DSP_N_PARTS][LOCAL_DSP_N_BINS]) {
    FILE *f = fopen(path, "rb");
    if (!f) return -1;
    uint8_t hdr[20];
    if (fread(hdr, 1, sizeof(hdr), f) != sizeof(hdr)) { fclose(f); return -1; }
    uint32_t ver, n_ch, n_parts, n_bins;
    memcpy(&ver, hdr + 4, 4);
    memcpy(&n_ch, hdr + 8, 4);
    memcpy(&n_parts, hdr + 12, 4);
    memcpy(&n_bins, hdr + 16, 4);
    if (memcmp(hdr, "PBFW", 4) != 0 || ver != 1 || n_ch != 7 ||
        n_parts != LOCAL_DSP_N_PARTS || n_bins != LOCAL_DSP_N_BINS) {
        fclose(f);
        return -1;
    }
    for (uint32_t c = 0; c < 7u; c++) {
        for (uint32_t pt = 0; pt < LOCAL_DSP_N_PARTS; pt++) {
            float pair[LOCAL_DSP_N_BINS * 2u];
            if (fread(pair, 1, sizeof(pair), f) != sizeof(pair)) {
                fclose(f);
                return -1;
            }
            for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k++) {
                w_init_re[c][pt][k] = pair[k * 2u];
                w_init_im[c][pt][k] = pair[k * 2u + 1u];
            }
        }
    }
    fclose(f);
    return 0;
}

/* ============================================================================
 * 7-mic 6-beam sqrt-Hann COLA Frequency-Domain Delay-and-Sum Beamformer
 * ============================================================================ */

struct ld_beamformer {
    float win[DTLN_BLOCK_LEN];
    float steer_re[LOCAL_DSP_NUM_BEAMS][7][LOCAL_DSP_N_BINS];
    float steer_im[LOCAL_DSP_NUM_BEAMS][7][LOCAL_DSP_N_BINS];
    float in_buf[7][DTLN_BLOCK_LEN];
    float ola_buf[LOCAL_DSP_NUM_BEAMS][LOCAL_DSP_HOP];
    float beam_energy[LOCAL_DSP_NUM_BEAMS];
    int best_beam;
};

/* Solve A * x = b for 7x7 complex Hermitian matrix A via Gaussian elimination with partial pivoting. */
static int solve_c7x7(float Ar[7][7], float Ai[7][7],
                      const float br[7], const float bi[7],
                      float xr[7], float xi[7]) {
    float Mr[7][8], Mi[7][8];
    for (int i = 0; i < 7; i++) {
        for (int j = 0; j < 7; j++) { Mr[i][j] = Ar[i][j]; Mi[i][j] = Ai[i][j]; }
        Mr[i][7] = br[i]; Mi[i][7] = bi[i];
    }
    for (int col = 0; col < 7; col++) {
        int piv = col;
        float best = Mr[col][col] * Mr[col][col] + Mi[col][col] * Mi[col][col];
        for (int r = col + 1; r < 7; r++) {
            float m2 = Mr[r][col] * Mr[r][col] + Mi[r][col] * Mi[r][col];
            if (m2 > best) { best = m2; piv = r; }
        }
        if (best < 1e-18f) return -1;
        if (piv != col) {
            for (int j = col; j < 8; j++) {
                float tr = Mr[col][j]; Mr[col][j] = Mr[piv][j]; Mr[piv][j] = tr;
                float ti = Mi[col][j]; Mi[col][j] = Mi[piv][j]; Mi[piv][j] = ti;
            }
        }
        float pr = Mr[col][col], pi = Mi[col][col];
        float inv = 1.0f / (pr * pr + pi * pi);
        for (int r = col + 1; r < 7; r++) {
            float ar = Mr[r][col], ai = Mi[r][col];
            /* f = a / p */
            float fr = (ar * pr + ai * pi) * inv;
            float fi = (ai * pr - ar * pi) * inv;
            for (int j = col; j < 8; j++) {
                Mr[r][j] -= fr * Mr[col][j] - fi * Mi[col][j];
                Mi[r][j] -= fr * Mi[col][j] + fi * Mr[col][j];
            }
        }
    }
    for (int i = 6; i >= 0; i--) {
        float sr = Mr[i][7], si = Mi[i][7];
        for (int j = i + 1; j < 7; j++) {
            sr -= Mr[i][j] * xr[j] - Mi[i][j] * xi[j];
            si -= Mr[i][j] * xi[j] + Mi[i][j] * xr[j];
        }
        float pr = Mr[i][i], pi = Mi[i][i];
        float inv = 1.0f / (pr * pr + pi * pi);
        xr[i] = (sr * pr + si * pi) * inv;
        xi[i] = (si * pr - sr * pi) * inv;
    }
    return 0;
}

static void ld_bf_init(struct ld_beamformer *bf, int use_mvdr) {
    memset(bf, 0, sizeof(*bf));
    /* numpy.hanning(512): 0.5 - 0.5 * cos(2*pi*n / (N-1)) */
    for (uint32_t n = 0; n < DTLN_BLOCK_LEN; n++) {
        float h = 0.5f - 0.5f * cosf(2.0f * (float)M_PI * (float)n / (float)(DTLN_BLOCK_LEN - 1u));
        bf->win[n] = sqrtf(h > 0.0f ? h : 0.0f);
    }

    /* Mic positions on Echo Dot 2 (6 perimeter @ R=34mm + 1 center @ origin) */
    float mx[7] = {0}, my[7] = {0};
    for (uint32_t m = 0; m < 6u; m++) {
        float mr = (float)g_beam_deg[m] * (float)M_PI / 180.0f;
        mx[m] = LD_MIC_RADIUS * cosf(mr);
        my[m] = LD_MIC_RADIUS * sinf(mr);
    }
    float dist[7][7];
    for (int i = 0; i < 7; i++) {
        for (int j = 0; j < 7; j++) {
            float dx = mx[i] - mx[j], dy = my[i] - my[j];
            dist[i][j] = sqrtf(dx * dx + dy * dy);
        }
    }

    const float inv7 = 1.0f / 7.0f;
    for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k++) {
        float freq = (float)k * (float)LOCAL_DSP_FS / (float)DTLN_BLOCK_LEN;
        float Ar[7][7] = {{0}}, Ai[7][7] = {{0}};
        if (use_mvdr) {
            /* Spherical diffuse-field noise coherence Gamma_ij(f) = sinc(2*f*d_ij/c) + 0.08*I */
            for (int i = 0; i < 7; i++) {
                for (int j = 0; j < 7; j++) {
                    float arg = 2.0f * (float)M_PI * freq * dist[i][j] / LD_C_SOUND;
                    Ar[i][j] = (i == j) ? (1.0f + 0.08f) : ((arg > 1e-6f) ? (sinf(arg) / arg) : 1.0f);
                    Ai[i][j] = 0.0f;
                }
            }
        }
        for (uint32_t b = 0; b < LOCAL_DSP_NUM_BEAMS; b++) {
            float br = (float)g_beam_deg[b] * (float)M_PI / 180.0f;
            float dr[7], di[7];
            for (uint32_t m = 0; m < 7u; m++) {
                float delay = 0.0f;
                if (m < 6u) {
                    float mr = (float)g_beam_deg[m] * (float)M_PI / 180.0f;
                    delay = (LD_MIC_RADIUS * cosf(br - mr)) / LD_C_SOUND;
                }
                float ph = 2.0f * (float)M_PI * delay * freq;
                dr[m] = cosf(ph);
                di[m] = -sinf(ph); /* steering vector d = exp(-j*2*pi*f*delay) so d^H aligns signals */
            }
            if (!use_mvdr) {
                for (uint32_t m = 0; m < 7u; m++) {
                    /* Match existing DS convention: steer = exp(+j*2*pi*f*delay) / 7 */
                    bf->steer_re[b][m][k] = dr[m] * inv7;
                    bf->steer_im[b][m][k] = -di[m] * inv7;
                }
            } else {
                float wr[7], wi[7];
                if (solve_c7x7(Ar, Ai, dr, di, wr, wi) == 0) {
                    /* Distortionless normalization: denom = d^H * w (real since A is Hermitian SPD) */
                    float den_r = 0.0f, den_i = 0.0f;
                    for (int m = 0; m < 7; m++) {
                        den_r += dr[m] * wr[m] + di[m] * wi[m];
                        den_i += dr[m] * wi[m] - di[m] * wr[m];
                    }
                    float d2 = den_r * den_r + den_i * den_i;
                    if (d2 > 1e-12f) {
                        for (int m = 0; m < 7; m++) {
                            float nr = (wr[m] * den_r + wi[m] * den_i) / d2;
                            float ni = (wi[m] * den_r - wr[m] * den_i) / d2;
                            /* Store w^H (conjugate) so sum(steer * F) computes w^H F */
                            bf->steer_re[b][m][k] = nr;
                            bf->steer_im[b][m][k] = -ni;
                        }
                    } else {
                        for (uint32_t m = 0; m < 7u; m++) {
                            bf->steer_re[b][m][k] = dr[m] * inv7;
                            bf->steer_im[b][m][k] = -di[m] * inv7;
                        }
                    }
                } else {
                    for (uint32_t m = 0; m < 7u; m++) {
                        bf->steer_re[b][m][k] = dr[m] * inv7;
                        bf->steer_im[b][m][k] = -di[m] * inv7;
                    }
                }
            }
        }
    }
    for (uint32_t b = 0; b < LOCAL_DSP_NUM_BEAMS; b++) {
        bf->beam_energy[b] = 1e-8f;
    }
    bf->best_beam = 0;
}

static void ld_bf_process_all(struct ld_beamformer *bf,
                              const float mics[LOCAL_DSP_HOP][7],
                              float out_beams[LOCAL_DSP_NUM_BEAMS][LOCAL_DSP_HOP],
                              int *out_best_beam, int *out_best_deg) {
    float f_re[7][LOCAL_DSP_N_BINS];
    float f_im[7][LOCAL_DSP_N_BINS];
    float windowed[DTLN_BLOCK_LEN];

    for (uint32_t m = 0; m < 7u; m++) {
        memmove(bf->in_buf[m], bf->in_buf[m] + LOCAL_DSP_HOP, LOCAL_DSP_HOP * sizeof(float));
        for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) {
            bf->in_buf[m][LOCAL_DSP_HOP + i] = mics[i][m];
        }
        for (uint32_t i = 0; i < DTLN_BLOCK_LEN; i++) {
            windowed[i] = bf->in_buf[m][i] * bf->win[i];
        }
        dtln_rfft512(windowed, f_re[m], f_im[m]);
    }

    float b_re[LOCAL_DSP_N_BINS];
    float b_im[LOCAL_DSP_N_BINS];
    float b_time[DTLN_BLOCK_LEN];

    int cand = 0;
    float cand_e = -1.0f;
    for (uint32_t b = 0; b < LOCAL_DSP_NUM_BEAMS; b++) {
        memset(b_re, 0, sizeof(b_re));
        memset(b_im, 0, sizeof(b_im));
        for (uint32_t m = 0; m < 7u; m++) {
            const float *sr = bf->steer_re[b][m];
            const float *si = bf->steer_im[b][m];
            const float *fr = f_re[m];
            const float *fi = f_im[m];
#if defined(__ARM_NEON)
            for (uint32_t k = 0; k < 256u; k += 4u) {
                float32x4_t srv = vld1q_f32(sr + k);
                float32x4_t siv = vld1q_f32(si + k);
                float32x4_t frv = vld1q_f32(fr + k);
                float32x4_t fiv = vld1q_f32(fi + k);
                float32x4_t brv = vld1q_f32(b_re + k);
                float32x4_t biv = vld1q_f32(b_im + k);
                brv = vmlaq_f32(brv, srv, frv);
                brv = vmlsq_f32(brv, siv, fiv);
                biv = vmlaq_f32(biv, srv, fiv);
                biv = vmlaq_f32(biv, siv, frv);
                vst1q_f32(b_re + k, brv);
                vst1q_f32(b_im + k, biv);
            }
            b_re[256] += sr[256] * fr[256] - si[256] * fi[256];
            b_im[256] += sr[256] * fi[256] + si[256] * fr[256];
#else
            for (uint32_t k = 0; k < LOCAL_DSP_N_BINS; k++) {
                b_re[k] += sr[k] * fr[k] - si[k] * fi[k];
                b_im[k] += sr[k] * fi[k] + si[k] * fr[k];
            }
#endif
        }
        /* Speech-band (500-4000 Hz, bins 16..128) DOA energy before IRFFT: immune to rumble. */
        float band_sum = 0.0f;
        for (uint32_t k = 16u; k <= 128u; k++) {
            band_sum += b_re[k] * b_re[k] + b_im[k] * b_im[k];
        }
        float e_now = band_sum / 113.0f;
        dtln_irfft512(b_re, b_im, b_time);

        for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) {
            float s = bf->ola_buf[b][i] + b_time[i] * bf->win[i];
            out_beams[b][i] = s;
            bf->ola_buf[b][i] = b_time[LOCAL_DSP_HOP + i] * bf->win[LOCAL_DSP_HOP + i];
        }
        bf->beam_energy[b] = 0.65f * bf->beam_energy[b] + 0.35f * e_now;
        if (bf->beam_energy[b] > cand_e) {
            cand_e = bf->beam_energy[b];
            cand = (int)b;
        }
    }
    if (bf->beam_energy[cand] > bf->beam_energy[bf->best_beam] * 1.10f) {
        bf->best_beam = cand;
    }
    if (out_best_beam) *out_best_beam = bf->best_beam;
    if (out_best_deg) *out_best_deg = g_beam_deg[bf->best_beam];
}

/* ============================================================================
 * microWakeWord runner (pure C, shared read-only .tflite buffer)
 * ============================================================================ */

struct ld_mww {
    struct mww_features fe;
    struct mww_model *model;
    uint16_t *ring;
    int stride;
    int frames;
    int *win;
    int window;
    int win_pos;
    int win_fill;
    int cutoff_256;
    int hold;
    int active;
};

static uint8_t *ld_read_file(const char *path, size_t *out_len) {
    FILE *f = fopen(path, "rb");
    if (!f) return NULL;
    fseek(f, 0, SEEK_END);
    long sz = ftell(f);
    fseek(f, 0, SEEK_SET);
    if (sz <= 0 || sz > MWW_MODEL_MAX) { fclose(f); return NULL; }
    uint8_t *buf = malloc((size_t)sz);
    if (!buf) { fclose(f); return NULL; }
    if (fread(buf, 1, (size_t)sz, f) != (size_t)sz) { free(buf); fclose(f); return NULL; }
    fclose(f);
    *out_len = (size_t)sz;
    return buf;
}

static int ld_mww_open_mem(struct ld_mww *r, const uint8_t *buf, size_t len,
                           float cutoff, int window) {
    memset(r, 0, sizeof(*r));
    char err[160];
    r->model = mww_model_load(buf, len, err, sizeof(err));
    if (!r->model) {
        fprintf(stderr, "[local-dsp] mww_model_load failed: %s\n", err);
        return -1;
    }
    if (mww_features_init(&r->fe) != 0) {
        mww_model_free(r->model);
        r->model = NULL;
        return -1;
    }
    r->stride = mww_model_stride(r->model);
    if (r->stride <= 0) r->stride = 1;
    r->window = (window >= 1 && window <= 20) ? window : 5;
    r->ring = calloc((size_t)r->stride * MWW_CHANNELS, sizeof(uint16_t));
    r->win = calloc((size_t)r->window, sizeof(int));
    if (!r->ring || !r->win) {
        free(r->ring); free(r->win);
        mww_features_free(&r->fe);
        mww_model_free(r->model);
        r->model = NULL;
        return -1;
    }
    float c = cutoff;
    if (c < 0.35f) c = 0.35f;
    if (c > 0.99f) c = 0.99f;
    r->cutoff_256 = (int)(c * 256.0f);
    r->hold = LD_HOLD_INFERENCES;
    r->active = 1;
    return 0;
}

static void ld_mww_close(struct ld_mww *r) {
    if (!r->active) return;
    free(r->ring);
    free(r->win);
    mww_features_free(&r->fe);
    mww_model_free(r->model);
    memset(r, 0, sizeof(*r));
}

static void ld_mww_reset(struct ld_mww *r) {
    if (!r->active) return;
    mww_features_reset(&r->fe);
    mww_model_reset(r->model);
    r->frames = 0;
    r->win_pos = 0;
    r->win_fill = 0;
    r->hold = LD_HOLD_INFERENCES;
}

static int ld_mww_feed(struct ld_mww *r, const int16_t *s, size_t n) {
    if (!r->active) return -1;
    size_t pos = 0;
    while (pos < n) {
        int done = 0;
        uint16_t feat[MWW_CHANNELS];
        size_t used = mww_features_run(&r->fe, s + pos, n - pos, feat, &done);
        pos += used;
        if (!done) continue;
        memcpy(r->ring + (size_t)r->frames * MWW_CHANNELS, feat, MWW_CHANNELS * sizeof(uint16_t));
        r->frames++;
        if (r->frames < r->stride) continue;
        r->frames = 0;
        int p = mww_model_run(r->model, r->ring);
        if (p < 0) continue;
        r->win[r->win_pos] = p;
        r->win_pos = (r->win_pos + 1) % r->window;
        if (r->win_fill < r->window) r->win_fill++;
        if (r->hold > 0) { r->hold--; continue; }
        if (r->win_fill < r->window) continue;
        int sum = 0;
        for (int i = 0; i < r->window; i++) sum += r->win[i];
        int mean = sum / r->window;
        if (mean > r->cutoff_256) {
            ld_mww_reset(r);
            return mean;
        }
    }
    return -1;
}

/* ============================================================================
 * Dual-mode local DSP context
 * ============================================================================ */

struct local_dsp_ctx {
    struct local_dsp_config cfg;
    int state_active; /* 0 = WAIT_WAKE, 1 = ACTIVE */
    int aec_bypassed;
    int has_pbfdaf_init;

    /* 8-channel 2nd-order Butterworth HPF (DF2T) */
    float hpf_z1[8];
    float hpf_z2[8];

    /* PBFDAF + pre-warmed initial weights */
    struct ld_pbfdaf aecs[7];
    float w_init_re[7][LOCAL_DSP_N_PARTS][LOCAL_DSP_N_BINS];
    float w_init_im[7][LOCAL_DSP_N_PARTS][LOCAL_DSP_N_BINS];

    /* 6-beam beamformer + silent-path 4th-order 180 Hz HPF + smooth beam crossfade */
    struct ld_beamformer bf;
    struct ld_hpf4 sil_hpf;
    struct ld_hpf4 wake_hpf[3];
    int prev_sil_beam;

    /* Optional DTLN-aec model & state */
    struct dtln_model *dtln_m;
    struct dtln_state *dtln_s;

    /* 3-beam WAIT_WAKE AGCs, KWS, preroll */
    struct ld_agc wake_agcs[3];
    struct ld_mww wake_mww[3];
    struct sherpa_kws *sherpa;
    int sherpa_beams; /* 1 or 3 */
    int16_t wake_preroll[3][LD_PREROLL_HOPS][LOCAL_DSP_HOP];
    uint32_t preroll_idx;
    uint32_t preroll_count;

    /* ACTIVE AGC + optional wake-barge-in KWS during playback */
    struct ld_agc active_agc;
    struct ld_mww barge_mww;

    /* Telemetry & state machine */
    uint64_t hops;
    uint64_t last_log_hop;
    int64_t last_pb_log_hop;
    int64_t last_barge_hop;
    int last_beam;
    int ref_hold_hops;
    int ref_active_hops;
    float echo_floor;
    int barge_streak;
    double total_ms;
    double max_ms;
};

static void emit_err_line(struct local_dsp_ctx *ctx, const char *line) {
    if (ctx->cfg.err_fd < 0) return;
    (void)fd_write_all(ctx->cfg.err_fd, line, strlen(line));
}

struct local_dsp_ctx *local_dsp_create(const struct local_dsp_config *cfg) {
    struct local_dsp_ctx *ctx = calloc(1, sizeof(*ctx));
    if (!ctx) return NULL;
    ctx->cfg = *cfg;
    ctx->state_active = cfg->wake_mode ? 0 : 1;
    ctx->aec_bypassed = 1;
    ctx->last_beam = -1;
    ctx->prev_sil_beam = -1;
    ctx->last_barge_hop = -1000;
    ctx->last_pb_log_hop = -100;
    ctx->echo_floor = 80.0f;

    dtln_fft512_init();
    for (int c = 0; c < 7; c++) ld_pbfdaf_init(&ctx->aecs[c]);
    const char *bf_env = getenv("MAYPHUS_BF_MODE");
    int use_mvdr = (bf_env && strcmp(bf_env, "mvdr") == 0);
    ld_bf_init(&ctx->bf, use_mvdr);
    fprintf(stderr, "[local-dsp] beamformer=%s\n", use_mvdr ? "mvdr" : "ds");
    ld_agc_init(&ctx->active_agc);
    for (int i = 0; i < 3; i++) ld_agc_init(&ctx->wake_agcs[i]);

    char msg[256];
    if (cfg->pbfdaf_w_path && cfg->pbfdaf_w_path[0] &&
        strcmp(cfg->pbfdaf_w_path, "none") != 0) {
        if (load_pbfdaf_weights(cfg->pbfdaf_w_path, ctx->w_init_re, ctx->w_init_im) == 0) {
            ctx->has_pbfdaf_init = 1;
            for (int c = 0; c < 7; c++) {
                memcpy(ctx->aecs[c].W_re, ctx->w_init_re[c], sizeof(ctx->w_init_re[c]));
                memcpy(ctx->aecs[c].W_im, ctx->w_init_im[c], sizeof(ctx->w_init_im[c]));
            }
            snprintf(msg, sizeof(msg), "[local-dsp] loaded pre-warmed PBFDAF weights: %s\n",
                     cfg->pbfdaf_w_path);
            emit_err_line(ctx, msg);
        } else {
            snprintf(msg, sizeof(msg), "[local-dsp] warning: failed to load PBFDAF weights %s (using zero init)\n",
                     cfg->pbfdaf_w_path);
            emit_err_line(ctx, msg);
        }
    }

    if (cfg->dtln_path && cfg->dtln_path[0] && strcmp(cfg->dtln_path, "none") != 0) {
        char err[160];
        ctx->dtln_m = dtln_model_load(cfg->dtln_path, err, sizeof(err));
        if (ctx->dtln_m) {
            int threads = cfg->dtln_threads;
            if (threads < 1) threads = 1;
            if (threads > 4) threads = 4;
            ctx->dtln_s = dtln_state_create(ctx->dtln_m, threads);
            snprintf(msg, sizeof(msg),
                     "[local-dsp] loaded DTLN-aec H=%u E=%u threads=%d from %s\n",
                     ctx->dtln_m->hidden_h, ctx->dtln_m->enc_dim, threads, cfg->dtln_path);
            emit_err_line(ctx, msg);
        } else {
            snprintf(msg, sizeof(msg), "[local-dsp] warning: DTLN-aec disabled (%s)\n", err);
            emit_err_line(ctx, msg);
        }
    }

    if (cfg->sherpa_model_dir && cfg->sherpa_model_dir[0] &&
        strcmp(cfg->sherpa_model_dir, "none") != 0) {
        struct sherpa_kws_config skcfg;
        memset(&skcfg, 0, sizeof(skcfg));
        skcfg.lib_dir = cfg->sherpa_lib_dir;
        skcfg.model_dir = cfg->sherpa_model_dir;
        skcfg.keywords_file = cfg->sherpa_keywords_file;
        skcfg.keywords_buf = cfg->sherpa_keywords_buf;
        skcfg.keywords_score = cfg->sherpa_score > 0.0f ? cfg->sherpa_score : 2.0f;
        skcfg.keywords_threshold = cfg->sherpa_thr > 0.0f ? cfg->sherpa_thr : 0.15f;
        skcfg.num_threads = cfg->sherpa_threads >= 2 ? 2 : 1;
        skcfg.num_streams = (cfg->sherpa_beams == 1) ? 1 : 3;
        char serr[220];
        ctx->sherpa = sherpa_kws_open(&skcfg, serr, sizeof(serr));
        if (ctx->sherpa) {
            ctx->sherpa_beams = skcfg.num_streams;
            snprintf(msg, sizeof(msg),
                     "[local-dsp] sherpa-onnx KWS ready (beams=%d threads=%d score=%.2f thr=%.2f model=%s)\n",
                     ctx->sherpa_beams, skcfg.num_threads, skcfg.keywords_score,
                     skcfg.keywords_threshold, cfg->sherpa_model_dir);
            emit_err_line(ctx, msg);
        } else {
            snprintf(msg, sizeof(msg),
                     "[local-dsp] warning: sherpa-onnx KWS unavailable (%s); falling back to microWakeWord\n",
                     serr);
            emit_err_line(ctx, msg);
        }
    }

    if (!ctx->sherpa) {
        if (cfg->wake_model && cfg->wake_model[0] && access(cfg->wake_model, R_OK) == 0) {
            size_t mlen = 0;
            uint8_t *mbuf = ld_read_file(cfg->wake_model, &mlen);
            if (mbuf) {
                int ok_wake = 1;
                for (int i = 0; i < 3; i++) {
                    if (ld_mww_open_mem(&ctx->wake_mww[i], mbuf, mlen,
                                        cfg->wake_cutoff, cfg->wake_window) != 0) {
                        ok_wake = 0;
                        break;
                    }
                }
                /* Reuse a 4th lightweight microWakeWord instance for wake-barge-in during playback. */
                float barge_cut = cfg->wake_cutoff + 0.04f;
                if (barge_cut > 0.92f) barge_cut = 0.92f;
                (void)ld_mww_open_mem(&ctx->barge_mww, mbuf, mlen, barge_cut, cfg->wake_window);
                free(mbuf);
                snprintf(msg, sizeof(msg),
                         "[local-dsp] 3-beam microWakeWord %s (model=%s cutoff=%.2f window=%d)\n",
                         ok_wake ? "ready" : "partial-fail", cfg->wake_model,
                         cfg->wake_cutoff, cfg->wake_window);
                emit_err_line(ctx, msg);
            }
        } else if (cfg->wake_mode) {
            snprintf(msg, sizeof(msg), "[local-dsp] warning: wake_mode=1 but wake model missing: %s\n",
                     cfg->wake_model ? cfg->wake_model : "(null)");
            emit_err_line(ctx, msg);
        }
    }

    return ctx;
}

void local_dsp_free(struct local_dsp_ctx *ctx) {
    if (!ctx) return;
    if (ctx->sherpa) {
        sherpa_kws_close(ctx->sherpa);
        ctx->sherpa = NULL;
    }
    for (int i = 0; i < 3; i++) ld_mww_close(&ctx->wake_mww[i]);
    ld_mww_close(&ctx->barge_mww);
    dtln_state_free(ctx->dtln_s);
    dtln_model_free(ctx->dtln_m);
    free(ctx);
}

static void select_silent_beam(struct local_dsp_ctx *ctx,
                               const float beams[LOCAL_DSP_NUM_BEAMS][LOCAL_DSP_HOP],
                               int best_beam, float out[LOCAL_DSP_HOP]) {
    memcpy(out, beams[best_beam], LOCAL_DSP_HOP * sizeof(float));
    if (ctx->prev_sil_beam >= 0 && ctx->prev_sil_beam != best_beam) {
        const float *prev = beams[ctx->prev_sil_beam];
        const float *curr = beams[best_beam];
        for (uint32_t i = 0; i < 32u; i++) {
            float w = (float)i * (1.0f / 32.0f);
            out[i] = prev[i] * (1.0f - w) + curr[i] * w;
        }
    }
    ctx->prev_sil_beam = best_beam;
}

static void restore_pbfdaf_if_bad(struct local_dsp_ctx *ctx) {
    for (int c = 0; c < 7; c++) {
        if (!ld_pbfdaf_is_finite(&ctx->aecs[c])) {
            if (ctx->has_pbfdaf_init) {
                memcpy(ctx->aecs[c].W_re, ctx->w_init_re[c], sizeof(ctx->w_init_re[c]));
                memcpy(ctx->aecs[c].W_im, ctx->w_init_im[c], sizeof(ctx->w_init_im[c]));
            } else {
                memset(ctx->aecs[c].W_re, 0, sizeof(ctx->aecs[c].W_re));
                memset(ctx->aecs[c].W_im, 0, sizeof(ctx->aecs[c].W_im));
            }
        }
        ld_pbfdaf_reset_buffers(&ctx->aecs[c]);
    }
}

int local_dsp_process_hop(struct local_dsp_ctx *ctx, const uint8_t raw_hop[LOCAL_DSP_HOP_BYTES]) {
    double t0 = now_ms();

    float data[LOCAL_DSP_HOP][8];
    unpack_s24_3le_8ch(raw_hop, data);

    /* Exact DF2T 2nd-order 80 Hz Butterworth highpass (zi = 0 initially) */
    float filt[LOCAL_DSP_HOP][8];
    double ref_sq = 0.0;
    for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) {
        for (uint32_t c = 0; c < 8u; c++) {
            float x = data[i][c];
            float y = g_sos_b0 * x + ctx->hpf_z1[c];
            ctx->hpf_z1[c] = g_sos_b1 * x - g_sos_a1 * y + ctx->hpf_z2[c];
            ctx->hpf_z2[c] = g_sos_b2 * x - g_sos_a2 * y;
            filt[i][c] = y;
        }
        double r = (double)filt[i][7];
        ref_sq += r * r;
    }

    float ref_rms = (float)sqrt(ref_sq / (double)LOCAL_DSP_HOP);
    float ref_dbfs = 20.0f * log10f(ref_rms > 1e-9f ? ref_rms : 1e-9f);

    if (ref_dbfs > -48.0f) {
        ctx->ref_hold_hops = 10; /* 160 ms reverb tail */
    } else if (ctx->ref_hold_hops > 0) {
        ctx->ref_hold_hops--;
    }
    int ref_playing = ctx->ref_hold_hops > 0;

    float beams[LOCAL_DSP_NUM_BEAMS][LOCAL_DSP_HOP];
    int best_beam = 0;
    int best_deg = 330;
    float out_rms = 0.0f;
    char msg[200];

    if (!ctx->state_active && !ref_playing) {
        /* Silent WAIT_WAKE: zero PBFDAF / DTLN-aec CPU, 3-beam 360-deg microWakeWord */
        ctx->aec_bypassed = 1;
        float mics7[LOCAL_DSP_HOP][7];
        for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) {
            memcpy(mics7[i], filt[i], 7u * sizeof(float));
        }
        ld_bf_process_all(&ctx->bf, mics7, beams, &best_beam, &best_deg);

        int hit_idx = -1;
        int hit_beam = 0;
        int hit_mean = -1;
        char hit_kw[64];
        hit_kw[0] = '\0';

        if (ctx->sherpa && ctx->sherpa_beams == 1) {
            int16_t *slot = ctx->wake_preroll[0][ctx->preroll_idx];
            float sel_beam[LOCAL_DSP_HOP];
            float hp_beam[LOCAL_DSP_HOP];
            select_silent_beam(ctx, beams, best_beam, sel_beam);
            ld_hpf4_process(&ctx->sil_hpf, sel_beam, hp_beam);
            ld_agc_process_i16(&ctx->active_agc, hp_beam, slot);
            out_rms = rms_i16(slot, LOCAL_DSP_HOP);
            if (sherpa_kws_feed_i16(ctx->sherpa, 0, slot, LOCAL_DSP_HOP, hit_kw, sizeof(hit_kw))) {
                hit_idx = 0;
                hit_beam = best_beam;
                hit_mean = 250;
            }
        } else {
            for (int wi = 0; wi < 3; wi++) {
                int b = g_wake_beams[wi];
                int16_t *slot = ctx->wake_preroll[wi][ctx->preroll_idx];
                float hp_beam[LOCAL_DSP_HOP];
                ld_hpf4_process(&ctx->wake_hpf[wi], beams[b], hp_beam);
                ld_agc_process_i16(&ctx->wake_agcs[wi], hp_beam, slot);
                if (b == best_beam || (best_beam != 0 && best_beam != 2 && best_beam != 4 && wi == 0)) {
                    out_rms = rms_i16(slot, LOCAL_DSP_HOP);
                }
                if (ctx->sherpa) {
                    if (hit_idx < 0 &&
                        sherpa_kws_feed_i16(ctx->sherpa, wi, slot, LOCAL_DSP_HOP, hit_kw, sizeof(hit_kw))) {
                        hit_idx = wi;
                        hit_beam = b;
                        hit_mean = 250;
                    }
                } else if (ctx->wake_mww[wi].active) {
                    int m = ld_mww_feed(&ctx->wake_mww[wi], slot, LOCAL_DSP_HOP);
                    if (m >= 0 && hit_idx < 0) {
                        hit_idx = wi;
                        hit_beam = b;
                        hit_mean = m;
                    }
                }
            }
        }
        ctx->preroll_idx = (ctx->preroll_idx + 1u) % LD_PREROLL_HOPS;
        if (ctx->preroll_count < LD_PREROLL_HOPS) ctx->preroll_count++;

        if (hit_idx >= 0) {
            if (!(ctx->sherpa && ctx->sherpa_beams == 1)) {
                ctx->active_agc.gain = ctx->wake_agcs[hit_idx].gain;
                ctx->active_agc.noise_rms = ctx->wake_agcs[hit_idx].noise_rms;
            }
            if (hit_kw[0]) {
                snprintf(msg, sizeof(msg), "WAKE %d beam=%d deg=%d kw=%s\n",
                         hit_mean, hit_beam, g_beam_deg[hit_beam], hit_kw);
            } else {
                snprintf(msg, sizeof(msg), "WAKE %d beam=%d deg=%d\n",
                         hit_mean, hit_beam, g_beam_deg[hit_beam]);
            }
            emit_err_line(ctx, msg);

            uint32_t start = (ctx->preroll_idx + LD_PREROLL_HOPS - ctx->preroll_count) % LD_PREROLL_HOPS;
            for (uint32_t h = 0; h < ctx->preroll_count; h++) {
                const int16_t *p = ctx->wake_preroll[hit_idx][(start + h) % LD_PREROLL_HOPS];
                if (fd_write_all(ctx->cfg.out_fd, p, LOCAL_DSP_HOP * sizeof(int16_t)) != 0) {
                    return -1;
                }
            }
            ctx->preroll_count = 0;
            ctx->preroll_idx = 0;
            ctx->state_active = 1;
            ctx->last_beam = hit_beam;
        }
    } else {
        int16_t pcm_i16[LOCAL_DSP_HOP];
        if (!ref_playing) {
            /* Silent ACTIVE: bypass PBFDAF + DTLN-aec so soft/far-field voices stay crisp */
            ctx->aec_bypassed = 1;
            float mics7[LOCAL_DSP_HOP][7];
            for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) {
                memcpy(mics7[i], filt[i], 7u * sizeof(float));
            }
            ld_bf_process_all(&ctx->bf, mics7, beams, &best_beam, &best_deg);
            float sel_beam[LOCAL_DSP_HOP];
            float hp_beam[LOCAL_DSP_HOP];
            select_silent_beam(ctx, beams, best_beam, sel_beam);
            ld_hpf4_process(&ctx->sil_hpf, sel_beam, hp_beam);
            ld_agc_process_i16(&ctx->active_agc, hp_beam, pcm_i16);
        } else {
            /* Playback active: 7-ch PBFDAF -> 6-beam BF -> DTLN-aec -> +24 dB soft limiter */
            ctx->prev_sil_beam = -1;
            if (ctx->aec_bypassed) {
                ctx->aec_bypassed = 0;
                restore_pbfdaf_if_bad(ctx);
                if (ctx->dtln_s) dtln_state_reset(ctx->dtln_s);
            }
            float clean_7[LOCAL_DSP_HOP][7];
            ld_pbfdaf_process_7ch(ctx->aecs, filt, clean_7);
            ld_bf_process_all(&ctx->bf, clean_7, beams, &best_beam, &best_deg);
            float ref_hop[LOCAL_DSP_HOP];
            for (uint32_t i = 0; i < LOCAL_DSP_HOP; i++) ref_hop[i] = filt[i][7];
            if (ctx->dtln_m && ctx->dtln_s) {
                float dtln_out[LOCAL_DSP_HOP];
                dtln_process_256(ctx->dtln_m, ctx->dtln_s, beams[best_beam], ref_hop, dtln_out);
                soft_limit_i16(dtln_out, pcm_i16, LOCAL_DSP_HOP, LD_PLAYBACK_GAIN);
            } else {
                soft_limit_i16(beams[best_beam], pcm_i16, LOCAL_DSP_HOP, LD_PLAYBACK_GAIN);
            }
        }

        out_rms = rms_i16(pcm_i16, LOCAL_DSP_HOP);

        int wake_hit = -1;
        if (ref_playing && ctx->barge_mww.active) {
            wake_hit = ld_mww_feed(&ctx->barge_mww, pcm_i16, LOCAL_DSP_HOP);
        }

        if (!ctx->state_active) {
            /* WAIT_WAKE while speaker is playing (rare: e.g. earcon/notification) */
            if (wake_hit >= 0) {
                snprintf(msg, sizeof(msg), "WAKE %d beam=%d deg=%d\n",
                         wake_hit, best_beam, best_deg);
                emit_err_line(ctx, msg);
                if (fd_write_all(ctx->cfg.out_fd, pcm_i16, sizeof(pcm_i16)) != 0) return -1;
                ctx->state_active = 1;
                ctx->last_beam = best_beam;
            }
        } else {
            if (fd_write_all(ctx->cfg.out_fd, pcm_i16, sizeof(pcm_i16)) != 0) return -1;
            if (best_beam != ctx->last_beam && out_rms > 250.0f) {
                ctx->last_beam = best_beam;
                snprintf(msg, sizeof(msg), "DOA beam=%d deg=%d\n", best_beam, best_deg);
                emit_err_line(ctx, msg);
            }
            if (ref_playing) {
                ctx->ref_active_hops++;
                if ((int64_t)ctx->hops - ctx->last_pb_log_hop >= 125) {
                    ctx->last_pb_log_hop = (int64_t)ctx->hops;
                    snprintf(msg, sizeof(msg),
                             "[local-dsp] pb_telem t=%.2fs out_rms=%.0f floor=%.0f ref=%.1fdBFS streak=%d\n",
                             (double)ctx->hops * 0.016, out_rms, ctx->echo_floor, ref_dbfs, ctx->barge_streak);
                    emit_err_line(ctx, msg);
                }
                if (wake_hit >= 0 && ((int64_t)ctx->hops - ctx->last_barge_hop) >= 94) {
                    snprintf(msg, sizeof(msg), "BARGE_IN voice\n");
                    emit_err_line(ctx, msg);
                    ctx->last_barge_hop = (int64_t)ctx->hops;
                    ctx->barge_streak = 0;
                } else if (ctx->ref_active_hops > 22) {
                    float thr = ctx->echo_floor * 4.0f;
                    if (thr < 300.0f) thr = 300.0f;
                    if (out_rms > thr) {
                        ctx->barge_streak++;
                        if (ctx->barge_streak >= 6 && ((int64_t)ctx->hops - ctx->last_barge_hop) >= 94) {
                            snprintf(msg, sizeof(msg),
                                     "[local-dsp] BARGE_IN voice out_rms=%.0f floor=%.0f thr=%.0f ref=%.1fdBFS t=%.2fs\n",
                                     out_rms, ctx->echo_floor, thr, ref_dbfs, (double)ctx->hops * 0.016);
                            emit_err_line(ctx, msg);
                            emit_err_line(ctx, "BARGE_IN voice\n");
                            ctx->last_barge_hop = (int64_t)ctx->hops;
                            ctx->barge_streak = 0;
                        }
                    } else {
                        ctx->barge_streak = 0;
                        if (out_rms < ctx->echo_floor) {
                            ctx->echo_floor = 0.94f * ctx->echo_floor + 0.06f * out_rms;
                        } else if (out_rms < 140.0f) {
                            ctx->echo_floor = 0.995f * ctx->echo_floor + 0.005f * out_rms;
                        }
                        if (ctx->echo_floor < 35.0f) ctx->echo_floor = 35.0f;
                        if (ctx->echo_floor > 120.0f) ctx->echo_floor = 120.0f;
                    }
                }
            } else {
                ctx->ref_active_hops = 0;
                ctx->barge_streak = 0;
            }
        }
    }

    double dt_ms = now_ms() - t0;
    ctx->hops++;
    ctx->total_ms += dt_ms;
    if (dt_ms > ctx->max_ms) ctx->max_ms = dt_ms;
    if (ctx->hops - ctx->last_log_hop >= 1875u) {
        ctx->last_log_hop = ctx->hops;
        snprintf(msg, sizeof(msg),
                 "[local-dsp] stats state=%s hops=%llu avg_ms=%.2f max_ms=%.2f gain=%.1fx out_rms=%.0f ref=%.1fdBFS\n",
                 ctx->state_active ? "ACTIVE" : "WAIT_WAKE",
                 (unsigned long long)ctx->hops,
                 ctx->total_ms / (double)ctx->hops, ctx->max_ms,
                 ctx->active_agc.gain, out_rms, ref_dbfs);
        emit_err_line(ctx, msg);
    }
    return 0;
}

/* ============================================================================
 * Offline benchmark & parity dumper (called by `mayphus-echo-audio bench-dsp`)
 * ============================================================================ */

int local_dsp_bench(const char *raw_path, const char *dtln_path,
                    const char *pbfdaf_w_path, int threads,
                    const char *out_pcm_path) {
    FILE *fin = fopen(raw_path, "rb");
    if (!fin) {
        fprintf(stderr, "bench-dsp: cannot open %s\n", raw_path);
        return 1;
    }
    FILE *fout = NULL;
    if (out_pcm_path && out_pcm_path[0]) {
        fout = fopen(out_pcm_path, "wb");
        if (!fout) {
            fprintf(stderr, "bench-dsp: cannot open output %s\n", out_pcm_path);
            fclose(fin);
            return 1;
        }
    }

    struct local_dsp_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    const char *bw_env = getenv("MAYPHUS_BENCH_WAKE");
    cfg.wake_mode = (bw_env && strcmp(bw_env, "1") == 0) ? 1 : 0;
    cfg.dtln_path = dtln_path;
    cfg.pbfdaf_w_path = pbfdaf_w_path;
    cfg.dtln_threads = threads;
    if (cfg.wake_mode) {
        cfg.sherpa_lib_dir = getenv("MAYPHUS_SHERPA_LIB_DIR");
        cfg.sherpa_model_dir = getenv("MAYPHUS_SHERPA_KWS_DIR");
        cfg.sherpa_keywords_file = getenv("MAYPHUS_SHERPA_KEYWORDS_FILE");
        cfg.sherpa_keywords_buf = getenv("MAYPHUS_SHERPA_KEYWORDS");
        const char *sc = getenv("MAYPHUS_SHERPA_SCORE");
        const char *th = getenv("MAYPHUS_SHERPA_THR");
        const char *st = getenv("MAYPHUS_SHERPA_THREADS");
        const char *sb = getenv("MAYPHUS_SHERPA_BEAMS");
        cfg.sherpa_score = (sc && sc[0]) ? (float)atof(sc) : 2.0f;
        cfg.sherpa_thr = (th && th[0]) ? (float)atof(th) : 0.15f;
        cfg.sherpa_threads = (st && st[0]) ? atoi(st) : 1;
        cfg.sherpa_beams = (sb && sb[0]) ? atoi(sb) : 3;
    }
    cfg.out_fd = fout ? fileno(fout) : -1;
    cfg.err_fd = STDERR_FILENO;

    struct local_dsp_ctx *ctx = local_dsp_create(&cfg);
    if (!ctx) {
        if (fout) fclose(fout);
        fclose(fin);
        return 1;
    }

    uint8_t hop[LOCAL_DSP_HOP_BYTES];
    double pb_total_ms = 0.0, pb_max_ms = 0.0;
    uint64_t pb_hops = 0;
    double sil_total_ms = 0.0, sil_max_ms = 0.0;
    uint64_t sil_hops = 0;

    while (fread(hop, 1, sizeof(hop), fin) == sizeof(hop)) {
        int was_bypass = ctx->aec_bypassed;
        double t0 = now_ms();
        if (local_dsp_process_hop(ctx, hop) != 0) break;
        double dt = now_ms() - t0;
        if (!ctx->aec_bypassed || !was_bypass) {
            pb_total_ms += dt;
            if (dt > pb_max_ms) pb_max_ms = dt;
            pb_hops++;
        } else {
            sil_total_ms += dt;
            if (dt > sil_max_ms) sil_max_ms = dt;
            sil_hops++;
        }
    }

    fprintf(stderr,
            "BENCH RESULT dtln=%s threads=%d hops=%llu | "
            "silent: %llu hops avg=%.2fms max=%.2fms | "
            "playback(PBFDAF+BF+DTLN): %llu hops avg=%.2fms max=%.2fms (budget=16.00ms)\n",
            dtln_path ? dtln_path : "none", threads,
            (unsigned long long)ctx->hops,
            (unsigned long long)sil_hops, sil_hops ? (sil_total_ms / (double)sil_hops) : 0.0, sil_max_ms,
            (unsigned long long)pb_hops, pb_hops ? (pb_total_ms / (double)pb_hops) : 0.0, pb_max_ms);

    local_dsp_free(ctx);
    if (fout) fclose(fout);
    fclose(fin);
    return 0;
}
