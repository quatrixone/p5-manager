/* Copyright (C) 2026 P5 Manager. MIT.
 *
 * Keeps a PS5 out of rest mode while P5 Manager is working on it.
 *
 * A console with nothing to do puts itself to rest on its own timer, which
 * is how a 30 GB copy, a conversion or an install gets cut off halfway. A
 * game stops that by telling the system it is busy; this does the same:
 * `sceSystemServicePowerTick()` every few seconds resets the idle timer.
 * It is the console's own mechanism - no kernel patch, nothing to undo.
 *
 * It does NOT fight the Remote Play wake window: a console woken over the
 * network goes back to rest after a few minutes when no Remote Play session
 * arrives, and only the console's own activity ends that state. Send this
 * payload once the jailbreak is up and it holds from there.
 *
 * Control is one line in, one line out, on TCP 9031:
 *
 *   status        ->  ok on=1 left=1750 ticks=42 every=5
 *   on            ->  ok on=1 left=- ticks=42 every=5      (no time limit)
 *   on 30         ->  ok on=1 left=1800 ticks=42 every=5   (1..10080 minutes)
 *   off           ->  ok on=0 left=- ticks=42 every=5      (stays loaded)
 *   quit          ->  ok bye                               (and it exits)
 *
 * Anything else answers `err what?`. The port is also the single-instance
 * guard: a second copy cannot bind it, says so and exits, so sending the
 * payload twice is harmless - and the port being open is how the app knows
 * it is already running.
 */
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define PORT 9031
#define TICK_SECONDS 5
#define MAX_MINUTES 10080 /* a week, as long as the app ever asks for */

/* libkernel.sprx is already linked by the SDK runtime. */
extern int sceKernelLoadStartModule(const char *path, size_t argc,
                                    const void *argv, unsigned int flags,
                                    void *unk1, int *result);
extern void *sceKernelDlsym(int handle, const char *name);

/* Resolved at runtime rather than linked, as pkg-install does: stub linkage
 * drifts between firmwares, a missing symbol here must not stop the payload
 * from loading. */
static int (*power_tick)(void);

static time_t now_seconds(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec;
}

static bool resolve_power_tick(void) {
    int handle = sceKernelLoadStartModule("libSceSystemService.sprx", 0, NULL, 0, NULL, NULL);
    if (handle < 0) {
        printf("[keepawake] error: libSceSystemService.sprx would not load (0x%x)\n", handle);
        return false;
    }
    power_tick = sceKernelDlsym(handle, "sceSystemServicePowerTick");
    if (!power_tick) {
        printf("[keepawake] error: sceSystemServicePowerTick is not in this firmware\n");
        return false;
    }
    return true;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("[keepawake] P5 Manager keep-awake payload\n");
    if (!resolve_power_tick()) return 1;

    int server = socket(AF_INET, SOCK_STREAM, 0);
    if (server < 0) {
        printf("[keepawake] error: no socket (%s)\n", strerror(errno));
        return 1;
    }
    struct sockaddr_in address;
    memset(&address, 0, sizeof(address));
    address.sin_family = AF_INET;
    address.sin_port = htons(PORT);
    address.sin_addr.s_addr = htonl(INADDR_ANY);
    if (bind(server, (struct sockaddr *)&address, sizeof(address)) < 0) {
        /* Port taken: another copy already holds the console. Saying so and
         * leaving is the whole of the "only one of me" rule. */
        printf("[keepawake] already running on port %d - nothing to do\n", PORT);
        close(server);
        return 0;
    }
    listen(server, 4);
    printf("[keepawake] ready on port %d, ticking every %ds\n", PORT, TICK_SECONDS);

    bool on = true;            /* sent = wanted: it holds until told otherwise */
    time_t until = 0;          /* 0 = no time limit */
    uint64_t ticks = 0;
    time_t last_tick = 0;
    bool running = true;

    while (running) {
        time_t now = now_seconds();
        if (on && until && now >= until) {
            on = false;
            until = 0;
            printf("[keepawake] the time was up - the console may rest again\n");
        }
        if (on && now - last_tick >= TICK_SECONDS) {
            power_tick();
            last_tick = now;
            ticks++;
        }

        struct pollfd waiting = { .fd = server, .events = POLLIN };
        if (poll(&waiting, 1, 1000) <= 0) continue;

        int client = accept(server, NULL, NULL);
        if (client < 0) continue;
        char line[64] = { 0 };
        ssize_t got = recv(client, line, sizeof(line) - 1, 0);
        char answer[128];
        if (got <= 0) {
            close(client);
            continue;
        }
        line[strcspn(line, "\r\n")] = 0;

        if (!strncmp(line, "on", 2) && (line[2] == 0 || line[2] == ' ')) {
            long minutes = line[2] == ' ' ? strtol(line + 3, NULL, 10) : 0;
            if (minutes < 0) minutes = 0;
            if (minutes > MAX_MINUTES) minutes = MAX_MINUTES;
            on = true;
            until = minutes ? now_seconds() + minutes * 60 : 0;
            last_tick = 0; /* hold it from this second, not from the last tick */
        } else if (!strcmp(line, "off")) {
            on = false;
            until = 0;
        } else if (!strcmp(line, "quit")) {
            running = false;
            snprintf(answer, sizeof(answer), "ok bye\n");
            send(client, answer, strlen(answer), 0);
            close(client);
            continue;
        } else if (strcmp(line, "status")) {
            snprintf(answer, sizeof(answer), "err what?\n");
            send(client, answer, strlen(answer), 0);
            close(client);
            continue;
        }
        if (until) {
            snprintf(answer, sizeof(answer), "ok on=%d left=%lld ticks=%llu every=%d\n",
                     on ? 1 : 0, (long long)(until - now_seconds()),
                     (unsigned long long)ticks, TICK_SECONDS);
        } else {
            snprintf(answer, sizeof(answer), "ok on=%d left=- ticks=%llu every=%d\n",
                     on ? 1 : 0, (unsigned long long)ticks, TICK_SECONDS);
        }
        send(client, answer, strlen(answer), 0);
        close(client);
    }
    close(server);
    printf("[keepawake] closed - the console may rest again\n");
    return 0;
}
