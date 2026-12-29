#define _GNU_SOURCE
#include "call_audio.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <sound/asound.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#define CALL_SAMPLE_RATE    16000U
#define CALL_CHANNELS       1U
#define CALL_PERIOD_FRAMES  320U /* 20 ms @ 16 kHz */
#define CALL_PERIODS        4U
#define CALL_BUFFER_FRAMES  (CALL_PERIOD_FRAMES * CALL_PERIODS)
#define CALL_FRAME_BYTES    2U   /* S16_LE mono */
#define CALL_PERIOD_BYTES   (CALL_PERIOD_FRAMES * CALL_FRAME_BYTES)

#define TX_RING_BYTES       (256U * 1024U) /* ~8 seconds @ 16 kHz mono S16_LE */
#define DEC_CTL_COUNT       9
#define DEFAULT_DEC_VOL     84
#define DEFAULT_RX_VOL      84

static const char *const RX_VOL_CTLS[] = {
  "RX0 Digital Volume",
  "RX1 Digital Volume",
  "RX2 Digital Volume",
  "RX3 Digital Volume",
  "RX4 Digital Volume",
  "RX7 Digital Volume",
  "RX8 Digital Volume",
};
#define RX_VOL_CTL_COUNT    (sizeof(RX_VOL_CTLS) / sizeof(RX_VOL_CTLS[0]))

struct pcm_route {
  const char *dev_path;
  const char *mixer_ctl;
  const char *label;
};

static const struct pcm_route RX_ROUTES[] = {
  { "/dev/snd/pcmC0D27c", "MultiMedia9 Mixer VOC_REC_DL", "MultiMedia9" },
  { "/dev/snd/pcmC0D0c",  "MultiMedia1 Mixer VOC_REC_DL", "MultiMedia1" },
};

static const struct pcm_route TX_ROUTES[] = {
  { "/dev/snd/pcmC0D27p", "Incall_Music Audio Mixer MultiMedia9", "MultiMedia9" },
  { "/dev/snd/pcmC0D1p",  "Incall_Music Audio Mixer MultiMedia2", "MultiMedia2" },
};

struct tx_ring {
  uint8_t buf[TX_RING_BYTES];
  size_t head; /* read index */
  size_t tail; /* write index */
  size_t len;
  pthread_mutex_t mu;
};

struct call_session {
  int sock_fd;
  int cap_fd;
  int play_fd;
  const struct pcm_route *rx_route;
  const struct pcm_route *tx_route;
  int saved_dec_vol[DEC_CTL_COUNT];
  int saved_rx_vol[RX_VOL_CTL_COUNT];
  volatile sig_atomic_t active;
  pthread_mutex_t send_mu;
  struct tx_ring tx;
};

static volatile sig_atomic_t *g_daemon_running = NULL;

static void tx_ring_init(struct tx_ring *r) {
  memset(r->buf, 0, sizeof(r->buf));
  r->head = 0;
  r->tail = 0;
  r->len = 0;
  pthread_mutex_init(&r->mu, NULL);
}

static void tx_ring_destroy(struct tx_ring *r) {
  pthread_mutex_destroy(&r->mu);
}

static void tx_ring_clear(struct tx_ring *r) {
  pthread_mutex_lock(&r->mu);
  r->head = 0;
  r->tail = 0;
  r->len = 0;
  pthread_mutex_unlock(&r->mu);
}

static void tx_ring_push(struct tx_ring *r, const uint8_t *data, size_t n) {
  if (n == 0) return;
  pthread_mutex_lock(&r->mu);
  if (n >= TX_RING_BYTES) {
    /* Keep the most recent TX_RING_BYTES. */
    memcpy(r->buf, data + (n - TX_RING_BYTES), TX_RING_BYTES);
    r->head = 0;
    r->tail = 0;
    r->len = TX_RING_BYTES;
    pthread_mutex_unlock(&r->mu);
    return;
  }
  if (r->len + n > TX_RING_BYTES) {
    size_t drop = (r->len + n) - TX_RING_BYTES;
    r->head = (r->head + drop) % TX_RING_BYTES;
    r->len -= drop;
  }
  size_t first = TX_RING_BYTES - r->tail;
  if (first > n) first = n;
  memcpy(r->buf + r->tail, data, first);
  if (n > first) {
    memcpy(r->buf, data + first, n - first);
  }
  r->tail = (r->tail + n) % TX_RING_BYTES;
  r->len += n;
  pthread_mutex_unlock(&r->mu);
}

