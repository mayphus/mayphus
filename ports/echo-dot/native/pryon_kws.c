#define _GNU_SOURCE
#include "pryon_kws.h"

#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <time.h>

#define PRYON_MAX_CHANNELS     32
#define PRYON_DETECTION_ACCEPT 2
#define PRYON_MODEL_SET_ID     "mayphus_dsp_ms"
#define PRYON_DECODER_PREFIX   "mayphus_dsp_dec_"

/* ---- libpryon.so ABI (32-bit ARM) ---- */
typedef struct PryonMultichannelAudioFormat {
    int32_t encoding;
    int32_t sample_rate;
    int32_t bits_per_sample;
    int32_t num_channels;
    int32_t channel_types[PRYON_MAX_CHANNELS];
} PryonMultichannelAudioFormat;

typedef struct PryonEnumeratedResult {
    uint8_t     _unknown00[0x08];
    uint64_t    begin_sample_index;   /* +0x08 */
    uint8_t     _unknown10[0x0c];
    const char *keyword;              /* +0x1c */
    uint8_t     _unknown20[0x04];
    int32_t     detection_type;       /* +0x24: 0=NearMiss, 2=Accept */
    uint32_t    metadata_size;        /* +0x28 */
    const void *metadata;             /* +0x2c */
    uint8_t     _unknown30[0x10];
    uint64_t    end_sample_index;     /* +0x40 */
} PryonEnumeratedResult;

typedef struct PryonClientProperty {
    const char *name;
    uint32_t    _pad;
    int64_t     value;                /* +0x08 */
} PryonClientProperty;

typedef struct PryonClientEvent {
    uint32_t                   one;   /* must be 1 */
    const PryonClientProperty *property;
} PryonClientEvent;

typedef void (*PryonLoggingCallback)(int level, const char *tag, const char *message);
typedef void (*PryonEnumeratedResultCallback)(const char *decoder_id, PryonEnumeratedResult *result);

struct pryon_stream {
    char dec_id[32];
    int created;
    int dead;
    int cur_playing;
    uint64_t sample_index;
    long long next_restart_ms;
};

struct pryon_kws {
    void *handle;
    int (*set_log_cb)(PryonLoggingCallback cb);
    int (*set_result_cb)(PryonEnumeratedResultCallback cb);
    int (*model_set_new)(const char *id, const char *manifest_path, const char *situation_list);
    int (*model_set_delete)(const char *id);
    void (*format_default)(PryonMultichannelAudioFormat *out);
    int (*decoder_new_spotter)(const char *dec_id, const char *ms_id, const char *model_id,
                               PryonMultichannelAudioFormat format, const char *config_json);
    int (*decoder_push_samples)(const char *dec_id, uint64_t sample_index,
                                const int16_t *samples, uint32_t sample_count);
    int (*push_client_events)(const char *dec_id, const PryonClientEvent *events, uint32_t count);
    int (*decoder_delete)(const char *dec_id);

    int model_set_created;
    int num_streams;
    struct pryon_stream streams[PRYON_KWS_MAX_STREAMS];
};

static pthread_mutex_t g_pryon_mu = PTHREAD_MUTEX_INITIALIZER;
static int g_pryon_hit[PRYON_KWS_MAX_STREAMS];
static char g_pryon_kw[PRYON_KWS_MAX_STREAMS][64];

static long long pryon_mono_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000LL + (long long)(t.tv_nsec / 1000000L);
}

static void pryon_on_log(int level, const char *tag, const char *msg) {
    if (tag && tag[0]) {
        if (strcmp(tag, "WARN") != 0 && strcmp(tag, "ERROR") != 0) return;
    } else if (level < 3) {
        return;
    }
    fprintf(stderr, "[pryon] %s: %s\n", tag ? tag : "", msg ? msg : "");
}

static int parse_stream_idx(const char *decoder_id) {
    if (!decoder_id) return -1;
    size_t plen = strlen(PRYON_DECODER_PREFIX);
    if (strncmp(decoder_id, PRYON_DECODER_PREFIX, plen) != 0) return -1;
    const char *p = decoder_id + plen;
    if (p[0] < '0' || p[0] > '9' || p[1] != '\0') return -1;
    int idx = p[0] - '0';
    return (idx >= 0 && idx < PRYON_KWS_MAX_STREAMS) ? idx : -1;
}

