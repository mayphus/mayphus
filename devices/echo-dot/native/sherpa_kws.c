#define _GNU_SOURCE
#include "sherpa_kws.h"

#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "sherpa_c_api.h"

#define SK_RING_CAP   32768u /* 2.048 s @ 16 kHz (power of 2) */
#define SK_RING_MASK  (SK_RING_CAP - 1u)
#define SK_POP_MIN    512u   /* 32 ms min wake chunk */
#define SK_POP_MAX    1024u  /* 64 ms max decode batch */

struct sherpa_kws {
    void *lib_cpp;
    void *lib_ort;
    void *lib_sherpa;

    const SherpaOnnxKeywordSpotter *(*create_kws)(const SherpaOnnxKeywordSpotterConfig *);
    void (*destroy_kws)(const SherpaOnnxKeywordSpotter *);
    const SherpaOnnxOnlineStream *(*create_stream)(const SherpaOnnxKeywordSpotter *);
    void (*destroy_stream)(const SherpaOnnxOnlineStream *);
    void (*accept_waveform)(const SherpaOnnxOnlineStream *, int32_t, const float *, int32_t);
    int32_t (*is_ready)(const SherpaOnnxKeywordSpotter *, const SherpaOnnxOnlineStream *);
    void (*decode_stream)(const SherpaOnnxKeywordSpotter *, const SherpaOnnxOnlineStream *);
    const SherpaOnnxKeywordResult *(*get_result)(const SherpaOnnxKeywordSpotter *,
                                                 const SherpaOnnxOnlineStream *);
    void (*destroy_result)(const SherpaOnnxKeywordResult *);
    void (*reset_stream)(const SherpaOnnxKeywordSpotter *, const SherpaOnnxOnlineStream *);

    const SherpaOnnxKeywordSpotter *spotter;
    int num_streams;
    const SherpaOnnxOnlineStream *streams[SHERPA_KWS_MAX_STREAMS];

    /* Async worker thread + 2s per-stream ring buffers (keeps ALSA loop < 1 ms) */
    pthread_t worker;
    int worker_started;
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int quit;

    float ring[SHERPA_KWS_MAX_STREAMS][SK_RING_CAP];
    uint32_t r_head[SHERPA_KWS_MAX_STREAMS]; /* consumer read pos */
    uint32_t r_tail[SHERPA_KWS_MAX_STREAMS]; /* producer write pos */
    int reset_req[SHERPA_KWS_MAX_STREAMS];

    int hit_flag;
    int hit_stream;
    char hit_kw[64];
};

static void *dlopen_from_dir(const char *dir, const char *name, int flags) {
    char path[512];
    if (dir && dir[0]) {
        snprintf(path, sizeof(path), "%s/%s", dir, name);
        if (access(path, R_OK) == 0) {
            void *h = dlopen(path, flags);
            if (h) return h;
        }
    }
    return dlopen(name, flags);
}

static int file_readable(const char *path) {
    return (path && path[0] && access(path, R_OK) == 0) ? 1 : 0;
}

static int any_stream_ready_locked(const struct sherpa_kws *sk) {
    for (int i = 0; i < sk->num_streams; i++) {
        if (sk->reset_req[i]) return 1;
        if ((sk->r_tail[i] - sk->r_head[i]) >= SK_POP_MIN) return 1;
    }
    return 0;
}

