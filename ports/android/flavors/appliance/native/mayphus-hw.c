#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <linux/uinput.h>
#include <math.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "call_audio.h"

#define LED_BRIGHTNESS_PATH "/sys/class/leds/white/brightness"
#define LED_BLINK_PATH      "/sys/class/leds/white/blink"
#define LED_TRIGGER_PATH    "/sys/class/leds/white/trigger"

#define SERVICE_TCP_PORT    9140
#define LED_UDP_PORT        9141
#define MAX_INPUT_DEVS      16
#define DEBOUNCE_MS         300
#define ESCAPE_HOLD_MS      4000
#define ESCAPE_RELEASE_SEC  60

enum led_mode {
  LED_IDLE = 0,
  LED_CONNECTING,
  LED_LISTENING,
  LED_THINKING,
  LED_SPEAKING,
  LED_ALERT,
  LED_ERROR
};

static volatile sig_atomic_t g_running = 1;

static pthread_mutex_t g_led_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t  g_led_cv = PTHREAD_COND_INITIALIZER;
static enum led_mode   g_led_mode = LED_IDLE;
static uint64_t        g_pulse_until_ms = 0;
static uint64_t        g_mode_started_ms = 0;

static uint64_t now_ms(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (uint64_t)ts.tv_sec * 1000ULL + (uint64_t)ts.tv_nsec / 1000000ULL;
}

static void write_sysfs(const char *path, const char *val) {
  int fd = open(path, O_WRONLY | O_CLOEXEC);
  if (fd < 0) return;
  ssize_t len = (ssize_t)strlen(val);
  (void)write(fd, val, (size_t)len);
  close(fd);
}

static void write_led_brightness(int val) {
  if (val < 0) val = 0;
  if (val > 255) val = 255;
  char buf[16];
  snprintf(buf, sizeof(buf), "%d", val);
  write_sysfs(LED_BRIGHTNESS_PATH, buf);
}

static void init_led_hardware(void) {
  write_sysfs(LED_BLINK_PATH, "0");
  write_sysfs(LED_TRIGGER_PATH, "none");
  write_led_brightness(0);
}

static void set_led_mode(enum led_mode mode) {
  pthread_mutex_lock(&g_led_mu);
  g_led_mode = mode;
  g_mode_started_ms = now_ms();
  pthread_cond_broadcast(&g_led_cv);
  pthread_mutex_unlock(&g_led_mu);
}

static void trigger_led_pulse(uint64_t duration_ms) {
  pthread_mutex_lock(&g_led_mu);
  uint64_t until = now_ms() + duration_ms;
  if (until > g_pulse_until_ms) {
    g_pulse_until_ms = until;
  }
  pthread_cond_broadcast(&g_led_cv);
  pthread_mutex_unlock(&g_led_mu);
}

