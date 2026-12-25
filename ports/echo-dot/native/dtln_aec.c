#define _GNU_SOURCE
#include "dtln_aec.h"

#include <math.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if defined(__ARM_NEON)
#include <arm_neon.h>
#endif

#ifndef M_PI
#define M_PI 3.14159265358979323846
#endif

#define DTLN_MAX_WORKERS 3 /* caller + up to 3 workers = up to 4 threads */
#define DTLN_SPIN_ITERS  400

/* ============================================================================
 * Half-size real 512-pt FFT / RFFT / IRFFT via 256-pt radix-2 complex FFT
 * (Exact match to numpy.fft.rfft / irfft, ~2x faster than 512-pt complex FFT)
 * ============================================================================ */

static int g_fft512_ready = 0;
static uint8_t g_bitrev256[256];
static float g_cos512[256];
static float g_sin512[256];
/* Stage-specific contiguous twiddle tables for cache-friendly NEON butterflies */
static float g_tw256_re[256];
static float g_tw256_im[256];
static uint32_t g_tw256_off[9];

void dtln_fft512_init(void) {
    if (g_fft512_ready) return;
    for (uint32_t i = 0; i < 256u; i++) {
        uint32_t x = i;
        uint32_t r = 0;
        for (int b = 0; b < 8; b++) {
            r = (r << 1) | (x & 1u);
            x >>= 1;
        }
        g_bitrev256[i] = (uint8_t)r;
    }
    for (uint32_t i = 0; i < 256u; i++) {
        double ang = -2.0 * M_PI * (double)i / 512.0;
        g_cos512[i] = (float)cos(ang);
        g_sin512[i] = (float)sin(ang);
    }
    uint32_t off = 0;
    for (uint32_t stage = 1u; stage <= 8u; stage++) {
        uint32_t len = 1u << stage;
        uint32_t half = len >> 1;
        g_tw256_off[stage] = off;
        for (uint32_t k = 0; k < half; k++) {
            double ang = -2.0 * M_PI * (double)k / (double)len;
            g_tw256_re[off + k] = (float)cos(ang);
            g_tw256_im[off + k] = (float)sin(ang);
        }
        off += half;
    }
    g_fft512_ready = 1;
}

static void fft256_complex(float re[256], float im[256]) {
    dtln_fft512_init();
    for (uint32_t i = 0; i < 256u; i++) {
        uint32_t j = g_bitrev256[i];
        if (i < j) {
            float tr = re[i]; re[i] = re[j]; re[j] = tr;
            float ti = im[i]; im[i] = im[j]; im[j] = ti;
        }
    }
    /* Stage 1 (len=2, half=1, tw=1) */
    for (uint32_t s = 0; s < 256u; s += 2u) {
        float ar = re[s], ai = im[s];
        float br = re[s + 1u], bi = im[s + 1u];
        re[s] = ar + br; im[s] = ai + bi;
        re[s + 1u] = ar - br; im[s + 1u] = ai - bi;
    }
    /* Stage 2 (len=4, half=2, tw=1, -j) */
    for (uint32_t s = 0; s < 256u; s += 4u) {
        float ar = re[s], ai = im[s];
        float br = re[s + 2u], bi = im[s + 2u];
        re[s] = ar + br; im[s] = ai + bi;
        re[s + 2u] = ar - br; im[s + 2u] = ai - bi;

        ar = re[s + 1u]; ai = im[s + 1u];
        br = im[s + 3u]; bi = -re[s + 3u];
        re[s + 1u] = ar + br; im[s + 1u] = ai + bi;
        re[s + 3u] = ar - br; im[s + 3u] = ai - bi;
    }
    /* Stage 3 (len=8, half=4) */
    {
        const float *twr = g_tw256_re + g_tw256_off[3];
        const float *twi = g_tw256_im + g_tw256_off[3];
#if defined(__ARM_NEON)
        float32x4_t wr = vld1q_f32(twr);
        float32x4_t wi = vld1q_f32(twi);
        for (uint32_t s = 0; s < 256u; s += 8u) {
            float32x4_t ar = vld1q_f32(re + s);
            float32x4_t ai = vld1q_f32(im + s);
            float32x4_t br = vld1q_f32(re + s + 4u);
            float32x4_t bi = vld1q_f32(im + s + 4u);
            float32x4_t tr = vmlsq_f32(vmulq_f32(wr, br), wi, bi);
            float32x4_t ti = vmlaq_f32(vmulq_f32(wr, bi), wi, br);
            vst1q_f32(re + s, vaddq_f32(ar, tr));
            vst1q_f32(im + s, vaddq_f32(ai, ti));
            vst1q_f32(re + s + 4u, vsubq_f32(ar, tr));
            vst1q_f32(im + s + 4u, vsubq_f32(ai, ti));
        }
#else
        for (uint32_t s = 0; s < 256u; s += 8u) {
            for (uint32_t k = 0; k < 4u; k++) {
                float wr = twr[k], wi = twi[k];
                uint32_t a = s + k, b = a + 4u;
                float tr = wr * re[b] - wi * im[b];
                float ti = wr * im[b] + wi * re[b];
                re[b] = re[a] - tr; im[b] = im[a] - ti;
                re[a] += tr; im[a] += ti;
            }
        }
#endif
    }
    /* Stages 4..8 (len=16..256, half=8..128) */
    for (uint32_t stage = 4u; stage <= 8u; stage++) {
        uint32_t len = 1u << stage;
        uint32_t half = len >> 1;
        const float *twr = g_tw256_re + g_tw256_off[stage];
        const float *twi = g_tw256_im + g_tw256_off[stage];
        for (uint32_t s = 0; s < 256u; s += len) {
#if defined(__ARM_NEON)
            for (uint32_t k = 0; k < half; k += 4u) {
                float32x4_t wr = vld1q_f32(twr + k);
                float32x4_t wi = vld1q_f32(twi + k);
                float32x4_t ar = vld1q_f32(re + s + k);
                float32x4_t ai = vld1q_f32(im + s + k);
                float32x4_t br = vld1q_f32(re + s + k + half);
                float32x4_t bi = vld1q_f32(im + s + k + half);
                float32x4_t tr = vmlsq_f32(vmulq_f32(wr, br), wi, bi);
                float32x4_t ti = vmlaq_f32(vmulq_f32(wr, bi), wi, br);
                vst1q_f32(re + s + k, vaddq_f32(ar, tr));
                vst1q_f32(im + s + k, vaddq_f32(ai, ti));
                vst1q_f32(re + s + k + half, vsubq_f32(ar, tr));
                vst1q_f32(im + s + k + half, vsubq_f32(ai, ti));
            }
#else
            for (uint32_t k = 0; k < half; k++) {
                float wr = twr[k], wi = twi[k];
                uint32_t a = s + k, b = a + half;
                float tr = wr * re[b] - wi * im[b];
                float ti = wr * im[b] + wi * re[b];
                re[b] = re[a] - tr; im[b] = im[a] - ti;
                re[a] += tr; im[a] += ti;
            }
#endif
        }
    }
}

