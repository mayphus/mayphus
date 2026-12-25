#ifndef MAYPHUS_PRYON_KWS_H
#define MAYPHUS_PRYON_KWS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define PRYON_DEFAULT_MANIFEST "/system/local/models/keyword/en-US/ALEXA/pryon.manifest"
#define PRYON_KWS_MAX_STREAMS  6

struct pryon_kws;

/* Load /system/lib/libpryon.so and create 1..PRYON_KWS_MAX_STREAMS spotter decoders
 * sharing one PryonModelSet for manifest_path (phase-staggered across scorer frames). */
struct pryon_kws *pryon_kws_open(const char *manifest_path, int num_streams,
                                 char *err, size_t errsz);

int pryon_kws_num_streams(const struct pryon_kws *pk);

/* Notify a Pryon decoder stream when speaker playback starts or stops (only on state change). */
void pryon_kws_set_playback(struct pryon_kws *pk, int stream_idx, int playing);

/* Feed 16 kHz mono PCM16 samples into decoder stream `stream_idx`.
 * Returns 1 if an accepted keyword fired (writing text into out_kw), 0 otherwise. */
int pryon_kws_feed_i16(struct pryon_kws *pk, int stream_idx, const int16_t *samples, size_t n,
                       char *out_kw, size_t out_kw_sz);

/* Delete decoders and model set; intentionally skips dlclose() on libpryon.so. */
void pryon_kws_close(struct pryon_kws *pk);

#ifdef __cplusplus
}
#endif

#endif /* MAYPHUS_PRYON_KWS_H */