static void *led_thread_fn(void *arg) {
  (void)arg;
  int last_written = -1;

  for (;;) {
    pthread_mutex_lock(&g_led_mu);
    while (g_running && g_led_mode == LED_IDLE && now_ms() >= g_pulse_until_ms) {
      if (last_written != 0) {
        pthread_mutex_unlock(&g_led_mu);
        write_led_brightness(0);
        last_written = 0;
        pthread_mutex_lock(&g_led_mu);
        continue;
      }
      pthread_cond_wait(&g_led_cv, &g_led_mu);
    }
    if (!g_running) {
      pthread_mutex_unlock(&g_led_mu);
      break;
    }

    enum led_mode mode = g_led_mode;
    uint64_t started = g_mode_started_ms;
    uint64_t pulse_until = g_pulse_until_ms;
    pthread_mutex_unlock(&g_led_mu);

    uint64_t t = now_ms();
    int brightness = 0;

    if (t < pulse_until) {
      brightness = 255;
    } else {
      uint64_t diff = (t >= started) ? (t - started) : 0;
      double elapsed = (double)diff / 1000.0;
      switch (mode) {
        case LED_IDLE:
          brightness = 0;
          break;
        case LED_CONNECTING: {
          double phase = 0.5 * (1.0 - cos(2.0 * M_PI * elapsed / 0.8));
          brightness = 30 + (int)(170.0 * phase);
          break;
        }
        case LED_LISTENING: {
          double phase = 0.5 * (1.0 - cos(2.0 * M_PI * elapsed / 2.6));
          brightness = 160 + (int)(95.0 * phase);
          break;
        }
        case LED_THINKING: {
          double phase = 0.5 * (1.0 - cos(2.0 * M_PI * elapsed / 1.3));
          brightness = 10 + (int)(230.0 * phase);
          break;
        }
        case LED_SPEAKING: {
          double phase = 0.5 * (1.0 - cos(2.0 * M_PI * elapsed / 2.0));
          brightness = 30 + (int)(150.0 * phase);
          break;
        }
        case LED_ALERT: {
          double mod = fmod(elapsed, 2.5);
          if (mod < 0.14 || (mod >= 0.28 && mod < 0.42)) {
            brightness = 255;
          } else {
            brightness = 0;
          }
          break;
        }
        case LED_ERROR: {
          if (elapsed >= 0.90) {
            pthread_mutex_lock(&g_led_mu);
            if (g_led_mode == LED_ERROR && g_mode_started_ms == started) {
              g_led_mode = LED_IDLE;
            }
            pthread_mutex_unlock(&g_led_mu);
            brightness = 0;
          } else {
            double mod = fmod(elapsed, 0.30);
            brightness = (mod < 0.15) ? 255 : 0;
          }
          break;
        }
      }
    }

    if (brightness != last_written) {
      write_led_brightness(brightness);
      last_written = brightness;
    }

    usleep(25000);
  }

  write_led_brightness(0);
  return NULL;
}

static void *udp_thread_fn(void *arg) {
  (void)arg;
  int sock = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
  if (sock < 0) return NULL;

  int reuse = 1;
  setsockopt(sock, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse));

  struct sockaddr_in addr;
  memset(&addr, 0, sizeof(addr));
  addr.sin_family = AF_INET;
  addr.sin_port = htons(LED_UDP_PORT);
  addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);

  if (bind(sock, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
    close(sock);
    return NULL;
  }

  struct timeval tv = { .tv_sec = 1, .tv_usec = 0 };
  setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));

  char buf[128];
  while (g_running) {
    ssize_t n = recv(sock, buf, sizeof(buf) - 1, 0);
    if (n <= 0) continue;
    buf[n] = '\0';
    for (ssize_t i = n - 1; i >= 0 && (buf[i] == '\n' || buf[i] == '\r' || buf[i] == ' '); i--) {
      buf[i] = '\0';
    }
    if (strcmp(buf, "idle") == 0 || strcmp(buf, "off") == 0) {
      set_led_mode(LED_IDLE);
    } else if (strcmp(buf, "connecting") == 0) {
      set_led_mode(LED_CONNECTING);
    } else if (strcmp(buf, "listening") == 0) {
      set_led_mode(LED_LISTENING);
    } else if (strcmp(buf, "thinking") == 0) {
      set_led_mode(LED_THINKING);
    } else if (strcmp(buf, "speaking") == 0) {
      set_led_mode(LED_SPEAKING);
    } else if (strcmp(buf, "alert") == 0) {
      set_led_mode(LED_ALERT);
    } else if (strcmp(buf, "error") == 0) {
      set_led_mode(LED_ERROR);
    } else if (strcmp(buf, "pulse") == 0) {
      trigger_led_pulse(150);
    }
  }

  close(sock);
  return NULL;
}