void dtln_rfft512(const float in[512], float re_out[257], float im_out[257]) {
    float zr[256];
    float zi[256];
    for (uint32_t k = 0; k < 256u; k++) {
        zr[k] = in[2u * k];
        zi[k] = in[2u * k + 1u];
    }
    fft256_complex(zr, zi);

    re_out[0] = zr[0] + zi[0];
    im_out[0] = 0.0f;
    re_out[256] = zr[0] - zi[0];
    im_out[256] = 0.0f;
    for (uint32_t k = 1u; k < 256u; k++) {
        uint32_t m = 256u - k;
        float er = 0.5f * (zr[k] + zr[m]);
        float ei = 0.5f * (zi[k] - zi[m]);
        float or_ = 0.5f * (zi[k] + zi[m]);
        float oi = 0.5f * (zr[m] - zr[k]);
        float wr = g_cos512[k];
        float wi = g_sin512[k];
        re_out[k] = er + (wr * or_ - wi * oi);
        im_out[k] = ei + (wr * oi + wi * or_);
    }
}

void dtln_irfft512(const float re_in[257], const float im_in[257], float out[512]) {
    dtln_fft512_init();
    float zr[256];
    float zi[256];
    zr[0] = 0.5f * (re_in[0] + re_in[256]);
    zi[0] = -0.5f * (re_in[0] - re_in[256]); /* conjugated for forward FFT */
    for (uint32_t k = 1u; k < 256u; k++) {
        uint32_t m = 256u - k;
        float er = 0.5f * (re_in[k] + re_in[m]);
        float ei = 0.5f * (im_in[k] - im_in[m]);
        float dr = 0.5f * (re_in[k] - re_in[m]);
        float di = 0.5f * (im_in[k] + im_in[m]);
        float wr = g_cos512[k];
        float wi = g_sin512[k];
        float or_ = dr * wr + di * wi;
        float oi = di * wr - dr * wi;
        zr[k] = er - oi;
        zi[k] = -(ei + or_); /* conjugated for forward FFT */
    }
    fft256_complex(zr, zi);
    const float inv = 1.0f / 256.0f;
    for (uint32_t k = 0; k < 256u; k++) {
        out[2u * k] = zr[k] * inv;
        out[2u * k + 1u] = -zi[k] * inv;
    }
}

/* ============================================================================
 * Binary loader for DTLN v1
 * ============================================================================ */

static int read_exact_file(FILE *f, void *buf, size_t n) {
    return fread(buf, 1, n, f) == n ? 0 : -1;
}

static void *xcalloc_aligned(size_t n) {
    void *p = NULL;
    if (posix_memalign(&p, 16, n ? n : 16) != 0) return NULL;
    memset(p, 0, n ? n : 16);
    return p;
}

static int read_f32_vec(FILE *f, float **out, uint32_t len) {
    float *v = xcalloc_aligned((size_t)len * sizeof(float));
    if (!v) return -1;
    if (read_exact_file(f, v, (size_t)len * sizeof(float)) != 0) {
        free(v);
        return -1;
    }
    *out = v;
    return 0;
}

static int read_qmat(FILE *f, struct dtln_qmat *m, uint32_t rows, uint32_t cols) {
    uint32_t cols_pad = (cols + 15u) & ~15u;
    m->rows = rows;
    m->cols = cols;
    m->cols_pad = cols_pad;
    m->scale = xcalloc_aligned((size_t)rows * sizeof(float));
    m->q = xcalloc_aligned((size_t)rows * cols_pad);
    if (!m->scale || !m->q) {
        free(m->scale);
        free(m->q);
        m->scale = NULL;
        m->q = NULL;
        return -1;
    }
    if (read_exact_file(f, m->scale, (size_t)rows * sizeof(float)) != 0) {
        free(m->scale);
        free(m->q);
        m->scale = NULL;
        m->q = NULL;
        return -1;
    }
    for (uint32_t r = 0; r < rows; r++) {
        if (read_exact_file(f, m->q + (size_t)r * cols_pad, cols) != 0) {
            free(m->scale);
            free(m->q);
            m->scale = NULL;
            m->q = NULL;
            return -1;
        }
    }
    return 0;
}

