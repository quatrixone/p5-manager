// keepawake-ps4 - keeps a PS4 out of rest mode while P5 Manager works on it.
//
// The same idea as the PS5 payload beside this one: a console with nothing
// to do puts itself to rest on its own timer, which is how a long copy or
// an install gets cut off halfway. `sceSystemServicePowerTick()` every few
// seconds resets that timer, exactly as a running game does. No kernel
// patch, nothing to undo.
//
// Control is a file, not a port, because that is how every PS4 payload in
// this project is driven: GoldHEN's BinLoader closes its socket without a
// word, so the app writes over FTP and the payload reads. While
//
//   /data/.p5m-keepawake
//
// exists, the console is held awake; delete it and the payload exits, so
// "off" and "unload" are the same thing and nothing is left running. The
// file may hold a number of minutes (its whole content, e.g. "30") after
// which the payload gives up by itself - an app that crashes mid-job must
// not leave the console awake for ever. Empty means "until the file goes".
//
// What it did goes into /data/.p5m-keepawake.log, which is how the app
// reads back whether it is working.
#include "common.h"

#define FLAG_PATH "/data/.p5m-keepawake"
#define LOG_PATH "/data/.p5m-keepawake.log"
#define TICK_SECONDS 5
#define MAX_MINUTES 10080 /* a week, as long as the app ever asks for */

// The flag file, read whole: its content is the minute limit, if it has one.
// Returns -1 when the file is gone - which is the signal to stop.
static long read_limit(void) {
  int fd = syscall(5, FLAG_PATH, 0, 0); /* O_RDONLY */
  if (fd < 0) return -1;
  char text[32];
  int got = syscall(3, fd, text, sizeof(text) - 1);
  syscall(6, fd);
  if (got <= 0) return 0;
  text[got] = 0;
  long minutes = 0;
  for (int i = 0; i < got; i++) {
    if (text[i] < '0' || text[i] > '9') break;
    minutes = minutes * 10 + (text[i] - '0');
    if (minutes > MAX_MINUTES) return MAX_MINUTES;
  }
  return minutes;
}

int _main(void) {
  if (rp_init(LOG_PATH)) return -1;

  int (*power_tick)(void) =
      (void *)rp_symbol("libSceSystemService.sprx", "sceSystemServicePowerTick");
  if (!power_tick) {
    rp_log("[keepawake] error: sceSystemServicePowerTick is not in this firmware\n");
    printf_notification("P5 Manager: this PS4 has no power tick - it may still rest");
    rp_close();
    return -1;
  }
  if (read_limit() < 0) {
    rp_log("[keepawake] nothing to do: %s is not there\n", FLAG_PATH);
    rp_close();
    return 0;
  }
  rp_log("[keepawake] holding the console awake, ticking every %ds\n", TICK_SECONDS);
  printf_notification("P5 Manager: keeping this PS4 awake");

  unsigned long ticks = 0;
  for (;;) {
    long minutes = read_limit();
    if (minutes < 0) {
      rp_log("[keepawake] %s is gone after %lu tick(s) - the console may rest again\n",
             FLAG_PATH, ticks);
      break;
    }
    if (minutes > 0 && ticks * TICK_SECONDS >= (unsigned long)minutes * 60) {
      rp_log("[keepawake] the %ld minute(s) are up - the console may rest again\n", minutes);
      break;
    }
    power_tick();
    ticks++;
    usleep(TICK_SECONDS * 1000 * 1000);
  }
  printf_notification("P5 Manager: this PS4 may rest again");
  rp_close();
  return 0;
}