static void pryon_on_result(const char *decoder_id, PryonEnumeratedResult *r) {
    if (!r || r->detection_type != PRYON_DETECTION_ACCEPT || !r->keyword || !r->keyword[0]) {
        return;
    }
    if (strcasecmp(r->keyword, "STOP") == 0) {
        return;
    }
    int idx = parse_stream_idx(decoder_id);
    if (idx < 0) return;
    pthread_mutex_lock(&g_pryon_mu);
    g_pryon_hit[idx] = 1;
    snprintf(g_pryon_kw[idx], sizeof(g_pryon_kw[idx]), "%s", r->keyword);
    pthread_mutex_unlock(&g_pryon_mu);
}

static int pryon_push_playback_event(struct pryon_kws *pk, struct pryon_stream *st, int playing) {
    if (!pk || !st || !pk->push_client_events || !st->created || st->dead) {
        return 0;
    }
    int64_t val = playing ? 1 : 0;
    PryonClientProperty props[2] = {
        { "audio_playback", 0, val },
        { "AudioPlayerState", 0, val },
    };
    PryonClientEvent events[2] = {
        { 1, &props[0] },
        { 1, &props[1] },
    };
    return pk->push_client_events(st->dec_id, events, 2);
}

static int pryon_restart_stream(struct pryon_kws *pk, int stream_idx) {
    struct pryon_stream *st = &pk->streams[stream_idx];
    long long now = pryon_mono_ms();
    if (now < st->next_restart_ms) return -1;
    st->next_restart_ms = now + 10000LL;

    if (st->created && !st->dead && pk->decoder_delete) {
        (void)pk->decoder_delete(st->dec_id);
    }
    st->created = 0;

    PryonMultichannelAudioFormat fmt;
    pk->format_default(&fmt);
    if (pk->decoder_new_spotter(st->dec_id, PRYON_MODEL_SET_ID, "pryon", fmt, "{}") != 0) {
        st->dead = 1;
        fprintf(stderr, "[pryon] decoder[%d] restart failed\n", stream_idx);
        return -1;
    }
    st->created = 1;
    st->dead = 0;
    st->sample_index = 0;
    (void)pryon_push_playback_event(pk, st, st->cur_playing);
    fprintf(stderr, "[pryon] decoder[%d] restarted ok\n", stream_idx);
    return 0;
}

struct pryon_kws *pryon_kws_open(const char *manifest_path, int num_streams,
                                 char *err, size_t errsz) {
    const char *manifest = (manifest_path && manifest_path[0]) ? manifest_path : PRYON_DEFAULT_MANIFEST;
    if (num_streams < 1) num_streams = 1;
    if (num_streams > PRYON_KWS_MAX_STREAMS) num_streams = PRYON_KWS_MAX_STREAMS;

    struct pryon_kws *pk = calloc(1, sizeof(*pk));
    if (!pk) {
        if (err && errsz) snprintf(err, errsz, "oom");
        return NULL;
    }
    pk->num_streams = num_streams;
    for (int i = 0; i < num_streams; i++) {
        snprintf(pk->streams[i].dec_id, sizeof(pk->streams[i].dec_id), "%s%d", PRYON_DECODER_PREFIX, i);
        pk->streams[i].cur_playing = -1;
    }

    pk->handle = dlopen("/system/lib/libpryon.so", RTLD_NOW);
    if (!pk->handle) pk->handle = dlopen("libpryon.so", RTLD_NOW);
    if (!pk->handle) {
        if (err && errsz) snprintf(err, errsz, "dlopen libpryon.so failed: %s", dlerror());
        free(pk);
        return NULL;
    }

    pk->set_log_cb = dlsym(pk->handle, "PryonApi_SetLoggingCallback");
    pk->set_result_cb = dlsym(pk->handle, "PryonApi_SetEnumeratedResultCallback");
    pk->model_set_new = dlsym(pk->handle, "PryonModelSet_New");
    pk->model_set_delete = dlsym(pk->handle, "PryonModelSet_Delete");
    pk->format_default = dlsym(pk->handle, "PryonDecoder_NewPryonMultichannelAudioFormat_Default");
    pk->decoder_new_spotter = dlsym(pk->handle, "PryonDecoder_NewSpotterAudioDecoder");
    pk->decoder_push_samples = dlsym(pk->handle, "PryonDecoder_PushAudioEventSamples");
    pk->push_client_events = dlsym(pk->handle, "PryonDecoder_PushClientEvents");
    pk->decoder_delete = dlsym(pk->handle, "PryonDecoder_Delete");

    if (!pk->set_result_cb || !pk->model_set_new || !pk->model_set_delete ||
        !pk->format_default || !pk->decoder_new_spotter ||
        !pk->decoder_push_samples || !pk->decoder_delete) {
        if (err && errsz) snprintf(err, errsz, "missing required symbols in libpryon.so");
        free(pk);
        return NULL;
    }

    pthread_mutex_lock(&g_pryon_mu);
    memset(g_pryon_hit, 0, sizeof(g_pryon_hit));
    memset(g_pryon_kw, 0, sizeof(g_pryon_kw));
    pthread_mutex_unlock(&g_pryon_mu);

    if (pk->set_log_cb) pk->set_log_cb(pryon_on_log);
    pk->set_result_cb(pryon_on_result);

    if (pk->model_set_new(PRYON_MODEL_SET_ID, manifest, "") != 0) {
        if (err && errsz) snprintf(err, errsz, "PryonModelSet_New(%s) failed", manifest);
        free(pk);
        return NULL;
    }
    pk->model_set_created = 1;

    static const int16_t k_zero_pad[PRYON_KWS_MAX_STREAMS * 160];
    for (int i = 0; i < num_streams; i++) {
        struct pryon_stream *st = &pk->streams[i];
        PryonMultichannelAudioFormat fmt;
        pk->format_default(&fmt);
        if (pk->decoder_new_spotter(st->dec_id, PRYON_MODEL_SET_ID, "pryon", fmt, "{}") != 0) {
            if (err && errsz) {
                snprintf(err, errsz, "PryonDecoder_NewSpotterAudioDecoder[%d] failed", i);
            }
            pryon_kws_close(pk);
            return NULL;
        }
        st->created = 1;
        st->cur_playing = 0;
        (void)pryon_push_playback_event(pk, st, 0);

        /* Phase-stagger decoders by i * 10 ms so 50 ms NN scorer frames spread across hops. */
        if (i > 0) {
            uint32_t pad_n = (uint32_t)(i * 160);
            if (pk->decoder_push_samples(st->dec_id, 0, k_zero_pad, pad_n) == 0) {
                st->sample_index = pad_n;
            }
        }
    }
    return pk;
}