static void free_qmat(struct dtln_qmat *m) {
    free(m->scale);
    free(m->q);
    m->scale = NULL;
    m->q = NULL;
}

struct dtln_model *dtln_model_load(const char *path, char *err, size_t errsz) {
    FILE *f = fopen(path, "rb");
    if (!f) {
        if (err && errsz) snprintf(err, errsz, "cannot open %s", path);
        return NULL;
    }

    uint8_t hdr[32];
    if (read_exact_file(f, hdr, sizeof(hdr)) != 0) {
        fclose(f);
        if (err && errsz) snprintf(err, errsz, "short header in %s", path);
        return NULL;
    }
    if (memcmp(hdr, "DTLN", 4) != 0) {
        fclose(f);
        if (err && errsz) snprintf(err, errsz, "bad magic in %s", path);
        return NULL;
    }

    uint32_t ver, H, E, bins;
    float eps1_log, eps1_ln, eps2_ln;
    memcpy(&ver, hdr + 4, 4);
    memcpy(&H, hdr + 8, 4);
    memcpy(&E, hdr + 12, 4);
    memcpy(&bins, hdr + 16, 4);
    memcpy(&eps1_log, hdr + 20, 4);
    memcpy(&eps1_ln, hdr + 24, 4);
    memcpy(&eps2_ln, hdr + 28, 4);

    if (ver != 1 || bins != DTLN_FFT_BINS || H == 0 || H > 1024 || E == 0 || E > 1024) {
        fclose(f);
        if (err && errsz) snprintf(err, errsz, "unsupported DTLN header ver=%u H=%u E=%u bins=%u", ver, H, E, bins);
        return NULL;
    }

    struct dtln_model *m = calloc(1, sizeof(*m));
    if (!m) {
        fclose(f);
        if (err && errsz) snprintf(err, errsz, "oom");
        return NULL;
    }
    m->hidden_h = H;
    m->enc_dim = E;
    m->fft_bins = bins;
    m->eps1_log = eps1_log;
    m->eps1_ln = eps1_ln;
    m->eps2_ln = eps2_ln;

    int rc = 0;
    rc |= read_f32_vec(f, &m->ln1_mic_g, bins);
    rc |= read_f32_vec(f, &m->ln1_mic_b, bins);
    rc |= read_f32_vec(f, &m->ln1_lpb_g, bins);
    rc |= read_f32_vec(f, &m->ln1_lpb_b, bins);
    rc |= read_f32_vec(f, &m->p1_l1_b, 4u * H);
    rc |= read_f32_vec(f, &m->p1_l2_b, 4u * H);
    rc |= read_f32_vec(f, &m->p1_out_b, bins);
    rc |= read_f32_vec(f, &m->p2_enc_b, E);
    rc |= read_f32_vec(f, &m->ln2_mic_g, E);
    rc |= read_f32_vec(f, &m->ln2_mic_b, E);
    rc |= read_f32_vec(f, &m->ln2_lpb_g, E);
    rc |= read_f32_vec(f, &m->ln2_lpb_b, E);
    rc |= read_f32_vec(f, &m->p2_l1_b, 4u * H);
    rc |= read_f32_vec(f, &m->p2_l2_b, 4u * H);
    rc |= read_f32_vec(f, &m->p2_mask_b, E);
    rc |= read_f32_vec(f, &m->p2_dec_b, DTLN_BLOCK_LEN);

    rc |= read_qmat(f, &m->p1_l1_wx, 4u * H, 2u * bins);
    rc |= read_qmat(f, &m->p1_l1_wh, 4u * H, H);
    rc |= read_qmat(f, &m->p1_l2_wx, 4u * H, H);
    rc |= read_qmat(f, &m->p1_l2_wh, 4u * H, H);
    rc |= read_qmat(f, &m->p1_out_w, bins, H);

    rc |= read_qmat(f, &m->p2_enc_w, E, DTLN_BLOCK_LEN);
    rc |= read_qmat(f, &m->p2_l1_wx, 4u * H, 2u * E);
    rc |= read_qmat(f, &m->p2_l1_wh, 4u * H, H);
    rc |= read_qmat(f, &m->p2_l2_wx, 4u * H, H);
    rc |= read_qmat(f, &m->p2_l2_wh, 4u * H, H);
    rc |= read_qmat(f, &m->p2_mask_w, E, H);
    rc |= read_qmat(f, &m->p2_dec_w, DTLN_BLOCK_LEN, E);

    fclose(f);
    if (rc != 0) {
        if (err && errsz) snprintf(err, errsz, "truncated or corrupt model %s", path);
        dtln_model_free(m);
        return NULL;
    }
    dtln_fft512_init();
    return m;
}

void dtln_model_free(struct dtln_model *m) {
    if (!m) return;
    free(m->ln1_mic_g); free(m->ln1_mic_b);
    free(m->ln1_lpb_g); free(m->ln1_lpb_b);
    free(m->p1_l1_b); free(m->p1_l2_b); free(m->p1_out_b);
    free(m->p2_enc_b);
    free(m->ln2_mic_g); free(m->ln2_mic_b);
    free(m->ln2_lpb_g); free(m->ln2_lpb_b);
    free(m->p2_l1_b); free(m->p2_l2_b); free(m->p2_mask_b); free(m->p2_dec_b);
    free_qmat(&m->p1_l1_wx); free_qmat(&m->p1_l1_wh);
    free_qmat(&m->p1_l2_wx); free_qmat(&m->p1_l2_wh);
    free_qmat(&m->p1_out_w);
    free_qmat(&m->p2_enc_w);
    free_qmat(&m->p2_l1_wx); free_qmat(&m->p2_l1_wh);
    free_qmat(&m->p2_l2_wx); free_qmat(&m->p2_l2_wh);
    free_qmat(&m->p2_mask_w);
    free_qmat(&m->p2_dec_w);
    free(m);
}

