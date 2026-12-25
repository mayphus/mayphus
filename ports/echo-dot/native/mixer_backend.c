/*
 * Amazon native audio backend for Echo Dot 2 (RS03QR / biscuit_puffin).
 * Reuses the running Amazon `mixer` daemon via `/system/lib/libmixerAPI.so`
 * (7-mic beamforming + hardware-calibrated multi-channel AEC + noise reduction)
 * and Amazon's on-device wake-word engine via `/system/lib/libpryon.so`.
 *
 * The `libmixerAPI.so` and `libpryon.so` C ABI layouts below are reused from
 * Gamer92000/echo-dot-assist (MIT License, Copyright (c) 2026 Julian Imhof).
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <poll.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef M_PI
#define M_PI 3.14159265358979323846
#endif

#define VOLUME_FILE_PATH       "/data/local/mayphus/volume"
#define PLAYING_FLAG_PATH      "/data/local/mayphus/.playing"
#define EARCON_DIR_DEFAULT     "/system/local/share/earcon/base"
#define DEFAULT_PRYON_MANIFEST "/system/local/models/keyword/en-US/ALEXA/pryon.manifest"
#define STALL_READS            3
#define PRYON_MAX_CHANNELS     32
#define PRYON_DETECTION_ACCEPT 2
#define PLAY_DRAIN_MS          1500
#define PLAY_TAIL_GUARD_US     200000

#define MICGAIN_FRAME             160
#define MICGAIN_LEVEL_DEFAULT     (-24)
#define MICGAIN_LEVEL_MIN         (-35)
#define MICGAIN_LEVEL_MAX         (-15)
#define MICGAIN_SPEECH_OVER_FLOOR 9.0f
#define MICGAIN_FLOOR_MIN_DB      (-85.0f)
#define MICGAIN_PEAK_MAX          29000.0f
#define MICGAIN_LEVEL_AVG         0.02f
#define MICGAIN_MIN_DB            (-12.0f)
#define MICGAIN_MAX_DB            38.0f

/* ---- libmixerAPI.so ABI ---- */
typedef void *MixerHandle;

struct mixer_api {
    void *handle;
    MixerHandle (*open_rec)(const char *type);
    void *(*get_buf_rec)(MixerHandle h, int *status, unsigned *num_bytes);
    int (*release_buf_rec)(MixerHandle h);
    MixerHandle (*open_play)(unsigned rate, unsigned num_ch, unsigned bits, const char *type);
    void *(*get_buf_play)(MixerHandle h, int *status, unsigned *block_bytes);
    int (*release_buf_play)(MixerHandle h, unsigned bytes_written);
    int (*drain)(MixerHandle h);
    int (*flush)(MixerHandle h);
    int (*close_stream)(MixerHandle h);
    unsigned (*get_rate)(MixerHandle h);
    unsigned (*get_num_ch)(MixerHandle h);
    unsigned (*get_bits)(MixerHandle h);
    unsigned (*get_buf_size)(MixerHandle h);
    unsigned (*get_num_bytes)(MixerHandle h);
};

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
    int64_t     value;              /* +0x08 */
} PryonClientProperty;

typedef struct PryonClientEvent {
    uint32_t                   one; /* must be 1 */
    const PryonClientProperty *property;
} PryonClientEvent;

typedef void (*PryonLoggingCallback)(int level, const char *tag, const char *message);
typedef void (*PryonEnumeratedResultCallback)(const char *decoder_id, PryonEnumeratedResult *result);

struct pryon_api {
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
};

static atomic_int g_pryon_woke = 0;
static atomic_int g_pryon_barge = 0; /* 0=none, 1=alexa, 2=stop */
static atomic_int g_pryon_streaming = 0;

static long long mono_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000LL + (long long)(t.tv_nsec / 1000000L);
}

/*
 * Toggle Amazon libasp.so listening mode via LIPC so the AFE does not attenuate
 * user speech as background interference after ~1.5s. Uses double-fork so it is
 * non-blocking and leaves no zombie processes.
 */
static void afe_set_listening(int on) {
    pid_t pid = fork();
    if (pid < 0) return;
    if (pid == 0) {
        pid_t grand = fork();
        if (grand < 0) _exit(1);
        if (grand == 0) {
            (void)setegid(0);
            int devnull = open("/dev/null", O_RDWR);
            if (devnull >= 0) {
                dup2(devnull, STDIN_FILENO);
                dup2(devnull, STDOUT_FILENO);
                dup2(devnull, STDERR_FILENO);
                if (devnull > 2) close(devnull);
            }
            if (on) {
                execl("/system/bin/lipc-set-prop", "lipc-set-prop", "-i",
                      "com.doppler.lasp", "LASP_CMD_SET_LISTENING_MODE", "1", (char *)NULL);
            } else {
                execl("/system/bin/sh", "sh", "-c",
                      "/system/bin/lipc-set-prop -i com.doppler.lasp LASP_CMD_SET_LISTENING_MODE 0; "
                      "/system/bin/lipc-set-prop -i com.doppler.lasp LASP_CMD_NOTIFY_ASR_STREAM_STOPPED 1",
                      (char *)NULL);
            }
            _exit(127);
        }
        _exit(0);
    }
    int status = 0;
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {
    }
}