int pryon_kws_num_streams(const struct pryon_kws *pk) {
    return pk ? pk->num_streams : 0;
}

void pryon_kws_set_playback(struct pryon_kws *pk, int stream_idx, int playing) {
    if (!pk || stream_idx < 0 || stream_idx >= pk->num_streams) return;
    struct pryon_stream *st = &pk->streams[stream_idx];
    int norm = playing ? 1 : 0;
    if (st->cur_playing == norm) return;
    st->cur_playing = norm;
    (void)pryon_push_playback_event(pk, st, norm);
}

int pryon_kws_feed_i16(struct pryon_kws *pk, int stream_idx, const int16_t *samples, size_t n,
                       char *out_kw, size_t out_kw_sz) {
    if (!pk || !samples || n == 0 || stream_idx < 0 || stream_idx >= pk->num_streams) return 0;

    struct pryon_stream *st = &pk->streams[stream_idx];
    if (st->dead) {
        if (pryon_restart_stream(pk, stream_idx) != 0) return 0;
    }

    int rc = pk->decoder_push_samples(st->dec_id, st->sample_index, samples, (uint32_t)n);
    st->sample_index += (uint64_t)n;
    if (rc != 0) {
        fprintf(stderr, "[pryon] PushAudioEventSamples[%d] failed rc=%d\n", stream_idx, rc);
        st->dead = 1;
        (void)pryon_restart_stream(pk, stream_idx);
        return 0;
    }

    int fired = 0;
    pthread_mutex_lock(&g_pryon_mu);
    if (g_pryon_hit[stream_idx]) {
        if (out_kw && out_kw_sz > 0) {
            snprintf(out_kw, out_kw_sz, "%s", g_pryon_kw[stream_idx]);
        }
        g_pryon_hit[stream_idx] = 0;
        g_pryon_kw[stream_idx][0] = '\0';
        fired = 1;
    }
    pthread_mutex_unlock(&g_pryon_mu);
    return fired;
}

void pryon_kws_close(struct pryon_kws *pk) {
    if (!pk) return;
    for (int i = 0; i < pk->num_streams; i++) {
        struct pryon_stream *st = &pk->streams[i];
        if (st->created && !st->dead && pk->decoder_delete) {
            (void)pk->decoder_delete(st->dec_id);
            st->created = 0;
        }
    }
    if (pk->model_set_created && pk->model_set_delete) {
        (void)pk->model_set_delete(PRYON_MODEL_SET_ID);
        pk->model_set_created = 0;
    }
    /* Intentionally skip dlclose(pk->handle): libpryon.so C++ static destructors segfault on unload. */
    free(pk);
}
