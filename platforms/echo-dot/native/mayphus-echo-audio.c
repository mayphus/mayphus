#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <netdb.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#include "mww.h"

#ifndef M_PI
#define M_PI 3.14159265358979323846
#endif

#define JACK_STATE_PATH    "/sys/class/switch/h2w/state"
#define VOLUME_FILE_PATH   "/data/local/mayphus/volume"
#define EARCON_DIR_DEFAULT "/system/local/share/earcon/base"
#define HOLD_INFERENCES    33 /* ~1s warmup matching ESPHome microWakeWord */

int cmd_sync_clock(int argc, char **argv);

#define PCM_OUT 0x00000000u
#define PCM_IN  0x10000000u

#define CARD_DEFAULT    0u
#define PLAY_DEVICE     23u /* TLV320AIC3204 Playback */
#define CAPTURE_DEVICE  24u /* TLV320AIC3101 Capture  */
#define CAPTURE_CHANS   9u
#define CAPTURE_RATE    16000u
#define CAPTURE_PERIOD  256u
#define CAPTURE_COUNT   8u
#define PLAY_CHANS      2u
#define PLAY_RATE       48000u
#define PLAY_PERIOD     1024u
#define PLAY_COUNT      2u

struct pcm;
struct mixer;
struct mixer_ctl;

/* Standard Android 7.1.2 tinyalsa pcm_config layout. */
struct pcm_config {
    unsigned int channels;
    unsigned int rate;
    unsigned int period_size;
    unsigned int period_count;
    unsigned int format;
    unsigned int start_threshold;
    unsigned int stop_threshold;
    unsigned int silence_threshold;
    unsigned int avail_min;
};

struct tinyalsa_api {
    void *handle;
    struct pcm *(*pcm_open)(unsigned int card, unsigned int device,
                            unsigned int flags, struct pcm_config *config);
    int (*pcm_is_ready)(struct pcm *pcm);
    const char *(*pcm_get_error)(struct pcm *pcm);
    int (*pcm_read)(struct pcm *pcm, void *data, unsigned int count);
    int (*pcm_write)(struct pcm *pcm, const void *data, unsigned int count);
    int (*pcm_close)(struct pcm *pcm);
    unsigned int (*pcm_format_to_bits)(unsigned int format);
    unsigned int (*pcm_frames_to_bytes)(struct pcm *pcm, unsigned int frames);
    struct mixer *(*mixer_open)(unsigned int card);
    void (*mixer_close)(struct mixer *mixer);
    struct mixer_ctl *(*mixer_get_ctl_by_name)(struct mixer *mixer, const char *name);
    int (*mixer_ctl_set_enum_by_string)(struct mixer_ctl *ctl, const char *string);
    int (*mixer_ctl_set_value)(struct mixer_ctl *ctl, unsigned int id, int value);
};

static volatile sig_atomic_t g_running = 1;

static void handle_sig(int sig) {
    (void)sig;
    g_running = 0;
}

static int load_tinyalsa(struct tinyalsa_api *api) {
    memset(api, 0, sizeof(*api));
    api->handle = dlopen("/system/lib/libtinyalsa.so", RTLD_NOW);
    if (!api->handle) {
        api->handle = dlopen("libtinyalsa.so", RTLD_NOW);
    }
    if (!api->handle) {
        fprintf(stderr, "dlopen libtinyalsa.so failed: %s\n", dlerror());
        return -1;
    }

    api->pcm_open = dlsym(api->handle, "pcm_open");
    api->pcm_is_ready = dlsym(api->handle, "pcm_is_ready");
    api->pcm_get_error = dlsym(api->handle, "pcm_get_error");
    api->pcm_read = dlsym(api->handle, "pcm_read");
    api->pcm_write = dlsym(api->handle, "pcm_write");
    api->pcm_close = dlsym(api->handle, "pcm_close");
    api->pcm_format_to_bits = dlsym(api->handle, "pcm_format_to_bits");
    api->pcm_frames_to_bytes = dlsym(api->handle, "pcm_frames_to_bytes");
    api->mixer_open = dlsym(api->handle, "mixer_open");
    api->mixer_close = dlsym(api->handle, "mixer_close");
    api->mixer_get_ctl_by_name = dlsym(api->handle, "mixer_get_ctl_by_name");
    api->mixer_ctl_set_enum_by_string = dlsym(api->handle, "mixer_ctl_set_enum_by_string");
    api->mixer_ctl_set_value = dlsym(api->handle, "mixer_ctl_set_value");

    if (!api->pcm_open || !api->pcm_is_ready || !api->pcm_get_error ||
        !api->pcm_read || !api->pcm_write || !api->pcm_close ||
        !api->pcm_format_to_bits || !api->pcm_frames_to_bytes) {
        fprintf(stderr, "missing required symbol in libtinyalsa.so\n");
        dlclose(api->handle);
        return -1;
    }
    return 0;
}

static int is_jack_inserted(void) {
    int fd = open(JACK_STATE_PATH, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return 0;
    char buf[8];
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    return (n > 0 && buf[0] == '1') ? 1 : 0;
}

static int read_saved_volume(int fallback) {
    const char *path = getenv("MAYPHUS_VOLUME_FILE");
    if (!path || !path[0]) path = VOLUME_FILE_PATH;
    FILE *f = fopen(path, "r");
    if (!f) return fallback;
    int val = fallback;
    if (fscanf(f, "%d", &val) != 1) val = fallback;
    fclose(f);
    if (val < 5) val = 5;
    if (val > 100) val = 100;
    return val;
}

static float volume_pct_to_gain(int vol_pct) {
    if (vol_pct <= 0) return 0.0f;
    if (vol_pct > 100) vol_pct = 100;
    return powf((float)vol_pct / 100.0f, 1.8f);
}

static void set_speaker_amp(struct tinyalsa_api *api, int enable) {
    if (!api->mixer_open || !api->mixer_close || !api->mixer_get_ctl_by_name) {
        return;
    }
    struct mixer *mx = api->mixer_open(CARD_DEFAULT);
    if (!mx) return;

    struct mixer_ctl *dac = api->mixer_get_ctl_by_name(mx, "HP DAC Playback Switch");
    struct mixer_ctl *amp = api->mixer_get_ctl_by_name(mx, "Ext_Speaker_Amp_Switch");
    struct mixer_ctl *mux = api->mixer_get_ctl_by_name(mx, "Headphone_Speaker_Mux");
    struct mixer_ctl *dac_mux = api->mixer_get_ctl_by_name(mx, "Audio_DacMux_Setting");
    struct mixer_ctl *right_only = api->mixer_get_ctl_by_name(mx, "Right Channel Only");
    struct mixer_ctl *hp_gain = api->mixer_get_ctl_by_name(mx, "HP Driver Gain Volume");

    if (enable) {
        int jack = is_jack_inserted();
        if (mux && api->mixer_ctl_set_enum_by_string) {
            (void)api->mixer_ctl_set_enum_by_string(mux, jack ? "Headphone" : "Speaker");
        }
        if (dac_mux && api->mixer_ctl_set_enum_by_string) {
            (void)api->mixer_ctl_set_enum_by_string(dac_mux, jack ? "On" : "Off");
        }
        if (right_only && api->mixer_ctl_set_enum_by_string) {
            (void)api->mixer_ctl_set_enum_by_string(right_only, jack ? "Off" : "On");
        }
        if (hp_gain && api->mixer_ctl_set_value) {
            int g = jack ? 11 : 6;
            (void)api->mixer_ctl_set_value(hp_gain, 0, g);
            (void)api->mixer_ctl_set_value(hp_gain, 1, g);
        }
        if (dac && api->mixer_ctl_set_value) {
            (void)api->mixer_ctl_set_value(dac, 0, 1);
            (void)api->mixer_ctl_set_value(dac, 1, 1);
        }
        if (amp) {
            const char *target = jack ? "Off" : "On";
            int iv = jack ? 0 : 1;
            int rc = -1;
            if (api->mixer_ctl_set_enum_by_string) {
                rc = api->mixer_ctl_set_enum_by_string(amp, target);
            }
            if (rc != 0 && api->mixer_ctl_set_value) {
                rc = api->mixer_ctl_set_value(amp, 0, iv);
            }
            if (rc != 0) {
                fprintf(stderr, "failed to set Ext_Speaker_Amp_Switch=%s (rc=%d)\n", target, rc);
            }
        }
    } else {
        if (amp) {
            int rc = -1;
            if (api->mixer_ctl_set_enum_by_string) {
                rc = api->mixer_ctl_set_enum_by_string(amp, "Off");
            }
            if (rc != 0 && api->mixer_ctl_set_value) {
                rc = api->mixer_ctl_set_value(amp, 0, 0);
            }
            if (rc != 0) {
                fprintf(stderr, "failed to disable Ext_Speaker_Amp_Switch (rc=%d)\n", rc);
            }
        }
        if (dac && api->mixer_ctl_set_value) {
            (void)api->mixer_ctl_set_value(dac, 0, 0);
            (void)api->mixer_ctl_set_value(dac, 1, 0);
        }
    }

    api->mixer_close(mx);
}

static unsigned int find_s24_3le_format(struct tinyalsa_api *api) {
    for (unsigned int fmt = 0; fmt < 16; fmt++) {
        if (api->pcm_format_to_bits(fmt) == 24) {
            return fmt;
        }
    }
    return 4u;
}

static ssize_t write_all(int fd, const void *buf, size_t len) {
    const uint8_t *p = (const uint8_t *)buf;
    size_t sent = 0;
    while (sent < len && g_running) {
        ssize_t n = write(fd, p + sent, len - sent);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) return -1;
        sent += (size_t)n;
    }
    return (ssize_t)sent;
}

static ssize_t read_some(int fd, void *buf, size_t len) {
    for (;;) {
        ssize_t n = read(fd, buf, len);
        if (n < 0 && errno == EINTR) {
            if (!g_running) return 0;
            continue;
        }
        return n;
    }
}

static float extract_s24_3le_f(const uint8_t *sample3) {
    int32_t s24 = (int32_t)(((uint32_t)sample3[2] << 24) |
                            ((uint32_t)sample3[1] << 16) |
                            ((uint32_t)sample3[0] << 8)) >> 8;
    return (float)s24 / 256.0f;
}

static int16_t clamp_i16(float x) {
    if (x > 32767.0f) return 32767;
    if (x < -32768.0f) return -32768;
    return (int16_t)x;
}

struct bq_hpf {
    float z1;
    float z2;
};

/* 2nd-order Butterworth HPF, fc=80 Hz @ fs=16000 Hz (Direct Form II Transposed) */
static float bq_hpf_step(struct bq_hpf *f, float in) {
    const float b0 = 0.9780305f;
    const float b1 = -1.9560610f;
    const float b2 = 0.9780305f;
    const float a1 = -1.9555782f;
    const float a2 = 0.9565437f;
    float y = b0 * in + f->z1;
    f->z1 = b1 * in - a1 * y + f->z2;
    f->z2 = b2 * in - a2 * y;
    return y;
}

#define DENOISE_N    256u
#define DENOISE_HOP  128u
#define DENOISE_BINS (DENOISE_N / 2u + 1u)

static int g_denoise_tables_ready = 0;
static float g_denoise_win[DENOISE_N];
static float g_fft_cos[DENOISE_N / 2u];
static float g_fft_sin[DENOISE_N / 2u];