static int load_mixer(struct mixer_api *m) {
    memset(m, 0, sizeof(*m));
    m->handle = dlopen("/system/lib/libmixerAPI.so", RTLD_NOW);
    if (!m->handle) m->handle = dlopen("libmixerAPI.so", RTLD_NOW);
    if (!m->handle) {
        fprintf(stderr, "mixer: dlopen libmixerAPI.so failed: %s\n", dlerror());
        return -1;
    }
    m->open_rec = dlsym(m->handle, "MixerOpenRec");
    m->get_buf_rec = dlsym(m->handle, "MixerGetBufRec");
    m->release_buf_rec = dlsym(m->handle, "MixerReleaseBufRec");
    m->open_play = dlsym(m->handle, "MixerOpenPlay");
    m->get_buf_play = dlsym(m->handle, "MixerGetBufPlay");
    m->release_buf_play = dlsym(m->handle, "MixerReleaseBufPlay");
    m->drain = dlsym(m->handle, "MixerDrain");
    m->flush = dlsym(m->handle, "MixerFlush");
    m->close_stream = dlsym(m->handle, "MixerClose");
    m->get_rate = dlsym(m->handle, "MixerGetRate");
    m->get_num_ch = dlsym(m->handle, "MixerGetNumCh");
    m->get_bits = dlsym(m->handle, "MixerGetSampleSizeBits");
    m->get_buf_size = dlsym(m->handle, "MixerGetBufSize");
    m->get_num_bytes = dlsym(m->handle, "MixerGetNumBytes");

    if (!m->open_rec || !m->get_buf_rec || !m->release_buf_rec ||
        !m->open_play || !m->get_buf_play || !m->release_buf_play ||
        !m->drain || !m->flush || !m->close_stream || !m->get_num_bytes) {
        fprintf(stderr, "mixer: missing required symbols in libmixerAPI.so\n");
        dlclose(m->handle);
        m->handle = NULL;
        return -1;
    }
    return 0;
}

static int load_pryon(struct pryon_api *p) {
    memset(p, 0, sizeof(*p));
    p->handle = dlopen("/system/lib/libpryon.so", RTLD_NOW);
    if (!p->handle) p->handle = dlopen("libpryon.so", RTLD_NOW);
    if (!p->handle) {
        fprintf(stderr, "pryon: dlopen libpryon.so failed: %s\n", dlerror());
        return -1;
    }
    p->set_log_cb = dlsym(p->handle, "PryonApi_SetLoggingCallback");
    p->set_result_cb = dlsym(p->handle, "PryonApi_SetEnumeratedResultCallback");
    p->model_set_new = dlsym(p->handle, "PryonModelSet_New");
    p->model_set_delete = dlsym(p->handle, "PryonModelSet_Delete");
    p->format_default = dlsym(p->handle, "PryonDecoder_NewPryonMultichannelAudioFormat_Default");
    p->decoder_new_spotter = dlsym(p->handle, "PryonDecoder_NewSpotterAudioDecoder");
    p->decoder_push_samples = dlsym(p->handle, "PryonDecoder_PushAudioEventSamples");
    p->push_client_events = dlsym(p->handle, "PryonDecoder_PushClientEvents");
    p->decoder_delete = dlsym(p->handle, "PryonDecoder_Delete");

    if (!p->set_result_cb || !p->model_set_new || !p->model_set_delete ||
        !p->format_default || !p->decoder_new_spotter ||
        !p->decoder_push_samples || !p->decoder_delete) {
        fprintf(stderr, "pryon: missing required symbols in libpryon.so\n");
        dlclose(p->handle);
        p->handle = NULL;
        return -1;
    }
    return 0;
}

static void pryon_on_log(int level, const char *tag, const char *msg) {
    if (level > 3) return;
    if (msg && (strstr(msg, "itmask frame indices") ||
                strstr(msg, "WindowAverageTracker request for average is before existing history"))) {
        return;
    }
    fprintf(stderr, "pryon %s: %s\n", tag ? tag : "", msg ? msg : "");
}

static void pryon_on_result(const char *decoder_id, PryonEnumeratedResult *r) {
    (void)decoder_id;
    if (!r || r->detection_type != PRYON_DETECTION_ACCEPT || !r->keyword) {
        return;
    }
    int is_stop = (strcasecmp(r->keyword, "STOP") == 0);
    if (!atomic_load(&g_pryon_streaming)) {
        if (!is_stop) {
            atomic_store(&g_pryon_woke, 1);
        }
    } else {
        atomic_store(&g_pryon_barge, is_stop ? 2 : 1);
    }
}

static int write_all_fd(int fd, const void *buf, size_t len) {
    const uint8_t *p = (const uint8_t *)buf;
    size_t sent = 0;
    while (sent < len) {
        ssize_t n = write(fd, p + sent, len - sent);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) return -1;
        sent += (size_t)n;
    }
    return 0;
}

static ssize_t read_some_fd(int fd, void *buf, size_t len) {
    for (;;) {
        ssize_t n = read(fd, buf, len);
        if (n < 0 && errno == EINTR) continue;
        return n;
    }
}

static int read_vol_pct(int fallback) {
    const char *path = getenv("MAYPHUS_VOLUME_FILE");
    if (!path || !path[0]) path = VOLUME_FILE_PATH;
    FILE *f = fopen(path, "r");
    if (!f) return fallback;
    int v = fallback;
    if (fscanf(f, "%d", &v) != 1) v = fallback;
    fclose(f);
    if (v < 5) v = 5;
    if (v > 100) v = 100;
    return v;
}

static float vol_to_gain(int vol_pct) {
    if (vol_pct <= 0) return 0.0f;
    if (vol_pct > 100) vol_pct = 100;
    return powf((float)vol_pct / 100.0f, 1.8f);
}

static int16_t clamp_i16(float x) {
    if (x > 32767.0f) return 32767;
    if (x < -32768.0f) return -32768;
    return (int16_t)lrintf(x);
}

