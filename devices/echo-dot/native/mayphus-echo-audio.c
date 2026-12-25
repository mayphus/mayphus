#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <netdb.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#include "mww.h"
#include "local_dsp.h"

#ifndef M_PI
#define M_PI 3.14159265358979323846
#endif

#define JACK_STATE_PATH    "/sys/class/switch/h2w/state"
#define VOLUME_FILE_PATH   "/data/local/mayphus/volume"
#define EARCON_DIR_DEFAULT "/system/local/share/earcon/base"
#define HOLD_INFERENCES    33 /* ~1s warmup matching ESPHome microWakeWord */

int cmd_sync_clock(int argc, char **argv);
int cmd_mixer_dispatch(int argc, char **argv, volatile sig_atomic_t *running);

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
        /* Let Class-D amp settle before muting DAC to prevent shutdown pop. */
        usleep(5000);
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

static int cmd_raw_capture(struct tinyalsa_api *api, int max_secs) {
    struct pcm_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.channels = CAPTURE_CHANS;
    cfg.rate = CAPTURE_RATE;
    cfg.period_size = CAPTURE_PERIOD;
    cfg.period_count = CAPTURE_COUNT;
    cfg.format = find_s24_3le_format(api);

    struct pcm *pcm = api->pcm_open(CARD_DEFAULT, CAPTURE_DEVICE, PCM_IN, &cfg);
    if (!pcm || !api->pcm_is_ready(pcm)) {
        fprintf(stderr, "pcm_open raw-capture failed: %s\n", pcm ? api->pcm_get_error(pcm) : "null");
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
    if (!in_buf) {
        fprintf(stderr, "malloc failed\n");
        api->pcm_close(pcm);
        return 1;
    }

    unsigned long max_frames = (max_secs > 0) ? (unsigned long)max_secs * CAPTURE_RATE : 0ul;
    unsigned long total_frames = 0ul;
    int rc = 0;

    while (g_running) {
        if (api->pcm_read(pcm, in_buf, (unsigned int)in_bytes) != 0) {
            fprintf(stderr, "pcm_read failed: %s\n", api->pcm_get_error(pcm));
            rc = 1;
            break;
        }
        if (write_all(STDOUT_FILENO, in_buf, in_bytes) != (ssize_t)in_bytes) {
            rc = (g_running ? 1 : 0);
            break;
        }
        total_frames += CAPTURE_PERIOD;
        if (max_frames > 0ul && total_frames >= max_frames) {
            break;
        }
    }

    free(in_buf);
    api->pcm_close(pcm);
    return rc;
}

struct remote_dsp_rx_ctx {
    int sock;
    volatile sig_atomic_t alive;
};

static int read_exact_fd(int fd, void *buf, size_t len) {
    uint8_t *p = (uint8_t *)buf;
    size_t got = 0;
    while (got < len && g_running) {
        ssize_t n = read(fd, p + got, len - got);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) return -1;
        got += (size_t)n;
    }
    return (got == len) ? 0 : -1;
}

static void *remote_dsp_rx_thread(void *arg) {
    struct remote_dsp_rx_ctx *ctx = (struct remote_dsp_rx_ctx *)arg;
    uint8_t hdr[3];
    uint8_t payload[65536];
    while (g_running && ctx->alive) {
        if (read_exact_fd(ctx->sock, hdr, 3) != 0) break;
        uint8_t type = hdr[0];
        uint16_t len = (uint16_t)hdr[1] | ((uint16_t)hdr[2] << 8);
        if (len > 0 && read_exact_fd(ctx->sock, payload, len) != 0) break;
        if (type == 0x01 && len > 0) {
            if (write_all(STDOUT_FILENO, payload, len) != (ssize_t)len) break;
        } else if (type == 0x02 && len > 0) {
            (void)write_all(STDERR_FILENO, payload, len);
            if (payload[len - 1] != '\n') {
                char nl = '\n';
                (void)write_all(STDERR_FILENO, &nl, 1);
            }
            fflush(stderr);
        }
    }
    ctx->alive = 0;
    return NULL;
}