static void denoise_ensure_tables(void) {
    if (g_denoise_tables_ready) return;
    for (unsigned int i = 0; i < DENOISE_N; i++) {
        g_denoise_win[i] = 0.5f - 0.5f * cosf((2.0f * (float)M_PI * (float)i) / (float)DENOISE_N);
    }
    for (unsigned int i = 0; i < DENOISE_N / 2u; i++) {
        float ang = (-2.0f * (float)M_PI * (float)i) / (float)DENOISE_N;
        g_fft_cos[i] = cosf(ang);
        g_fft_sin[i] = sinf(ang);
    }
    g_denoise_tables_ready = 1;
}

static void fft256(float *re, float *im) {
    /* Bit-reversal permutation */
    for (unsigned int i = 1, j = 0; i < DENOISE_N; i++) {
        unsigned int bit = DENOISE_N >> 1;
        for (; j & bit; bit >>= 1) j ^= bit;
        j ^= bit;
        if (i < j) {
            float tr = re[i]; re[i] = re[j]; re[j] = tr;
            float ti = im[i]; im[i] = im[j]; im[j] = ti;
        }
    }
    for (unsigned int len = 2; len <= DENOISE_N; len <<= 1) {
        unsigned int half = len >> 1;
        unsigned int step = DENOISE_N / len;
        for (unsigned int i = 0; i < DENOISE_N; i += len) {
            unsigned int tw = 0;
            for (unsigned int j = 0; j < half; j++) {
                float wr = g_fft_cos[tw];
                float wi = g_fft_sin[tw];
                unsigned int u = i + j;
                unsigned int v = u + half;
                float xr = re[v] * wr - im[v] * wi;
                float xi = re[v] * wi + im[v] * wr;
                re[v] = re[u] - xr;
                im[v] = im[u] - xi;
                re[u] += xr;
                im[u] += xi;
                tw += step;
            }
        }
    }
}

#define NUM_BEAMS 6u

/* Echo Dot 2 (biscuit) perimeter mics: ch0..ch5 clockwise at 330, 30, 90, 150, 210, 270 deg; ch6 center. */
struct multibeam {
    struct bq_hpf hpf[7];
    float prev[7][4];
    int off[NUM_BEAMS][6];
    float w0[NUM_BEAMS][6];
    float w1[NUM_BEAMS][6];
    float beam_bg[NUM_BEAMS];
    float beam_score[NUM_BEAMS];
    int active_beam;
};

static void multibeam_init(struct multibeam *mb) {
    memset(mb, 0, sizeof(*mb));
    const float tau_max = 0.034f / 343.0f * (float)CAPTURE_RATE; /* ~1.586 samples */
    for (unsigned int b = 0; b < NUM_BEAMS; b++) {
        mb->beam_bg[b] = 25.0f;
        for (unsigned int m = 0; m < 6u; m++) {
            float delay = tau_max * cosf((float)((int)b - (int)m) * (float)M_PI / 3.0f);
            float pos = 2.0f - delay;
            if (pos < 0.0f) pos = 0.0f;
            if (pos > 3.999f) pos = 3.999f;
            int idx = (int)floorf(pos);
            float frac = pos - (float)idx;
            mb->off[b][m] = idx;
            mb->w1[b][m] = frac;
            mb->w0[b][m] = 1.0f - frac;
        }
    }
    mb->active_beam = -1;
}

static void multibeam_compute_all(struct multibeam *mb, const uint8_t *in_buf,
                                  unsigned int frame_bytes, unsigned int n,
                                  float beams[NUM_BEAMS][CAPTURE_PERIOD],
                                  float ch6_out[CAPTURE_PERIOD]) {
    if (n > CAPTURE_PERIOD) n = CAPTURE_PERIOD;
    float pad[7][4 + CAPTURE_PERIOD];
    for (unsigned int c = 0; c < 7u; c++) {
        memcpy(pad[c], mb->prev[c], 4u * sizeof(float));
    }
    for (unsigned int i = 0; i < n; i++) {
        const uint8_t *frame = in_buf + ((size_t)i * frame_bytes);
        for (unsigned int c = 0; c < 7u; c++) {
            pad[c][4u + i] = bq_hpf_step(&mb->hpf[c], extract_s24_3le_f(frame + (size_t)c * 3u));
        }
    }

    const float *ref6 = pad[6] + 2;
    const float inv7 = 1.0f / 7.0f;
    for (unsigned int b = 0; b < NUM_BEAMS; b++) {
        float *dst = beams[b];
        for (unsigned int i = 0; i < n; i++) {
            float sum = ref6[i];
            for (unsigned int m = 0; m < 6u; m++) {
                int idx = mb->off[b][m] + (int)i;
                sum += mb->w0[b][m] * pad[m][idx] + mb->w1[b][m] * pad[m][idx + 1];
            }
            dst[i] = sum * inv7;
        }
    }
    if (ch6_out) {
        memcpy(ch6_out, ref6, n * sizeof(float));
    }

    for (unsigned int c = 0; c < 7u; c++) {
        memcpy(mb->prev[c], pad[c] + n, 4u * sizeof(float));
    }
}

static void multibeam_select_capture(struct multibeam *mb,
                                     const float beams[NUM_BEAMS][CAPTURE_PERIOD],
                                     const float ch6[CAPTURE_PERIOD],
                                     unsigned int n, int freeze_beam,
                                     float *out, int *out_doa_changed) {
    if (n == 0) return;
    int prev_beam = mb->active_beam;
    if (out_doa_changed) *out_doa_changed = 0;

    if (!freeze_beam) {
        int best_b = -1;
        float max_snr = 0.0f;
        for (unsigned int b = 0; b < NUM_BEAMS; b++) {
            double sq = 0.0;
            for (unsigned int i = 0; i < n; i++) {
                sq += (double)beams[b][i] * (double)beams[b][i];
            }
            float rms = (float)sqrt(sq / (double)n);
            if (rms < mb->beam_bg[b]) {
                mb->beam_bg[b] = 0.90f * mb->beam_bg[b] + 0.10f * rms;
            } else {
                mb->beam_bg[b] = 0.996f * mb->beam_bg[b] + 0.004f * rms;
            }
            if (mb->beam_bg[b] < 2.0f) mb->beam_bg[b] = 2.0f;
            float snr = rms / (mb->beam_bg[b] + 1.0f);
            mb->beam_score[b] = 0.70f * mb->beam_score[b] + 0.30f * snr;
            if (snr > max_snr) {
                max_snr = snr;
                best_b = (int)b;
            }
        }
        if (best_b >= 0 && max_snr > 1.45f) {
            if (mb->active_beam < 0 ||
                mb->beam_score[best_b] > 1.08f * mb->beam_score[mb->active_beam]) {
                mb->active_beam = best_b;
            }
        }
    }

    const float *cur = (mb->active_beam >= 0) ? beams[mb->active_beam] : ch6;
    if (mb->active_beam != prev_beam && n > 0) {
        const float *old = (prev_beam >= 0) ? beams[prev_beam] : ch6;
        float inv_n = 1.0f / (float)n;
        for (unsigned int i = 0; i < n; i++) {
            float t = (float)(i + 1u) * inv_n;
            out[i] = old[i] * (1.0f - t) + cur[i] * t;
        }
        if (out_doa_changed && mb->active_beam >= 0) {
            *out_doa_changed = 1;
        }
    } else {
        memcpy(out, cur, n * sizeof(float));
    }
}

struct spectral_denoise {
    float in_ring[DENOISE_N];
    float ola[DENOISE_HOP];
    float noise_psd[DENOISE_BINS];
    float gain_prev[DENOISE_BINS];
    int init_frames;
};

static void denoise_init(struct spectral_denoise *sd) {
    denoise_ensure_tables();
    memset(sd, 0, sizeof(*sd));
    for (unsigned int k = 0; k < DENOISE_BINS; k++) {
        sd->gain_prev[k] = 1.0f;
    }
}

static void denoise_process_hop(struct spectral_denoise *sd, const float *in_hop,
                                int freeze_noise, float *out_hop) {
    memmove(sd->in_ring, sd->in_ring + DENOISE_HOP, DENOISE_HOP * sizeof(float));
    memcpy(sd->in_ring + DENOISE_HOP, in_hop, DENOISE_HOP * sizeof(float));

    float re[DENOISE_N];
    float im[DENOISE_N];
    for (unsigned int i = 0; i < DENOISE_N; i++) {
        re[i] = sd->in_ring[i] * g_denoise_win[i];
        im[i] = 0.0f;
    }

    fft256(re, im);

    for (unsigned int k = 0; k < DENOISE_BINS; k++) {
        float psd = re[k] * re[k] + im[k] * im[k];
        if (sd->init_frames < 4) {
            sd->noise_psd[k] = (sd->init_frames == 0)
                ? psd
                : (0.7f * sd->noise_psd[k] + 0.3f * psd);
        } else if (!freeze_noise) {
            float npsd = sd->noise_psd[k];
            if (psd < npsd) {
                sd->noise_psd[k] = 0.85f * npsd + 0.15f * psd;
            } else if (psd < 3.0f * npsd) {
                sd->noise_psd[k] = 0.992f * npsd + 0.008f * psd;
            } else {
                sd->noise_psd[k] = 0.9995f * npsd + 0.0005f * psd;
            }
        }
        float snr = psd / (sd->noise_psd[k] + 1e-3f);
        float g = 1.0f - 1.4f / (snr + 1e-3f);
        if (g < 0.12f) g = 0.12f;
        if (g > 1.0f) g = 1.0f;
        float gs = 0.5f * sd->gain_prev[k] + 0.5f * g;
        sd->gain_prev[k] = gs;
        re[k] *= gs;
        im[k] *= gs;
        if (k > 0 && k < DENOISE_N / 2u) {
            unsigned int mk = DENOISE_N - k;
            re[mk] *= gs;
            im[mk] *= gs;
        }
    }
    if (sd->init_frames < 4) {
        sd->init_frames++;
    }

    /* Inverse FFT via conjugate */
    for (unsigned int i = 0; i < DENOISE_N; i++) im[i] = -im[i];
    fft256(re, im);
    const float inv_n = 1.0f / (float)DENOISE_N;
    for (unsigned int i = 0; i < DENOISE_HOP; i++) {
        out_hop[i] = sd->ola[i] + re[i] * inv_n;
        sd->ola[i] = re[DENOISE_HOP + i] * inv_n;
    }
}

static void denoise_process_period(struct spectral_denoise *sd, const float *in,
                                   unsigned int n, int freeze_noise, float *out) {
    unsigned int off = 0;
    while (off + DENOISE_HOP <= n) {
        denoise_process_hop(sd, in + off, freeze_noise, out + off);
        off += DENOISE_HOP;
    }
    if (off < n) {
        memcpy(out + off, in + off, (n - off) * sizeof(float));
    }
}

struct agc_state {
    float gain;
    float noise_rms;
    float env_rms;
};

static void agc_init(struct agc_state *agc) {
    agc->gain = 16.0f;
    agc->noise_rms = 30.0f;
    agc->env_rms = 30.0f;
}

