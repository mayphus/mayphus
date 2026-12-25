#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netdb.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#define NTP_EPOCH_OFFSET 2208988800u /* 1900 -> 1970 */

static int sntp_query(const char *host, uint32_t *out_unix_sec) {
    struct addrinfo hints, *res = NULL;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_DGRAM;
    if (getaddrinfo(host, "123", &hints, &res) != 0 || !res) {
        return -1;
    }

    int fd = socket(res->ai_family, res->ai_socktype, res->ai_protocol);
    if (fd < 0) {
        freeaddrinfo(res);
        return -1;
    }

    struct timeval tv;
    tv.tv_sec = 3;
    tv.tv_usec = 0;
    (void)setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    (void)setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));

    uint8_t pkt[48];
    memset(pkt, 0, sizeof(pkt));
    pkt[0] = 0x1b; /* LI=0, VN=3, Mode=3 (client) */

    int ok = -1;
    if (sendto(fd, pkt, sizeof(pkt), 0, res->ai_addr, res->ai_addrlen) == (ssize_t)sizeof(pkt)) {
        ssize_t got = recv(fd, pkt, sizeof(pkt), 0);
        if (got >= 48) {
            uint32_t ntp_sec = 0;
            memcpy(&ntp_sec, pkt + 40, sizeof(ntp_sec));
            ntp_sec = ntohl(ntp_sec);
            if (ntp_sec > NTP_EPOCH_OFFSET) {
                uint32_t unix_sec = ntp_sec - NTP_EPOCH_OFFSET;
                if (unix_sec > 1700000000u) {
                    *out_unix_sec = unix_sec;
                    ok = 0;
                }
            }
        }
    }

    close(fd);
    freeaddrinfo(res);
    return ok;
}

int cmd_sync_clock(int argc, char **argv) {
    static const char *defaults[] = {
        "ntp.aliyun.com",
        "ntp.tencent.com",
        "time.cloudflare.com",
        "time.google.com",
        "pool.ntp.org",
    };
    const char **hosts = defaults;
    int nhosts = (int)(sizeof(defaults) / sizeof(defaults[0]));
    if (argc > 2) {
        hosts = (const char **)(argv + 2);
        nhosts = argc - 2;
    }

    for (int i = 0; i < nhosts; i++) {
        uint32_t unix_sec = 0;
        if (sntp_query(hosts[i], &unix_sec) == 0) {
            struct timespec ts;
            ts.tv_sec = (time_t)unix_sec;
            ts.tv_nsec = 0;
            if (clock_settime(CLOCK_REALTIME, &ts) == 0) {
                printf("clock_synced=%u host=%s\n", unix_sec, hosts[i]);
                fflush(stdout);
                return 0;
            }
            fprintf(stderr, "clock_settime failed: %s\n", strerror(errno));
            return 1;
        }
    }
    fprintf(stderr, "sync-clock failed on all %d NTP servers\n", nhosts);
    return 1;
}