static int connect_dsp_tcp(const char *addr_spec) {
    char host[128];
    const char *port_str = "9125";
    const char *colon = strrchr(addr_spec, ':');
    if (colon && colon > addr_spec && colon[1] != '\0') {
        size_t hlen = (size_t)(colon - addr_spec);
        if (hlen >= sizeof(host)) hlen = sizeof(host) - 1;
        memcpy(host, addr_spec, hlen);
        host[hlen] = '\0';
        port_str = colon + 1;
    } else {
        snprintf(host, sizeof(host), "%s", addr_spec);
    }

    struct addrinfo hints;
    struct addrinfo *res = NULL;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    if (getaddrinfo(host, port_str, &hints, &res) != 0 || !res) {
        fprintf(stderr, "pb62 dsp getaddrinfo failed for %s:%s\n", host, port_str);
        return -1;
    }

    int fd = socket(res->ai_family, res->ai_socktype, res->ai_protocol);
    if (fd < 0) {
        freeaddrinfo(res);
        return -1;
    }
    int one = 1;
    (void)setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));

    int flags = fcntl(fd, F_GETFL, 0);
    if (flags >= 0) (void)fcntl(fd, F_SETFL, flags | O_NONBLOCK);
    int crc = connect(fd, res->ai_addr, res->ai_addrlen);
    if (crc < 0 && errno != EINPROGRESS) {
        close(fd);
        freeaddrinfo(res);
        return -1;
    }
    if (crc < 0) {
        struct pollfd pfd;
        pfd.fd = fd;
        pfd.events = POLLOUT;
        int prc = poll(&pfd, 1, 5000);
        int so_err = 0;
        socklen_t slen = sizeof(so_err);
        if (prc <= 0 || getsockopt(fd, SOL_SOCKET, SO_ERROR, &so_err, &slen) != 0 || so_err != 0) {
            close(fd);
            freeaddrinfo(res);
            return -1;
        }
    }
    if (flags >= 0) (void)fcntl(fd, F_SETFL, flags);
    freeaddrinfo(res);
    return fd;
}

static int cmd_remote_dsp(struct tinyalsa_api *api, int wake_mode) {
    const char *addr = getenv("MAYPHUS_DSP_ADDR");
    if (!addr || !addr[0]) addr = "192.168.66.170:9125";

    int sock = connect_dsp_tcp(addr);
    if (sock < 0) {
        fprintf(stderr, "pb62 dsp connect failed: %s\n", addr);
        return 1;
    }
    uint8_t hello[5] = {'M', 'P', 'H', '9', (uint8_t)(wake_mode ? 1 : 0)};
    if (write_all(sock, hello, sizeof(hello)) != (ssize_t)sizeof(hello)) {
        fprintf(stderr, "pb62 dsp handshake failed\n");
        close(sock);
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
        fprintf(stderr, "pcm_open pb62 capture failed: %s\n", pcm ? api->pcm_get_error(pcm) : "null");
        if (pcm) api->pcm_close(pcm);
        close(sock);
        return 1;
    }
    unsigned int frame_bytes = api->pcm_frames_to_bytes(pcm, 1);
    if (frame_bytes != CAPTURE_CHANS * 3u) {
        fprintf(stderr, "unexpected frame_bytes=%u (expected %u)\n", frame_bytes, CAPTURE_CHANS * 3u);
        api->pcm_close(pcm);
        close(sock);
        return 1;
    }
    size_t in_bytes = (size_t)CAPTURE_PERIOD * frame_bytes;
    uint8_t *in_buf = malloc(in_bytes);
    if (!in_buf) {
        api->pcm_close(pcm);
        close(sock);
        return 1;
    }

    struct remote_dsp_rx_ctx rx_ctx;
    rx_ctx.sock = sock;
    rx_ctx.alive = 1;
    pthread_t th;
    if (pthread_create(&th, NULL, remote_dsp_rx_thread, &rx_ctx) != 0) {
        free(in_buf);
        api->pcm_close(pcm);
        close(sock);
        return 1;
    }

    fprintf(stderr, "pb62 dsp connected: %s (mode=%s)\n", addr, wake_mode ? "wake-capture" : "capture");
    fflush(stderr);

    int rc = 0;
    while (g_running && rx_ctx.alive) {
        if (api->pcm_read(pcm, in_buf, (unsigned int)in_bytes) != 0) {
            fprintf(stderr, "pcm_read failed: %s\n", api->pcm_get_error(pcm));
            rc = 1;
            break;
        }
        if (write_all(sock, in_buf, in_bytes) != (ssize_t)in_bytes) {
            rc = (g_running ? 1 : 0);
            break;
        }
    }

    rx_ctx.alive = 0;
    shutdown(sock, SHUT_RDWR);
    pthread_join(th, NULL);
    close(sock);
    free(in_buf);
    api->pcm_close(pcm);
    return rc;
}