static size_t tx_ring_pop(struct tx_ring *r, uint8_t *out, size_t n) {
  pthread_mutex_lock(&r->mu);
  size_t take = n < r->len ? n : r->len;
  if (take > 0) {
    size_t first = TX_RING_BYTES - r->head;
    if (first > take) first = take;
    memcpy(out, r->buf + r->head, first);
    if (take > first) {
      memcpy(out + first, r->buf, take - first);
    }
    r->head = (r->head + take) % TX_RING_BYTES;
    r->len -= take;
  }
  pthread_mutex_unlock(&r->mu);
  if (take < n) {
    memset(out + take, 0, n - take);
  }
  return take;
}

static int run_cmd_quiet(char *const argv[]) {
  pid_t pid = fork();
  if (pid < 0) return -1;
  if (pid == 0) {
    int devnull = open("/dev/null", O_RDWR);
    if (devnull >= 0) {
      dup2(devnull, STDIN_FILENO);
      dup2(devnull, STDOUT_FILENO);
      dup2(devnull, STDERR_FILENO);
      if (devnull > 2) close(devnull);
    }
    execv(argv[0], argv);
    _exit(127);
  }
  int status = 0;
  if (waitpid(pid, &status, 0) < 0) return -1;
  return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

static int tinymix_set_bool2(const char *ctl, bool on) {
  const char *v = on ? "1" : "0";
  char *const argv[] = {
    "/system/bin/tinymix",
    (char *)ctl,
    (char *)v,
    (char *)v,
    NULL
  };
  int rc = run_cmd_quiet(argv);
  if (rc != 0) {
    /* Some single-channel controls only accept one value. */
    char *const argv1[] = {
      "/system/bin/tinymix",
      (char *)ctl,
      (char *)v,
      NULL
    };
    rc = run_cmd_quiet(argv1);
  }
  return rc;
}

static int tinymix_set_int1(const char *ctl, int val) {
  char valbuf[16];
  snprintf(valbuf, sizeof(valbuf), "%d", val);
  char *const argv[] = {
    "/system/bin/tinymix",
    (char *)ctl,
    valbuf,
    NULL
  };
  return run_cmd_quiet(argv);
}

static int tinymix_get_int1(const char *ctl, int fallback) {
  int pipefd[2];
  if (pipe2(pipefd, O_CLOEXEC) < 0) return fallback;
  pid_t pid = fork();
  if (pid < 0) {
    close(pipefd[0]);
    close(pipefd[1]);
    return fallback;
  }
  if (pid == 0) {
    int devnull = open("/dev/null", O_RDWR);
    if (devnull >= 0) {
      dup2(devnull, STDIN_FILENO);
      dup2(devnull, STDERR_FILENO);
      if (devnull > 2) close(devnull);
    }
    dup2(pipefd[1], STDOUT_FILENO);
    close(pipefd[0]);
    close(pipefd[1]);
    execl("/system/bin/tinymix", "/system/bin/tinymix", ctl, NULL);
    _exit(127);
  }
  close(pipefd[1]);
  char buf[256];
  ssize_t n = read(pipefd[0], buf, sizeof(buf) - 1);
  close(pipefd[0]);
  int status = 0;
  (void)waitpid(pid, &status, 0);
  if (n <= 0) return fallback;
  buf[n] = '\0';
  /* Typical tinymix output: "DEC0 Volume: 84 (ds 0..124)" */
  char *colon = strchr(buf, ':');
  if (!colon) return fallback;
  char *end = NULL;
  long v = strtol(colon + 1, &end, 10);
  if (end == colon + 1 || v < 0 || v > 255) return fallback;
  return (int)v;
}

static void mute_room_mics(int saved_vol[DEC_CTL_COUNT]) {
  char ctl[32];
  for (int i = 0; i < DEC_CTL_COUNT; i++) {
    snprintf(ctl, sizeof(ctl), "DEC%d Volume", i);
    saved_vol[i] = tinymix_get_int1(ctl, DEFAULT_DEC_VOL);
    (void)tinymix_set_int1(ctl, 0);
  }
  fprintf(stderr, "[call-audio] muted DEC0..DEC%d room mic volumes\n", DEC_CTL_COUNT - 1);
}

static void restore_room_mics(const int saved_vol[DEC_CTL_COUNT]) {
  char ctl[32];
  for (int i = 0; i < DEC_CTL_COUNT; i++) {
    snprintf(ctl, sizeof(ctl), "DEC%d Volume", i);
    int v = saved_vol[i] > 0 ? saved_vol[i] : DEFAULT_DEC_VOL;
    (void)tinymix_set_int1(ctl, v);
  }
  fprintf(stderr, "[call-audio] restored DEC0..DEC%d room mic volumes\n", DEC_CTL_COUNT - 1);
}

static void mute_local_speakers(int saved_rx_vol[RX_VOL_CTL_COUNT]) {
  for (size_t i = 0; i < RX_VOL_CTL_COUNT; i++) {
    saved_rx_vol[i] = tinymix_get_int1(RX_VOL_CTLS[i], DEFAULT_RX_VOL);
    (void)tinymix_set_int1(RX_VOL_CTLS[i], 0);
  }
  (void)tinymix_set_int1("SmartPA Mute", 1);
  fprintf(stderr, "[call-audio] muted local earpiece/speaker (RX Digital Volume=0, SmartPA Mute=1)\n");
}

static void reapply_local_mutes(void) {
  char ctl[32];
  for (int i = 0; i < DEC_CTL_COUNT; i++) {
    snprintf(ctl, sizeof(ctl), "DEC%d Volume", i);
    (void)tinymix_set_int1(ctl, 0);
  }
  for (size_t i = 0; i < RX_VOL_CTL_COUNT; i++) {
    (void)tinymix_set_int1(RX_VOL_CTLS[i], 0);
  }
  (void)tinymix_set_int1("SmartPA Mute", 1);
  fprintf(stderr, "[call-audio] re-applied local mic/speaker mutes\n");
}

static void restore_local_speakers(const int saved_rx_vol[RX_VOL_CTL_COUNT]) {
  for (size_t i = 0; i < RX_VOL_CTL_COUNT; i++) {
    int v = saved_rx_vol[i] > 0 ? saved_rx_vol[i] : DEFAULT_RX_VOL;
    (void)tinymix_set_int1(RX_VOL_CTLS[i], v);
  }
  (void)tinymix_set_int1("SmartPA Mute", 0);
  fprintf(stderr, "[call-audio] restored local earpiece/speaker (RX Digital Volume, SmartPA Mute=0)\n");
}

static void hw_params_any(struct snd_pcm_hw_params *params) {
  memset(params, 0, sizeof(*params));
  for (unsigned int i = SNDRV_PCM_HW_PARAM_FIRST_MASK; i <= SNDRV_PCM_HW_PARAM_LAST_MASK; i++) {
    struct snd_mask *m = &params->masks[i - SNDRV_PCM_HW_PARAM_FIRST_MASK];
    memset(m->bits, 0xff, sizeof(m->bits));
  }
  for (unsigned int i = SNDRV_PCM_HW_PARAM_FIRST_INTERVAL; i <= SNDRV_PCM_HW_PARAM_LAST_INTERVAL; i++) {
    struct snd_interval *iv = &params->intervals[i - SNDRV_PCM_HW_PARAM_FIRST_INTERVAL];
    iv->min = 0;
    iv->max = UINT_MAX;
    iv->openmin = 0;
    iv->openmax = 0;
    iv->integer = 0;
    iv->empty = 0;
  }
  params->rmask = 0xffffffffU;
}

static void hw_params_set_mask(struct snd_pcm_hw_params *params, unsigned int param, unsigned int val) {
  struct snd_mask *m = &params->masks[param - SNDRV_PCM_HW_PARAM_FIRST_MASK];
  memset(m->bits, 0, sizeof(m->bits));
  m->bits[val / 32] = (1U << (val % 32));
}

static void hw_params_set_int(struct snd_pcm_hw_params *params, unsigned int param, unsigned int val) {
  struct snd_interval *iv = &params->intervals[param - SNDRV_PCM_HW_PARAM_FIRST_INTERVAL];
  iv->min = val;
  iv->max = val;
  iv->openmin = 0;
  iv->openmax = 0;
  iv->integer = 1;
  iv->empty = 0;
}

static void hw_params_set_min(struct snd_pcm_hw_params *params, unsigned int param, unsigned int min_val) {
  struct snd_interval *iv = &params->intervals[param - SNDRV_PCM_HW_PARAM_FIRST_INTERVAL];
  iv->min = min_val;
  iv->max = UINT_MAX;
  iv->openmin = 0;
  iv->openmax = 0;
  iv->integer = 1;
  iv->empty = 0;
}

static int configure_pcm(int fd, bool is_capture) {
  struct snd_pcm_hw_params hw;
  hw_params_any(&hw);
  hw_params_set_mask(&hw, SNDRV_PCM_HW_PARAM_ACCESS, SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  hw_params_set_mask(&hw, SNDRV_PCM_HW_PARAM_FORMAT, SNDRV_PCM_FORMAT_S16_LE);
  hw_params_set_int(&hw, SNDRV_PCM_HW_PARAM_CHANNELS, CALL_CHANNELS);
  hw_params_set_int(&hw, SNDRV_PCM_HW_PARAM_RATE, CALL_SAMPLE_RATE);
  hw_params_set_int(&hw, SNDRV_PCM_HW_PARAM_PERIOD_SIZE, CALL_PERIOD_FRAMES);
  hw_params_set_int(&hw, SNDRV_PCM_HW_PARAM_PERIODS, CALL_PERIODS);
  hw_params_set_min(&hw, SNDRV_PCM_HW_PARAM_BUFFER_SIZE, CALL_BUFFER_FRAMES);

  if (ioctl(fd, SNDRV_PCM_IOCTL_HW_PARAMS, &hw) < 0) {
    int first_err = errno;
    /* Retry without fixing BUFFER_SIZE explicitly in case driver constrains it from period*periods. */
    hw_params_any(&hw);
    hw_params_set_mask(&hw, SNDRV_PCM_HW_PARAM_ACCESS, SNDRV_PCM_ACCESS_RW_INTERLEAVED);
    hw_params_set_mask(&hw, SNDRV_PCM_HW_PARAM_FORMAT, SNDRV_PCM_FORMAT_S16_LE);
    hw_params_set_int(&hw, SNDRV_PCM_HW_PARAM_CHANNELS, CALL_CHANNELS);
    hw_params_set_int(&hw, SNDRV_PCM_HW_PARAM_RATE, CALL_SAMPLE_RATE);
    hw_params_set_int(&hw, SNDRV_PCM_HW_PARAM_PERIOD_SIZE, CALL_PERIOD_FRAMES);
    hw_params_set_int(&hw, SNDRV_PCM_HW_PARAM_PERIODS, CALL_PERIODS);
    if (ioctl(fd, SNDRV_PCM_IOCTL_HW_PARAMS, &hw) < 0) {
      fprintf(stderr, "[call-audio] HW_PARAMS failed (%s): first=%s retry=%s\n",
              is_capture ? "rx" : "tx", strerror(first_err), strerror(errno));
      return -1;
    }
  }

  unsigned int period_size = hw.intervals[SNDRV_PCM_HW_PARAM_PERIOD_SIZE - SNDRV_PCM_HW_PARAM_FIRST_INTERVAL].min;
  unsigned int buffer_size = hw.intervals[SNDRV_PCM_HW_PARAM_BUFFER_SIZE - SNDRV_PCM_HW_PARAM_FIRST_INTERVAL].min;
  if (period_size == 0) period_size = CALL_PERIOD_FRAMES;
  if (buffer_size == 0) buffer_size = CALL_BUFFER_FRAMES;

  struct snd_pcm_sw_params sw;
  memset(&sw, 0, sizeof(sw));
  sw.tstamp_mode = SNDRV_PCM_TSTAMP_NONE;
  sw.period_step = 1;
  sw.avail_min = period_size;
  sw.start_threshold = is_capture ? 1U : (period_size * 2U);
  sw.stop_threshold = buffer_size;
  sw.silence_threshold = 0;
  sw.silence_size = 0;
  if (ioctl(fd, SNDRV_PCM_IOCTL_SW_PARAMS, &sw) < 0) {
    fprintf(stderr, "[call-audio] SW_PARAMS failed (%s): %s\n",
            is_capture ? "rx" : "tx", strerror(errno));
    return -1;
  }

  if (ioctl(fd, SNDRV_PCM_IOCTL_PREPARE) < 0) {
    fprintf(stderr, "[call-audio] PREPARE failed (%s): %s\n",
            is_capture ? "rx" : "tx", strerror(errno));
    return -1;
  }

  fprintf(stderr, "[call-audio] PCM configured (%s): 16kHz mono S16_LE period=%u buf=%u\n",
          is_capture ? "rx" : "tx", period_size, buffer_size);
  return 0;
}

static int open_pcm_with_fallback(
    const struct pcm_route *routes,
    size_t count,
    bool is_capture,
    const struct pcm_route **chosen_out) {
  for (size_t i = 0; i < count; i++) {
    const struct pcm_route *r = &routes[i];
    if (tinymix_set_bool2(r->mixer_ctl, true) != 0) {
      fprintf(stderr, "[call-audio] warning: tinymix enable failed for %s\n", r->mixer_ctl);
    }
    int fd = open(r->dev_path, (is_capture ? O_RDONLY : O_WRONLY) | O_CLOEXEC);
    if (fd < 0) {
      fprintf(stderr, "[call-audio] open %s (%s) failed: %s\n",
              r->dev_path, r->label, strerror(errno));
      (void)tinymix_set_bool2(r->mixer_ctl, false);
      continue;
    }
    if (configure_pcm(fd, is_capture) < 0) {
      close(fd);
      (void)tinymix_set_bool2(r->mixer_ctl, false);
      continue;
    }
    *chosen_out = r;
    fprintf(stderr, "[call-audio] opened %s route %s (%s)\n",
            is_capture ? "RX" : "TX", r->label, r->dev_path);
    return fd;
  }
  return -1;
}

static bool write_all(int fd, const uint8_t *buf, size_t len) {
  size_t off = 0;
  while (off < len) {
    ssize_t n = send(fd, buf + off, len - off, MSG_NOSIGNAL);
    if (n < 0) {
      if (errno == EINTR) continue;
      return false;
    }
    if (n == 0) return false;
    off += (size_t)n;
  }
  return true;
}

static bool read_all(int fd, uint8_t *buf, size_t len, volatile sig_atomic_t *active) {
  size_t off = 0;
  while (off < len && *active && (!g_daemon_running || *g_daemon_running)) {
    ssize_t n = recv(fd, buf + off, len - off, 0);
    if (n < 0) {
      if (errno == EINTR) continue;
      if (errno == EAGAIN || errno == EWOULDBLOCK) continue;
      return false;
    }
    if (n == 0) return false;
    off += (size_t)n;
  }
  return off == len;
}

static bool send_pcm_frame(struct call_session *s, const uint8_t *pcm, uint16_t len) {
  uint8_t hdr[4];
  hdr[0] = CALL_AUDIO_MSG_PCM;
  hdr[1] = 0;
  hdr[2] = (uint8_t)(len & 0xff);
  hdr[3] = (uint8_t)((len >> 8) & 0xff);
  pthread_mutex_lock(&s->send_mu);
  bool ok = write_all(s->sock_fd, hdr, sizeof(hdr)) && write_all(s->sock_fd, pcm, len);
  pthread_mutex_unlock(&s->send_mu);
  return ok;
}

static void *rx_thread_fn(void *arg) {
  struct call_session *s = (struct call_session *)arg;
  uint8_t pcm[CALL_PERIOD_BYTES];
  if (ioctl(s->cap_fd, SNDRV_PCM_IOCTL_START) < 0 && errno != EALREADY && errno != EBADFD) {
    /* READI_FRAMES auto-starts when start_threshold=1, so ignore benign errors. */
    fprintf(stderr, "[call-audio] RX start note: %s\n", strerror(errno));
  }
  while (s->active && (!g_daemon_running || *g_daemon_running)) {
    struct snd_xferi x;
    memset(&x, 0, sizeof(x));
    x.buf = pcm;
    x.frames = CALL_PERIOD_FRAMES;
    if (ioctl(s->cap_fd, SNDRV_PCM_IOCTL_READI_FRAMES, &x) < 0) {
      int err = errno;
      if (err == EINTR) continue;
      if (err == EPIPE) {
        (void)ioctl(s->cap_fd, SNDRV_PCM_IOCTL_PREPARE);
        continue;
      }
      if (!s->active) break;
      fprintf(stderr, "[call-audio] RX READI_FRAMES failed: %s\n", strerror(err));
      usleep(20000);
      continue;
    }
    if (x.result == 0) continue;
    uint16_t bytes = (uint16_t)(x.result * CALL_FRAME_BYTES);
    if (bytes > CALL_PERIOD_BYTES) bytes = CALL_PERIOD_BYTES;
    if (!send_pcm_frame(s, pcm, bytes)) {
      s->active = 0;
      break;
    }
  }
  return NULL;
}

static void *tx_writer_thread_fn(void *arg) {
  struct call_session *s = (struct call_session *)arg;
  uint8_t pcm[CALL_PERIOD_BYTES];
  while (s->active && (!g_daemon_running || *g_daemon_running)) {
    (void)tx_ring_pop(&s->tx, pcm, sizeof(pcm));
    struct snd_xferi x;
    memset(&x, 0, sizeof(x));
    x.buf = pcm;
    x.frames = CALL_PERIOD_FRAMES;
    if (ioctl(s->play_fd, SNDRV_PCM_IOCTL_WRITEI_FRAMES, &x) < 0) {
      int err = errno;
      if (err == EINTR) continue;
      if (err == EPIPE) {
        (void)ioctl(s->play_fd, SNDRV_PCM_IOCTL_PREPARE);
        continue;
      }
      if (!s->active) break;
      fprintf(stderr, "[call-audio] TX WRITEI_FRAMES failed: %s\n", strerror(err));
      usleep(20000);
    }
  }
  return NULL;
}

static void run_call_session(int client_fd) {
  int one = 1;
  (void)setsockopt(client_fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
  struct timeval rtv = { .tv_sec = 0, .tv_usec = 500000 };
  (void)setsockopt(client_fd, SOL_SOCKET, SO_RCVTIMEO, &rtv, sizeof(rtv));

  struct call_session s;
  memset(&s, 0, sizeof(s));
  s.sock_fd = client_fd;
  s.cap_fd = -1;
  s.play_fd = -1;
  s.active = 1;
  pthread_mutex_init(&s.send_mu, NULL);
  tx_ring_init(&s.tx);

  fprintf(stderr, "[call-audio] client connected, setting up incall DSP routes\n");
  mute_room_mics(s.saved_dec_vol);
  mute_local_speakers(s.saved_rx_vol);

  s.cap_fd = open_pcm_with_fallback(
      RX_ROUTES, sizeof(RX_ROUTES) / sizeof(RX_ROUTES[0]), true, &s.rx_route);
  s.play_fd = open_pcm_with_fallback(
      TX_ROUTES, sizeof(TX_ROUTES) / sizeof(TX_ROUTES[0]), false, &s.tx_route);

  if (s.cap_fd < 0 && s.play_fd < 0) {
    fprintf(stderr, "[call-audio] ERROR: neither RX nor TX PCM route could be opened\n");
    goto cleanup;
  }

  /* Re-apply local mutes once after PCM routes open in case AudioHAL finished routing after STATE_ACTIVE. */
  usleep(300000);
  reapply_local_mutes();

  pthread_t rx_tid, tx_tid;
  bool rx_started = false;
  bool tx_started = false;

  if (s.cap_fd >= 0 && pthread_create(&rx_tid, NULL, rx_thread_fn, &s) == 0) {
    rx_started = true;
  }
  if (s.play_fd >= 0 && pthread_create(&tx_tid, NULL, tx_writer_thread_fn, &s) == 0) {
    tx_started = true;
  }

  uint8_t hdr[4];
  uint8_t payload[65536];
  while (s.active && (!g_daemon_running || *g_daemon_running)) {
    if (!read_all(client_fd, hdr, sizeof(hdr), &s.active)) {
      break;
    }
    uint8_t type = hdr[0];
    uint16_t len = (uint16_t)hdr[2] | ((uint16_t)hdr[3] << 8);
    if (len > 0 && !read_all(client_fd, payload, len, &s.active)) {
      break;
    }
    if (type == CALL_AUDIO_MSG_PCM && len > 0) {
      tx_ring_push(&s.tx, payload, len);
    } else if (type == CALL_AUDIO_MSG_FLUSH_TX) {
      tx_ring_clear(&s.tx);
    }
  }

  s.active = 0;
  if (s.cap_fd >= 0) (void)ioctl(s.cap_fd, SNDRV_PCM_IOCTL_DROP);
  if (s.play_fd >= 0) (void)ioctl(s.play_fd, SNDRV_PCM_IOCTL_DROP);

  if (rx_started) pthread_join(rx_tid, NULL);
  if (tx_started) pthread_join(tx_tid, NULL);

cleanup:
  if (s.cap_fd >= 0) {
    close(s.cap_fd);
    s.cap_fd = -1;
  }
  if (s.play_fd >= 0) {
    close(s.play_fd);
    s.play_fd = -1;
  }
  if (s.rx_route) {
    (void)tinymix_set_bool2(s.rx_route->mixer_ctl, false);
  }
  if (s.tx_route) {
    (void)tinymix_set_bool2(s.tx_route->mixer_ctl, false);
  }
  restore_local_speakers(s.saved_rx_vol);
  restore_room_mics(s.saved_dec_vol);
  tx_ring_destroy(&s.tx);
  pthread_mutex_destroy(&s.send_mu);
  close(client_fd);
  fprintf(stderr, "[call-audio] session closed and mixer restored\n");
}

static void *call_audio_server_fn(void *arg) {
  (void)arg;
  int srv = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
  if (srv < 0) {
    fprintf(stderr, "[call-audio] socket() failed: %s\n", strerror(errno));
    return NULL;
  }

  int reuse = 1;
  setsockopt(srv, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse));

  struct sockaddr_in addr;
  memset(&addr, 0, sizeof(addr));
  addr.sin_family = AF_INET;
  addr.sin_port = htons(CALL_AUDIO_TCP_PORT);
  addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);

  if (bind(srv, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
    fprintf(stderr, "[call-audio] bind(127.0.0.1:%d) failed: %s\n",
            CALL_AUDIO_TCP_PORT, strerror(errno));
    close(srv);
    return NULL;
  }
  if (listen(srv, 2) < 0) {
    fprintf(stderr, "[call-audio] listen() failed: %s\n", strerror(errno));
    close(srv);
    return NULL;
  }

  struct timeval tv = { .tv_sec = 1, .tv_usec = 0 };
  setsockopt(srv, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
  (void)tinymix_set_int1("SmartPA Mute", 0);
  fprintf(stderr, "[call-audio] listening on 127.0.0.1:%d\n", CALL_AUDIO_TCP_PORT);

  while (!g_daemon_running || *g_daemon_running) {
    int cfd = accept(srv, NULL, NULL);
    if (cfd < 0) {
      if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) continue;
      fprintf(stderr, "[call-audio] accept() failed: %s\n", strerror(errno));
      usleep(200000);
      continue;
    }
    run_call_session(cfd);
  }

  close(srv);
  return NULL;
}

int call_audio_start(volatile sig_atomic_t *running, pthread_t *out_tid) {
  g_daemon_running = running;
  return pthread_create(out_tid, NULL, call_audio_server_fn, NULL);
}
