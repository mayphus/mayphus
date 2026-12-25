#ifndef MAYPHUS_DTLN_AEC_H
#define MAYPHUS_DTLN_AEC_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define DTLN_BLOCK_LEN   512u
#define DTLN_BLOCK_SHIFT 128u
#define DTLN_FFT_BINS    257u

struct dtln_qmat {
    uint32_t rows;
    uint32_t cols;
    uint32_t cols_pad; /* rounded up to multiple of 16 for SIMD reads */
    float *scale;      /* [rows] */
    int8_t *q;         /* [rows * cols_pad], zero-padded beyond cols */
};

struct dtln_model {
    uint32_t hidden_h;
    uint32_t enc_dim;
    uint32_t fft_bins;
    float eps1_log;
    float eps1_ln;
    float eps2_ln;

    /* Part 1 FP32 vectors */
    float *ln1_mic_g, *ln1_mic_b;
    float *ln1_lpb_g, *ln1_lpb_b;
    float *p1_l1_b, *p1_l2_b, *p1_out_b;

    /* Part 2 FP32 vectors */
    float *p2_enc_b;
    float *ln2_mic_g, *ln2_mic_b;
    float *ln2_lpb_g, *ln2_lpb_b;
    float *p2_l1_b, *p2_l2_b, *p2_mask_b, *p2_dec_b;

    /* Part 1 quantized matrices */
    struct dtln_qmat p1_l1_wx; /* [4H, 514] */
    struct dtln_qmat p1_l1_wh; /* [4H, H]   */
    struct dtln_qmat p1_l2_wx; /* [4H, H]   */
    struct dtln_qmat p1_l2_wh; /* [4H, H]   */
    struct dtln_qmat p1_out_w; /* [257, H]  */

    /* Part 2 quantized matrices */
    struct dtln_qmat p2_enc_w;  /* [E, 512]  */
    struct dtln_qmat p2_l1_wx;  /* [4H, 2E]  */
    struct dtln_qmat p2_l1_wh;  /* [4H, H]   */
    struct dtln_qmat p2_l2_wx;  /* [4H, H]   */
    struct dtln_qmat p2_l2_wh;  /* [4H, H]   */
    struct dtln_qmat p2_mask_w; /* [E, H]    */
    struct dtln_qmat p2_dec_w;  /* [512, E]  */
};

struct dtln_state;

/* Shared radix-2 512-pt FFT helpers (unwindowed, matching numpy.fft.rfft/irfft). */
void dtln_fft512_init(void);
void dtln_rfft512(const float in[DTLN_BLOCK_LEN],
                  float re[DTLN_FFT_BINS], float im[DTLN_FFT_BINS]);
void dtln_irfft512(const float re[DTLN_FFT_BINS], const float im[DTLN_FFT_BINS],
                   float out[DTLN_BLOCK_LEN]);

/* Load/free read-only DTLN v1 binary model (returns NULL on error). */
struct dtln_model *dtln_model_load(const char *path, char *err, size_t errsz);
void dtln_model_free(struct dtln_model *m);

/* Per-session streaming state (supports 1 or 2 threads). */
struct dtln_state *dtln_state_create(const struct dtln_model *m, int num_threads);
void dtln_state_reset(struct dtln_state *s);
void dtln_state_free(struct dtln_state *s);

/* Process 128 or 256 samples (16 kHz mono float32 in [-1, 1]). */
void dtln_process_128(const struct dtln_model *m, struct dtln_state *s,
                      const float mic_128[DTLN_BLOCK_SHIFT],
                      const float ref_128[DTLN_BLOCK_SHIFT],
                      float out_128[DTLN_BLOCK_SHIFT]);
void dtln_process_256(const struct dtln_model *m, struct dtln_state *s,
                      const float mic_256[256],
                      const float ref_256[256],
                      float out_256[256]);

#ifdef __cplusplus
}
#endif

#endif /* MAYPHUS_DTLN_AEC_H */