static void agc_process_period(struct agc_state *agc, const float *in,
                               int16_t *out, unsigned int n, float max_gain,
                               int enable_expander, double *out_sum_sq) {
    if (n == 0) {
        if (out_sum_sq) *out_sum_sq = 0.0;
        return;
    }
    const float min_gain = 0.5f;
    const float peak_limit = 26000.0f;

    double sum_sq = 0.0;
    float peak = 0.0f;
    for (unsigned int i = 0; i < n; i++) {
        float a = fabsf(in[i]);
        if (a > peak) peak = a;
        sum_sq += (double)in[i] * (double)in[i];
    }
    float rms = (float)sqrt(sum_sq / (double)n);

    float target_rms = 2400.0f;
    float eff_max = max_gain;
    float snr = 10.0f;
    if (enable_expander) {
        agc->env_rms = 0.65f * agc->env_rms + 0.35f * rms;
        if (rms < agc->noise_rms) {
            agc->noise_rms = 0.88f * agc->noise_rms + 0.12f * rms;
        } else {
            agc->noise_rms = 0.998f * agc->noise_rms + 0.002f * rms;
        }
        if (agc->noise_rms < 4.0f) agc->noise_rms = 4.0f;
        if (agc->noise_rms > 200.0f) agc->noise_rms = 200.0f;

        snr = agc->env_rms / (agc->noise_rms + 1.0f);
        if (snr <= 1.35f) {
            target_rms = 130.0f;
            eff_max = 6.0f;
        } else if (snr >= 2.2f) {
            target_rms = 2400.0f;
            eff_max = max_gain;
        } else {
            float t = (snr - 1.35f) / 0.85f;
            target_rms = 130.0f + t * (2400.0f - 130.0f);
            eff_max = 6.0f + t * (max_gain - 6.0f);
        }
    }

    float desired = eff_max;
    if (rms > 1.0f) {
        desired = target_rms / rms;
        if (desired < min_gain) desired = min_gain;
        if (desired > eff_max) desired = eff_max;
    }

    float prev_gain = agc->gain;
    float next_gain;
    if (desired < prev_gain) {
        next_gain = 0.5f * prev_gain + 0.5f * desired;
    } else if (enable_expander && snr >= 1.6f) {
        next_gain = 0.55f * prev_gain + 0.45f * desired;
    } else if (enable_expander) {
        next_gain = 0.88f * prev_gain + 0.12f * desired;
    } else {
        next_gain = 0.94f * prev_gain + 0.06f * desired;
    }

    if (peak > 1.0f) {
        float peak_cap = peak_limit / peak;
        if (peak_cap < min_gain) peak_cap = min_gain;
        if (next_gain > peak_cap) next_gain = peak_cap;
        if (prev_gain > peak_cap) prev_gain = peak_cap;
    }
    agc->gain = next_gain;

    double out_sq = 0.0;
    float inv_n = 1.0f / (float)n;
    for (unsigned int i = 0; i < n; i++) {
        float g = prev_gain + (next_gain - prev_gain) * ((float)(i + 1) * inv_n);
        int16_t s = clamp_i16(in[i] * g);
        out[i] = s;
        out_sq += (double)s * (double)s;
    }
    if (out_sum_sq) *out_sum_sq = out_sq;
}

#define AEC_N     256u
#define AEC_HOP   128u
#define AEC_BINS  (AEC_N / 2u + 1u)
#define AEC_PARTS 8u /* 8 * 128 = 1024 taps = 64 ms @ 16 kHz */

struct aec_state {
    float x_time[AEC_N];
    float X_re[AEC_PARTS][AEC_BINS];
    float X_im[AEC_PARTS][AEC_BINS];
    float W_re[AEC_PARTS][AEC_BINS];
    float W_im[AEC_PARTS][AEC_BINS];
    float S[AEC_BINS];
    unsigned int head;
    float sup;
    float echo_gain;
    float ref_env;
    float y_env;
    int dt_streak;
    int ref_hangover;
    int warmup_blocks;
};

static void aec_init(struct aec_state *aec) {
    denoise_ensure_tables();
    memset(aec, 0, sizeof(*aec));
    aec->sup = 1.0f;
    aec->echo_gain = 2.2f;
}

static void aec_constrain_partition(struct aec_state *aec, unsigned int p) {
    float re[AEC_N];
    float im[AEC_N];
    memcpy(re, aec->W_re[p], AEC_BINS * sizeof(float));
    memcpy(im, aec->W_im[p], AEC_BINS * sizeof(float));
    for (unsigned int k = 1u; k < AEC_N / 2u; k++) {
        re[AEC_N - k] = re[k];
        im[AEC_N - k] = -im[k];
    }
    for (unsigned int i = 0; i < AEC_N; i++) im[i] = -im[i];
    fft256(re, im);
    const float inv_n = 1.0f / (float)AEC_N;
    for (unsigned int i = 0; i < AEC_HOP; i++) {
        re[i] *= inv_n;
    }
    memset(re + AEC_HOP, 0, AEC_HOP * sizeof(float));
    memset(im, 0, sizeof(im));
    fft256(re, im);
    memcpy(aec->W_re[p], re, AEC_BINS * sizeof(float));
    memcpy(aec->W_im[p], im, AEC_BINS * sizeof(float));
}

static int aec_process_hop(struct aec_state *aec, const float *mic_hop,
                           const float *ref_hop, float *out_hop,
                           float *sup_hop,
                           float *out_ref_rms, float *out_mic_rms,
                           float *out_err_rms) {
    double ref_sq = 0.0;
    double mic_sq = 0.0;
    for (unsigned int i = 0; i < AEC_HOP; i++) {
        ref_sq += (double)ref_hop[i] * (double)ref_hop[i];
        mic_sq += (double)mic_hop[i] * (double)mic_hop[i];
    }
    float ref_rms = (float)sqrt(ref_sq / (double)AEC_HOP);
    float mic_rms = (float)sqrt(mic_sq / (double)AEC_HOP);

    if (ref_rms > 1.5f) {
        aec->ref_hangover = 16; /* ~128 ms reverb tail */
    } else if (aec->ref_hangover > 0) {
        aec->ref_hangover--;
    }

    if (aec->ref_hangover == 0) {
        memset(aec->x_time, 0, sizeof(aec->x_time));
        memset(aec->X_re, 0, sizeof(aec->X_re));
        memset(aec->X_im, 0, sizeof(aec->X_im));
        memset(aec->S, 0, sizeof(aec->S));
        aec->warmup_blocks = 0;
        aec->sup = 1.0f;
        aec->ref_env = 0.0f;
        aec->y_env = 0.0f;
        aec->dt_streak = 0;
        memcpy(out_hop, mic_hop, AEC_HOP * sizeof(float));
        for (unsigned int i = 0; i < AEC_HOP; i++) {
            sup_hop[i] = 1.0f;
        }
        if (out_ref_rms) *out_ref_rms = ref_rms;
        if (out_mic_rms) *out_mic_rms = mic_rms;
        if (out_err_rms) *out_err_rms = mic_rms;
        return 0;
    }

    if (aec->warmup_blocks < 1000) {
        aec->warmup_blocks++;
    }

    /* Overlap-save input spectrum X[head] */
    memmove(aec->x_time, aec->x_time + AEC_HOP, AEC_HOP * sizeof(float));
    memcpy(aec->x_time + AEC_HOP, ref_hop, AEC_HOP * sizeof(float));
    float re[AEC_N];
    float im[AEC_N];
    memcpy(re, aec->x_time, AEC_N * sizeof(float));
    memset(im, 0, sizeof(im));
    fft256(re, im);
    unsigned int h = aec->head;
    memcpy(aec->X_re[h], re, AEC_BINS * sizeof(float));
    memcpy(aec->X_im[h], im, AEC_BINS * sizeof(float));

    /* Partitioned-block frequency-domain convolution across 8 partitions (64 ms) */
    float Y_re[AEC_BINS];
    float Y_im[AEC_BINS];
    memset(Y_re, 0, sizeof(Y_re));
    memset(Y_im, 0, sizeof(Y_im));
    for (unsigned int p = 0; p < AEC_PARTS; p++) {
        unsigned int idx = (h + AEC_PARTS - p) & (AEC_PARTS - 1u);
        const float *xr = aec->X_re[idx];
        const float *xi = aec->X_im[idx];
        const float *wr = aec->W_re[p];
        const float *wi = aec->W_im[p];
        for (unsigned int k = 0; k < AEC_BINS; k++) {
            Y_re[k] += wr[k] * xr[k] - wi[k] * xi[k];
            Y_im[k] += wr[k] * xi[k] + wi[k] * xr[k];
        }
    }

    memcpy(re, Y_re, AEC_BINS * sizeof(float));
    memcpy(im, Y_im, AEC_BINS * sizeof(float));
    for (unsigned int k = 1u; k < AEC_N / 2u; k++) {
        re[AEC_N - k] = re[k];
        im[AEC_N - k] = -im[k];
    }
    /* Inverse FFT via conjugate */
    for (unsigned int i = 0; i < AEC_N; i++) im[i] = -im[i];
    fft256(re, im);

    const float inv_n = 1.0f / (float)AEC_N;
    float err_hop[AEC_HOP];
    double y_sq = 0.0;
    double err_sq = 0.0;
    for (unsigned int i = 0; i < AEC_HOP; i++) {
        float y = re[AEC_HOP + i] * inv_n;
        float e = mic_hop[i] - y;
        err_hop[i] = e;
        y_sq += (double)y * (double)y;
        err_sq += (double)e * (double)e;
    }
    float y_rms = (float)sqrt(y_sq / (double)AEC_HOP);
    float err_rms = (float)sqrt(err_sq / (double)AEC_HOP);
    aec->ref_env = fmaxf(ref_rms, 0.88f * aec->ref_env);
    aec->y_env = fmaxf(y_rms, 0.86f * aec->y_env);

    if (ref_rms > 120.0f && mic_rms < 2.6f * ref_rms) {
        float g_inst = mic_rms / ref_rms;
        if (g_inst > aec->echo_gain) {
            aec->echo_gain = 0.85f * aec->echo_gain + 0.15f * g_inst;
        } else {
            aec->echo_gain = 0.992f * aec->echo_gain + 0.008f * g_inst;
        }
        if (aec->echo_gain < 0.5f) aec->echo_gain = 0.5f;
        if (aec->echo_gain > 3.0f) aec->echo_gain = 3.0f;
    }

    /* Guard against onset divergence: never let AEC amplify speaker echo. */
    int diverged = 0;
    if (err_rms > 1.08f * mic_rms && mic_rms > 10.0f) {
        diverged = 1;
        err_rms = mic_rms;
        memcpy(err_hop, mic_hop, AEC_HOP * sizeof(float));
        if (mic_rms > 0.0f && y_rms > 1.35f * mic_rms) {
            for (unsigned int p = 0; p < AEC_PARTS; p++) {
                for (unsigned int k = 0; k < AEC_BINS; k++) {
                    aec->W_re[p][k] *= 0.80f;
                    aec->W_im[p][k] *= 0.80f;
                }
            }
        }
    } else {
        memset(re, 0, AEC_HOP * sizeof(float));
        memcpy(re + AEC_HOP, err_hop, AEC_HOP * sizeof(float));
        memset(im, 0, sizeof(im));
        fft256(re, im);

        float est_echo = fmaxf(y_rms, aec->echo_gain * ref_rms);
        int double_talk = (mic_rms > 1.45f * est_echo + 80.0f)
            || (y_rms > 0.55f * mic_rms && err_rms > 1.35f * y_rms + 80.0f);
        float mu = double_talk ? 0.015f : 0.48f;
        for (unsigned int k = 0; k < AEC_BINS; k++) {
            float px = 0.0f;
            for (unsigned int p = 0; p < AEC_PARTS; p++) {
                unsigned int idx = (h + AEC_PARTS - p) & (AEC_PARTS - 1u);
                float xr = aec->X_re[idx][k];
                float xi = aec->X_im[idx][k];
                px += xr * xr + xi * xi;
            }
            float s_k = 0.85f * aec->S[k] + 0.15f * px;
            aec->S[k] = s_k;
            if (px > 4096.0f) {
                float norm = mu / (s_k + 800000.0f);
                float er = re[k] * norm;
                float ei = im[k] * norm;
                for (unsigned int p = 0; p < AEC_PARTS; p++) {
                    unsigned int idx = (h + AEC_PARTS - p) & (AEC_PARTS - 1u);
                    float xr = aec->X_re[idx][k];
                    float xi = aec->X_im[idx][k];
                    /* W += norm * E * conj(X) */
                    float wr = aec->W_re[p][k] * 0.9995f + (er * xr + ei * xi);
                    float wi = aec->W_im[p][k] * 0.9995f + (ei * xr - er * xi);
                    if (wr > 20.0f) wr = 20.0f;
                    if (wr < -20.0f) wr = -20.0f;
                    if (wi > 20.0f) wi = 20.0f;
                    if (wi < -20.0f) wi = -20.0f;
                    aec->W_re[p][k] = wr;
                    aec->W_im[p][k] = wi;
                }
            }
        }
        aec_constrain_partition(aec, 0u);
        aec_constrain_partition(aec, 1u + (h % (AEC_PARTS - 1u)));
    }

    aec->head = (h + 1u) & (AEC_PARTS - 1u);

    int converged = (aec->y_env > 0.35f * aec->echo_gain * aec->ref_env);
    float res_floor = converged
        ? (fmaxf(0.55f * aec->y_env, 0.48f * aec->echo_gain * aec->ref_env) + 90.0f)
        : (fmaxf(0.70f * aec->y_env, 0.62f * aec->echo_gain * aec->ref_env) + 90.0f);
    if (!diverged && aec->warmup_blocks > 20 && err_rms > res_floor) {
        if (aec->dt_streak < 100) aec->dt_streak++;
    } else {
        aec->dt_streak = 0;
    }

    float target_sup;
    if (diverged || aec->warmup_blocks <= 20 || aec->dt_streak < 5) {
        target_sup = 0.008f;
    } else if (err_rms >= 1.75f * res_floor) {
        target_sup = 1.0f;
    } else {
        target_sup = 0.008f + 0.992f * ((err_rms - res_floor) / (0.75f * res_floor));
    }
    /* Release gently during the post-playback reverb tail so follow-up speech isn't clipped. */
    if (ref_rms <= 15.0f && aec->ref_hangover > 0 && aec->ref_hangover <= 10) {
        float tail_floor = 0.25f + 0.75f * ((float)(10 - aec->ref_hangover) / 10.0f);
        if (target_sup < tail_floor) target_sup = tail_floor;
    }

    float prev_sup = aec->sup;
    float next_sup;
    if (diverged || aec->warmup_blocks <= 20) {
        prev_sup = 0.008f;
        next_sup = 0.008f;
    } else {
        next_sup = (target_sup > prev_sup)
            ? (0.60f * prev_sup + 0.40f * target_sup)
            : (0.45f * prev_sup + 0.55f * target_sup);
    }
    aec->sup = next_sup;

    memcpy(out_hop, err_hop, AEC_HOP * sizeof(float));
    float inv_hop = 1.0f / (float)AEC_HOP;
    for (unsigned int i = 0; i < AEC_HOP; i++) {
        sup_hop[i] = prev_sup + (next_sup - prev_sup) * ((float)(i + 1u) * inv_hop);
    }

    if (out_ref_rms) *out_ref_rms = ref_rms;
    if (out_mic_rms) *out_mic_rms = mic_rms;
    if (out_err_rms) *out_err_rms = err_rms;
    return 1;
}

