#ifndef MAYPHUS_TINYALSA_DYN_H
#define MAYPHUS_TINYALSA_DYN_H

#include <signal.h>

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

#endif /* MAYPHUS_TINYALSA_DYN_H */