static bool send_toggle_tcp(void) {
  int sock = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
  if (sock < 0) return false;

  int flags = fcntl(sock, F_GETFL, 0);
  fcntl(sock, F_SETFL, flags | O_NONBLOCK);

  struct sockaddr_in addr;
  memset(&addr, 0, sizeof(addr));
  addr.sin_family = AF_INET;
  addr.sin_port = htons(SERVICE_TCP_PORT);
  addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);

  int rc = connect(sock, (struct sockaddr *)&addr, sizeof(addr));
  if (rc < 0 && errno != EINPROGRESS) {
    close(sock);
    return false;
  }

  struct pollfd pfd = { .fd = sock, .events = POLLOUT, .revents = 0 };
  rc = poll(&pfd, 1, 450);
  if (rc <= 0 || !(pfd.revents & POLLOUT)) {
    close(sock);
    return false;
  }

  int so_err = 0;
  socklen_t len = sizeof(so_err);
  if (getsockopt(sock, SOL_SOCKET, SO_ERROR, &so_err, &len) < 0 || so_err != 0) {
    close(sock);
    return false;
  }

  const char *msg = "toggle\n";
  ssize_t sent = send(sock, msg, strlen(msg), MSG_NOSIGNAL);
  close(sock);
  return sent == (ssize_t)strlen(msg);
}

static void run_am_command(char *const argv[]) {
  pid_t pid = fork();
  if (pid == 0) {
    int devnull = open("/dev/null", O_RDWR);
    if (devnull >= 0) {
      dup2(devnull, STDIN_FILENO);
      dup2(devnull, STDOUT_FILENO);
      dup2(devnull, STDERR_FILENO);
      if (devnull > 2) close(devnull);
    }
    execv("/system/bin/am", argv);
    _exit(127);
  }
  if (pid > 0) {
    int status = 0;
    (void)waitpid(pid, &status, 0);
  }
}

static void wake_voice_service(void) {
  trigger_led_pulse(120);
  if (send_toggle_tcp()) {
    return;
  }
  char *const argv[] = {
    "/system/bin/am",
    "start-foreground-service",
    "-n", "org.mayphus.node/.MayphusVoiceService",
    "--es", "action", "toggle_voice",
    NULL
  };
  run_am_command(argv);
}

static void trigger_escape_wake_screen(void) {
  pid_t pid = fork();
  if (pid == 0) {
    int devnull = open("/dev/null", O_RDWR);
    if (devnull >= 0) {
      dup2(devnull, STDIN_FILENO);
      dup2(devnull, STDOUT_FILENO);
      dup2(devnull, STDERR_FILENO);
      if (devnull > 2) close(devnull);
    }
    execl("/system/bin/input", "/system/bin/input", "keyevent", "KEYCODE_WAKEUP", NULL);
    _exit(127);
  }
  if (pid > 0) {
    int status = 0;
    (void)waitpid(pid, &status, 0);
  }
}

static bool test_bit(const unsigned long *arr, int bit) {
  const int bits_per_long = (int)(sizeof(unsigned long) * 8);
  return (arr[bit / bits_per_long] & (1UL << (bit % bits_per_long))) != 0;
}

static bool is_physical_button_device(int fd, const char *name) {
  if (strstr(name, "uinput") || strstr(name, "mayphus") || strstr(name, "fts") ||
      strstr(name, "touch")) {
    return false;
  }
  unsigned long ev_bits[(EV_MAX / (sizeof(unsigned long) * 8)) + 1] = {0};
  unsigned long key_bits[(KEY_MAX / (sizeof(unsigned long) * 8)) + 1] = {0};
  unsigned long abs_bits[(ABS_MAX / (sizeof(unsigned long) * 8)) + 1] = {0};

  if (ioctl(fd, EVIOCGBIT(0, sizeof(ev_bits)), ev_bits) < 0) return false;
  if (!test_bit(ev_bits, EV_KEY)) return false;

  if (test_bit(ev_bits, EV_ABS) && ioctl(fd, EVIOCGBIT(EV_ABS, sizeof(abs_bits)), abs_bits) >= 0) {
    if (test_bit(abs_bits, ABS_MT_POSITION_X)) return false;
  }

  if (ioctl(fd, EVIOCGBIT(EV_KEY, sizeof(key_bits)), key_bits) < 0) return false;
  // Only grab devices carrying KEY_POWER so standalone volume-key devices (e.g. gpio-keys) stay native.
  return test_bit(key_bits, KEY_POWER);
}