static int cmd_local_dsp(struct tinyalsa_api *api, int wake_mode,
                         const char *wake_model, float cutoff, int window) {
    (void)setpriority(PRIO_PROCESS, 0, -10);
    struct pcm_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.channels = CAPTURE_CHANS;
    cfg.rate = CAPTURE_RATE;
    cfg.period_size = CAPTURE_PERIOD;
    cfg.period_count = CAPTURE_COUNT;
    cfg.format = find_s24_3le_format(api);

    struct pcm *pcm = api->pcm_open(CARD_DEFAULT, CAPTURE_DEVICE, PCM_IN, &cfg);
    if (!pcm || !api->pcm_is_ready(pcm)) {
        fprintf(stderr, "pcm_open local-dsp capture failed: %s\n", pcm ? api->pcm_get_error(pcm) : "null");
        if (pcm) api->pcm_close(pcm);
        return 1;
    }
    unsigned int frame_bytes = api->pcm_frames_to_bytes(pcm, 1);
    if (frame_bytes != CAPTURE_CHANS * 3u) {
        fprintf(stderr, "unexpected frame_bytes=%u (expected %u)\n", frame_bytes, CAPTURE_CHANS * 3u);
        api->pcm_close(pcm);
        return 1;
    }

    struct local_dsp_config dcfg;
    memset(&dcfg, 0, sizeof(dcfg));
    dcfg.wake_mode = wake_mode;
    dcfg.wake_model = wake_model;
    dcfg.wake_cutoff = cutoff;
    dcfg.wake_window = window;
    dcfg.dtln_path = getenv("MAYPHUS_DTLN_MODEL");
    dcfg.pbfdaf_w_path = getenv("MAYPHUS_PBFDAF_WEIGHTS");
    const char *th_env = getenv("MAYPHUS_DTLN_THREADS");
    dcfg.dtln_threads = (th_env && th_env[0]) ? atoi(th_env) : 1;
    dcfg.sherpa_lib_dir = getenv("MAYPHUS_SHERPA_LIB_DIR");
    dcfg.sherpa_model_dir = getenv("MAYPHUS_SHERPA_KWS_DIR");
    dcfg.sherpa_keywords_file = getenv("MAYPHUS_SHERPA_KEYWORDS_FILE");
    const char *kw_env = getenv("MAYPHUS_SHERPA_KEYWORDS");
    dcfg.sherpa_keywords_buf = (kw_env && kw_env[0]) ? kw_env : "▁COMP U TER @COMPUTER\n";
    const char *sk_score = getenv("MAYPHUS_SHERPA_SCORE");
    const char *sk_thr = getenv("MAYPHUS_SHERPA_THR");
    const char *sk_th = getenv("MAYPHUS_SHERPA_THREADS");
    const char *sk_beams = getenv("MAYPHUS_SHERPA_BEAMS");
    dcfg.sherpa_score = (sk_score && sk_score[0]) ? (float)atof(sk_score) : 2.0f;
    dcfg.sherpa_thr = (sk_thr && sk_thr[0]) ? (float)atof(sk_thr) : 0.15f;
    dcfg.sherpa_threads = (sk_th && sk_th[0]) ? atoi(sk_th) : 1;
    dcfg.sherpa_beams = (sk_beams && sk_beams[0]) ? atoi(sk_beams) : 3;
    dcfg.out_fd = STDOUT_FILENO;
    dcfg.err_fd = STDERR_FILENO;

    struct local_dsp_ctx *ctx = local_dsp_create(&dcfg);
    if (!ctx) {
        api->pcm_close(pcm);
        return 1;
    }

    size_t in_bytes = (size_t)CAPTURE_PERIOD * frame_bytes;
    uint8_t *in_buf = malloc(in_bytes);
    if (!in_buf) {
        local_dsp_free(ctx);
        api->pcm_close(pcm);
        return 1;
    }

    fprintf(stderr, "local-dsp active (mode=%s, dtln=%s, threads=%d)\n",
            wake_mode ? "wake-capture" : "capture",
            (dcfg.dtln_path && dcfg.dtln_path[0]) ? dcfg.dtln_path : "none",
            dcfg.dtln_threads);
    fflush(stderr);

    int rc = 0;
    while (g_running) {
        if (api->pcm_read(pcm, in_buf, (unsigned int)in_bytes) != 0) {
            fprintf(stderr, "pcm_read failed: %s\n", api->pcm_get_error(pcm));
            rc = 1;
            break;
        }
        if (local_dsp_process_hop(ctx, in_buf) != 0) {
            rc = (g_running ? 1 : 0);
            break;
        }
    }

    free(in_buf);
    local_dsp_free(ctx);
    api->pcm_close(pcm);
    return rc;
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
                                   int16_t hist[3], float prev_gain, float cur_gain,
                                   int fade_in, int16_t *last_out) {
    float inv_n = (in_samples > 0) ? (1.0f / (float)in_samples) : 0.0f;
    const size_t fade_in_samples = 96u; /* 4 ms @ 24 kHz */
    int16_t tail = 0;
    for (size_t i = 0; i < in_samples; i++) {
        int16_t s0 = hist[0];
        int16_t s1 = hist[1];
        int16_t s2 = hist[2];
        int16_t s3 = (i < got_samples) ? in_buf[i] : 0;
        /* 4-tap Catmull-Rom cubic half-sample interpolation between s1 and s2 */
        int32_t mid_i = (-(int32_t)s0 + 9 * (int32_t)s1 + 9 * (int32_t)s2 - (int32_t)s3 + 8) >> 4;
        float g = prev_gain + (cur_gain - prev_gain) * ((float)(i + 1) * inv_n);
        float env = (fade_in && i < fade_in_samples)
            ? ((float)i / (float)fade_in_samples)
            : 1.0f;
        float ge = g * env;
        int16_t out0 = clamp_i16((float)mid_i * ge);
        int16_t out1 = clamp_i16((float)s2 * ge);
        out_buf[i * 4u + 0u] = out0;
        out_buf[i * 4u + 1u] = out0;
        out_buf[i * 4u + 2u] = out1;
        out_buf[i * 4u + 3u] = out1;
        tail = out1;
        hist[0] = s1;
        hist[1] = s2;
        hist[2] = s3;
    }
    if (last_out) *last_out = tail;
    (void)api->pcm_write(pcm, out_buf, PLAY_PERIOD * PLAY_CHANS * sizeof(int16_t));
}

