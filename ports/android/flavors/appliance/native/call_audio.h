#ifndef MAYPHUS_CALL_AUDIO_H
#define MAYPHUS_CALL_AUDIO_H

#include <pthread.h>
#include <signal.h>

#define CALL_AUDIO_TCP_PORT 9142
#define CALL_AUDIO_MSG_PCM  1
#define CALL_AUDIO_MSG_FLUSH_TX 2

int call_audio_start(volatile sig_atomic_t *running, pthread_t *out_tid);

#endif