/* ============================================================================
 * Fast INT8 symmetric matvec (NEON 4-row unrolled + fused dual-matvec)
 * ============================================================================ */

struct matvec_task {
    const struct dtln_qmat *w1;
    const int8_t *xq1;
    float xs1;
    const struct dtln_qmat *w2; /* optional second matrix for fused LSTM */
    const int8_t *xq2;
    float xs2;
    const float *bias;
    float *out;
    uint32_t rows;
};

static inline void cpu_yield(void) {
#if defined(__arm__) || defined(__aarch64__)
    __asm__ volatile("yield" ::: "memory");
#elif defined(__x86_64__) || defined(__i386__)
    __asm__ volatile("pause" ::: "memory");
#endif
}

static float quantize_f32_to_i8(const float *x, uint32_t cols, uint32_t cols_pad, int8_t *xq) {
    float max_abs = 0.0f;
#if defined(__ARM_NEON)
    uint32_t c = 0;
    float32x4_t vmax = vdupq_n_f32(0.0f);
    for (; c + 4u <= cols; c += 4u) {
        float32x4_t v = vabsq_f32(vld1q_f32(x + c));
        vmax = vmaxq_f32(vmax, v);
    }
    float32x2_t m2 = vmax_f32(vget_low_f32(vmax), vget_high_f32(vmax));
    m2 = vpmax_f32(m2, m2);
    max_abs = vget_lane_f32(m2, 0);
    for (; c < cols; c++) {
        float a = fabsf(x[c]);
        if (a > max_abs) max_abs = a;
    }
#else
    for (uint32_t c = 0; c < cols; c++) {
        float a = fabsf(x[c]);
        if (a > max_abs) max_abs = a;
    }
#endif
    if (max_abs < 1e-12f) {
        memset(xq, 0, cols_pad);
        return 0.0f;
    }
    float inv = 127.0f / max_abs;
#if defined(__ARM_NEON)
    float32x4_t vinv = vdupq_n_f32(inv);
    float32x4_t vmin = vdupq_n_f32(-127.0f);
    float32x4_t vmaxc = vdupq_n_f32(127.0f);
    float32x4_t half = vdupq_n_f32(0.5f);
    float32x4_t nhalf = vdupq_n_f32(-0.5f);
    uint32_t i = 0;
    for (; i + 8u <= cols; i += 8u) {
        float32x4_t a0 = vmaxq_f32(vmin, vminq_f32(vmaxc, vmulq_f32(vld1q_f32(x + i), vinv)));
        float32x4_t a1 = vmaxq_f32(vmin, vminq_f32(vmaxc, vmulq_f32(vld1q_f32(x + i + 4u), vinv)));
        a0 = vaddq_f32(a0, vbslq_f32(vcgeq_f32(a0, vdupq_n_f32(0.0f)), half, nhalf));
        a1 = vaddq_f32(a1, vbslq_f32(vcgeq_f32(a1, vdupq_n_f32(0.0f)), half, nhalf));
        int16x4_t s0 = vmovn_s32(vcvtq_s32_f32(a0));
        int16x4_t s1 = vmovn_s32(vcvtq_s32_f32(a1));
        vst1_s8(xq + i, vmovn_s16(vcombine_s16(s0, s1)));
    }
    for (; i < cols; i++) {
        int q = (int)lrintf(x[i] * inv);
        if (q > 127) q = 127;
        if (q < -127) q = -127;
        xq[i] = (int8_t)q;
    }
#else
    for (uint32_t i = 0; i < cols; i++) {
        int q = (int)lrintf(x[i] * inv);
        if (q > 127) q = 127;
        if (q < -127) q = -127;
        xq[i] = (int8_t)q;
    }
#endif
    if (cols_pad > cols) {
        memset(xq + cols, 0, cols_pad - cols);
    }
    return max_abs / 127.0f;
}

#if defined(__ARM_NEON)
static inline int32_t hsum_s32x4(int32x4_t v) {
    int32x2_t s = vadd_s32(vget_low_s32(v), vget_high_s32(v));
    s = vpadd_s32(s, s);
    return vget_lane_s32(s, 0);
}
#endif