static int open_uinput_passthrough(void) {
  int ufd = open("/dev/uinput", O_WRONLY | O_NONBLOCK | O_CLOEXEC);
  if (ufd < 0) {
    fprintf(stderr, "[mayphus-hw] open /dev/uinput failed: %s\n", strerror(errno));
    return -1;
  }
  if (ioctl(ufd, UI_SET_EVBIT, EV_KEY) < 0 ||
      ioctl(ufd, UI_SET_EVBIT, EV_SYN) < 0 ||
      ioctl(ufd, UI_SET_KEYBIT, KEY_VOLUMEDOWN) < 0 ||
      ioctl(ufd, UI_SET_KEYBIT, KEY_VOLUMEUP) < 0) {
    fprintf(stderr, "[mayphus-hw] /dev/uinput ioctl setup failed: %s\n", strerror(errno));
    close(ufd);
    return -1;
  }

  struct uinput_user_dev uidev;
  memset(&uidev, 0, sizeof(uidev));
  snprintf(uidev.name, UINPUT_MAX_NAME_SIZE, "mayphus-vol-passthrough");
  uidev.id.bustype = BUS_VIRTUAL;
  uidev.id.vendor = 0x1d6b;
  uidev.id.product = 0x0104;
  uidev.id.version = 1;

  if (write(ufd, &uidev, sizeof(uidev)) != (ssize_t)sizeof(uidev)) {
    fprintf(stderr, "[mayphus-hw] write uinput_user_dev failed: %s\n", strerror(errno));
    close(ufd);
    return -1;
  }
  if (ioctl(ufd, UI_DEV_CREATE) < 0) {
    fprintf(stderr, "[mayphus-hw] UI_DEV_CREATE failed: %s\n", strerror(errno));
    close(ufd);
    return -1;
  }
  fprintf(stderr, "[mayphus-hw] created uinput volume passthrough device\n");
  return ufd;
}

static void forward_uinput_key(int ufd, uint16_t code, int32_t value) {
  if (ufd < 0) return;
  struct input_event ev[2];
  memset(ev, 0, sizeof(ev));
  ev[0].type = EV_KEY;
  ev[0].code = code;
  ev[0].value = value;
  ev[1].type = EV_SYN;
  ev[1].code = SYN_REPORT;
  ev[1].value = 0;
  (void)write(ufd, ev, sizeof(ev));
}

static void close_uinput_passthrough(int ufd) {
  if (ufd < 0) return;
  (void)ioctl(ufd, UI_DEV_DESTROY);
  close(ufd);
}

struct input_dev {
  int fd;
  char path[64];
  char name[128];
  bool grabbed;
};

static int open_button_devices(struct input_dev *devs, int max_devs) {
  DIR *dir = opendir("/dev/input");
  if (!dir) return 0;

  int count = 0;
  struct dirent *ent;
  while ((ent = readdir(dir)) != NULL && count < max_devs) {
    if (strncmp(ent->d_name, "event", 5) != 0) continue;
    char path[64];
    snprintf(path, sizeof(path), "/dev/input/%s", ent->d_name);
    int fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0) continue;

    char name[128] = "unknown";
    (void)ioctl(fd, EVIOCGNAME(sizeof(name)), name);
    if (!is_physical_button_device(fd, name)) {
      close(fd);
      continue;
    }

    if (ioctl(fd, EVIOCGRAB, 1) < 0) {
      fprintf(stderr, "[mayphus-hw] EVIOCGRAB failed on %s (%s): %s\n",
              path, name, strerror(errno));
      close(fd);
      continue;
    }

    devs[count].fd = fd;
    devs[count].grabbed = true;
    snprintf(devs[count].path, sizeof(devs[count].path), "%s", path);
    snprintf(devs[count].name, sizeof(devs[count].name), "%s", name);
    fprintf(stderr, "[mayphus-hw] grabbed %s (%s)\n", path, name);
    count++;
  }

  closedir(dir);
  return count;
}

static void set_grab_all(struct input_dev *devs, int count, bool grab) {
  for (int i = 0; i < count; i++) {
    if (devs[i].fd < 0) continue;
    if (devs[i].grabbed != grab) {
      if (ioctl(devs[i].fd, EVIOCGRAB, grab ? 1 : 0) == 0) {
        devs[i].grabbed = grab;
      }
    }
  }
}

static void on_signal(int sig) {
  (void)sig;
  g_running = 0;
}