static void *sherpa_worker_main(void *arg) {
    struct sherpa_kws *sk = arg;
    float batch[SK_POP_MAX];

    for (;;) {
        int work_idx = -1;
        int do_reset = 0;
        uint32_t take = 0;

        pthread_mutex_lock(&sk->mu);
        while (!sk->quit && !any_stream_ready_locked(sk)) {
            pthread_cond_wait(&sk->cv, &sk->mu);
        }
        if (sk->quit) {
            pthread_mutex_unlock(&sk->mu);
            break;
        }
        for (int i = 0; i < sk->num_streams; i++) {
            if (sk->reset_req[i]) {
                work_idx = i;
                do_reset = 1;
                sk->reset_req[i] = 0;
                sk->r_head[i] = sk->r_tail[i];
                break;
            }
            uint32_t avail = sk->r_tail[i] - sk->r_head[i];
            if (avail >= SK_POP_MIN) {
                work_idx = i;
                take = (avail > SK_POP_MAX) ? SK_POP_MAX : avail;
                uint32_t h = sk->r_head[i];
                for (uint32_t k = 0; k < take; k++) {
                    batch[k] = sk->ring[i][(h + k) & SK_RING_MASK];
                }
                sk->r_head[i] = h + take;
                break;
            }
        }
        pthread_mutex_unlock(&sk->mu);

        if (work_idx < 0) continue;
        const SherpaOnnxOnlineStream *st = sk->streams[work_idx];
        if (!st) continue;

        if (do_reset) {
            sk->reset_stream(sk->spotter, st);
            continue;
        }

        sk->accept_waveform(st, 16000, batch, (int32_t)take);
        while (sk->is_ready(sk->spotter, st)) {
            sk->decode_stream(sk->spotter, st);
        }
        const SherpaOnnxKeywordResult *res = sk->get_result(sk->spotter, st);
        if (res && res->keyword && res->keyword[0]) {
            sk->reset_stream(sk->spotter, st);
            pthread_mutex_lock(&sk->mu);
            if (!sk->hit_flag) {
                sk->hit_flag = 1;
                sk->hit_stream = work_idx;
                snprintf(sk->hit_kw, sizeof(sk->hit_kw), "%s", res->keyword);
            }
            pthread_mutex_unlock(&sk->mu);
        }
        if (res) sk->destroy_result(res);
    }
    return NULL;
}

struct sherpa_kws *sherpa_kws_open(const struct sherpa_kws_config *cfg, char *err, size_t errsz) {
    if (!cfg || !cfg->model_dir || !cfg->model_dir[0]) {
        if (err && errsz) snprintf(err, errsz, "missing sherpa model_dir");
        return NULL;
    }

    char encoder[512], decoder[512], joiner[512], tokens[512];
    snprintf(encoder, sizeof(encoder), "%s/encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx", cfg->model_dir);
    snprintf(decoder, sizeof(decoder), "%s/decoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx", cfg->model_dir);
    snprintf(joiner, sizeof(joiner), "%s/joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx", cfg->model_dir);
    snprintf(tokens, sizeof(tokens), "%s/tokens.txt", cfg->model_dir);

    if (!file_readable(encoder) || !file_readable(decoder) ||
        !file_readable(joiner) || !file_readable(tokens)) {
        if (err && errsz) snprintf(err, errsz, "missing sherpa KWS model files in %s", cfg->model_dir);
        return NULL;
    }

    struct sherpa_kws *sk = calloc(1, sizeof(*sk));
    if (!sk) {
        if (err && errsz) snprintf(err, errsz, "oom");
        return NULL;
    }
    pthread_mutex_init(&sk->mu, NULL);
    pthread_cond_init(&sk->cv, NULL);

    /* Preload optional bundled libc++_shared.so if present in lib_dir. */
    if (cfg->lib_dir && cfg->lib_dir[0]) {
        char cpp_path[512];
        snprintf(cpp_path, sizeof(cpp_path), "%s/libc++_shared.so", cfg->lib_dir);
        if (access(cpp_path, R_OK) == 0) {
            sk->lib_cpp = dlopen(cpp_path, RTLD_NOW | RTLD_GLOBAL);
            if (!sk->lib_cpp && err && errsz) {
                fprintf(stderr, "[sherpa-kws] warning: dlopen(%s) failed: %s\n", cpp_path, dlerror());
            }
        }
    }

    sk->lib_ort = dlopen_from_dir(cfg->lib_dir, "libonnxruntime.so", RTLD_NOW | RTLD_GLOBAL);
    if (!sk->lib_ort) {
        if (err && errsz) snprintf(err, errsz, "dlopen libonnxruntime.so failed: %s", dlerror());
        sherpa_kws_close(sk);
        return NULL;
    }

