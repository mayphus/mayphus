#define _GNU_SOURCE
#include "audio_out.h"

#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#ifndef M_PI
#define M_PI 3.14159265358979323846
#endif

#define JACK_STATE_PATH    "/sys/class/switch/h2w/state"
#define VOLUME_FILE_PATH   "/data/local/mayphus/volume"
#define EARCON_DIR_DEFAULT "/system/local/share/earcon/base"

static int is_jack_inserted(void) {
    int fd = open(JACK_STATE_PATH, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return 0;
    char buf[8];
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    return (n > 0 && buf[0] == '1') ? 1 : 0;
}

int read_saved_volume(int default_vol) {
    const char *path = getenv("MAYPHUS_VOLUME_FILE");
    if (!path || !path[0]) path = VOLUME_FILE_PATH;
    FILE *f = fopen(path, "r");
    if (!f) return default_vol;
    int val = default_vol;
    if (fscanf(f, "%d", &val) != 1) val = default_vol;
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

static int16_t clamp_i16(float x) {
    if (x > 32767.0f) return 32767;
    if (x < -32768.0f) return -32768;
    return (int16_t)x;
}

static ssize_t read_some(int fd, void *buf, size_t len, volatile sig_atomic_t *running) {
    for (;;) {
        ssize_t n = read(fd, buf, len);
        if (n < 0 && errno == EINTR) {
            if (!*running) return 0;
            continue;
        }
        return n;
    }
}

void set_speaker_amp(struct tinyalsa_api *api, int enable) {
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

int cmd_play(struct tinyalsa_api *api, int explicit_vol, volatile sig_atomic_t *running) {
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

    while (*running && !eof) {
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
            ssize_t n = read_some(STDIN_FILENO, dst + got_bytes, need - got_bytes, running);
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
                write_upsampled_period(api, pcm, in_buf, in_samples, in_samples, out_buf,
                                       hist, gain, target_gain, need_fade_in, &last_out);
                need_fade_in = 0;
                gain = target_gain;
                got_bytes = 0;
            }
        } else if (prc == 0 && pcm) {
            if (got_bytes >= sizeof(int16_t)) {
                size_t got_samples = got_bytes / sizeof(int16_t);
                size_t rem = got_bytes & 1u;
                write_upsampled_period(api, pcm, in_buf, got_samples, in_samples, out_buf,
                                       hist, gain, target_gain, need_fade_in, &last_out);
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

    close_playback_muted(api, &pcm, out_buf, hist, &last_out);
    return 0;
}

int cmd_tone(struct tinyalsa_api *api, int freq_hz, int ms, int vol_pct,
             volatile sig_atomic_t *running) {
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

    memset(out_buf, 0, sizeof(out_buf));
    (void)api->pcm_write(pcm, out_buf, sizeof(out_buf));
    set_speaker_amp(api, 1);

    while (done < total_frames && *running) {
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

int play_wav_file(struct tinyalsa_api *api, const char *path, int vol_pct, int quiet,
                  volatile sig_atomic_t *running) {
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
        if (fread(hdr, 1, sizeof(hdr), f) != sizeof(hdr)) break;
        uint32_t csz = read_u32_le(hdr + 4);
        long body_pos = ftell(f);
        if (body_pos < 0) { fclose(f); return -1; }
        if (memcmp(hdr, "fmt ", 4) == 0 && csz >= 16u) {
            uint8_t fmt[16];
            if (fread(fmt, 1, sizeof(fmt), f) != sizeof(fmt)) { fclose(f); return -1; }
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
        if (fseek(f, body_pos + (long)skip, SEEK_SET) != 0) { fclose(f); return -1; }
    }

    if (!have_fmt || !have_data || data_bytes == 0u) { fclose(f); return -1; }
    if (fseek(f, data_offset, SEEK_SET) != 0) { fclose(f); return -1; }

    struct pcm *pcm = open_playback_ex(api, quiet);
    if (!pcm) {
        fclose(f);
        return 1;
    }

    int16_t out_buf[PLAY_PERIOD * PLAY_CHANS];
    float gain = volume_pct_to_gain(vol_pct);
    const size_t fade_in_frames = 96u;
    const size_t fade_out_frames = 240u;
    size_t out_frame = 0;
    int rc = 0;

    write_silent_periods(api, pcm, out_buf, 1);
    set_speaker_amp(api, 1);

    if (sample_rate == PLAY_RATE) {
        const size_t frame_bytes = (size_t)channels * sizeof(int16_t);
        const size_t total_frames = (size_t)data_bytes / frame_bytes;
        int16_t in_buf[PLAY_PERIOD * 2u];
        size_t bytes_left = (size_t)data_bytes;
        while (bytes_left >= frame_bytes && *running) {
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
                if (!quiet) fprintf(stderr, "pcm_write wav failed: %s\n", api->pcm_get_error(pcm));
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

            while (out_frame < total_out && *running) {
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
                    if (!quiet) fprintf(stderr, "pcm_write wav resample failed: %s\n", api->pcm_get_error(pcm));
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

static int play_synth_earcon(struct tinyalsa_api *api, const char *name, int vol_pct, int quiet,
                             volatile sig_atomic_t *running) {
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

    while (done < total_frames && *running) {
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
            if (!quiet) fprintf(stderr, "pcm_write earcon failed: %s\n", api->pcm_get_error(pcm));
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

int cmd_earcon(struct tinyalsa_api *api, const char *name, int vol_pct,
               volatile sig_atomic_t *running) {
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
            int rc = play_wav_file(api, path, vol_pct, quiet, running);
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
            int rc = play_wav_file(api, path, vol_pct, quiet, running);
            if (rc >= 0) return rc;
        }
    }

    return play_synth_earcon(api, name, vol_pct, quiet, running);
}