static void write_fade_out_period(struct tinyalsa_api *api, struct pcm *pcm,
                                  int16_t *out_buf, int16_t start_sample) {
    if (start_sample == 0) return;
    const size_t fade_frames = 480u; /* 10 ms @ 48 kHz */
    for (size_t i = 0; i < PLAY_PERIOD; i++) {
        int16_t s = 0;
        if (i < fade_frames) {
            float env = 0.5f * (1.0f + cosf((float)M_PI * (float)i / (float)fade_frames));
            s = clamp_i16((float)start_sample * env);
        }
        out_buf[i * 2u + 0u] = s;
        out_buf[i * 2u + 1u] = s;
    }
    (void)api->pcm_write(pcm, out_buf, PLAY_PERIOD * PLAY_CHANS * sizeof(int16_t));
}

static void close_playback_muted(struct tinyalsa_api *api, struct pcm **pcm,
                                 int16_t *out_buf, int16_t hist[3],
                                 int16_t *last_out) {
    if (*pcm) {
        if (last_out && *last_out != 0) {
            write_fade_out_period(api, *pcm, out_buf, *last_out);
        }
        write_silent_periods(api, *pcm, out_buf, PLAY_COUNT + 1);
        set_speaker_amp(api, 0);
        api->pcm_close(*pcm);
        *pcm = NULL;
    } else {
        set_speaker_amp(api, 0);
    }
    if (last_out) *last_out = 0;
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
    int16_t last_out = 0;
    int need_fade_in = 1;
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
                need_fade_in = 1;
                last_out = 0;
            }

            if (pcm && got_bytes == need) {
                if (follow_live && (++period_count % 10u == 0u)) {
                    target_gain = refresh_live_gain(vol_path, &last_mtime, &last_size, target_gain, 0);
                }
                write_upsampled_period(api, pcm, in_buf, in_samples, in_samples, out_buf, hist, gain, target_gain, need_fade_in, &last_out);
                need_fade_in = 0;
                gain = target_gain;
                got_bytes = 0;
            }
        } else if (prc == 0 && pcm) {
            if (got_bytes >= sizeof(int16_t)) {
                size_t got_samples = got_bytes / sizeof(int16_t);
                size_t rem = got_bytes & 1u;
                write_upsampled_period(api, pcm, in_buf, got_samples, in_samples, out_buf, hist, gain, target_gain, need_fade_in, &last_out);
                need_fade_in = 0;
                gain = target_gain;
                if (rem) {
                    uint8_t *raw = (uint8_t *)in_buf;
                    raw[0] = raw[got_bytes - 1u];
                }
                got_bytes = rem;
                hist[0] = hist[1] = hist[2] = 0;
                idle_ms = 0;
            } else {
                if (last_out != 0) {
                    write_fade_out_period(api, pcm, out_buf, last_out);
                    last_out = 0;
                } else {
                    memset(out_buf, 0, sizeof(out_buf));
                    (void)api->pcm_write(pcm, out_buf, sizeof(out_buf));
                }
                idle_ms += 22;
                if (idle_ms >= 500) {
                    close_playback_muted(api, &pcm, out_buf, hist, &last_out);
                    got_bytes = 0;
                    idle_ms = 0;
                }
            }
        }
    }

    /* Discard partial un-faded tail on EOF/stop; fade out smoothly from last_out and drain DMA. */
    close_playback_muted(api, &pcm, out_buf, hist, &last_out);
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
    const size_t fade_out_frames = 240u; /* 5 ms @ 48 kHz */
    size_t out_frame = 0;
    int rc = 0;

    write_silent_periods(api, pcm, out_buf, 1);
    set_speaker_amp(api, 1);

    if (sample_rate == PLAY_RATE) {
        const size_t frame_bytes = (size_t)channels * sizeof(int16_t);
        const size_t total_frames = (size_t)data_bytes / frame_bytes;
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
                    float env = 1.0f;
                    if (out_frame < fade_in_frames) {
                        env = (float)out_frame / (float)fade_in_frames;
                    } else if (total_frames > fade_out_frames && out_frame >= total_frames - fade_out_frames) {
                        env = (float)(total_frames - 1u - out_frame) / (float)fade_out_frames;
                    }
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
                        float env = 1.0f;
                        if (out_frame < fade_in_frames) {
                            env = (float)out_frame / (float)fade_in_frames;
                        } else if (total_out > fade_out_frames && out_frame >= total_out - fade_out_frames) {
                            env = (float)(total_out - 1u - out_frame) / (float)fade_out_frames;
                        }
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

    write_silent_periods(api, pcm, out_buf, PLAY_COUNT + 1);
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
    if (strcmp(name, "end") == 0 && vol_pct > 50) vol_pct = 50;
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
            "  %s capture                                           # 9ch local/pb62/mixer DSP -> S16_LE 16k mono stdout\n"
            "  %s raw-capture [secs]                                # 9ch S24_3LE 16k raw stdout (7 mics + ref)\n"
            "  %s play [vol_pct]                                    # S16_LE 24k mono stdin -> 48k stereo/jack\n"
            "  %s tone <freq_hz> <ms> [vol_pct]                     # play sine chime (defaults 660 150 saved_vol)\n"
            "  %s wav <path.wav> [vol_pct]                          # play PCM16 mono/stereo WAV file\n"
            "  %s earcon <wake|end|mute_on|mute_off|volume|error> [vol_pct]\n"
            "  %s probe                                             # capture 16 periods and print RMS per channel\n"
            "  %s wake-capture [model.tflite] [cutoff] [window]     # seamless wake->capture on one ALSA handle\n"
            "  %s wake-test <model.tflite> [cutoff] [window]        # test model against S16_LE 16k mono stdin\n"
            "  %s mute                                              # disable speaker amp and mute DAC\n"
            "  %s sync-clock [ntp_host ...]                         # sync UTC clock via SNTP (UDP 123)\n"
            "  %s bench-dsp <raw.9ch> <dtln.bin|none> [pbfdaf_w.bin|none] [threads] [out.pcm]\n",
            prog, prog, prog, prog, prog, prog, prog, prog, prog, prog, prog, prog);
}

