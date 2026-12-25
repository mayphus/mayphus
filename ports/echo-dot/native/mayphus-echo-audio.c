#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <math.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <unistd.h>

#include "audio_out.h"
#include "local_dsp.h"
#include "tinyalsa_dyn.h"

int cmd_sync_clock(int argc, char **argv);
int cmd_mixer_dispatch(int argc, char **argv, volatile sig_atomic_t *running);

static volatile sig_atomic_t g_running = 1;

static void handle_sig(int sig) {
    (void)sig;
    g_running = 0;
}

static int load_tinyalsa(struct tinyalsa_api *api) {
    memset(api, 0, sizeof(*api));
    api->handle = dlopen("/system/lib/libtinyalsa.so", RTLD_NOW);
    if (!api->handle) api->handle = dlopen("libtinyalsa.so", RTLD_NOW);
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

static unsigned int find_s24_3le_format(struct tinyalsa_api *api) {
    for (unsigned int fmt = 0; fmt < 16; fmt++) {
        if (api->pcm_format_to_bits(fmt) == 24) return fmt;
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

static float extract_s24_3le_f(const uint8_t *sample3) {
    int32_t s24 = (int32_t)(((uint32_t)sample3[2] << 24) |
                            ((uint32_t)sample3[1] << 16) |
                            ((uint32_t)sample3[0] << 8)) >> 8;
    return (float)s24 / 256.0f;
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
        fprintf(stderr, "unexpected frame_bytes=%u (expected %u)\n", frame_bytes, CAPTURE_CHANS * 3u);
        api->pcm_close(pcm);
        return 1;
    }

    size_t in_bytes = (size_t)CAPTURE_PERIOD * frame_bytes;
    uint8_t *in_buf = malloc(in_bytes);
    if (!in_buf) {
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
        if (max_frames > 0ul && total_frames >= max_frames) break;
    }

    free(in_buf);
    api->pcm_close(pcm);
    return rc;
}

static int cmd_local_dsp(struct tinyalsa_api *api, int wake_mode) {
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
    dcfg.kws_engine = getenv("MAYPHUS_KWS");
    dcfg.pryon_manifest = getenv("MAYPHUS_PRYON_MANIFEST");
    const char *ps_env = getenv("MAYPHUS_PRYON_STREAMS");
    dcfg.pryon_streams = (ps_env && ps_env[0]) ? atoi(ps_env) : (int)LOCAL_DSP_NUM_BEAMS;
    dcfg.dtln_path = getenv("MAYPHUS_DTLN_MODEL");
    dcfg.pbfdaf_w_path = getenv("MAYPHUS_PBFDAF_WEIGHTS");
    const char *th_env = getenv("MAYPHUS_DTLN_THREADS");
    dcfg.dtln_threads = (th_env && th_env[0]) ? atoi(th_env) : 2;
    dcfg.sherpa_lib_dir = getenv("MAYPHUS_SHERPA_LIB_DIR");
    dcfg.sherpa_model_dir = getenv("MAYPHUS_SHERPA_KWS_DIR");
    dcfg.sherpa_keywords_file = getenv("MAYPHUS_SHERPA_KEYWORDS_FILE");
    const char *kw_env = getenv("MAYPHUS_SHERPA_KEYWORDS");
    dcfg.sherpa_keywords_buf = (kw_env && kw_env[0]) ? kw_env : "▁COMP U TER @COMPUTER\n";
    const char *sk_score = getenv("MAYPHUS_SHERPA_SCORE");
    const char *sk_thr = getenv("MAYPHUS_SHERPA_THR");
    const char *sk_th = getenv("MAYPHUS_SHERPA_THREADS");
    dcfg.sherpa_score = (sk_score && sk_score[0]) ? (float)atof(sk_score) : 2.6f;
    dcfg.sherpa_thr = (sk_thr && sk_thr[0]) ? (float)atof(sk_thr) : 0.10f;
    dcfg.sherpa_threads = (sk_th && sk_th[0]) ? atoi(sk_th) : 2;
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

    if (read_ok == 0) return 1;

    double count = (double)read_ok * (double)CAPTURE_PERIOD;
    printf("fmt=%u frame_bytes=%u periods=%d\n", cfg.format, frame_bytes, read_ok);
    for (unsigned int c = 0; c < CAPTURE_CHANS; c++) {
        printf("ch%u_rms=%.2f\n", c, sqrt(sum_sq[c] / count));
    }
    return 0;
}

static void usage(const char *prog) {
    fprintf(stderr,
            "usage:\n"
            "  %s capture                                   # 9ch local/mixer DSP -> S16_LE 16k mono stdout\n"
            "  %s wake-capture                              # seamless wake->capture on one ALSA handle\n"
            "  %s raw-capture [secs]                        # 9ch S24_3LE 16k raw stdout (7 mics + ref)\n"
            "  %s play [vol_pct]                            # S16_LE 24k mono stdin -> 48k stereo/jack\n"
            "  %s tone <freq_hz> <ms> [vol_pct]             # play sine chime\n"
            "  %s wav <path.wav> [vol_pct]                  # play PCM16 mono/stereo WAV file\n"
            "  %s earcon <wake|end|mute_on|mute_off|volume|error> [vol_pct]\n"
            "  %s probe                                     # capture 16 periods and print RMS per channel\n"
            "  %s mute                                      # disable speaker amp and mute DAC\n"
            "  %s sync-clock [ntp_host ...]                 # sync UTC clock via SNTP (UDP 123)\n"
            "  %s bench-dsp <raw.9ch> <dtln.bin|none> [pbfdaf_w.bin|none] [threads] [out.pcm]\n",
            prog, prog, prog, prog, prog, prog, prog, prog, prog, prog, prog);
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
        int th = (argc >= 6) ? atoi(argv[5]) : 2;
        const char *outp = (argc >= 7) ? argv[6] : NULL;
        return local_dsp_bench(argv[2], argv[3], pw, th, outp);
    }

    const char *audio_backend = getenv("MAYPHUS_AUDIO_BACKEND");
    if (audio_backend && strcmp(audio_backend, "mixer") == 0) {
        return cmd_mixer_dispatch(argc, argv, &g_running);
    }

    struct tinyalsa_api api;
    if (load_tinyalsa(&api) != 0) {
        return 1;
    }

    int rc = 1;
    if (strcmp(argv[1], "wake-capture") == 0) {
        rc = cmd_local_dsp(&api, 1);
    } else if (strcmp(argv[1], "capture") == 0) {
        rc = cmd_local_dsp(&api, 0);
    } else if (strcmp(argv[1], "raw-capture") == 0) {
        int secs = (argc >= 3) ? atoi(argv[2]) : 0;
        rc = cmd_raw_capture(&api, secs);
    } else if (strcmp(argv[1], "play") == 0) {
        int vol = (argc >= 3) ? atoi(argv[2]) : -1;
        rc = cmd_play(&api, vol, &g_running);
    } else if (strcmp(argv[1], "mute") == 0) {
        set_speaker_amp(&api, 0);
        rc = 0;
    } else if (strcmp(argv[1], "tone") == 0) {
        int freq = (argc >= 3) ? atoi(argv[2]) : 660;
        int ms = (argc >= 4) ? atoi(argv[3]) : 150;
        int vol = (argc >= 5) ? atoi(argv[4]) : read_saved_volume(40);
        rc = cmd_tone(&api, freq, ms, vol, &g_running);
    } else if (strcmp(argv[1], "wav") == 0) {
        if (argc < 3) {
            usage(argv[0]);
        } else {
            int vol = (argc >= 4) ? atoi(argv[3]) : read_saved_volume(70);
            int wrc = play_wav_file(&api, argv[2], vol, 0, &g_running);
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
            rc = cmd_earcon(&api, argv[2], vol, &g_running);
        }
    } else if (strcmp(argv[1], "probe") == 0) {
        rc = cmd_probe(&api);
    } else {
        usage(argv[0]);
    }

    dlclose(api.handle);
    return rc;
}