static float calc_rms_i16(const int16_t *samples, size_t n) {
    if (n == 0) return 0.0f;
    double sq = 0.0;
    for (size_t i = 0; i < n; i++) {
        double v = (double)samples[i];
        sq += v * v;
    }
    return (float)sqrt(sq / (double)n);
}

static int read_micgain_level(void) {
    const char *env = getenv("MAYPHUS_MIXER_MIC_LEVEL");
    int lvl = MICGAIN_LEVEL_DEFAULT;
    if (env && env[0]) {
        char *end = NULL;
        long parsed = strtol(env, &end, 10);
        if (end && end != env) {
            lvl = (int)parsed;
        }
    }
    if (lvl < MICGAIN_LEVEL_MIN) lvl = MICGAIN_LEVEL_MIN;
    if (lvl > MICGAIN_LEVEL_MAX) lvl = MICGAIN_LEVEL_MAX;
    return lvl;
}

/*
 * Speech-only ITU-T P.56 AGC adapted from Gamer92000/echo-dot-assist (MIT License)
 * and calibrated for Echo Dot 2's measured micAsr floor (~-79 dBFS).
 */
struct micgain {
    int level;
    int hold;
    float speech_pow;
    float noise_db;
    float gain_db;
    float applied;
};

static float mg_db_to_lin(float db) {
    return powf(10.0f, db / 20.0f);
}

static float mg_speech_db(const struct micgain *g) {
    return 10.0f * log10f(g->speech_pow + 1e-12f);
}

static float mg_wanted_db(const struct micgain *g) {
    float d = (float)g->level - mg_speech_db(g);
    if (d < MICGAIN_MIN_DB) return MICGAIN_MIN_DB;
    if (d > MICGAIN_MAX_DB) return MICGAIN_MAX_DB;
    return d;
}

static void micgain_init(struct micgain *g, int level) {
    g->level = level;
    g->hold = 0;
    g->speech_pow = 1e-6f; /* -60 dBFS initial speech estimate */
    g->noise_db = -78.0f;
    g->gain_db = mg_wanted_db(g);
    g->applied = mg_db_to_lin(g->gain_db);
}

static void micgain_start(struct micgain *g, float keyword_db) {
    if (keyword_db <= 0.0f && isfinite(keyword_db)) {
        g->speech_pow = powf(10.0f, keyword_db / 10.0f);
    }
    g->gain_db = mg_wanted_db(g);
    g->applied = mg_db_to_lin(g->gain_db);
}

static void micgain_frame(struct micgain *g, const int16_t *in, int16_t *out, size_t n) {
    float sum = 0.0f;
    float peak = 1.0f;
    for (size_t i = 0; i < n; i++) {
        float v = (float)in[i];
        sum += v * v;
        float av = fabsf(v);
        if (av > peak) peak = av;
    }
    float p = sum / (float)n / (32768.0f * 32768.0f);
    float db = 10.0f * log10f(p + 1e-10f);
    float step = (float)n / (float)MICGAIN_FRAME;

    if (!g->hold) {
        if (db < g->noise_db) {
            g->noise_db = (db > MICGAIN_FLOOR_MIN_DB) ? db : MICGAIN_FLOOR_MIN_DB;
        } else {
            g->noise_db += 0.03f * step;
        }
        if (db > g->noise_db + MICGAIN_SPEECH_OVER_FLOOR) {
            g->speech_pow += (p - g->speech_pow) * MICGAIN_LEVEL_AVG * step;
            float w = mg_wanted_db(g);
            if (w < g->gain_db) {
                g->gain_db = w;
            } else if (g->gain_db + 0.12f * step < w) {
                g->gain_db += 0.12f * step;
            } else {
                g->gain_db = w;
            }
        }
    }

    float to = mg_db_to_lin(g->gain_db);
    if (peak * to > MICGAIN_PEAK_MAX) {
        to = MICGAIN_PEAK_MAX / peak;
    }
    float from = (to < g->applied) ? to : g->applied;
    float d = (to - from) / (float)n;
    for (size_t i = 0; i < n; i++) {
        out[i] = clamp_i16((float)in[i] * (from + d * (float)(i + 1)));
    }
    g->applied = to;
}

static int mixer_write_mic_agc(struct micgain *g, const int16_t *samples, size_t nbytes) {
    size_t total = nbytes / 2u;
    if (total == 0) return 0;
    int16_t out[MICGAIN_FRAME];
    size_t off = 0;
    while (off < total) {
        size_t chunk = total - off;
        if (chunk > MICGAIN_FRAME) chunk = MICGAIN_FRAME;
        micgain_frame(g, samples + off, out, chunk);
        if (write_all_fd(STDOUT_FILENO, out, chunk * 2u) != 0) {
            return -1;
        }
        off += chunk;
    }
    return 0;
}

static void pryon_set_playback(struct pryon_api *p, const char *dec_id, int playing) {
    if (!p->push_client_events) return;
    int64_t val = playing ? 1 : 0;
    PryonClientProperty props[2] = {
        { "audio_playback", 0, val },
        { "AudioPlayerState", 0, val },
    };
    PryonClientEvent events[2] = {
        { 1, &props[0] },
        { 1, &props[1] },
    };
    (void)p->push_client_events(dec_id, events, 2);
}

static void set_playing_flag(int on) {
    if (on) {
        int fd = open(PLAYING_FLAG_PATH, O_CREAT | O_WRONLY | O_TRUNC, 0644);
        if (fd >= 0) close(fd);
    } else {
        (void)unlink(PLAYING_FLAG_PATH);
    }
}

