#ifndef MAYPHUS_PRYON_KWS_H
#define MAYPHUS_PRYON_KWS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define PRYON_DEFAULT_MANIFEST "/system/local/models/keyword/en-US/ALEXA/pryon.manifest"

struct pryon_kws;

/* Load /system/lib/libpryon.so and create a 16 kHz mono spotter decoder for manifest_path. */
struct pryon_kws *pryon_kws_open(const char *manifest_path, char *err, size_t errsz);

/* Notify Pryon when speaker playback starts or stops (only pushes events on state change). */
void pryon_kws_set_playback(struct pryon_kws *pk, int playing);

/* Feed 16 kHz mono PCM16 samples into Pryon.
 * Returns 1 if an accepted keyword fired (writing text into out_kw), 0 otherwise. */
int pryon_kws_feed_i16(struct pryon_kws *pk, const int16_t *samples, size_t n,
                       char *out_kw, size_t out_kw_sz);

/* Delete decoder and model set; intentionally skips dlclose() on libpryon.so. */
void pryon_kws_close(struct pryon_kws *pk);

#ifdef __cplusplus
}
#endif

#endif /* MAYPHUS_PRYON_KWS_H */