    sk->lib_sherpa = dlopen_from_dir(cfg->lib_dir, "libsherpa-onnx-c-api.so", RTLD_NOW | RTLD_LOCAL);
    if (!sk->lib_sherpa) {
        if (err && errsz) snprintf(err, errsz, "dlopen libsherpa-onnx-c-api.so failed: %s", dlerror());
        sherpa_kws_close(sk);
        return NULL;
    }

#define LOAD_SYM(field, sym)                                                              \
    do {                                                                                  \
        sk->field = dlsym(sk->lib_sherpa, sym);                                           \
        if (!sk->field) {                                                                 \
            if (err && errsz) snprintf(err, errsz, "missing symbol %s: %s", sym, dlerror()); \
            sherpa_kws_close(sk);                                                         \
            return NULL;                                                                  \
        }                                                                                 \
    } while (0)

    LOAD_SYM(create_kws, "SherpaOnnxCreateKeywordSpotter");
    LOAD_SYM(destroy_kws, "SherpaOnnxDestroyKeywordSpotter");
    LOAD_SYM(create_stream, "SherpaOnnxCreateKeywordStream");
    LOAD_SYM(destroy_stream, "SherpaOnnxDestroyOnlineStream");
    LOAD_SYM(accept_waveform, "SherpaOnnxOnlineStreamAcceptWaveform");
    LOAD_SYM(is_ready, "SherpaOnnxIsKeywordStreamReady");
    LOAD_SYM(decode_stream, "SherpaOnnxDecodeKeywordStream");
    LOAD_SYM(get_result, "SherpaOnnxGetKeywordResult");
    LOAD_SYM(destroy_result, "SherpaOnnxDestroyKeywordResult");
    LOAD_SYM(reset_stream, "SherpaOnnxResetKeywordStream");
#undef LOAD_SYM

    SherpaOnnxKeywordSpotterConfig sc;
    memset(&sc, 0, sizeof(sc));
    sc.feat_config.sample_rate = 16000;
    sc.feat_config.feature_dim = 80;
    sc.model_config.transducer.encoder = encoder;
    sc.model_config.transducer.decoder = decoder;
    sc.model_config.transducer.joiner = joiner;
    sc.model_config.tokens = tokens;
    sc.model_config.num_threads = (cfg->num_threads >= 2) ? 2 : 1;
    sc.model_config.provider = "cpu";
    sc.max_active_paths = 4;
    sc.num_trailing_blanks = 2;
    sc.keywords_score = (cfg->keywords_score > 0.0f) ? cfg->keywords_score : 2.6f;
    sc.keywords_threshold = (cfg->keywords_threshold > 0.0f) ? cfg->keywords_threshold : 0.10f;

    if (file_readable(cfg->keywords_file)) {
        sc.keywords_file = cfg->keywords_file;
    } else if (cfg->keywords_buf && cfg->keywords_buf[0]) {
        sc.keywords_buf = cfg->keywords_buf;
        sc.keywords_buf_size = (int32_t)strlen(cfg->keywords_buf);
    } else {
        static const char *k_default_kw = "▁COMP U TER @COMPUTER\n";
        sc.keywords_buf = k_default_kw;
        sc.keywords_buf_size = (int32_t)strlen(k_default_kw);
    }

    sk->spotter = sk->create_kws(&sc);
    if (!sk->spotter) {
        if (err && errsz) snprintf(err, errsz, "SherpaOnnxCreateKeywordSpotter returned NULL");
        sherpa_kws_close(sk);
        return NULL;
    }

    int ns = cfg->num_streams;
    if (ns < 1) ns = 1;
    if (ns > SHERPA_KWS_MAX_STREAMS) ns = SHERPA_KWS_MAX_STREAMS;
    sk->num_streams = ns;