static float frame_power_db(const int16_t *samples, size_t n) {
    if (n == 0) return -100.0f;
    float sum = 0.0f;
    for (size_t i = 0; i < n; i++) {
        float v = (float)samples[i];
        sum += v * v;
    }
    float p = sum / (float)n / (32768.0f * 32768.0f);
    return 10.0f * log10f(p + 1e-10f);
}

static int mixer_write_pcm_scaled(struct mixer_api *m, MixerHandle h,
                                  const int16_t *samples, size_t nbytes,
                                  float *cur_gain, float target_gain) {
    const uint8_t *src = (const uint8_t *)samples;
    size_t rem = nbytes;
    while (rem > 0) {
        int status = 0;
        unsigned cap = 0;
        uint8_t *dst = (uint8_t *)m->get_buf_play(h, &status, &cap);
        if (!dst || cap == 0) {
            return -1;
        }
        unsigned n = (unsigned)((rem < cap ? rem : cap) & ~1u);
        if (n == 0) {
            n = (unsigned)(rem < cap ? rem : cap);
            memcpy(dst, src, n);
        } else {
            size_t count = n / 2u;
            const int16_t *in_s = (const int16_t *)src;
            int16_t *out_s = (int16_t *)dst;
            float g = *cur_gain;
            float step = (count > 0) ? (target_gain - g) / (float)count : 0.0f;
            for (size_t i = 0; i < count; i++) {
                g += step;
                out_s[i] = clamp_i16((float)in_s[i] * g);
            }
            *cur_gain = target_gain;
        }
        m->release_buf_play(h, n);
        src += n;
        rem -= n;
    }
    return 0;
}

static void mixer_wait_drain(struct mixer_api *m, MixerHandle h,
                             unsigned max_ms, volatile sig_atomic_t *running) {
    m->drain(h);
    unsigned waited = 0;
    while (waited < max_ms && *running && m->get_num_bytes(h) > 0) {
        usleep(20000);
        waited += 20;
    }
}

static int mixer_restart_pryon_decoder(struct pryon_api *p, const char *dec_id,
                                       const char *ms_id, int *dead,
                                       long long *next_try_ms) {
    long long now = mono_ms();
    if (now < *next_try_ms) return -1;
    *next_try_ms = now + 1000LL;
    if (!*dead) {
        p->decoder_delete(dec_id);
    }
    PryonMultichannelAudioFormat fmt;
    p->format_default(&fmt);
    *dead = (p->decoder_new_spotter(dec_id, ms_id, "pryon", fmt, "{}") != 0);
    fprintf(stderr, "pryon: decoder restarted (%s)\n", *dead ? "failed" : "ok");
    return *dead ? -1 : 0;
}

static unsigned fmt_meta(unsigned v, unsigned fallback) {
    return (v == 0 || v == 0xffffffffu) ? fallback : v;
}

static void mixer_set_hw_volume(int vol_pct) {
    if (vol_pct < 0) vol_pct = 0;
    if (vol_pct > 100) vol_pct = 100;
    char cmd[160];
    snprintf(cmd, sizeof(cmd),
             "/system/bin/audio_manager_set_prop MainVolume %d; "
             "/system/bin/audio_manager_set_prop TTSVolume %d",
             vol_pct, vol_pct);
    pid_t pid = fork();
    if (pid < 0) return;
    if (pid == 0) {
        pid_t grand = fork();
        if (grand < 0) _exit(1);
        if (grand == 0) {
            (void)setegid(0);
            int devnull = open("/dev/null", O_RDWR);
            if (devnull >= 0) {
                dup2(devnull, STDIN_FILENO);
                dup2(devnull, STDOUT_FILENO);
                dup2(devnull, STDERR_FILENO);
                if (devnull > 2) close(devnull);
            }
            execl("/system/bin/sh", "sh", "-c", cmd, (char *)NULL);
            _exit(127);
        }
        _exit(0);
    }
    int status = 0;
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {
    }
}

static int mixer_cmd_capture(struct mixer_api *m, volatile sig_atomic_t *running) {
    MixerHandle cap = m->open_rec("micAsr");
    if (!cap) {
        fprintf(stderr, "mixer: MixerOpenRec(micAsr) failed\n");
        return 1;
    }
    struct micgain mg;
    int agc_level = read_micgain_level();
    micgain_init(&mg, agc_level);
    fprintf(stderr, "mixer: micAsr rate=%u ch=%u bits=%u agc_level=%d dBFS\n",
            fmt_meta(m->get_rate ? m->get_rate(cap) : 0, 16000),
            fmt_meta(m->get_num_ch ? m->get_num_ch(cap) : 0, 1),
            fmt_meta(m->get_bits ? m->get_bits(cap) : 0, 16),
            agc_level);
    fflush(stderr);
    afe_set_listening(1);

    int empty = 0;
    while (*running) {
        int status = 0;
        unsigned nbytes = 0;
        void *buf = m->get_buf_rec(cap, &status, &nbytes);
        if (!buf) {
            if (++empty >= STALL_READS) {
                fprintf(stderr, "mixer: micAsr stalled (status=%d); reopening\n", status);
                m->close_stream(cap);
                cap = m->open_rec("micAsr");
                if (cap) {
                    afe_set_listening(1);
                } else {
                    sleep(1);
                }
                empty = 0;
            }
            continue;
        }
        empty = 0;
        int wrc = (nbytes > 0) ? mixer_write_mic_agc(&mg, (const int16_t *)buf, nbytes) : 0;
        m->release_buf_rec(cap);
        if (wrc != 0) break;
    }
    afe_set_listening(0);
    if (cap) m->close_stream(cap);
    return 0;
}

