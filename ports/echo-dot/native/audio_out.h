#ifndef MAYPHUS_AUDIO_OUT_H
#define MAYPHUS_AUDIO_OUT_H

#include "tinyalsa_dyn.h"

int read_saved_volume(int default_vol);
void set_speaker_amp(struct tinyalsa_api *api, int enable);
int cmd_play(struct tinyalsa_api *api, int explicit_vol, volatile sig_atomic_t *running);
int cmd_tone(struct tinyalsa_api *api, int freq_hz, int ms, int vol_pct,
             volatile sig_atomic_t *running);
int play_wav_file(struct tinyalsa_api *api, const char *path, int vol_pct, int quiet,
                  volatile sig_atomic_t *running);
int cmd_earcon(struct tinyalsa_api *api, const char *name, int vol_pct,
               volatile sig_atomic_t *running);

#endif /* MAYPHUS_AUDIO_OUT_H */