static void matvec_slice_into(const struct dtln_qmat *w, const int8_t *xq, float xs,
                              const float *bias, float *out,
                              uint32_t r_start, uint32_t r_end, int add_to_out) {
    const uint32_t cp = w->cols_pad;
    uint32_t r = r_start;

    if (xs == 0.0f) {
        if (add_to_out) {
            if (bias) {
                for (; r < r_end; r++) out[r] += bias[r];
            }
        } else if (bias) {
            memcpy(out + r, bias + r, (size_t)(r_end - r) * sizeof(float));
        } else {
            memset(out + r, 0, (size_t)(r_end - r) * sizeof(float));
        }
        return;
    }

#if defined(__ARM_NEON)
    for (; r + 4u <= r_end; r += 4u) {
        const int8_t *w0 = w->q + (size_t)r * cp;
        const int8_t *w1 = w0 + cp;
        const int8_t *w2 = w1 + cp;
        const int8_t *w3 = w2 + cp;
        int32x4_t a0 = vdupq_n_s32(0);
        int32x4_t a1 = vdupq_n_s32(0);
        int32x4_t a2 = vdupq_n_s32(0);
        int32x4_t a3 = vdupq_n_s32(0);
        for (uint32_t c = 0; c < cp; c += 16u) {
            int8x16_t xv = vld1q_s8(xq + c);
            int8x8_t xlo = vget_low_s8(xv);
            int8x8_t xhi = vget_high_s8(xv);

            int8x16_t r0 = vld1q_s8(w0 + c);
            int16x8_t p0 = vmull_s8(vget_low_s8(r0), xlo);
            p0 = vmlal_s8(p0, vget_high_s8(r0), xhi);
            a0 = vpadalq_s16(a0, p0);

            int8x16_t r1 = vld1q_s8(w1 + c);
            int16x8_t p1 = vmull_s8(vget_low_s8(r1), xlo);
            p1 = vmlal_s8(p1, vget_high_s8(r1), xhi);
            a1 = vpadalq_s16(a1, p1);

            int8x16_t r2 = vld1q_s8(w2 + c);
            int16x8_t p2 = vmull_s8(vget_low_s8(r2), xlo);
            p2 = vmlal_s8(p2, vget_high_s8(r2), xhi);
            a2 = vpadalq_s16(a2, p2);

            int8x16_t r3 = vld1q_s8(w3 + c);
            int16x8_t p3 = vmull_s8(vget_low_s8(r3), xlo);
            p3 = vmlal_s8(p3, vget_high_s8(r3), xhi);
            a3 = vpadalq_s16(a3, p3);
        }
        float v0 = (float)hsum_s32x4(a0) * (w->scale[r] * xs);
        float v1 = (float)hsum_s32x4(a1) * (w->scale[r + 1u] * xs);
        float v2 = (float)hsum_s32x4(a2) * (w->scale[r + 2u] * xs);
        float v3 = (float)hsum_s32x4(a3) * (w->scale[r + 3u] * xs);
        if (bias) {
            v0 += bias[r];
            v1 += bias[r + 1u];
            v2 += bias[r + 2u];
            v3 += bias[r + 3u];
        }
        if (add_to_out) {
            out[r] += v0;
            out[r + 1u] += v1;
            out[r + 2u] += v2;
            out[r + 3u] += v3;
        } else {
            out[r] = v0;
            out[r + 1u] = v1;
            out[r + 2u] = v2;
            out[r + 3u] = v3;
        }
    }
    for (; r < r_end; r++) {
        const int8_t *wr = w->q + (size_t)r * cp;
        int32x4_t a0 = vdupq_n_s32(0);
        for (uint32_t c = 0; c < cp; c += 16u) {
            int8x16_t xv = vld1q_s8(xq + c);
            int8x16_t rv = vld1q_s8(wr + c);
            int16x8_t p = vmull_s8(vget_low_s8(rv), vget_low_s8(xv));
            p = vmlal_s8(p, vget_high_s8(rv), vget_high_s8(xv));
            a0 = vpadalq_s16(a0, p);
        }
        float v = (float)hsum_s32x4(a0) * (w->scale[r] * xs);
        if (bias) v += bias[r];
        if (add_to_out) out[r] += v;
        else out[r] = v;
    }
#else
    for (; r < r_end; r++) {
        const int8_t *wr = w->q + (size_t)r * cp;
        int32_t acc = 0;
        for (uint32_t c = 0; c < w->cols; c++) {
            acc += (int32_t)wr[c] * (int32_t)xq[c];
        }
        float v = (float)acc * (w->scale[r] * xs);
        if (bias) v += bias[r];
        if (add_to_out) out[r] += v;
        else out[r] = v;
    }
#endif
}

static void exec_task_slice(const struct matvec_task *t, uint32_t r_start, uint32_t r_end) {
    if (r_start >= r_end) return;
    matvec_slice_into(t->w1, t->xq1, t->xs1, t->bias, t->out, r_start, r_end, 0);
    if (t->w2) {
        matvec_slice_into(t->w2, t->xq2, t->xs2, NULL, t->out, r_start, r_end, 1);
    }
}

/* ============================================================================
 * Per-session streaming state with 1..4 thread hybrid spin-then-condvar pool
 * ============================================================================ */

struct dtln_worker {
    struct dtln_state *state;
    uint32_t tid; /* 1..n_workers */
    pthread_t th;
    int started;
};

struct dtln_state {
    uint32_t H;
    uint32_t E;
    uint32_t num_threads;
    uint32_t n_workers;

    /* Streaming audio buffers */
    float in_buf[DTLN_BLOCK_LEN];
    float lpb_buf[DTLN_BLOCK_LEN];
    float out_buf[DTLN_BLOCK_LEN];

    /* LSTM hidden/cell states */
    float *p1_h1, *p1_c1, *p1_h2, *p1_c2;
    float *p2_h1, *p2_c1, *p2_h2, *p2_c2;

    /* Scratch buffers */
    int8_t *xq_buf;
    int8_t *hq_buf;
    float *gates;
    float *x1;
    float *x2;
    float *em_raw;
    float *el_raw;
    float *mask2;

    /* Hybrid atomic spin + condvar barrier pool */
    struct dtln_worker workers[DTLN_MAX_WORKERS];
    struct matvec_task task;
    uint32_t job_gen;
    uint32_t active_left;
    int quit_flag;
    int sleeping_workers;
    pthread_mutex_t mu;
    pthread_cond_t cv_start;
    pthread_cond_t cv_done;
};

static void slice_bounds(uint32_t rows, uint32_t total_threads, uint32_t tid,
                         uint32_t *r_start, uint32_t *r_end) {
    uint32_t chunk = ((rows + total_threads - 1u) / total_threads + 3u) & ~3u;
    uint32_t s = tid * chunk;
    if (s > rows) s = rows;
    uint32_t e = (tid + 1u == total_threads) ? rows : (s + chunk);
    if (e > rows) e = rows;
    *r_start = s;
    *r_end = e;
}