    for (int i = 0; i < ns; i++) {
        sk->streams[i] = sk->create_stream(sk->spotter);
        if (!sk->streams[i]) {
            if (err && errsz) snprintf(err, errsz, "SherpaOnnxCreateKeywordStream[%d] failed", i);
            sherpa_kws_close(sk);
            return NULL;
        }
    }

    if (pthread_create(&sk->worker, NULL, sherpa_worker_main, sk) != 0) {
        if (err && errsz) snprintf(err, errsz, "pthread_create failed");
        sherpa_kws_close(sk);
        return NULL;
    }
    sk->worker_started = 1;
    return sk;
}

void sherpa_kws_reset_stream(struct sherpa_kws *sk, int idx) {
    if (!sk || idx < 0 || idx >= sk->num_streams) return;
    pthread_mutex_lock(&sk->mu);
    sk->reset_req[idx] = 1;
    sk->r_head[idx] = sk->r_tail[idx];
    if (sk->hit_flag && sk->hit_stream == idx) {
        sk->hit_flag = 0;
        sk->hit_kw[0] = '\0';
    }
    pthread_cond_signal(&sk->cv);
    pthread_mutex_unlock(&sk->mu);
}

void sherpa_kws_close(struct sherpa_kws *sk) {
    if (!sk) return;
    if (sk->worker_started) {
        pthread_mutex_lock(&sk->mu);
        sk->quit = 1;
        pthread_cond_broadcast(&sk->cv);
        pthread_mutex_unlock(&sk->mu);
        pthread_join(sk->worker, NULL);
        sk->worker_started = 0;
    }
    for (int i = 0; i < SHERPA_KWS_MAX_STREAMS; i++) {
        if (sk->streams[i] && sk->destroy_stream) {
            sk->destroy_stream(sk->streams[i]);
            sk->streams[i] = NULL;
        }
    }
    if (sk->spotter && sk->destroy_kws) {
        sk->destroy_kws(sk->spotter);
        sk->spotter = NULL;
    }
    if (sk->lib_sherpa) {
        dlclose(sk->lib_sherpa);
        sk->lib_sherpa = NULL;
    }
    if (sk->lib_ort) {
        dlclose(sk->lib_ort);
        sk->lib_ort = NULL;
    }
    if (sk->lib_cpp) {
        dlclose(sk->lib_cpp);
        sk->lib_cpp = NULL;
    }
    pthread_cond_destroy(&sk->cv);
    pthread_mutex_destroy(&sk->mu);
    free(sk);
}

int sherpa_kws_feed_i16(struct sherpa_kws *sk, int idx, const int16_t *samples, size_t n,
                        char *out_kw, size_t out_kw_sz) {
    if (!sk || !samples || idx < 0 || idx >= sk->num_streams || !sk->streams[idx]) return 0;

    int fired = 0;
    pthread_mutex_lock(&sk->mu);
    uint32_t t = sk->r_tail[idx];
    uint32_t h = sk->r_head[idx];
    for (size_t i = 0; i < n; i++) {
        if ((t - h) >= SK_RING_CAP) {
            /* Drop oldest if worker falls far behind; keeps latency bounded. */
            h++;
        }
        sk->ring[idx][t & SK_RING_MASK] = (float)samples[i] * (1.0f / 32768.0f);
        t++;
    }
    sk->r_head[idx] = h;
    sk->r_tail[idx] = t;

    if ((t - h) >= SK_POP_MIN) {
        pthread_cond_signal(&sk->cv);
    }

    if (sk->hit_flag && sk->hit_stream == idx) {
        if (out_kw && out_kw_sz > 0) {
            snprintf(out_kw, out_kw_sz, "%s", sk->hit_kw);
        }
        sk->hit_flag = 0;
        sk->hit_kw[0] = '\0';
        sk->r_head[idx] = sk->r_tail[idx];
        sk->reset_req[idx] = 1;
        pthread_cond_signal(&sk->cv);
        fired = 1;
    }
    pthread_mutex_unlock(&sk->mu);
    return fired;
}
