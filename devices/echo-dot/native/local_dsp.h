#ifndef MAYPHUS_LOCAL_DSP_H
#define MAYPHUS_LOCAL_DSP_H

#include <signal.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define LOCAL_DSP_FS         16000u
#define LOCAL_DSP_NUM_CH     9u
#define LOCAL_DSP_HOP        256u
#define LOCAL_DSP_HOP_BYTES  (LOCAL_DSP_HOP * LOCAL_DSP_NUM_CH * 3u) /* 6912 B / 16 ms */
#define LOCAL_DSP_NUM_BEAMS  6u
#define LOCAL_DSP_N_PARTS    8u
#define LOCAL_DSP_N_BINS     257u

struct local_dsp_config {
    int wake_mode;              /* 1 = start in WAIT_WAKE (3-beam KWS), 0 = start ACTIVE */
    const char *wake_model;     /* path to microWakeWord .tflite (e.g. alexa.tflite) */
    float wake_cutoff;          /* e.g. 0.72f */
    int wake_window;            /* e.g. 5 */
    const char *dtln_path;      /* path to DTLN v1 .bin, or NULL/"none" to skip */
    const char *pbfdaf_w_path;  /* path to PBFW v1 .bin, or NULL/"none" for zero init */
    int dtln_threads;           /* 1..4 */
    /* Optional Sherpa-ONNX Zipformer KWS (takes exclusive priority over microWakeWord) */
    const char *sherpa_lib_dir;
    const char *sherpa_model_dir;
    const char *sherpa_keywords_file;
    const char *sherpa_keywords_buf;
    float sherpa_score;
    float sherpa_thr;
    int sherpa_threads;         /* 1 or 2 */
    int sherpa_beams;           /* 1 (best beam) or 3 (360-deg beams 0,2,4) */
    int out_fd;                 /* STDOUT_FILENO for PCM S16_LE */
    int err_fd;                 /* STDERR_FILENO for WAKE / DOA / BARGE_IN / stats */
};

struct local_dsp_ctx;

struct local_dsp_ctx *local_dsp_create(const struct local_dsp_config *cfg);
void local_dsp_free(struct local_dsp_ctx *ctx);

/* Process one 16 ms hop (6912 bytes: 256 frames x 9ch S24_3LE). Returns 0 or -1 on write error. */
int local_dsp_process_hop(struct local_dsp_ctx *ctx, const uint8_t raw_hop[LOCAL_DSP_HOP_BYTES]);

/* Offline benchmark + optional PCM dump (matches pb62-dsp on doubletalk.raw). */
int local_dsp_bench(const char *raw_path, const char *dtln_path,
                    const char *pbfdaf_w_path, int threads,
                    const char *out_pcm_path);

#ifdef __cplusplus
}
#endif

#endif /* MAYPHUS_LOCAL_DSP_H */