static int aec_process_period(struct aec_state *aec, const float *mic_in,
                              const float *ref_in, float *out, float *sup_out,
                              unsigned int n,
                              float *out_ref_rms, float *out_mic_rms,
                              float *out_err_rms) {
    unsigned int off = 0;
    int active = 0;
    float ref_r = 0.0f, mic_r = 0.0f, err_r = 0.0f;
    while (off + AEC_HOP <= n) {
        float rr = 0.0f, mr = 0.0f, er = 0.0f;
        if (aec_process_hop(aec, mic_in + off, ref_in + off, out + off,
                            sup_out + off, &rr, &mr, &er)) {
            active = 1;
        }
        ref_r = rr;
        mic_r = mr;
        err_r = er;
        off += AEC_HOP;
    }
    if (off < n) {
        memcpy(out + off, mic_in + off, (n - off) * sizeof(float));
        for (unsigned int i = off; i < n; i++) {
            sup_out[i] = 1.0f;
        }
    }
    if (out_ref_rms) *out_ref_rms = ref_r;
    if (out_mic_rms) *out_mic_rms = mic_r;
    if (out_err_rms) *out_err_rms = err_r;
    return active;
}

static int cmd_capture(struct tinyalsa_api *api, int ch) {
    if (ch < 0 || ch >= (int)CAPTURE_CHANS) {
        fprintf(stderr, "invalid channel %d (expected 0..%u)\n", ch, CAPTURE_CHANS - 1);
        return 1;
    }

    struct pcm_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.channels = CAPTURE_CHANS;
    cfg.rate = CAPTURE_RATE;
    cfg.period_size = CAPTURE_PERIOD;
    cfg.period_count = CAPTURE_COUNT;
    cfg.format = find_s24_3le_format(api);

    struct pcm *pcm = api->pcm_open(CARD_DEFAULT, CAPTURE_DEVICE, PCM_IN, &cfg);
    if (!pcm || !api->pcm_is_ready(pcm)) {
        fprintf(stderr, "pcm_open capture failed: %s\n", pcm ? api->pcm_get_error(pcm) : "null");
        if (pcm) api->pcm_close(pcm);
        return 1;
    }

    unsigned int frame_bytes = api->pcm_frames_to_bytes(pcm, 1);
    if (frame_bytes != CAPTURE_CHANS * 3u) {
        fprintf(stderr, "unexpected frame_bytes=%u (expected %u, fmt=%u)\n",
                frame_bytes, CAPTURE_CHANS * 3u, cfg.format);
        api->pcm_close(pcm);
        return 1;
    }

    size_t in_bytes = (size_t)CAPTURE_PERIOD * frame_bytes;
    uint8_t *in_buf = malloc(in_bytes);
    int16_t out_buf[CAPTURE_PERIOD];
    if (!in_buf) {
        fprintf(stderr, "malloc failed\n");
        api->pcm_close(pcm);
        return 1;
    }

    struct multibeam *mb = calloc(1, sizeof(*mb));
    struct aec_state *aec = calloc(1, sizeof(*aec));
    if (!mb || !aec) {
        free(mb);
        free(aec);
        free(in_buf);
        api->pcm_close(pcm);
        return 1;
    }
    multibeam_init(mb);
    aec_init(aec);

    struct bq_hpf hpf_mic;
    struct bq_hpf hpf_ref;
    memset(&hpf_mic, 0, sizeof(hpf_mic));
    memset(&hpf_ref, 0, sizeof(hpf_ref));
    struct spectral_denoise denoise;
    denoise_init(&denoise);
    struct agc_state agc;
    agc_init(&agc);
    float beams[NUM_BEAMS][CAPTURE_PERIOD];
    float ch6_buf[CAPTURE_PERIOD];
    float mic_hp[CAPTURE_PERIOD];
    float ref_hp[CAPTURE_PERIOD];
    float aec_buf[CAPTURE_PERIOD];
    float sup_buf[CAPTURE_PERIOD];
    float den_buf[CAPTURE_PERIOD];
    unsigned int log_periods = 0;
    int logged_first_ref = 0;

    while (g_running) {
        int rc = api->pcm_read(pcm, in_buf, (unsigned int)in_bytes);
        if (rc != 0) {
            fprintf(stderr, "pcm_read failed: %s\n", api->pcm_get_error(pcm));
            break;
        }
        if (ch == 6) {
            int doa_changed = 0;
            multibeam_compute_all(mb, in_buf, frame_bytes, CAPTURE_PERIOD, beams, ch6_buf);
            multibeam_select_capture(mb, beams, ch6_buf, CAPTURE_PERIOD,
                                     aec->ref_hangover > 0, mic_hp, &doa_changed);
            if (doa_changed && mb->active_beam >= 0) {
                fprintf(stderr, "DOA %d %d\n", mb->active_beam, (330 + 60 * mb->active_beam) % 360);
                fflush(stderr);
            }
            for (unsigned int i = 0; i < CAPTURE_PERIOD; i++) {
                const uint8_t *frame = in_buf + ((size_t)i * frame_bytes);
                float ref_raw = 0.5f * (extract_s24_3le_f(frame + 7u * 3u) +
                                        extract_s24_3le_f(frame + 8u * 3u));
                ref_hp[i] = bq_hpf_step(&hpf_ref, ref_raw);
            }
        } else {
            for (unsigned int i = 0; i < CAPTURE_PERIOD; i++) {
                const uint8_t *frame = in_buf + ((size_t)i * frame_bytes);
                mic_hp[i] = bq_hpf_step(&hpf_mic, extract_s24_3le_f(frame + (size_t)ch * 3u));
                float ref_raw = 0.5f * (extract_s24_3le_f(frame + 7u * 3u) +
                                        extract_s24_3le_f(frame + 8u * 3u));
                ref_hp[i] = bq_hpf_step(&hpf_ref, ref_raw);
            }
        }
        float ref_rms = 0.0f, mic_rms = 0.0f, err_rms = 0.0f;
        int ref_active = aec_process_period(aec, mic_hp, ref_hp, aec_buf, sup_buf, CAPTURE_PERIOD,
                                            &ref_rms, &mic_rms, &err_rms);
        denoise_process_period(&denoise, aec_buf, CAPTURE_PERIOD, ref_active, den_buf);
        agc_process_period(&agc, den_buf, out_buf, CAPTURE_PERIOD,
                           ref_active ? 10.0f : 36.0f, ref_active ? 0 : 1, NULL);
        if (ref_active) {
            for (unsigned int i = 0; i < CAPTURE_PERIOD; i++) {
                out_buf[i] = clamp_i16((float)out_buf[i] * sup_buf[i]);
            }
        }
        if (ref_rms > 10.0f) {
            if (!logged_first_ref || (++log_periods % 64u == 0u)) {
                fprintf(stderr, "aec ref=%.0f mic=%.0f err=%.0f sup=%.3f\n",
                        ref_rms, mic_rms, err_rms, aec->sup);
                fflush(stderr);
                logged_first_ref = 1;
            }
        }
        if (write_all(STDOUT_FILENO, out_buf, sizeof(out_buf)) < 0) {
            break;
        }
    }

    free(mb);
    free(aec);
    free(in_buf);
    api->pcm_close(pcm);
    return 0;
}