int main(int argc, char **argv) {
    signal(SIGPIPE, SIG_IGN);
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = handle_sig;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;
    sigaction(SIGINT, &sa, NULL);
    sigaction(SIGTERM, &sa, NULL);

    if (argc < 2) {
        usage(argv[0]);
        return 1;
    }

    if (strcmp(argv[1], "sync-clock") == 0) {
        return cmd_sync_clock(argc, argv);
    }
    if (strcmp(argv[1], "bench-dsp") == 0) {
        if (argc < 4) {
            usage(argv[0]);
            return 1;
        }
        const char *pw = (argc >= 5) ? argv[4] : NULL;
        int th = (argc >= 6) ? atoi(argv[5]) : 1;
        const char *outp = (argc >= 7) ? argv[6] : NULL;
        return local_dsp_bench(argv[2], argv[3], pw, th, outp);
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

    const char *audio_backend = getenv("MAYPHUS_AUDIO_BACKEND");
    if (audio_backend && strcmp(audio_backend, "mixer") == 0) {
        return cmd_mixer_dispatch(argc, argv, &g_running);
    }

    struct tinyalsa_api api;
    if (load_tinyalsa(&api) != 0) {
        return 1;
    }

    int is_pb62 = (audio_backend && strcmp(audio_backend, "pb62") == 0);
    int rc = 1;
    if (is_pb62 && strcmp(argv[1], "wake-capture") == 0) {
        rc = cmd_remote_dsp(&api, 1);
    } else if (is_pb62 && strcmp(argv[1], "capture") == 0) {
        rc = cmd_remote_dsp(&api, 0);
    } else if (strcmp(argv[1], "wake-capture") == 0) {
        const char *wm = (argc >= 3) ? argv[2] : getenv("MAYPHUS_WAKE_MODEL");
        float cutoff = (argc >= 4) ? (float)atof(argv[3]) : 0.72f;
        int window = (argc >= 5) ? atoi(argv[4]) : 5;
        rc = cmd_local_dsp(&api, 1, wm, cutoff, window);
    } else if (strcmp(argv[1], "capture") == 0) {
        const char *wm = getenv("MAYPHUS_WAKE_MODEL");
        rc = cmd_local_dsp(&api, 0, wm, 0.76f, 5);
    } else if (strcmp(argv[1], "raw-capture") == 0) {
        int secs = (argc >= 3) ? atoi(argv[2]) : 0;
        rc = cmd_raw_capture(&api, secs);
    } else if (strcmp(argv[1], "play") == 0) {
        int vol = (argc >= 3) ? atoi(argv[2]) : -1;
        rc = cmd_play(&api, vol);
    } else if (strcmp(argv[1], "mute") == 0) {
        set_speaker_amp(&api, 0);
        rc = 0;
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
    } else {
        usage(argv[0]);
    }

    dlclose(api.handle);
    return rc;
}
