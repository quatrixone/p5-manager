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

/* Linked through the SDK's own stub (-lSceSystemService), not resolved at
 * runtime: sceKernelLoadStartModule("libSceSystemService.sprx") never returns
 * on this firmware - it took the payload down before it reached its port, and
 * the app then only saw a refused connection. Measured on FW 13.60: the
 * linked call answers 0x0. */
extern int sceSystemServicePowerTick(void);

static time_t now_seconds(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec;
}

/* The first tick is also the test: a firmware that refuses it says so here,
 * on a port that is already open, rather than by not being there at all. */
static bool first_tick_works(void) {
    int result = sceSystemServicePowerTick();
    if (result != 0) {
        printf("[keepawake] error: sceSystemServicePowerTick answered 0x%x\n", result);
        return false;
    }
    return true;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("[keepawake] P5 Manager keep-awake payload\n");

    /* The port is opened before the symbol is looked up, so a payload that
     * cannot tick still answers and says so. Giving up before the port meant
     * the app only ever saw "connection refused" and could not tell a missing
     * payload from a broken one. */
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

    const bool can_tick = first_tick_works();
    if (can_tick) {
        printf("[keepawake] ready on port %d, ticking every %ds\n", PORT, TICK_SECONDS);
    } else {
        printf("[keepawake] listening on port %d, but there is nothing to tick with\n", PORT);
    }

    bool on = can_tick;        /* sent = wanted: it holds until told otherwise */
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
            sceSystemServicePowerTick();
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
            on = can_tick;
            until = minutes && can_tick ? now_seconds() + minutes * 60 : 0;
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
        if (!can_tick) {
            snprintf(answer, sizeof(answer),
                     "err sceSystemServicePowerTick is not reachable on this firmware\n");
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