static int cmd_probe(struct tinyalsa_api *api) {
    struct pcm_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.channels = CAPTURE_CHANS;
    cfg.rate = CAPTURE_RATE;
    cfg.period_size = CAPTURE_PERIOD;
    cfg.period_count = CAPTURE_COUNT;
    cfg.format = find_s24_3le_format(api);

    struct pcm *pcm = api->pcm_open(CARD_DEFAULT, CAPTURE_DEVICE, PCM_IN, &cfg);
    if (!pcm || !api->pcm_is_ready(pcm)) {
        fprintf(stderr, "pcm_open probe failed (fmt=%u): %s\n",
                cfg.format, pcm ? api->pcm_get_error(pcm) : "null");
        if (pcm) api->pcm_close(pcm);
        return 1;
    }

    unsigned int frame_bytes = api->pcm_frames_to_bytes(pcm, 1);
    size_t in_bytes = (size_t)CAPTURE_PERIOD * frame_bytes;
    uint8_t *in_buf = malloc(in_bytes);
    if (!in_buf) {
        api->pcm_close(pcm);
        return 1;
    }

    double sum_sq[CAPTURE_CHANS];
    memset(sum_sq, 0, sizeof(sum_sq));
    const int periods = 16;
    int read_ok = 0;

    for (int p = 0; p < periods && g_running; p++) {
        if (api->pcm_read(pcm, in_buf, (unsigned int)in_bytes) != 0) {
            fprintf(stderr, "pcm_read failed on period %d: %s\n", p, api->pcm_get_error(pcm));
            break;
        }
        read_ok++;
        if (frame_bytes == CAPTURE_CHANS * 3u) {
            for (unsigned int i = 0; i < CAPTURE_PERIOD; i++) {
                const uint8_t *frame = in_buf + ((size_t)i * frame_bytes);
                for (unsigned int c = 0; c < CAPTURE_CHANS; c++) {
                    double s = (double)extract_s24_3le_f(frame + (size_t)c * 3u);
                    sum_sq[c] += s * s;
                }
            }
        }
    }

    free(in_buf);
    api->pcm_close(pcm);

    if (read_ok == 0) {
        return 1;
    }

    double count = (double)read_ok * (double)CAPTURE_PERIOD;
    printf("fmt=%u frame_bytes=%u periods=%d\n", cfg.format, frame_bytes, read_ok);
    for (unsigned int c = 0; c < CAPTURE_CHANS; c++) {
        double rms = sqrt(sum_sq[c] / count);
        printf("ch%u_rms=%.2f\n", c, rms);
    }
    return 0;
}

static struct pcm *open_playback_ex(struct tinyalsa_api *api, int quiet) {
    struct pcm_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.channels = PLAY_CHANS;
    cfg.rate = PLAY_RATE;
    cfg.period_size = PLAY_PERIOD;
    cfg.period_count = PLAY_COUNT;
    cfg.format = 0u; /* PCM_FORMAT_S16_LE */

    struct pcm *pcm = api->pcm_open(CARD_DEFAULT, PLAY_DEVICE, PCM_OUT, &cfg);
    if (!pcm || !api->pcm_is_ready(pcm)) {
        if (!quiet) {
            fprintf(stderr, "pcm_open playback failed: %s\n", pcm ? api->pcm_get_error(pcm) : "null");
        }
        if (pcm) api->pcm_close(pcm);
        return NULL;
    }
    return pcm;
}

static struct pcm *open_playback(struct tinyalsa_api *api) {
    return open_playback_ex(api, 0);
}

static void write_silent_periods(struct tinyalsa_api *api, struct pcm *pcm,
                                 int16_t *out_buf, int count) {
    memset(out_buf, 0, PLAY_PERIOD * PLAY_CHANS * sizeof(int16_t));
    for (int i = 0; i < count; i++) {
        (void)api->pcm_write(pcm, out_buf, PLAY_PERIOD * PLAY_CHANS * sizeof(int16_t));
    }
}

static void write_upsampled_period(struct tinyalsa_api *api, struct pcm *pcm,
                                   const int16_t *in_buf, size_t got_samples,
                                   size_t in_samples, int16_t *out_buf,
                                   int16_t hist[3], float prev_gain, float cur_gain) {
    float inv_n = (in_samples > 0) ? (1.0f / (float)in_samples) : 0.0f;
    for (size_t i = 0; i < in_samples; i++) {
        int16_t s0 = hist[0];
        int16_t s1 = hist[1];
        int16_t s2 = hist[2];
        int16_t s3 = (i < got_samples) ? in_buf[i] : 0;
        /* 4-tap Catmull-Rom cubic half-sample interpolation between s1 and s2 */
        int32_t mid_i = (-(int32_t)s0 + 9 * (int32_t)s1 + 9 * (int32_t)s2 - (int32_t)s3 + 8) >> 4;
        float g = prev_gain + (cur_gain - prev_gain) * ((float)(i + 1) * inv_n);
        int16_t out0 = clamp_i16((float)mid_i * g);
        int16_t out1 = clamp_i16((float)s2 * g);
        out_buf[i * 4u + 0u] = out0;
        out_buf[i * 4u + 1u] = out0;
        out_buf[i * 4u + 2u] = out1;
        out_buf[i * 4u + 3u] = out1;
        hist[0] = s1;
        hist[1] = s2;
        hist[2] = s3;
    }
    (void)api->pcm_write(pcm, out_buf, PLAY_PERIOD * PLAY_CHANS * sizeof(int16_t));
}

static void close_playback_muted(struct tinyalsa_api *api, struct pcm **pcm,
                                 int16_t *out_buf, int16_t hist[3]) {
    if (*pcm) {
        memset(out_buf, 0, PLAY_PERIOD * PLAY_CHANS * sizeof(int16_t));
        (void)api->pcm_write(*pcm, out_buf, PLAY_PERIOD * PLAY_CHANS * sizeof(int16_t));
        set_speaker_amp(api, 0);
        api->pcm_close(*pcm);
        *pcm = NULL;
    } else {
        set_speaker_amp(api, 0);
    }
    hist[0] = 0;
    hist[1] = 0;
    hist[2] = 0;
}

static float refresh_live_gain(const char *vol_path, time_t *last_mtime, off_t *last_size,
                               float cur_gain, int force) {
    struct stat st;
    if (stat(vol_path, &st) != 0) {
        return cur_gain;
    }
    if (force || st.st_mtime != *last_mtime || st.st_size != *last_size) {
        *last_mtime = st.st_mtime;
        *last_size = st.st_size;
        return volume_pct_to_gain(read_saved_volume(70));
    }
    return cur_gain;
}

static int cmd_play(struct tinyalsa_api *api, int explicit_vol) {
    const char *vol_path = getenv("MAYPHUS_VOLUME_FILE");
    if (!vol_path || !vol_path[0]) vol_path = VOLUME_FILE_PATH;
    int follow_live = (explicit_vol < 0);
    time_t last_mtime = 0;
    off_t last_size = 0;
    float target_gain = follow_live
        ? refresh_live_gain(vol_path, &last_mtime, &last_size, volume_pct_to_gain(70), 1)
        : volume_pct_to_gain(explicit_vol);
    float gain = target_gain;
    unsigned int period_count = 0;

    /* Keep speaker amp OFF until real audio arrives, and auto-mute on idle. */
    set_speaker_amp(api, 0);

    struct pcm *pcm = NULL;
    const size_t in_samples = PLAY_PERIOD / 2u; /* 512 samples @ 24kHz -> 1024 @ 48kHz */
    const size_t need = in_samples * sizeof(int16_t);
    int16_t in_buf[PLAY_PERIOD / 2u];
    int16_t out_buf[PLAY_PERIOD * PLAY_CHANS];
    int16_t hist[3] = {0, 0, 0};
    size_t got_bytes = 0;
    int idle_ms = 0;
    int eof = 0;

    while (g_running && !eof) {
        struct pollfd pfd;
        pfd.fd = STDIN_FILENO;
        pfd.events = POLLIN;
        pfd.revents = 0;
        int timeout_ms = pcm ? 20 : 200;
        int prc = poll(&pfd, 1, timeout_ms);
        if (prc < 0) {
            if (errno == EINTR) continue;
            break;
        }

        if (prc > 0 && (pfd.revents & (POLLIN | POLLHUP | POLLERR))) {
            uint8_t *dst = (uint8_t *)in_buf;
            ssize_t n = read_some(STDIN_FILENO, dst + got_bytes, need - got_bytes);
            if (n <= 0) {
                eof = 1;
                break;
            }
            got_bytes += (size_t)n;
            idle_ms = 0;

            if (!pcm && got_bytes >= sizeof(int16_t)) {
                if (follow_live) {
                    target_gain = refresh_live_gain(vol_path, &last_mtime, &last_size, target_gain, 1);
                    gain = target_gain;
                }
                pcm = open_playback(api);
                if (!pcm) {
                    set_speaker_amp(api, 0);
                    return 1;
                }
                memset(out_buf, 0, sizeof(out_buf));
                (void)api->pcm_write(pcm, out_buf, sizeof(out_buf));
                set_speaker_amp(api, 1);
            }

            if (pcm && got_bytes == need) {
                if (follow_live && (++period_count % 10u == 0u)) {
                    target_gain = refresh_live_gain(vol_path, &last_mtime, &last_size, target_gain, 0);
                }
                write_upsampled_period(api, pcm, in_buf, in_samples, in_samples, out_buf, hist, gain, target_gain);
                gain = target_gain;
                got_bytes = 0;
            }
        } else if (prc == 0 && pcm) {
            if (got_bytes >= sizeof(int16_t)) {
                size_t got_samples = got_bytes / sizeof(int16_t);
                size_t rem = got_bytes & 1u;
                write_upsampled_period(api, pcm, in_buf, got_samples, in_samples, out_buf, hist, gain, target_gain);
                gain = target_gain;
                if (rem) {
                    uint8_t *raw = (uint8_t *)in_buf;
                    raw[0] = raw[got_bytes - 1u];
                }
                got_bytes = rem;
                hist[0] = hist[1] = hist[2] = 0;
                idle_ms = 0;
            } else {
                memset(out_buf, 0, sizeof(out_buf));
                (void)api->pcm_write(pcm, out_buf, sizeof(out_buf));
                idle_ms += 22;
                if (idle_ms >= 500) {
                    close_playback_muted(api, &pcm, out_buf, hist);
                    got_bytes = 0;
                    idle_ms = 0;
                }
            }
        }
    }

    if (pcm && got_bytes >= sizeof(int16_t)) {
        size_t got_samples = got_bytes / sizeof(int16_t);
        size_t rem = got_bytes & 1u;
        write_upsampled_period(api, pcm, in_buf, got_samples, in_samples, out_buf, hist, gain, target_gain);
        if (rem) {
            uint8_t *raw = (uint8_t *)in_buf;
            raw[0] = raw[got_bytes - 1u];
        }
        got_bytes = rem;
    }
    close_playback_muted(api, &pcm, out_buf, hist);
    return 0;
}