static void *dtln_worker_main(void *arg) {
    struct dtln_worker *w = arg;
    struct dtln_state *s = w->state;
    uint32_t my_gen = 0;

    for (;;) {
        uint32_t spin = 0;
        uint32_t gen;
        int q;
        for (;;) {
            gen = __atomic_load_n(&s->job_gen, __ATOMIC_ACQUIRE);
            q = __atomic_load_n(&s->quit_flag, __ATOMIC_ACQUIRE);
            if (gen != my_gen || q) break;
            if (++spin >= DTLN_SPIN_ITERS) {
                pthread_mutex_lock(&s->mu);
                __atomic_fetch_add(&s->sleeping_workers, 1, __ATOMIC_SEQ_CST);
                while (__atomic_load_n(&s->job_gen, __ATOMIC_ACQUIRE) == my_gen &&
                       !__atomic_load_n(&s->quit_flag, __ATOMIC_ACQUIRE)) {
                    pthread_cond_wait(&s->cv_start, &s->mu);
                }
                __atomic_fetch_sub(&s->sleeping_workers, 1, __ATOMIC_SEQ_CST);
                gen = __atomic_load_n(&s->job_gen, __ATOMIC_ACQUIRE);
                q = __atomic_load_n(&s->quit_flag, __ATOMIC_ACQUIRE);
                pthread_mutex_unlock(&s->mu);
                break;
            }
            cpu_yield();
        }
        if (q) break;
        my_gen = gen;

        uint32_t rs, re;
        slice_bounds(s->task.rows, s->n_workers + 1u, w->tid, &rs, &re);
        exec_task_slice(&s->task, rs, re);

        if (__atomic_sub_fetch(&s->active_left, 1u, __ATOMIC_SEQ_CST) == 0u) {
            if (__atomic_load_n(&s->sleeping_workers, __ATOMIC_SEQ_CST) > 0) {
                pthread_mutex_lock(&s->mu);
                pthread_cond_signal(&s->cv_done);
                pthread_mutex_unlock(&s->mu);
            }
        }
    }
    return NULL;
}

static void dispatch_task(struct dtln_state *s, const struct matvec_task *task) {
    if (s->n_workers == 0u || task->rows < 128u) {
        exec_task_slice(task, 0u, task->rows);
        return;
    }
    s->task = *task;
    __atomic_store_n(&s->active_left, s->n_workers, __ATOMIC_RELEASE);
    __atomic_add_fetch(&s->job_gen, 1u, __ATOMIC_SEQ_CST);
    if (__atomic_load_n(&s->sleeping_workers, __ATOMIC_SEQ_CST) > 0) {
        pthread_mutex_lock(&s->mu);
        pthread_cond_broadcast(&s->cv_start);
        pthread_mutex_unlock(&s->mu);
    }

    uint32_t rs, re;
    slice_bounds(task->rows, s->n_workers + 1u, 0u, &rs, &re);
    exec_task_slice(&s->task, rs, re);

    uint32_t spin = 0;
    while (__atomic_load_n(&s->active_left, __ATOMIC_ACQUIRE) != 0u) {
        if (++spin < DTLN_SPIN_ITERS * 8u) {
            cpu_yield();
        } else {
            pthread_mutex_lock(&s->mu);
            __atomic_fetch_add(&s->sleeping_workers, 1, __ATOMIC_SEQ_CST);
            while (__atomic_load_n(&s->active_left, __ATOMIC_ACQUIRE) != 0u) {
                pthread_cond_wait(&s->cv_done, &s->mu);
            }
            __atomic_fetch_sub(&s->sleeping_workers, 1, __ATOMIC_SEQ_CST);
            pthread_mutex_unlock(&s->mu);
            break;
        }
    }
}

static void run_matvec_i8(struct dtln_state *s, const struct dtln_qmat *w,
                          const int8_t *xq, float x_scale,
                          const float *bias, float *out) {
    struct matvec_task task = {w, xq, x_scale, NULL, NULL, 0.0f, bias, out, w->rows};
    dispatch_task(s, &task);
}

static void run_matvec2_i8(struct dtln_state *s,
                           const struct dtln_qmat *w1, const int8_t *xq1, float xs1,
                           const struct dtln_qmat *w2, const int8_t *xq2, float xs2,
                           const float *bias, float *out) {
    struct matvec_task task = {w1, xq1, xs1, w2, xq2, xs2, bias, out, w1->rows};
    dispatch_task(s, &task);
}

struct dtln_state *dtln_state_create(const struct dtln_model *m, int num_threads) {
    if (!m) return NULL;
    struct dtln_state *s = calloc(1, sizeof(*s));
    if (!s) return NULL;
    s->H = m->hidden_h;
    s->E = m->enc_dim;
    int nt = num_threads;
    if (nt < 1) nt = 1;
    if (nt > DTLN_MAX_WORKERS + 1) nt = DTLN_MAX_WORKERS + 1;
    s->num_threads = (uint32_t)nt;

    uint32_t H = s->H;
    uint32_t E = s->E;
    uint32_t max_cols = 2u * E;
    if (2u * DTLN_FFT_BINS > max_cols) max_cols = 2u * DTLN_FFT_BINS;
    if (DTLN_BLOCK_LEN > max_cols) max_cols = DTLN_BLOCK_LEN;
    max_cols = (max_cols + 15u) & ~15u;

