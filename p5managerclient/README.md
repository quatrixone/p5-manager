# p5managerclient

Host-side client-tooling for P5 Manager — everything we need on the
host that builds payloads / talks to the PS5 directly:

- The vendored
  [ps5-payload-dev/sdk](https://github.com/ps5-payload-dev/sdk)
  toolchain (`sdk/`, gitignored — 35 MB binary toolchain).
- PS5 payload projects that compile against it:
  - `offact/` — headless offline PSN activation. Derived from
    [ps5-payload-dev/offact](https://github.com/ps5-payload-dev/offact),
    GPL-3.0-or-later.
  - `rp-get-pin/` — Remote Play PIN + Account ID harvester. A patched
    copy of
    [idlesauce/ps5-remoteplay-get-pin](https://github.com/idlesauce/ps5-remoteplay-get-pin)
    (no licence stated upstream).
  - `pkg-install/` — fake-PKG installer for the install queue. Written
    for this project, MIT.
  - `save-mounter/` — mounts and creates save data (File Ops → Saves). The payload of
    [n0llptr/Playstation-5-Save-Mounter](https://github.com/n0llptr/Playstation-5-Save-Mounter),
    GPL-3.0.
  - `forge/` — PS5 Dump Forge's console payload, which converts between every
    format on the console itself (see LEGAL.md for its licence and source)

## Layout

```
p5managerclient/
├── README.md       (you are here)
├── sdk/            ← ps5-payload-dev SDK, GITIGNORED
│   ├── bin/        ← prospero-clang, prospero-ld, …
│   ├── target/     ← Sce*.sprx stubs + headers
│   ├── toolchain/prospero.mk
│   ├── samples/
│   └── …
├── offact/         ← headless PSN-activation payload (source + Makefile)
├── pkg-install/    ← fake-PKG installer payload (source + Makefile)
├── save-mounter/   ← save data mounter payload (source + Makefile)
├── forge/          ← PS5 Dump Forge: the console converter payload
└── rp-get-pin/     ← Remote Play PIN harvester payload (source + Makefile)
```

`sdk/` is **not** committed; each developer bootstraps it locally.
The payload Makefiles auto-detect the sibling SDK via:

```make
PS5_PAYLOAD_SDK := $(abspath …/p5managerclient/sdk)
```

so once `sdk/` exists, `cd p5managerclient/offact && make` works
without any exported env vars.

## Bootstrapping the SDK

Upstream publishes a ready-built SDK with every release. From the repo
root:

```bash
# Option A: the released binary distribution
wget https://github.com/ps5-payload-dev/sdk/releases/latest/download/ps5-payload-sdk.zip
unzip -d p5managerclient ps5-payload-sdk.zip
mv p5managerclient/ps5-payload-sdk p5managerclient/sdk

# Option B: build it from source
REPO=$(pwd)
git clone https://github.com/ps5-payload-dev/sdk.git /tmp/ps5-payload-sdk-src
make -C /tmp/ps5-payload-sdk-src DESTDIR="$REPO/p5managerclient/sdk" install
```

Either way you should end up with `p5managerclient/sdk/toolchain/prospero.mk`
on disk. To verify:

```bash
cd p5managerclient/offact && make -n
# → /…/p5managerclient/sdk/bin/prospero-clang -O2 -Wl,-s -lSceRegMgr … -o offact.elf …
```

## Falling back to an external SDK

If you already keep the SDK at `/opt/ps5-payload-sdk` (or anywhere
else) you can keep using it — just export the env var before
`make`:

```bash
PS5_PAYLOAD_SDK=/opt/ps5-payload-sdk make -C p5managerclient/offact
```

The Makefiles only auto-detect the in-tree SDK when
`PS5_PAYLOAD_SDK` is *unset*.

## keepawake

`keepawake/` (PS5, MIT) and `keepawake-ps4/` (PS4, MIT) keep a console out of
rest mode while P5 Manager works on it, by calling the console's own
`sceSystemServicePowerTick()` every few seconds - the same thing a running
game does. No kernel patch, nothing to undo; stop them and the console's own
timer is back.

- PS5: sent to the ELF loader (9021), then driven over TCP **9031** with one
  line in, one line out (`status`, `on`, `on <minutes>`, `off`, `quit`). The
  port is also the single-instance guard and how the app knows it is running.
- PS4: sent to GoldHEN's BinLoader, and driven by `/data/.p5m-keepawake` over
  FTP, because BinLoader closes its socket without a word - the same way the
  other PS4 payloads here are driven. While the file is there the console is
  held; delete it and the payload exits.

Neither helps in the first minutes after a network Wake: a console woken that
way goes back to rest by itself when no Remote Play session arrives, and only
the console's own activity ends that state.

The idea (power tick in a loop) is the one [mortyzip/KeepAwake][ka] uses; the
code here is our own.

[ka]: https://github.com/mortyzip/KeepAwake