int main(void) {
  signal(SIGINT, on_signal);
  signal(SIGTERM, on_signal);
  signal(SIGPIPE, SIG_IGN);

  init_led_hardware();

  pthread_t led_tid, udp_tid, call_tid;
  bool call_started = false;
  pthread_create(&led_tid, NULL, led_thread_fn, NULL);
  pthread_create(&udp_tid, NULL, udp_thread_fn, NULL);
  if (call_audio_start(&g_running, &call_tid) == 0) {
    call_started = true;
  } else {
    fprintf(stderr, "[mayphus-hw] warning: failed to start call_audio server\n");
  }

  int uinput_fd = open_uinput_passthrough();

  struct input_dev devs[MAX_INPUT_DEVS];
  int dev_count = open_button_devices(devs, MAX_INPUT_DEVS);
  if (dev_count == 0) {
    fprintf(stderr, "[mayphus-hw] warning: no physical button devices grabbed\n");
  }

  struct pollfd pfds[MAX_INPUT_DEVS];
  for (int i = 0; i < dev_count; i++) {
    pfds[i].fd = devs[i].fd;
    pfds[i].events = POLLIN;
    pfds[i].revents = 0;
  }

  bool power_down = false;
  uint64_t power_held_since = 0;
  uint64_t escape_until_ms = 0;
  uint64_t last_trigger_ms = 0;

  while (g_running) {
    if (escape_until_ms > 0 && now_ms() >= escape_until_ms) {
      fprintf(stderr, "[mayphus-hw] re-grabbing physical buttons after debug release\n");
      set_grab_all(devs, dev_count, true);
      escape_until_ms = 0;
    }

    int timeout_ms = power_down || escape_until_ms > 0 ? 250 : 2000;
    int rc = dev_count > 0 ? poll(pfds, (nfds_t)dev_count, timeout_ms) : (usleep(250000), 0);

    uint64_t t = now_ms();
    if (power_down && power_held_since > 0 &&
        t - power_held_since >= ESCAPE_HOLD_MS && escape_until_ms == 0) {
      fprintf(stderr, "[mayphus-hw] debug escape: releasing EVIOCGRAB for %ds\n", ESCAPE_RELEASE_SEC);
      set_grab_all(devs, dev_count, false);
      escape_until_ms = t + (uint64_t)ESCAPE_RELEASE_SEC * 1000ULL;
      power_held_since = 0;
      trigger_led_pulse(400);
      trigger_escape_wake_screen();
    }

    if (rc <= 0) continue;

    for (int i = 0; i < dev_count; i++) {
      if (!(pfds[i].revents & POLLIN)) continue;
      struct input_event ev;
      while (read(devs[i].fd, &ev, sizeof(ev)) == (ssize_t)sizeof(ev)) {
        if (ev.type != EV_KEY) continue;

        if (ev.code == KEY_VOLUMEDOWN || ev.code == KEY_VOLUMEUP) {
          forward_uinput_key(uinput_fd, ev.code, ev.value);
          continue;
        }
        if (ev.code != KEY_POWER) continue;

        if (ev.value == 1) {
          power_down = true;
          if (power_held_since == 0) power_held_since = now_ms();
          if (escape_until_ms == 0) {
            uint64_t cur = now_ms();
            if (cur - last_trigger_ms >= DEBOUNCE_MS) {
              last_trigger_ms = cur;
              wake_voice_service();
            }
          }
        } else if (ev.value == 0) {
          power_down = false;
          power_held_since = 0;
        }
      }
    }
  }

  set_grab_all(devs, dev_count, false);
  for (int i = 0; i < dev_count; i++) {
    close(devs[i].fd);
  }
  close_uinput_passthrough(uinput_fd);

  pthread_mutex_lock(&g_led_mu);
  pthread_cond_broadcast(&g_led_cv);
  pthread_mutex_unlock(&g_led_mu);

  pthread_join(led_tid, NULL);
  pthread_join(udp_tid, NULL);
  if (call_started) {
    pthread_join(call_tid, NULL);
  }
  write_led_brightness(0);
  return 0;
}