    s->p1_h1 = xcalloc_aligned(H * sizeof(float));
    s->p1_c1 = xcalloc_aligned(H * sizeof(float));
    s->p1_h2 = xcalloc_aligned(H * sizeof(float));
    s->p1_c2 = xcalloc_aligned(H * sizeof(float));
    s->p2_h1 = xcalloc_aligned(H * sizeof(float));
    s->p2_c1 = xcalloc_aligned(H * sizeof(float));
    s->p2_h2 = xcalloc_aligned(H * sizeof(float));
    s->p2_c2 = xcalloc_aligned(H * sizeof(float));
    s->xq_buf = xcalloc_aligned(max_cols);
    s->hq_buf = xcalloc_aligned((H + 15u) & ~15u);
    s->gates = xcalloc_aligned(4u * H * sizeof(float));
    s->x1 = xcalloc_aligned(2u * DTLN_FFT_BINS * sizeof(float));
    s->x2 = xcalloc_aligned(2u * E * sizeof(float));
    s->em_raw = xcalloc_aligned(E * sizeof(float));
    s->el_raw = xcalloc_aligned(E * sizeof(float));
    s->mask2 = xcalloc_aligned(E * sizeof(float));

    if (!s->p1_h1 || !s->p1_c1 || !s->p1_h2 || !s->p1_c2 ||
        !s->p2_h1 || !s->p2_c1 || !s->p2_h2 || !s->p2_c2 ||
        !s->xq_buf || !s->hq_buf || !s->gates || !s->x1 || !s->x2 ||
        !s->em_raw || !s->el_raw || !s->mask2) {
        dtln_state_free(s);
        return NULL;
    }

    if (s->num_threads > 1u) {
        pthread_mutex_init(&s->mu, NULL);
        pthread_cond_init(&s->cv_start, NULL);
        pthread_cond_init(&s->cv_done, NULL);
        uint32_t want = s->num_threads - 1u;
        for (uint32_t i = 0; i < want; i++) {
            s->workers[i].state = s;
            s->workers[i].tid = i + 1u;
            if (pthread_create(&s->workers[i].th, NULL, dtln_worker_main, &s->workers[i]) == 0) {
                s->workers[i].started = 1;
                s->n_workers++;
            } else {
                break;
            }
        }
    }
    return s;
}

void dtln_state_reset(struct dtln_state *s) {
    if (!s) return;
    memset(s->in_buf, 0, sizeof(s->in_buf));
    memset(s->lpb_buf, 0, sizeof(s->lpb_buf));
    memset(s->out_buf, 0, sizeof(s->out_buf));
    size_t hb = (size_t)s->H * sizeof(float);
    memset(s->p1_h1, 0, hb);
    memset(s->p1_c1, 0, hb);
    memset(s->p1_h2, 0, hb);
    memset(s->p1_c2, 0, hb);
    memset(s->p2_h1, 0, hb);
    memset(s->p2_c1, 0, hb);
    memset(s->p2_h2, 0, hb);
    memset(s->p2_c2, 0, hb);
}

void dtln_state_free(struct dtln_state *s) {
    if (!s) return;
    if (s->n_workers > 0u) {
        __atomic_store_n(&s->quit_flag, 1, __ATOMIC_RELEASE);
        pthread_mutex_lock(&s->mu);
        pthread_cond_broadcast(&s->cv_start);
        pthread_mutex_unlock(&s->mu);
        for (uint32_t i = 0; i < DTLN_MAX_WORKERS; i++) {
            if (s->workers[i].started) {
                pthread_join(s->workers[i].th, NULL);
            }
        }
        pthread_cond_destroy(&s->cv_done);
        pthread_cond_destroy(&s->cv_start);
        pthread_mutex_destroy(&s->mu);
    }
    free(s->p1_h1); free(s->p1_c1); free(s->p1_h2); free(s->p1_c2);
    free(s->p2_h1); free(s->p2_c1); free(s->p2_h2); free(s->p2_c2);
    free(s->xq_buf);
    free(s->hq_buf);
    free(s->gates);
    free(s->x1);
    free(s->x2);
    free(s->em_raw);
    free(s->el_raw);
    free(s->mask2);
    free(s);
}

/* ============================================================================
 * DTLN-aec streaming forward pass
 * ============================================================================ */

static inline float fast_sigmoid(float x) {
    if (x < -40.0f) return 0.0f;
    if (x > 40.0f) return 1.0f;
    return 1.0f / (1.0f + expf(-x));
}

static void layer_norm_f32(const float *x, const float *gamma, const float *beta,
                           uint32_t n, float eps, float *out) {
    float mean = 0.0f;
    for (uint32_t i = 0; i < n; i++) mean += x[i];
    mean /= (float)n;
    float var = 0.0f;
    for (uint32_t i = 0; i < n; i++) {
        float d = x[i] - mean;
        var += d * d;
    }
    var /= (float)n;
    float inv = 1.0f / sqrtf(var + eps);
    for (uint32_t i = 0; i < n; i++) {
        out[i] = (x[i] - mean) * inv * gamma[i] + beta[i];
    }
}

static void lstm_step_i8(struct dtln_state *s,
                         const float *x, const struct dtln_qmat *wx,
                         float *h, float *c, const struct dtln_qmat *wh,
                         const float *bias) {
    uint32_t H = s->H;
    float *g = s->gates;
    float xs = quantize_f32_to_i8(x, wx->cols, wx->cols_pad, s->xq_buf);
    float hs = quantize_f32_to_i8(h, wh->cols, wh->cols_pad, s->hq_buf);
    run_matvec2_i8(s, wx, s->xq_buf, xs, wh, s->hq_buf, hs, bias, g);

    for (uint32_t k = 0; k < H; k++) {
        float ig = fast_sigmoid(g[k]);
        float fg = fast_sigmoid(g[H + k]);
        float cg = tanhf(g[2u * H + k]);
        float og = fast_sigmoid(g[3u * H + k]);
        float cn = fg * c[k] + ig * cg;
        c[k] = cn;
        h[k] = og * tanhf(cn);
    }
}

