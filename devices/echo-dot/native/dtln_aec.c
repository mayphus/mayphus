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

/* ============================================================================
 * Shared radix-2 512-pt FFT / RFFT / IRFFT (matches numpy.fft.rfft / irfft)
 * ============================================================================ */

static int g_fft512_ready = 0;
static uint16_t g_bitrev512[512];
static float g_cos512[256];
static float g_sin512[256];

void dtln_fft512_init(void) {
    if (g_fft512_ready) return;
    for (uint32_t i = 0; i < 512u; i++) {
        uint32_t x = i;
        uint32_t r = 0;
        for (int b = 0; b < 9; b++) {
            r = (r << 1) | (x & 1u);
            x >>= 1;
        }
        g_bitrev512[i] = (uint16_t)r;
    }
    for (uint32_t i = 0; i < 256u; i++) {
        double ang = -2.0 * M_PI * (double)i / 512.0;
        g_cos512[i] = (float)cos(ang);
        g_sin512[i] = (float)sin(ang);
    }
    g_fft512_ready = 1;
}

static void fft512_complex(float re[512], float im[512]) {
    dtln_fft512_init();
    for (uint32_t i = 0; i < 512u; i++) {
        uint32_t j = g_bitrev512[i];
        if (i < j) {
            float tr = re[i]; re[i] = re[j]; re[j] = tr;
            float ti = im[i]; im[i] = im[j]; im[j] = ti;
        }
    }
    for (uint32_t len = 2u; len <= 512u; len <<= 1) {
        uint32_t half = len >> 1;
        uint32_t step = 512u / len;
        for (uint32_t start = 0; start < 512u; start += len) {
            uint32_t tw = 0;
            for (uint32_t k = 0; k < half; k++, tw += step) {
                float wr = g_cos512[tw];
                float wi = g_sin512[tw];
                uint32_t a = start + k;
                uint32_t b = a + half;
                float tr = wr * re[b] - wi * im[b];
                float ti = wr * im[b] + wi * re[b];
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
    }
}

void dtln_rfft512(const float in[512], float re_out[257], float im_out[257]) {
    float re[512];
    float im[512];
    memcpy(re, in, sizeof(re));
    memset(im, 0, sizeof(im));
    fft512_complex(re, im);
    memcpy(re_out, re, 257u * sizeof(float));
    memcpy(im_out, im, 257u * sizeof(float));
}

void dtln_irfft512(const float re_in[257], const float im_in[257], float out[512]) {
    float re[512];
    float im[512];
    re[0] = re_in[0];
    im[0] = 0.0f;
    re[256] = re_in[256];
    im[256] = 0.0f;
    for (uint32_t k = 1u; k < 256u; k++) {
        re[k] = re_in[k];
        im[k] = -im_in[k];
        re[512u - k] = re_in[k];
        im[512u - k] = im_in[k];
    }
    fft512_complex(re, im);
    const float inv = 1.0f / 512.0f;
    for (uint32_t i = 0; i < 512u; i++) {
        out[i] = re[i] * inv;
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
 * Fast INT8 symmetric matvec (NEON 4-row unrolled on ARMv7, optional 2-thread)
 * ============================================================================ */

struct matvec_job {
    const struct dtln_qmat *w;
    const int8_t *xq;
    float x_scale;
    const float *bias; /* may be NULL */
    float *out;
    uint32_t r_start;
    uint32_t r_end;
    int add_to_out;
};

static inline float quantize_f32_to_i8(const float *x, uint32_t cols, uint32_t cols_pad, int8_t *xq) {
    float max_abs = 0.0f;
    for (uint32_t c = 0; c < cols; c++) {
        float a = fabsf(x[c]);
        if (a > max_abs) max_abs = a;
    }
    if (max_abs < 1e-12f) {
        memset(xq, 0, cols_pad);
        return 0.0f;
    }
    float inv = 127.0f / max_abs;
    for (uint32_t c = 0; c < cols; c++) {
        float v = x[c] * inv;
        int q = (int)lrintf(v);
        if (q > 127) q = 127;
        if (q < -127) q = -127;
        xq[c] = (int8_t)q;
    }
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

static void matvec_range(const struct matvec_job *job) {
    const uint32_t cp = job->w->cols_pad;
    const int8_t *xq = job->xq;
    const float xs = job->x_scale;
    const float *bias = job->bias;
    float *out = job->out;
    uint32_t r = job->r_start;
    const uint32_t r_end = job->r_end;

    if (xs == 0.0f) {
        if (job->add_to_out) {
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
        const int8_t *w0 = job->w->q + (size_t)r * cp;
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
        float v0 = (float)hsum_s32x4(a0) * (job->w->scale[r] * xs);
        float v1 = (float)hsum_s32x4(a1) * (job->w->scale[r + 1u] * xs);
        float v2 = (float)hsum_s32x4(a2) * (job->w->scale[r + 2u] * xs);
        float v3 = (float)hsum_s32x4(a3) * (job->w->scale[r + 3u] * xs);
        if (bias) {
            v0 += bias[r];
            v1 += bias[r + 1u];
            v2 += bias[r + 2u];
            v3 += bias[r + 3u];
        }
        if (job->add_to_out) {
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
        const int8_t *wr = job->w->q + (size_t)r * cp;
        int32x4_t a0 = vdupq_n_s32(0);
        for (uint32_t c = 0; c < cp; c += 16u) {
            int8x16_t xv = vld1q_s8(xq + c);
            int8x16_t rv = vld1q_s8(wr + c);
            int16x8_t p = vmull_s8(vget_low_s8(rv), vget_low_s8(xv));
            p = vmlal_s8(p, vget_high_s8(rv), vget_high_s8(xv));
            a0 = vpadalq_s16(a0, p);
        }
        float v = (float)hsum_s32x4(a0) * (job->w->scale[r] * xs);
        if (bias) v += bias[r];
        if (job->add_to_out) out[r] += v;
        else out[r] = v;
    }
#else
    for (; r < r_end; r++) {
        const int8_t *wr = job->w->q + (size_t)r * cp;
        int32_t acc = 0;
        for (uint32_t c = 0; c < job->w->cols; c++) {
            acc += (int32_t)wr[c] * (int32_t)xq[c];
        }
        float v = (float)acc * (job->w->scale[r] * xs);
        if (bias) v += bias[r];
        if (job->add_to_out) out[r] += v;
        else out[r] = v;
    }
#endif
}

/* ============================================================================
 * Per-session streaming state with optional 2-thread worker pool
 * ============================================================================ */

struct dtln_state {
    uint32_t H;
    uint32_t E;
    int num_threads;

    /* Streaming audio buffers */
    float in_buf[DTLN_BLOCK_LEN];
    float lpb_buf[DTLN_BLOCK_LEN];
    float out_buf[DTLN_BLOCK_LEN];

    /* LSTM hidden/cell states */
    float *p1_h1, *p1_c1, *p1_h2, *p1_c2;
    float *p2_h1, *p2_c1, *p2_h2, *p2_c2;

    /* Scratch buffers */
    int8_t *xq_buf;
    float *gates;
    float *x1;
    float *x2;
    float *em_raw;
    float *el_raw;
    float *mask2;

    /* Optional 1 worker thread (runs half of big matvecs in parallel with caller) */
    pthread_t worker;
    int worker_started;
    pthread_mutex_t mu;
    pthread_cond_t cv_start;
    pthread_cond_t cv_done;
    int worker_cmd; /* 0=idle, 1=run, 2=quit */
    struct matvec_job worker_job;
};

static void *dtln_worker_main(void *arg) {
    struct dtln_state *s = arg;
    for (;;) {
        pthread_mutex_lock(&s->mu);
        while (s->worker_cmd == 0) {
            pthread_cond_wait(&s->cv_start, &s->mu);
        }
        int cmd = s->worker_cmd;
        struct matvec_job job = s->worker_job;
        pthread_mutex_unlock(&s->mu);
        if (cmd == 2) break;
        matvec_range(&job);
        pthread_mutex_lock(&s->mu);
        s->worker_cmd = 0;
        pthread_cond_signal(&s->cv_done);
        pthread_mutex_unlock(&s->mu);
    }
    return NULL;
}

static void run_matvec_i8(struct dtln_state *s, const struct dtln_qmat *w,
                          const int8_t *xq, float x_scale,
                          const float *bias, float *out, int add_to_out) {
    if (s->worker_started && w->rows >= 256u && w->cols >= 128u && x_scale != 0.0f) {
        uint32_t mid = (w->rows / 2u) & ~3u;
        struct matvec_job main_job = {w, xq, x_scale, bias, out, 0, mid, add_to_out};
        pthread_mutex_lock(&s->mu);
        s->worker_job.w = w;
        s->worker_job.xq = xq;
        s->worker_job.x_scale = x_scale;
        s->worker_job.bias = bias;
        s->worker_job.out = out;
        s->worker_job.r_start = mid;
        s->worker_job.r_end = w->rows;
        s->worker_job.add_to_out = add_to_out;
        s->worker_cmd = 1;
        pthread_cond_signal(&s->cv_start);
        pthread_mutex_unlock(&s->mu);

        matvec_range(&main_job);

        pthread_mutex_lock(&s->mu);
        while (s->worker_cmd != 0) {
            pthread_cond_wait(&s->cv_done, &s->mu);
        }
        pthread_mutex_unlock(&s->mu);
    } else {
        struct matvec_job job = {w, xq, x_scale, bias, out, 0, w->rows, add_to_out};
        matvec_range(&job);
    }
}

struct dtln_state *dtln_state_create(const struct dtln_model *m, int num_threads) {
    if (!m) return NULL;
    struct dtln_state *s = calloc(1, sizeof(*s));
    if (!s) return NULL;
    s->H = m->hidden_h;
    s->E = m->enc_dim;
    s->num_threads = (num_threads >= 2) ? 2 : 1;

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
    s->gates = xcalloc_aligned(4u * H * sizeof(float));
    s->x1 = xcalloc_aligned(2u * DTLN_FFT_BINS * sizeof(float));
    s->x2 = xcalloc_aligned(2u * E * sizeof(float));
    s->em_raw = xcalloc_aligned(E * sizeof(float));
    s->el_raw = xcalloc_aligned(E * sizeof(float));
    s->mask2 = xcalloc_aligned(E * sizeof(float));

    if (!s->p1_h1 || !s->p1_c1 || !s->p1_h2 || !s->p1_c2 ||
        !s->p2_h1 || !s->p2_c1 || !s->p2_h2 || !s->p2_c2 ||
        !s->xq_buf || !s->gates || !s->x1 || !s->x2 ||
        !s->em_raw || !s->el_raw || !s->mask2) {
        dtln_state_free(s);
        return NULL;
    }

    if (s->num_threads >= 2) {
        pthread_mutex_init(&s->mu, NULL);
        pthread_cond_init(&s->cv_start, NULL);
        pthread_cond_init(&s->cv_done, NULL);
        if (pthread_create(&s->worker, NULL, dtln_worker_main, s) == 0) {
            s->worker_started = 1;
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
    if (s->worker_started) {
        pthread_mutex_lock(&s->mu);
        s->worker_cmd = 2;
        pthread_cond_signal(&s->cv_start);
        pthread_mutex_unlock(&s->mu);
        pthread_join(s->worker, NULL);
        pthread_cond_destroy(&s->cv_done);
        pthread_cond_destroy(&s->cv_start);
        pthread_mutex_destroy(&s->mu);
    }
    free(s->p1_h1); free(s->p1_c1); free(s->p1_h2); free(s->p1_c2);
    free(s->p2_h1); free(s->p2_c1); free(s->p2_h2); free(s->p2_c2);
    free(s->xq_buf);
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
    run_matvec_i8(s, wx, s->xq_buf, xs, bias, g, 0);
    float hs = quantize_f32_to_i8(h, wh->cols, wh->cols_pad, s->xq_buf);
    run_matvec_i8(s, wh, s->xq_buf, hs, NULL, g, 1);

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
    run_matvec_i8(s, &m->p1_out_w, s->xq_buf, hs, m->p1_out_b, mask1, 0);
    for (uint32_t k = 0; k < B; k++) {
        float mk = fast_sigmoid(mask1[k]);
        mic_re[k] *= mk;
        mic_im[k] *= mk;
    }

    float est_blk[512];
    dtln_irfft512(mic_re, mic_im, est_blk);

    /* Part 2: learned encoder/mask/decoder */
    float xs = quantize_f32_to_i8(est_blk, 512u, m->p2_enc_w.cols_pad, s->xq_buf);
    run_matvec_i8(s, &m->p2_enc_w, s->xq_buf, xs, m->p2_enc_b, s->em_raw, 0);
    layer_norm_f32(s->em_raw, m->ln2_mic_g, m->ln2_mic_b, E, m->eps2_ln, s->x2);

    xs = quantize_f32_to_i8(s->lpb_buf, 512u, m->p2_enc_w.cols_pad, s->xq_buf);
    run_matvec_i8(s, &m->p2_enc_w, s->xq_buf, xs, m->p2_enc_b, s->el_raw, 0);
    layer_norm_f32(s->el_raw, m->ln2_lpb_g, m->ln2_lpb_b, E, m->eps2_ln, s->x2 + E);

    lstm_step_i8(s, s->x2, &m->p2_l1_wx, s->p2_h1, s->p2_c1, &m->p2_l1_wh, m->p2_l1_b);
    lstm_step_i8(s, s->p2_h1, &m->p2_l2_wx, s->p2_h2, s->p2_c2, &m->p2_l2_wh, m->p2_l2_b);

    hs = quantize_f32_to_i8(s->p2_h2, H, m->p2_mask_w.cols_pad, s->xq_buf);
    run_matvec_i8(s, &m->p2_mask_w, s->xq_buf, hs, m->p2_mask_b, s->mask2, 0);
    for (uint32_t k = 0; k < E; k++) {
        s->mask2[k] = s->em_raw[k] * fast_sigmoid(s->mask2[k]);
    }

    float out_blk[512];
    xs = quantize_f32_to_i8(s->mask2, E, m->p2_dec_w.cols_pad, s->xq_buf);
    run_matvec_i8(s, &m->p2_dec_w, s->xq_buf, xs, m->p2_dec_b, out_blk, 0);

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
