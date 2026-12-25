#ifndef MAYPHUS_SHERPA_KWS_H
#define MAYPHUS_SHERPA_KWS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define SHERPA_KWS_MAX_STREAMS 3
#define SHERPA_KWS_CHUNK_SIZE  1024u

struct sherpa_kws_config {
    const char *lib_dir;       /* dir containing libonnxruntime.so & libsherpa-onnx-c-api.so */
    const char *model_dir;     /* dir containing encoder/decoder/joiner*.int8.onnx & tokens.txt */
    const char *keywords_file; /* optional path to keywords.txt (takes precedence if readable) */
    const char *keywords_buf;  /* fallback inline keywords (e.g. "▁COMP U TER @COMPUTER\n") */
    float keywords_score;      /* default 2.0f */
    float keywords_threshold;  /* default 0.15f */
    int num_threads;           /* 1 or 2 */
    int num_streams;           /* 1..3 */
};

struct sherpa_kws;

struct sherpa_kws *sherpa_kws_open(const struct sherpa_kws_config *cfg, char *err, size_t errsz);
void sherpa_kws_close(struct sherpa_kws *sk);
void sherpa_kws_reset_stream(struct sherpa_kws *sk, int idx);

/* Feed 256 mono S16_LE samples (16 ms @ 16 kHz) into stream `idx`.
 * Returns 1 if a keyword fired (writing text into out_kw), 0 otherwise. */
int sherpa_kws_feed_i16(struct sherpa_kws *sk, int idx, const int16_t *samples, size_t n,
                        char *out_kw, size_t out_kw_sz);

#ifdef __cplusplus
}
#endif

#endif /* MAYPHUS_SHERPA_KWS_H */