static int cmd_tone(struct tinyalsa_api *api, int freq_hz, int ms, int vol_pct) {
    if (freq_hz < 50) freq_hz = 50;
    if (freq_hz > 12000) freq_hz = 12000;
    if (ms < 10) ms = 10;
    if (ms > 5000) ms = 5000;
    if (vol_pct < 0) vol_pct = 0;
    if (vol_pct > 100) vol_pct = 100;

    struct pcm *pcm = open_playback(api);
    if (!pcm) return 1;

    size_t total_frames = ((size_t)PLAY_RATE * (size_t)ms) / 1000u;
    size_t fade_frames = PLAY_RATE / 100u; /* 10 ms fade in/out */
    if (fade_frames * 2u > total_frames) fade_frames = total_frames / 2u;

    double amp = 32767.0 * (double)volume_pct_to_gain(vol_pct);
    double phase_inc = 2.0 * M_PI * (double)freq_hz / (double)PLAY_RATE;
    double phase = 0.0;
    size_t done = 0;
    int16_t out_buf[PLAY_PERIOD * PLAY_CHANS];
    int rc = 0;

    /* Stabilize I2S clocks with one silent period before unmuting speaker amp. */
    memset(out_buf, 0, sizeof(out_buf));
    (void)api->pcm_write(pcm, out_buf, sizeof(out_buf));
    set_speaker_amp(api, 1);

    while (done < total_frames && g_running) {
        for (size_t i = 0; i < PLAY_PERIOD; i++) {
            int16_t s = 0;
            size_t idx = done + i;
            if (idx < total_frames) {
                double env = 1.0;
                if (fade_frames > 0 && idx < fade_frames) {
                    env = (double)idx / (double)fade_frames;
                } else if (fade_frames > 0 && idx >= total_frames - fade_frames) {
                    env = (double)(total_frames - 1u - idx) / (double)fade_frames;
                }
                s = clamp_i16((float)(sin(phase) * amp * env));
                phase += phase_inc;
            }
            out_buf[i * 2u + 0u] = s;
            out_buf[i * 2u + 1u] = s;
        }
        if (api->pcm_write(pcm, out_buf, sizeof(out_buf)) != 0) {
            fprintf(stderr, "pcm_write tone failed: %s\n", api->pcm_get_error(pcm));
            rc = 1;
            break;
        }
        done += PLAY_PERIOD;
    }

    write_silent_periods(api, pcm, out_buf, 2);
    set_speaker_amp(api, 0);
    api->pcm_close(pcm);
    return rc;
}

static uint16_t read_u16_le(const uint8_t *p) {
    return (uint16_t)((uint16_t)p[0] | ((uint16_t)p[1] << 8));
}

static uint32_t read_u32_le(const uint8_t *p) {
    return (uint32_t)p[0] |
           ((uint32_t)p[1] << 8) |
           ((uint32_t)p[2] << 16) |
           ((uint32_t)p[3] << 24);
}

/* Returns -1 if file missing/invalid/unsupported, 0 on success, 1 on playback failure/busy. */
static int play_wav_file(struct tinyalsa_api *api, const char *path, int vol_pct, int quiet) {
    if (vol_pct < 0) vol_pct = 0;
    if (vol_pct > 100) vol_pct = 100;

    FILE *f = fopen(path, "rb");
    if (!f) return -1;

    uint8_t riff[12];
    if (fread(riff, 1, sizeof(riff), f) != sizeof(riff) ||
        memcmp(riff, "RIFF", 4) != 0 ||
        memcmp(riff + 8, "WAVE", 4) != 0) {
        fclose(f);
        return -1;
    }

    int have_fmt = 0;
    int have_data = 0;
    uint16_t channels = 0;
    uint32_t sample_rate = 0;
    long data_offset = 0;
    uint32_t data_bytes = 0;

    while (!have_data) {
        uint8_t hdr[8];
        if (fread(hdr, 1, sizeof(hdr), f) != sizeof(hdr)) {
            break;
        }
        uint32_t csz = read_u32_le(hdr + 4);
        long body_pos = ftell(f);
        if (body_pos < 0) {
            fclose(f);
            return -1;
        }
        if (memcmp(hdr, "fmt ", 4) == 0 && csz >= 16u) {
            uint8_t fmt[16];
            if (fread(fmt, 1, sizeof(fmt), f) != sizeof(fmt)) {
                fclose(f);
                return -1;
            }
            uint16_t audio_fmt = read_u16_le(fmt + 0);
            uint16_t ch = read_u16_le(fmt + 2);
            uint32_t sr = read_u32_le(fmt + 4);
            uint16_t bits = read_u16_le(fmt + 14);
            if (audio_fmt != 1u || (ch != 1u && ch != 2u) ||
                sr < 8000u || sr > 96000u || bits != 16u) {
                fclose(f);
                return -1;
            }
            channels = ch;
            sample_rate = sr;
            have_fmt = 1;
        } else if (memcmp(hdr, "data", 4) == 0) {
            data_offset = body_pos;
            data_bytes = csz;
            have_data = 1;
            break;
        }
        uint32_t skip = csz + (csz & 1u);
        if (fseek(f, body_pos + (long)skip, SEEK_SET) != 0) {
            fclose(f);
            return -1;
        }
    }

    if (!have_fmt || !have_data || data_bytes == 0u) {
        fclose(f);
        return -1;
    }
    if (fseek(f, data_offset, SEEK_SET) != 0) {
        fclose(f);
        return -1;
    }

    struct pcm *pcm = open_playback_ex(api, quiet);
    if (!pcm) {
        /* Never mute speaker amp when playback device is busy or failed to open. */
        fclose(f);
        return 1;
    }

    int16_t out_buf[PLAY_PERIOD * PLAY_CHANS];
    float gain = volume_pct_to_gain(vol_pct);
    const size_t fade_in_frames = 96u; /* 2 ms @ 48 kHz */
    size_t out_frame = 0;
    int rc = 0;

    write_silent_periods(api, pcm, out_buf, 1);
    set_speaker_amp(api, 1);

    if (sample_rate == PLAY_RATE) {
        const size_t frame_bytes = (size_t)channels * sizeof(int16_t);
        int16_t in_buf[PLAY_PERIOD * 2u];
        size_t bytes_left = (size_t)data_bytes;
        while (bytes_left >= frame_bytes && g_running) {
            size_t want_frames = PLAY_PERIOD;
            size_t max_frames = bytes_left / frame_bytes;
            if (want_frames > max_frames) want_frames = max_frames;
            size_t want_bytes = want_frames * frame_bytes;
            size_t got_bytes = fread(in_buf, 1, want_bytes, f);
            size_t got_frames = got_bytes / frame_bytes;
            if (got_frames == 0) break;
            bytes_left -= got_bytes;

            for (size_t i = 0; i < PLAY_PERIOD; i++) {
                int16_t l = 0, r = 0;
                if (i < got_frames) {
                    float env = (out_frame < fade_in_frames)
                        ? ((float)out_frame / (float)fade_in_frames)
                        : 1.0f;
                    float g = gain * env;
                    if (channels == 1u) {
                        l = clamp_i16((float)in_buf[i] * g);
                        r = l;
                    } else {
                        l = clamp_i16((float)in_buf[i * 2u + 0u] * g);
                        r = clamp_i16((float)in_buf[i * 2u + 1u] * g);
                    }
                    out_frame++;
                }
                out_buf[i * 2u + 0u] = l;
                out_buf[i * 2u + 1u] = r;
            }
            if (api->pcm_write(pcm, out_buf, sizeof(out_buf)) != 0) {
                if (!quiet) {
                    fprintf(stderr, "pcm_write wav failed: %s\n", api->pcm_get_error(pcm));
                }
                rc = 1;
                break;
            }
        }
    } else {
        const size_t frame_bytes = (size_t)channels * sizeof(int16_t);
        const size_t max_read = 4u * 1024u * 1024u;
        size_t read_bytes = (size_t)data_bytes;
        if (read_bytes > max_read) read_bytes = max_read;
        read_bytes -= (read_bytes % frame_bytes);
        int16_t *src = (read_bytes > 0) ? malloc(read_bytes) : NULL;
        if (!src) {
            rc = 1;
        } else {
            size_t got_bytes = fread(src, 1, read_bytes, f);
            size_t in_frames = got_bytes / frame_bytes;
            size_t total_out = (size_t)(((double)in_frames * (double)PLAY_RATE) / (double)sample_rate);
            double step = (double)sample_rate / (double)PLAY_RATE;

            while (out_frame < total_out && g_running) {
                for (size_t i = 0; i < PLAY_PERIOD; i++) {
                    int16_t l = 0, r = 0;
                    if (out_frame < total_out && in_frames > 0) {
                        double pos = (double)out_frame * step;
                        size_t idx = (size_t)pos;
                        if (idx >= in_frames) idx = in_frames - 1u;
                        size_t idx2 = (idx + 1u < in_frames) ? (idx + 1u) : idx;
                        float frac = (float)(pos - (double)idx);
                        float env = (out_frame < fade_in_frames)
                            ? ((float)out_frame / (float)fade_in_frames)
                            : 1.0f;
                        float g = gain * env;
                        if (channels == 1u) {
                            float s = (float)src[idx] + ((float)src[idx2] - (float)src[idx]) * frac;
                            l = clamp_i16(s * g);
                            r = l;
                        } else {
                            float sl = (float)src[idx * 2u] + ((float)src[idx2 * 2u] - (float)src[idx * 2u]) * frac;
                            float sr = (float)src[idx * 2u + 1u] + ((float)src[idx2 * 2u + 1u] - (float)src[idx * 2u + 1u]) * frac;
                            l = clamp_i16(sl * g);
                            r = clamp_i16(sr * g);
                        }
                        out_frame++;
                    }
                    out_buf[i * 2u + 0u] = l;
                    out_buf[i * 2u + 1u] = r;
                }
                if (api->pcm_write(pcm, out_buf, sizeof(out_buf)) != 0) {
                    if (!quiet) {
                        fprintf(stderr, "pcm_write wav resample failed: %s\n", api->pcm_get_error(pcm));
                    }
                    rc = 1;
                    break;
                }
            }
            free(src);
        }
    }

    write_silent_periods(api, pcm, out_buf, 2);
    set_speaker_amp(api, 0);
    api->pcm_close(pcm);
    fclose(f);
    return rc;
}

struct chime_note {
    float start_s;
    float dur_s;
    float f0;
    float f1;
    float amp;
    float decay;
    float h2;
    float h3;
};