static int mixer_cmd_wake(struct mixer_api *m, int continue_capture,
                          volatile sig_atomic_t *running) {
    const char *manifest = getenv("MAYPHUS_PRYON_MANIFEST");
    if (!manifest || !manifest[0]) manifest = DEFAULT_PRYON_MANIFEST;

    struct pryon_api p;
    if (load_pryon(&p) != 0) return 1;

    atomic_store(&g_pryon_woke, 0);
    atomic_store(&g_pryon_barge, 0);
    atomic_store(&g_pryon_streaming, 0);

    if (p.set_log_cb) p.set_log_cb(pryon_on_log);
    p.set_result_cb(pryon_on_result);

    const char *ms_id = "mayphus-ms";
    const char *dec_id = "mayphus-dec";
    if (p.model_set_new(ms_id, manifest, "") != 0) {
        fprintf(stderr, "pryon: PryonModelSet_New(%s) failed\n", manifest);
        dlclose(p.handle);
        return 1;
    }
    PryonMultichannelAudioFormat fmt;
    p.format_default(&fmt);
    if (p.decoder_new_spotter(dec_id, ms_id, "pryon", fmt, "{}") != 0) {
        fprintf(stderr, "pryon: PryonDecoder_NewSpotterAudioDecoder failed\n");
        p.model_set_delete(ms_id);
        dlclose(p.handle);
        return 1;
    }

    MixerHandle cap = m->open_rec("micAsr");
    if (!cap) {
        fprintf(stderr, "mixer: MixerOpenRec(micAsr) failed\n");
        p.decoder_delete(dec_id);
        p.model_set_delete(ms_id);
        dlclose(p.handle);
        return 1;
    }
    struct micgain mg;
    int agc_level = read_micgain_level();
    micgain_init(&mg, agc_level);
    fprintf(stderr, "mixer: micAsr rate=%u ch=%u bits=%u agc_level=%d dBFS (pryon ready: %s)\n",
            fmt_meta(m->get_rate ? m->get_rate(cap) : 0, 16000),
            fmt_meta(m->get_num_ch ? m->get_num_ch(cap) : 0, 1),
            fmt_meta(m->get_bits ? m->get_bits(cap) : 0, 16),
            agc_level,
            manifest);
    fflush(stderr);

    uint64_t sample_idx = 0;
    int dead = 0;
    long long next_restart_ms = 0;
    int empty = 0;
    int streaming = 0;
    long long wake_ms = 0;
    int cur_playing = 0;
    unsigned blocks = 0;
    /* Track last ~600ms of 10ms frame powers (dBFS) to seed AGC on wake. */
    float kw_hist[60];
    size_t kw_pos = 0;
    size_t kw_fill = 0;
    for (size_t i = 0; i < 60; i++) kw_hist[i] = -80.0f;

    while (*running) {
        int status = 0;
        unsigned nbytes = 0;
        void *buf = m->get_buf_rec(cap, &status, &nbytes);
        if (!buf) {
            if (++empty >= STALL_READS) {
                fprintf(stderr, "mixer: micAsr stalled (status=%d); reopening\n", status);
                m->close_stream(cap);
                cap = m->open_rec("micAsr");
                if (cap) {
                    if (streaming) afe_set_listening(1);
                } else {
                    sleep(1);
                }
                empty = 0;
            }
            continue;
        }
        empty = 0;
        blocks++;

        unsigned nsamples = nbytes / 2u;
        if (!streaming && nsamples > 0) {
            const int16_t *sbuf = (const int16_t *)buf;
            for (unsigned off = 0; off < nsamples; off += MICGAIN_FRAME) {
                unsigned cnt = nsamples - off;
                if (cnt > MICGAIN_FRAME) cnt = MICGAIN_FRAME;
                kw_hist[kw_pos] = frame_power_db(sbuf + off, cnt);
                kw_pos = (kw_pos + 1u) % 60u;
                if (kw_fill < 60u) kw_fill++;
            }
        }
        if (nsamples > 0) {
            if (dead || p.decoder_push_samples(dec_id, sample_idx, (const int16_t *)buf, nsamples) != 0) {
                if (mixer_restart_pryon_decoder(&p, dec_id, ms_id, &dead, &next_restart_ms) == 0) {
                    pryon_set_playback(&p, dec_id, cur_playing);
                }
            }
            sample_idx += nsamples;
        }

        if (!streaming && atomic_exchange(&g_pryon_woke, 0)) {
            wake_ms = mono_ms();
            fprintf(stderr, "WAKE 100 beam=6 deg=-1\n");
            fflush(stderr);
            if (!continue_capture) {
                m->release_buf_rec(cap);
                break;
            }
            /* Seed AGC with active speech level from the wake-word window. */
            float min_db = 0.0f;
            for (size_t i = 0; i < kw_fill; i++) {
                if (kw_hist[i] < min_db) min_db = kw_hist[i];
            }
            double active_sum = 0.0;
            unsigned active_cnt = 0;
            for (size_t i = 0; i < kw_fill; i++) {
                if (kw_hist[i] > min_db + MICGAIN_SPEECH_OVER_FLOOR) {
                    active_sum += pow(10.0, (double)kw_hist[i] / 10.0);
                    active_cnt++;
                }
            }
            float kw_db = (active_cnt > 0)
                ? (float)(10.0 * log10(active_sum / (double)active_cnt + 1e-12))
                : -62.0f;
            micgain_start(&mg, kw_db);
            cur_playing = (access(PLAYING_FLAG_PATH, F_OK) == 0);
            mg.hold = cur_playing;
            pryon_set_playback(&p, dec_id, cur_playing);
            streaming = 1;
            atomic_store(&g_pryon_streaming, 1);
            atomic_store(&g_pryon_barge, 0);
            afe_set_listening(1);
        }

        int wrc = 0;
        if (streaming) {
            if ((blocks % 2u) == 0u) {
                int now_playing = (access(PLAYING_FLAG_PATH, F_OK) == 0);
                if (now_playing != cur_playing) {
                    cur_playing = now_playing;
                    mg.hold = cur_playing;
                    pryon_set_playback(&p, dec_id, cur_playing);
                }
            }
            if (nbytes > 0) {
                wrc = mixer_write_mic_agc(&mg, (const int16_t *)buf, nbytes);
            }
            int barge = atomic_exchange(&g_pryon_barge, 0);
            if (barge != 0 && (mono_ms() - wake_ms) >= 1000) {
                fprintf(stderr, "BARGE_IN %s\n", (barge == 2) ? "stop" : "alexa");
                fflush(stderr);
            }
        }

        m->release_buf_rec(cap);
        if (wrc != 0) break;
    }

    if (streaming) afe_set_listening(0);
    if (cap) m->close_stream(cap);
    if (!dead) p.decoder_delete(dec_id);
    p.model_set_delete(ms_id);
    /* Intentionally skip dlclose(p.handle): libpryon.so C++ static destructors segfault on unload. */
    return 0;
}