void dtln_process_128(const struct dtln_model *m, struct dtln_state *s,
                      const float mic_128[128],
                      const float ref_128[128],
                      float out_128[128]) {
    const uint32_t B = DTLN_FFT_BINS;
    const uint32_t E = m->enc_dim;
    const uint32_t H = m->hidden_h;

    memmove(s->in_buf, s->in_buf + 128, (512 - 128) * sizeof(float));
    memcpy(s->in_buf + (512 - 128), mic_128, 128 * sizeof(float));
    memmove(s->lpb_buf, s->lpb_buf + 128, (512 - 128) * sizeof(float));
    memcpy(s->lpb_buf + (512 - 128), ref_128, 128 * sizeof(float));

    /* Part 1: spectral magnitude mask */
    float mic_re[B], mic_im[B], lpb_re[B], lpb_im[B];
    dtln_rfft512(s->in_buf, mic_re, mic_im);
    dtln_rfft512(s->lpb_buf, lpb_re, lpb_im);

    float mic_log[B], lpb_log[B];
    for (uint32_t k = 0; k < B; k++) {
        mic_log[k] = logf(mic_re[k] * mic_re[k] + mic_im[k] * mic_im[k] + m->eps1_log);
        lpb_log[k] = logf(lpb_re[k] * lpb_re[k] + lpb_im[k] * lpb_im[k] + m->eps1_log);
    }
    layer_norm_f32(mic_log, m->ln1_mic_g, m->ln1_mic_b, B, m->eps1_ln, s->x1);
    layer_norm_f32(lpb_log, m->ln1_lpb_g, m->ln1_lpb_b, B, m->eps1_ln, s->x1 + B);

    lstm_step_i8(s, s->x1, &m->p1_l1_wx, s->p1_h1, s->p1_c1, &m->p1_l1_wh, m->p1_l1_b);
    lstm_step_i8(s, s->p1_h1, &m->p1_l2_wx, s->p1_h2, s->p1_c2, &m->p1_l2_wh, m->p1_l2_b);

    float mask1[B];
    float hs = quantize_f32_to_i8(s->p1_h2, H, m->p1_out_w.cols_pad, s->xq_buf);
    run_matvec_i8(s, &m->p1_out_w, s->xq_buf, hs, m->p1_out_b, mask1);
    for (uint32_t k = 0; k < B; k++) {
        float mk = fast_sigmoid(mask1[k]);
        mic_re[k] *= mk;
        mic_im[k] *= mk;
    }

    float est_blk[512];
    dtln_irfft512(mic_re, mic_im, est_blk);

    /* Part 2: learned encoder/mask/decoder */
    float xs = quantize_f32_to_i8(est_blk, 512u, m->p2_enc_w.cols_pad, s->xq_buf);
    run_matvec_i8(s, &m->p2_enc_w, s->xq_buf, xs, m->p2_enc_b, s->em_raw);
    layer_norm_f32(s->em_raw, m->ln2_mic_g, m->ln2_mic_b, E, m->eps2_ln, s->x2);

    xs = quantize_f32_to_i8(s->lpb_buf, 512u, m->p2_enc_w.cols_pad, s->xq_buf);
    run_matvec_i8(s, &m->p2_enc_w, s->xq_buf, xs, m->p2_enc_b, s->el_raw);
    layer_norm_f32(s->el_raw, m->ln2_lpb_g, m->ln2_lpb_b, E, m->eps2_ln, s->x2 + E);

    lstm_step_i8(s, s->x2, &m->p2_l1_wx, s->p2_h1, s->p2_c1, &m->p2_l1_wh, m->p2_l1_b);
    lstm_step_i8(s, s->p2_h1, &m->p2_l2_wx, s->p2_h2, s->p2_c2, &m->p2_l2_wh, m->p2_l2_b);

    hs = quantize_f32_to_i8(s->p2_h2, H, m->p2_mask_w.cols_pad, s->xq_buf);
    run_matvec_i8(s, &m->p2_mask_w, s->xq_buf, hs, m->p2_mask_b, s->mask2);
    for (uint32_t k = 0; k < E; k++) {
        s->mask2[k] = s->em_raw[k] * fast_sigmoid(s->mask2[k]);
    }

    float out_blk[512];
    xs = quantize_f32_to_i8(s->mask2, E, m->p2_dec_w.cols_pad, s->xq_buf);
    run_matvec_i8(s, &m->p2_dec_w, s->xq_buf, xs, m->p2_dec_b, out_blk);

    memmove(s->out_buf, s->out_buf + 128, (512 - 128) * sizeof(float));
    memset(s->out_buf + (512 - 128), 0, 128 * sizeof(float));
    for (uint32_t i = 0; i < 512u; i++) {
        s->out_buf[i] += out_blk[i];
    }
    memcpy(out_128, s->out_buf, 128 * sizeof(float));
}

void dtln_process_256(const struct dtln_model *m, struct dtln_state *s,
                      const float mic_256[256],
                      const float ref_256[256],
                      float out_256[256]) {
    dtln_process_128(m, s, mic_256, ref_256, out_256);
    dtln_process_128(m, s, mic_256 + 128, ref_256 + 128, out_256 + 128);
}