static int play_synth_earcon(struct tinyalsa_api *api, const char *name, int vol_pct, int quiet) {
    if (vol_pct < 0) vol_pct = 0;
    if (vol_pct > 100) vol_pct = 100;

    struct chime_note notes[2];
    size_t num_notes = 0;
    if (strcmp(name, "volume") == 0) {
        float base = 380.0f + 3.2f * (float)vol_pct;
        notes[0] = (struct chime_note){0.0f, 0.115f, base * 1.03f, base, 0.85f, 26.0f, 0.25f, 0.08f};
        num_notes = 1;
    } else if (strcmp(name, "error") == 0) {
        notes[0] = (struct chime_note){0.0f, 0.16f, 392.0f, 386.0f, 0.72f, 16.0f, 0.18f, 0.04f};
        notes[1] = (struct chime_note){0.12f, 0.22f, 311.1f, 305.0f, 0.78f, 13.0f, 0.18f, 0.04f};
        num_notes = 2;
    } else if (strcmp(name, "wake") == 0) {
        notes[0] = (struct chime_note){0.0f, 0.22f, 587.3f, 587.3f, 0.65f, 11.0f, 0.22f, 0.07f};
        notes[1] = (struct chime_note){0.085f, 0.255f, 880.0f, 880.0f, 0.75f, 10.0f, 0.22f, 0.07f};
        num_notes = 2;
    } else if (strcmp(name, "end") == 0) {
        notes[0] = (struct chime_note){0.0f, 0.20f, 880.0f, 880.0f, 0.55f, 12.0f, 0.20f, 0.05f};
        notes[1] = (struct chime_note){0.085f, 0.255f, 587.3f, 587.3f, 0.60f, 11.0f, 0.20f, 0.05f};
        num_notes = 2;
    } else if (strcmp(name, "mute_on") == 0) {
        notes[0] = (struct chime_note){0.0f, 0.18f, 523.3f, 392.0f, 0.65f, 18.0f, 0.20f, 0.05f};
        num_notes = 1;
    } else if (strcmp(name, "mute_off") == 0) {
        notes[0] = (struct chime_note){0.0f, 0.18f, 392.0f, 523.3f, 0.65f, 18.0f, 0.20f, 0.05f};
        num_notes = 1;
    } else {
        fprintf(stderr, "unknown earcon: %s\n", name);
        return 1;
    }

    float total_s = 0.0f;
    for (size_t n = 0; n < num_notes; n++) {
        float end_s = notes[n].start_s + notes[n].dur_s;
        if (end_s > total_s) total_s = end_s;
    }
    size_t total_frames = (size_t)((double)total_s * (double)PLAY_RATE);

    struct pcm *pcm = open_playback_ex(api, quiet);
    if (!pcm) return 1;

    int16_t out_buf[PLAY_PERIOD * PLAY_CHANS];
    float master = 0.42f * 32767.0f * volume_pct_to_gain(vol_pct);
    size_t done = 0;
    int rc = 0;

    write_silent_periods(api, pcm, out_buf, 1);
    set_speaker_amp(api, 1);

    while (done < total_frames && g_running) {
        for (size_t i = 0; i < PLAY_PERIOD; i++) {
            int16_t s = 0;
            size_t idx = done + i;
            if (idx < total_frames) {
                double t = (double)idx / (double)PLAY_RATE;
                float mix = 0.0f;
                for (size_t n = 0; n < num_notes; n++) {
                    const struct chime_note *cn = &notes[n];
                    double dt = t - (double)cn->start_s;
                    if (dt < 0.0 || dt >= (double)cn->dur_s) continue;
                    double atk = (dt < 0.005) ? (0.5 * (1.0 - cos(M_PI * dt / 0.005))) : 1.0;
                    double rem = (double)cn->dur_s - dt;
                    double rel = (rem < 0.005) ? (0.5 * (1.0 - cos(M_PI * rem / 0.005))) : 1.0;
                    double env = atk * rel * exp(-dt * (double)cn->decay);
                    double ph = 2.0 * M_PI * ((double)cn->f0 * dt +
                                0.5 * (double)(cn->f1 - cn->f0) * dt * dt / (double)cn->dur_s);
                    double tone = sin(ph) +
                                  (double)cn->h2 * exp(-dt * (double)cn->decay * 0.8) * sin(2.0 * ph) +
                                  (double)cn->h3 * exp(-dt * (double)cn->decay * 2.2) * sin(3.0 * ph);
                    mix += (float)((double)cn->amp * env * tone);
                }
                s = clamp_i16(tanhf(mix) * master);
            }
            out_buf[i * 2u + 0u] = s;
            out_buf[i * 2u + 1u] = s;
        }
        if (api->pcm_write(pcm, out_buf, sizeof(out_buf)) != 0) {
            if (!quiet) {
                fprintf(stderr, "pcm_write earcon failed: %s\n", api->pcm_get_error(pcm));
            }
            rc = 1;
            break;
        }
        done += PLAY_PERIOD;
    }

    write_silent_periods(api, pcm, out_buf, 2);
    set_speaker_amp(api, 0);
    api->pcm_close(pcm);
    return rc;
}

static int cmd_earcon(struct tinyalsa_api *api, const char *name, int vol_pct) {
    if (vol_pct < 0) vol_pct = read_saved_volume(70);
    if (vol_pct < 0) vol_pct = 0;
    if (vol_pct > 100) vol_pct = 100;
    int quiet = (strcmp(name, "volume") == 0) ? 1 : 0;

    char path[512];
    const char *env_dir = getenv("MAYPHUS_EARCON_DIR");
    if (env_dir && env_dir[0]) {
        int n = snprintf(path, sizeof(path), "%s/%s.wav", env_dir, name);
        if (n > 0 && (size_t)n < sizeof(path) && access(path, R_OK) == 0) {
            int rc = play_wav_file(api, path, vol_pct, quiet);
            if (rc >= 0) return rc;
        }
    }

    const char *stock = NULL;
    if (strcmp(name, "wake") == 0) {
        stock = "ui_wakesound.wav";
    } else if (strcmp(name, "end") == 0) {
        stock = "ui_endpointing.wav";
    } else if (strcmp(name, "mute_on") == 0) {
        stock = "state_privacy_mode_on.wav";
    } else if (strcmp(name, "mute_off") == 0) {
        stock = "state_privacy_mode_off.wav";
    }
    if (stock) {
        int n = snprintf(path, sizeof(path), "%s/%s", EARCON_DIR_DEFAULT, stock);
        if (n > 0 && (size_t)n < sizeof(path) && access(path, R_OK) == 0) {
            int rc = play_wav_file(api, path, vol_pct, quiet);
            if (rc >= 0) return rc;
        }
    }

    return play_synth_earcon(api, name, vol_pct, quiet);
}

struct mww_runner {
    struct mww_features fe;
    struct mww_model *model;
    int stride;
    int window;
    int threshold;
    int have;
    int nprob;
    int hold;
    int max_mean;
    uint8_t prob[MWW_WINDOW_MAX];
    uint16_t feat[16][MWW_CHANNELS];
    uint64_t samples;
};

static int mww_runner_open_mem(struct mww_runner *r, const char *label,
                               const uint8_t *buf, size_t n,
                               float cutoff, int window) {
    memset(r, 0, sizeof(*r));
    if (window < MWW_WINDOW_MIN) window = MWW_WINDOW_MIN;
    if (window > MWW_WINDOW_MAX) window = MWW_WINDOW_MAX;
    if (cutoff < MWW_CUTOFF_MIN) cutoff = MWW_CUTOFF_MIN;
    if (cutoff > MWW_CUTOFF_MAX) cutoff = MWW_CUTOFF_MAX;

    char err[256];
    r->model = mww_model_load(buf, n, err, sizeof(err));
    if (!r->model) {
        fprintf(stderr, "mww_model_load(%s) failed: %s\n", label, err);
        return -1;
    }
    if (mww_features_init(&r->fe) != 0) {
        mww_model_free(r->model);
        r->model = NULL;
        fprintf(stderr, "mww_features_init failed\n");
        return -1;
    }
    r->stride = mww_model_stride(r->model);
    if (r->stride < 1 || r->stride > 16) r->stride = 3;
    r->window = window;
    r->threshold = (int)(cutoff * 255.0f);
    r->hold = HOLD_INFERENCES;
    return 0;
}

static uint8_t *read_model_file(const char *path, size_t *out_len) {
    FILE *f = fopen(path, "rb");
    if (!f) {
        fprintf(stderr, "failed to open model %s: %s\n", path, strerror(errno));
        return NULL;
    }
    uint8_t *buf = malloc(MWW_MODEL_MAX);
    if (!buf) {
        fclose(f);
        return NULL;
    }
    size_t n = fread(buf, 1, MWW_MODEL_MAX, f);
    fclose(f);
    *out_len = n;
    return buf;
}

static int mww_runner_open(struct mww_runner *r, const char *path, float cutoff, int window) {
    size_t n = 0;
    uint8_t *buf = read_model_file(path, &n);
    if (!buf) {
        return -1;
    }
    int rc = mww_runner_open_mem(r, path, buf, n, cutoff, window);
    free(buf);
    return rc;
}

static void mww_runner_close(struct mww_runner *r) {
    mww_features_free(&r->fe);
    mww_model_free(r->model);
    r->model = NULL;
}

/* Returns mean probability (0..255) when wake word triggers, or -1 otherwise. */
static int mww_runner_feed(struct mww_runner *r, const int16_t *s, size_t n) {
    while (n > 0) {
        int done = 0;
        size_t k = mww_features_run(&r->fe, s, n, r->feat[r->have], &done);
        if (k == 0) break;
        s += k;
        n -= k;
        r->samples += k;
        if (!done || ++r->have < r->stride) continue;
        r->have = 0;
        int p = mww_model_run(r->model, r->feat[0]);
        if (p < 0) {
            mww_model_reset(r->model);
            r->nprob = 0;
            continue;
        }
        memmove(r->prob + 1, r->prob, sizeof(r->prob[0]) * (MWW_WINDOW_MAX - 1));
        r->prob[0] = (uint8_t)p;
        if (r->nprob < r->window) r->nprob++;
        if (r->hold > 0) {
            r->hold--;
            continue;
        }
        if (r->nprob < r->window) continue;
        int sum = 0;
        for (int i = 0; i < r->window; i++) sum += r->prob[i];
        int mean = sum / r->window;
        if (mean > r->max_mean) r->max_mean = mean;
        if (sum > r->threshold * r->window) {
            return mean;
        }
    }
    return -1;
}