static int mixer_cmd_play(struct mixer_api *m, int explicit_vol,
                          volatile sig_atomic_t *running) {
    const char *vol_path = getenv("MAYPHUS_VOLUME_FILE");
    if (!vol_path || !vol_path[0]) vol_path = VOLUME_FILE_PATH;
    int follow_live = (explicit_vol < 0);
    int last_hw_vol = -1;
    float target_gain = 1.0f;
    float cur_gain = 1.0f;
    if (!follow_live) {
        target_gain = vol_to_gain(explicit_vol);
        cur_gain = target_gain;
    } else {
        int v = read_vol_pct(60);
        mixer_set_hw_volume(v);
        last_hw_vol = v;
        target_gain = (v < 5) ? vol_to_gain(v) : 1.0f;
        cur_gain = target_gain;
    }

    MixerHandle play = NULL;
    uint8_t in_buf[2048];
    size_t carry = 0;
    int idle_ms = 0;
    unsigned chunks = 0;
    int eof = 0;

    while (*running && !eof) {
        struct pollfd pfd;
        pfd.fd = STDIN_FILENO;
        pfd.events = POLLIN;
        pfd.revents = 0;
        int timeout_ms = play ? 20 : 200;
        int prc = poll(&pfd, 1, timeout_ms);
        if (prc < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (prc > 0 && (pfd.revents & (POLLIN | POLLHUP | POLLERR))) {
            ssize_t n = read_some_fd(STDIN_FILENO, in_buf + carry, sizeof(in_buf) - carry);
            if (n <= 0) {
                eof = 1;
                break;
            }
            size_t total = carry + (size_t)n;
            size_t usable = total & ~1u;
            carry = total - usable;
            idle_ms = 0;

            if (!play && usable > 0) {
                if (follow_live) {
                    int v = read_vol_pct(60);
                    if (v != last_hw_vol) {
                        mixer_set_hw_volume(v);
                        last_hw_vol = v;
                    }
                    target_gain = (v < 5) ? vol_to_gain(v) : 1.0f;
                    cur_gain = target_gain;
                }
                play = m->open_play(24000, 1, 16, "TTS");
                if (!play) {
                    fprintf(stderr, "mixer: MixerOpenPlay(24000, 1, 16, TTS) failed\n");
                    return 1;
                }
                set_playing_flag(1);
            }
            if (play && usable > 0) {
                if (follow_live && (++chunks % 10u == 0u)) {
                    int v = read_vol_pct(60);
                    if (v != last_hw_vol) {
                        mixer_set_hw_volume(v);
                        last_hw_vol = v;
                    }
                    target_gain = (v < 5) ? vol_to_gain(v) : 1.0f;
                }
                if (mixer_write_pcm_scaled(m, play, (const int16_t *)in_buf, usable,
                                           &cur_gain, target_gain) != 0) {
                    break;
                }
            }
            if (carry) {
                in_buf[0] = in_buf[usable];
            }
        } else if (prc == 0 && play) {
            idle_ms += timeout_ms;
            if (idle_ms >= 350) {
                mixer_wait_drain(m, play, PLAY_DRAIN_MS, running);
                m->close_stream(play);
                if (*running) usleep(PLAY_TAIL_GUARD_US);
                set_playing_flag(0);
                play = NULL;
                idle_ms = 0;
            }
        }
    }

    if (play) {
        if (*running) {
            mixer_wait_drain(m, play, PLAY_DRAIN_MS, running);
            m->close_stream(play);
            usleep(PLAY_TAIL_GUARD_US);
        } else {
            m->flush(play);
            m->close_stream(play);
        }
        set_playing_flag(0);
    }
    return 0;
}

static uint16_t rd_le16(const uint8_t *b) {
    return (uint16_t)b[0] | ((uint16_t)b[1] << 8);
}

static uint32_t rd_le32(const uint8_t *b) {
    return (uint32_t)b[0] | ((uint32_t)b[1] << 8) |
           ((uint32_t)b[2] << 16) | ((uint32_t)b[3] << 24);
}

static int mixer_play_wav(struct mixer_api *m, const char *path, int vol_pct,
                          volatile sig_atomic_t *running) {
    FILE *f = fopen(path, "rb");
    if (!f) return -1;
    uint8_t hdr[12];
    if (fread(hdr, 1, 12, f) != 12 || memcmp(hdr, "RIFF", 4) != 0 ||
        memcmp(hdr + 8, "WAVE", 4) != 0) {
        fclose(f);
        return -1;
    }
    uint16_t audio_fmt = 0, ch = 0, bits = 0;
    uint32_t rate = 0, data_size = 0;
    long data_off = -1;

    uint8_t chdr[8];
    while (fread(chdr, 1, 8, f) == 8) {
        uint32_t csize = rd_le32(chdr + 4);
        if (memcmp(chdr, "fmt ", 4) == 0 && csize >= 16) {
            uint8_t fb[16];
            if (fread(fb, 1, 16, f) != 16) break;
            audio_fmt = rd_le16(fb);
            ch = rd_le16(fb + 2);
            rate = rd_le32(fb + 4);
            bits = rd_le16(fb + 14);
            if (csize > 16) fseek(f, (long)(csize - 16), SEEK_CUR);
        } else if (memcmp(chdr, "data", 4) == 0) {
            data_off = ftell(f);
            data_size = csize;
            break;
        } else {
            fseek(f, (long)csize, SEEK_CUR);
        }
        if (csize & 1u) fseek(f, 1, SEEK_CUR);
    }

    if (audio_fmt != 1 || bits != 16 || ch == 0 || rate < 8000 ||
        data_off < 0 || data_size == 0) {
        fclose(f);
        return -1;
    }

    uint8_t *pcm = (uint8_t *)malloc(data_size);
    if (!pcm) {
        fclose(f);
        return -1;
    }
    fseek(f, data_off, SEEK_SET);
    size_t got = fread(pcm, 1, data_size, f);
    fclose(f);
    if (got < 2) {
        free(pcm);
        return -1;
    }
    got &= ~1u;

    MixerHandle h = m->open_play(rate, ch, 16, "Earcon");
    if (!h) {
        free(pcm);
        fprintf(stderr, "mixer: MixerOpenPlay(Earcon) failed\n");
        return 1;
    }
    float g = vol_to_gain(vol_pct);
    mixer_write_pcm_scaled(m, h, (const int16_t *)pcm, got, &g, g);
    free(pcm);
    unsigned dur_ms = (unsigned)((got / (size_t)(ch * 2u)) * 1000u / rate);
    mixer_wait_drain(m, h, dur_ms + 1000u, running);
    if (!*running) m->flush(h);
    m->close_stream(h);
    return 0;
}

static int mixer_play_synth_chime(struct mixer_api *m, const char *name, int vol_pct,
                                  volatile sig_atomic_t *running) {
    unsigned rate = 16000;
    float f1 = 660.0f, f2 = 880.0f;
    unsigned ms = 140;
    if (strcmp(name, "error") == 0) {
        f1 = 440.0f; f2 = 330.0f; ms = 180;
    } else if (strcmp(name, "volume") == 0) {
        f1 = 520.0f; f2 = 520.0f; ms = 60;
    } else if (strcmp(name, "end") == 0) {
        f1 = 660.0f; f2 = 495.0f; ms = 120;
    }
    size_t n = (rate * ms) / 1000u;
    int16_t *buf = (int16_t *)malloc(n * sizeof(int16_t));
    if (!buf) return 1;
    float g = vol_to_gain(vol_pct);
    for (size_t i = 0; i < n; i++) {
        float t = (float)i / (float)n;
        float freq = (t < 0.5f) ? f1 : f2;
        float env = (t < 0.08f) ? (t / 0.08f) : ((t > 0.8f) ? ((1.0f - t) / 0.2f) : 1.0f);
        float s = sinf(2.0f * (float)M_PI * freq * ((float)i / (float)rate));
        buf[i] = clamp_i16(s * env * g * 12000.0f);
    }
    MixerHandle h = m->open_play(rate, 1, 16, "Earcon");
    if (!h) {
        free(buf);
        return 1;
    }
    float fg = 1.0f;
    mixer_write_pcm_scaled(m, h, buf, n * sizeof(int16_t), &fg, 1.0f);
    free(buf);
    mixer_wait_drain(m, h, ms + 800u, running);
    m->close_stream(h);
    return 0;
}

static int mixer_cmd_earcon(struct mixer_api *m, const char *name, int vol_pct,
                            volatile sig_atomic_t *running) {
    int hw_vol = read_vol_pct(60);
    if (vol_pct < 0) {
        mixer_set_hw_volume(hw_vol);
        vol_pct = (strcmp(name, "end") == 0 || strcmp(name, "volume") == 0) ? 75 : 100;
    } else {
        if (vol_pct > 100) vol_pct = 100;
        if (strcmp(name, "volume") == 0) {
            mixer_set_hw_volume(vol_pct);
            vol_pct = 75;
        }
    }

    char path[512];
    const char *env_dir = getenv("MAYPHUS_EARCON_DIR");
    if (env_dir && env_dir[0]) {
        int n = snprintf(path, sizeof(path), "%s/%s.wav", env_dir, name);
        if (n > 0 && (size_t)n < sizeof(path) && access(path, R_OK) == 0) {
            if (mixer_play_wav(m, path, vol_pct, running) == 0) return 0;
        }
    }
    const char *stock = NULL;
    if (strcmp(name, "wake") == 0) stock = "ui_wakesound.wav";
    else if (strcmp(name, "end") == 0) stock = "ui_endpointing.wav";
    else if (strcmp(name, "mute_on") == 0) stock = "state_privacy_mode_on.wav";
    else if (strcmp(name, "mute_off") == 0) stock = "state_privacy_mode_off.wav";
    if (stock) {
        int n = snprintf(path, sizeof(path), "%s/%s", EARCON_DIR_DEFAULT, stock);
        if (n > 0 && (size_t)n < sizeof(path) && access(path, R_OK) == 0) {
            if (mixer_play_wav(m, path, vol_pct, running) == 0) return 0;
        }
    }
    return mixer_play_synth_chime(m, name, vol_pct, running);
}

static int mixer_cmd_probe(struct mixer_api *m) {
    MixerHandle cap = m->open_rec("micAsr");
    if (!cap) {
        fprintf(stderr, "probe: FAIL MixerOpenRec(micAsr) returned NULL\n");
        return 1;
    }
    printf("probe: micAsr opened rate=%u ch=%u bits=%u bufSize=%u\n",
           m->get_rate ? m->get_rate(cap) : 0,
           m->get_num_ch ? m->get_num_ch(cap) : 0,
           m->get_bits ? m->get_bits(cap) : 0,
           m->get_buf_size ? m->get_buf_size(cap) : 0);

    int ok_blocks = 0;
    uint64_t sample_idx = 0;

    const char *manifest = getenv("MAYPHUS_PRYON_MANIFEST");
    if (!manifest || !manifest[0]) manifest = DEFAULT_PRYON_MANIFEST;

    struct pryon_api p;
    int pryon_ok = (load_pryon(&p) == 0);
    if (pryon_ok) {
        if (p.set_log_cb) p.set_log_cb(pryon_on_log);
        p.set_result_cb(pryon_on_result);
        if (p.model_set_new("probe-ms", manifest, "") != 0) {
            fprintf(stderr, "probe: FAIL PryonModelSet_New(%s)\n", manifest);
            pryon_ok = 0;
        } else {
            PryonMultichannelAudioFormat fmt;
            p.format_default(&fmt);
            if (p.decoder_new_spotter("probe-dec", "probe-ms", "pryon", fmt, "{}") != 0) {
                fprintf(stderr, "probe: FAIL PryonDecoder_NewSpotterAudioDecoder\n");
                p.model_set_delete("probe-ms");
                pryon_ok = 0;
            } else {
                printf("probe: pryon loaded ok (%s)\n", manifest);
            }
        }
    }

    for (int i = 0; i < 5; i++) {
        int status = 0;
        unsigned nbytes = 0;
        void *buf = m->get_buf_rec(cap, &status, &nbytes);
        if (!buf) {
            fprintf(stderr, "probe: block %d NULL (status=%d)\n", i, status);
            continue;
        }
        unsigned nsamples = nbytes / 2u;
        float rms = calc_rms_i16((const int16_t *)buf, nsamples);
        printf("probe: block %d bytes=%u samples=%u rms=%.1f\n", i, nbytes, nsamples, rms);
        if (pryon_ok && nsamples > 0) {
            int prc = p.decoder_push_samples("probe-dec", sample_idx, (const int16_t *)buf, nsamples);
            if (prc != 0) {
                fprintf(stderr, "probe: FAIL PryonDecoder_PushAudioEventSamples rc=%d\n", prc);
                pryon_ok = 0;
            }
            sample_idx += nsamples;
        }
        m->release_buf_rec(cap);
        ok_blocks++;
    }

    m->close_stream(cap);
    if (p.handle) {
        if (pryon_ok) {
            printf("probe: pryon push ok (samples=%llu)\n", (unsigned long long)sample_idx);
            p.decoder_delete("probe-dec");
            p.model_set_delete("probe-ms");
        }
        /* Intentionally skip dlclose(p.handle): libpryon.so C++ static destructors segfault on unload. */
    }
    return (ok_blocks > 0 && pryon_ok) ? 0 : 1;
}

int cmd_mixer_dispatch(int argc, char **argv, volatile sig_atomic_t *running) {
    if (strcmp(argv[1], "mute") == 0) {
        return 0;
    }

    /*
     * Amazon's `mixer` runs as uid/gid 1005 (audio) with supplementary group aipc (5105).
     * libmixerAPI creates descriptor files in /data/mixer_streams/ with 0660 perms, so
     * switch egid to audio (1005) while keeping euid=0 so mixer can open our mstream* files.
     */
    if (getegid() == 0) {
        (void)setegid(1005);
    }

    struct mixer_api m;
    if (load_mixer(&m) != 0) {
        return 1;
    }

    int rc = 1;
    if (strcmp(argv[1], "capture") == 0) {
        rc = mixer_cmd_capture(&m, running);
    } else if (strcmp(argv[1], "play") == 0) {
        int vol = (argc >= 3) ? atoi(argv[2]) : -1;
        rc = mixer_cmd_play(&m, vol, running);
    } else if (strcmp(argv[1], "earcon") == 0) {
        if (argc >= 3) {
            int vol = (argc >= 4) ? atoi(argv[3]) : -1;
            rc = mixer_cmd_earcon(&m, argv[2], vol, running);
        }
    } else if (strcmp(argv[1], "wav") == 0) {
        if (argc >= 3) {
            int vol = (argc >= 4) ? atoi(argv[3]) : read_vol_pct(70);
            rc = mixer_play_wav(&m, argv[2], vol, running);
        }
    } else if (strcmp(argv[1], "probe") == 0) {
        rc = mixer_cmd_probe(&m);
    } else if (strcmp(argv[1], "wake") == 0 || strcmp(argv[1], "wake-capture") == 0) {
        int continue_capture = (strcmp(argv[1], "wake-capture") == 0);
        rc = mixer_cmd_wake(&m, continue_capture, running);
    } else {
        fprintf(stderr, "mixer backend: unsupported subcommand '%s'\n", argv[1]);
    }

    dlclose(m.handle);
    return rc;
}