static int cmd_wake(struct tinyalsa_api *api, const char *model_path,
                    float cutoff, int window, int ch) {
    if (ch < 0 || ch >= (int)CAPTURE_CHANS) {
        fprintf(stderr, "invalid channel %d (expected 0..%u)\n", ch, CAPTURE_CHANS - 1);
        return 1;
    }

    size_t model_len = 0;
    uint8_t *model_buf = read_model_file(model_path, &model_len);
    if (!model_buf) {
        return 1;
    }

    struct mww_runner runner;
    if (mww_runner_open_mem(&runner, model_path, model_buf, model_len, cutoff, window) != 0) {
        free(model_buf);
        return 1;
    }

    struct pcm_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.channels = CAPTURE_CHANS;
    cfg.rate = CAPTURE_RATE;
    cfg.period_size = CAPTURE_PERIOD;
    cfg.period_count = CAPTURE_COUNT;
    cfg.format = find_s24_3le_format(api);

    struct pcm *pcm = api->pcm_open(CARD_DEFAULT, CAPTURE_DEVICE, PCM_IN, &cfg);
    if (!pcm || !api->pcm_is_ready(pcm)) {
        fprintf(stderr, "pcm_open wake failed: %s\n", pcm ? api->pcm_get_error(pcm) : "null");
        if (pcm) api->pcm_close(pcm);
        mww_runner_close(&runner);
        free(model_buf);
        return 1;
    }

    unsigned int frame_bytes = api->pcm_frames_to_bytes(pcm, 1);
    if (frame_bytes != CAPTURE_CHANS * 3u) {
        fprintf(stderr, "unexpected frame_bytes=%u (expected %u)\n", frame_bytes, CAPTURE_CHANS * 3u);
        api->pcm_close(pcm);
        mww_runner_close(&runner);
        free(model_buf);
        return 1;
    }

    size_t in_bytes = (size_t)CAPTURE_PERIOD * frame_bytes;
    uint8_t *in_buf = malloc(in_bytes);
    int16_t mono_buf[CAPTURE_PERIOD];
    if (!in_buf) {
        api->pcm_close(pcm);
        mww_runner_close(&runner);
        free(model_buf);
        return 1;
    }

    int rc = 130;
    int multi = (ch == 6);
    int n_runners = multi ? 7 : 1;
    struct mww_runner *extra_runners = NULL;
    if (multi) {
        extra_runners = calloc(6, sizeof(*extra_runners));
        if (!extra_runners) {
            free(in_buf);
            api->pcm_close(pcm);
            mww_runner_close(&runner);
            free(model_buf);
            return 1;
        }
        for (int b = 0; b < 6; b++) {
            if (mww_runner_open_mem(&extra_runners[b], model_path, model_buf, model_len, cutoff, window) != 0) {
                for (int j = 0; j < b; j++) mww_runner_close(&extra_runners[j]);
                free(extra_runners);
                free(in_buf);
                api->pcm_close(pcm);
                mww_runner_close(&runner);
                free(model_buf);
                return 1;
            }
        }
    }
    free(model_buf);

    struct multibeam *mb = multi ? calloc(1, sizeof(*mb)) : NULL;
    if (multi && !mb) {
        for (int j = 0; j < 6; j++) mww_runner_close(&extra_runners[j]);
        free(extra_runners);
        free(in_buf);
        api->pcm_close(pcm);
        mww_runner_close(&runner);
        return 1;
    }
    if (mb) multibeam_init(mb);

    struct bq_hpf hpf;
    memset(&hpf, 0, sizeof(hpf));
    struct agc_state agcs[7];
    for (int i = 0; i < 7; i++) agc_init(&agcs[i]);

    float beams[NUM_BEAMS][CAPTURE_PERIOD];
    float ch6_buf[CAPTURE_PERIOD];
    int16_t s16_buf[CAPTURE_PERIOD];
    uint64_t last_log_sample = 0;
    int logged_ambient = 0;

    while (g_running) {
        if (api->pcm_read(pcm, in_buf, (unsigned int)in_bytes) != 0) {
            fprintf(stderr, "pcm_read wake failed: %s\n", api->pcm_get_error(pcm));
            rc = 1;
            break;
        }
        double sum_sq[7];
        memset(sum_sq, 0, sizeof(sum_sq));
        int triggered = 0;

        if (multi) {
            multibeam_compute_all(mb, in_buf, frame_bytes, CAPTURE_PERIOD, beams, ch6_buf);
            for (int b = 0; b < 6; b++) {
                agc_process_period(&agcs[b], beams[b], s16_buf, CAPTURE_PERIOD, 28.0f, 0, &sum_sq[b]);
                int mean = mww_runner_feed(&extra_runners[b], s16_buf, CAPTURE_PERIOD);
                if (mean >= 0) {
                    printf("WAKE %d beam=%d deg=%d\n", mean, b, (330 + 60 * b) % 360);
                    fflush(stdout);
                    rc = 0;
                    triggered = 1;
                    break;
                }
            }
            if (triggered) break;
            agc_process_period(&agcs[6], ch6_buf, mono_buf, CAPTURE_PERIOD, 28.0f, 0, &sum_sq[6]);
            int mean6 = mww_runner_feed(&runner, mono_buf, CAPTURE_PERIOD);
            if (mean6 >= 0) {
                printf("WAKE %d beam=6 deg=-1\n", mean6);
                fflush(stdout);
                rc = 0;
                break;
            }
        } else {
            for (unsigned int i = 0; i < CAPTURE_PERIOD; i++) {
                const uint8_t *frame = in_buf + ((size_t)i * frame_bytes);
                ch6_buf[i] = bq_hpf_step(&hpf, extract_s24_3le_f(frame + (size_t)ch * 3u));
            }
            agc_process_period(&agcs[6], ch6_buf, mono_buf, CAPTURE_PERIOD, 28.0f, 0, &sum_sq[6]);
            int mean = mww_runner_feed(&runner, mono_buf, CAPTURE_PERIOD);
            if (mean >= 0) {
                printf("WAKE %d beam=%d deg=-1\n", mean, ch);
                fflush(stdout);
                rc = 0;
                break;
            }
        }

        if (!logged_ambient && runner.samples >= CAPTURE_RATE * 2u) {
            double rms = sqrt(sum_sq[multi ? 0 : 6] / (double)CAPTURE_PERIOD);
            fprintf(stderr, "wake_ambient rms=%.0f gain=%.1f beams=%d\n",
                    rms, agcs[multi ? 0 : 6].gain, n_runners);
            fflush(stderr);
            logged_ambient = 1;
        }
        if (runner.nprob >= runner.window && runner.hold == 0) {
            int best_mean = 0;
            int best_idx = 6;
            int cur_sum = 0;
            for (int i = 0; i < runner.window; i++) cur_sum += runner.prob[i];
            best_mean = cur_sum / runner.window;
            if (multi) {
                for (int b = 0; b < 6; b++) {
                    struct mww_runner *rb = &extra_runners[b];
                    if (rb->nprob >= rb->window && rb->hold == 0) {
                        int bsum = 0;
                        for (int i = 0; i < rb->window; i++) bsum += rb->prob[i];
                        int bmean = bsum / rb->window;
                        if (bmean > best_mean) {
                            best_mean = bmean;
                            best_idx = b;
                        }
                    }
                }
            }
            if (best_mean >= 60 && runner.samples >= last_log_sample + CAPTURE_RATE) {
                double rms = sqrt(sum_sq[best_idx] / (double)CAPTURE_PERIOD);
                fprintf(stderr, "wake_score=%d/%d beam=%d (rms=%.0f gain=%.1f)\n",
                        best_mean, runner.threshold, best_idx, rms, agcs[best_idx].gain);
                fflush(stderr);
                last_log_sample = runner.samples;
            }
        }
    }

    if (multi) {
        for (int b = 0; b < 6; b++) mww_runner_close(&extra_runners[b]);
        free(extra_runners);
        free(mb);
    }
    free(in_buf);
    api->pcm_close(pcm);
    mww_runner_close(&runner);
    return rc;
}

static int cmd_wake_test(const char *model_path, float cutoff, int window) {
    struct mww_runner runner;
    if (mww_runner_open(&runner, model_path, cutoff, window) != 0) {
        return 1;
    }

    int16_t buf[CAPTURE_PERIOD];
    size_t carry = 0;
    while (g_running) {
        uint8_t *dst = ((uint8_t *)buf) + carry;
        ssize_t n = read_some(STDIN_FILENO, dst, sizeof(buf) - carry);
        if (n <= 0) break;
        size_t total = carry + (size_t)n;
        size_t samples = total / sizeof(int16_t);
        size_t rem = total & 1u;
        if (samples > 0) {
            int mean = mww_runner_feed(&runner, buf, samples);
            if (mean >= 0) {
                unsigned long ms = (unsigned long)((runner.samples * 1000ULL) / CAPTURE_RATE);
                printf("WAKE %d at_ms=%lu\n", mean, ms);
                fflush(stdout);
                mww_runner_close(&runner);
                return 0;
            }
        }
        if (rem) {
            uint8_t *raw = (uint8_t *)buf;
            raw[0] = raw[total - 1u];
        }
        carry = rem;
    }

    printf("NO_WAKE max_mean=%d\n", runner.max_mean);
    fflush(stdout);
    mww_runner_close(&runner);
    return 1;
}

static void usage(const char *prog) {
    fprintf(stderr,
            "usage:\n"
            "  %s capture [channel]                                 # 0..8, default 6 -> S16_LE 16k mono stdout\n"
            "  %s play [vol_pct]                                    # S16_LE 24k mono stdin -> 48k stereo/jack\n"
            "  %s tone <freq_hz> <ms> [vol_pct]                     # play sine chime (defaults 660 150 saved_vol)\n"
            "  %s wav <path.wav> [vol_pct]                          # play PCM16 mono/stereo WAV file\n"
            "  %s earcon <wake|end|mute_on|mute_off|volume|error> [vol_pct]\n"
            "  %s probe                                             # capture 16 periods and print RMS per channel\n"
            "  %s wake <model.tflite> [cutoff] [window] [channel]   # run local microWakeWord; exit 0 on WAKE\n"
            "  %s wake-test <model.tflite> [cutoff] [window]        # test model against S16_LE 16k mono stdin\n"
            "  %s sync-clock [ntp_host ...]                         # sync UTC clock via SNTP (UDP 123)\n",
            prog, prog, prog, prog, prog, prog, prog, prog, prog);
}

int main(int argc, char **argv) {
    signal(SIGPIPE, SIG_IGN);
    signal(SIGINT, handle_sig);
    signal(SIGTERM, handle_sig);

    if (argc < 2) {
        usage(argv[0]);
        return 1;
    }

    if (strcmp(argv[1], "sync-clock") == 0) {
        return cmd_sync_clock(argc, argv);
    }
    if (strcmp(argv[1], "wake-test") == 0) {
        if (argc < 3) {
            usage(argv[0]);
            return 1;
        }
        float cutoff = (argc >= 4) ? (float)atof(argv[3]) : 0.66f;
        int window = (argc >= 5) ? atoi(argv[4]) : 5;
        return cmd_wake_test(argv[2], cutoff, window);
    }

    struct tinyalsa_api api;
    if (load_tinyalsa(&api) != 0) {
        return 1;
    }

    int rc = 1;
    if (strcmp(argv[1], "capture") == 0) {
        int ch = (argc >= 3) ? atoi(argv[2]) : 6;
        rc = cmd_capture(&api, ch);
    } else if (strcmp(argv[1], "play") == 0) {
        int vol = (argc >= 3) ? atoi(argv[2]) : -1;
        rc = cmd_play(&api, vol);
    } else if (strcmp(argv[1], "tone") == 0) {
        int freq = (argc >= 3) ? atoi(argv[2]) : 660;
        int ms = (argc >= 4) ? atoi(argv[3]) : 150;
        int vol = (argc >= 5) ? atoi(argv[4]) : read_saved_volume(40);
        rc = cmd_tone(&api, freq, ms, vol);
    } else if (strcmp(argv[1], "wav") == 0) {
        if (argc < 3) {
            usage(argv[0]);
        } else {
            int vol = (argc >= 4) ? atoi(argv[3]) : read_saved_volume(70);
            int wrc = play_wav_file(&api, argv[2], vol, 0);
            if (wrc < 0) {
                fprintf(stderr, "failed to read supported PCM16 WAV: %s\n", argv[2]);
                rc = 1;
            } else {
                rc = wrc;
            }
        }
    } else if (strcmp(argv[1], "earcon") == 0) {
        if (argc < 3) {
            usage(argv[0]);
        } else {
            int vol = (argc >= 4) ? atoi(argv[3]) : -1;
            rc = cmd_earcon(&api, argv[2], vol);
        }
    } else if (strcmp(argv[1], "probe") == 0) {
        rc = cmd_probe(&api);
    } else if (strcmp(argv[1], "wake") == 0) {
        if (argc < 3) {
            usage(argv[0]);
        } else {
            float cutoff = (argc >= 4) ? (float)atof(argv[3]) : 0.66f;
            int window = (argc >= 5) ? atoi(argv[4]) : 5;
            int ch = (argc >= 6) ? atoi(argv[5]) : 6;
            rc = cmd_wake(&api, argv[2], cutoff, window, ch);
        }
    } else {
        usage(argv[0]);
    }

    dlclose(api.handle);
    return rc;
}
