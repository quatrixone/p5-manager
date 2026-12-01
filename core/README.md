# P5 Manager core (Rust)

One codebase for every platform. The same crates are the self-hosted server in
Docker, the engine of the desktop app on Linux, Windows and macOS, and the
server inside the Android app - and all of them serve the project's own React
build, so there is one interface and one place to change it.

```
core/
├── Cargo.toml                 workspace, shared dependency versions, lints
├── rust-toolchain.toml        stable + the Android target
├── .cargo/config.toml         the NDK linker, for a plain cross build
└── crates/
    ├── p5-domain/             types and rules, no I/O at all
    │   ├── builtins.rs       the curated lists, and the user's edits on top
    │   ├── bundle.rs          the settings bundle two installations exchange
    │   ├── ddp.rs             the Device Discovery Protocol's messages
    │   ├── archive.rs        which tool unpacks which archive
    │   ├── catalog.rs        the FPKGi hub and the catalogs a user adds
    │   ├── catalog_links.rs  the marketplace's encrypted download links
    │   ├── news.rs           what has changed in the catalogs since last time
    │   ├── store.rs          what a marketplace item is, and how it lists
    │   ├── download.rs        what a download may fetch, and its name
    │   ├── exfat.rs          exFAT images, laid out and encoded
    │   ├── install.rs       installing a package on the console
    │   ├── library.rs         the game Library's volumes and destinations
    │   ├── save_mounter.rs   the save mounter's line protocol
    │   ├── sfo.rs            param.sfo: reading it, and re-signing one
    │   ├── sequence.rs       what a sequence may hold, and the watcher's rules
    │   ├── smb.rs            Windows shares, as smbclient is driven
    │   ├── update.rs         which app bundle fits this installation
    │   ├── upload.rs         where each sent file lands on the console
    │   ├── pairing.rs         the Remote Play pairing a console row carries
    │   └── profile.rs         what a console row is made of
    ├── p5-store/              the database (SQLite, compiled in)
    ├── p5-console/            the console: DDP sockets, port probes, the
    │                          payload loader, PS5 Dump Forge's and
    │                          ShadowMountPlus's APIs, its FTP server
    ├── p5-api/                the routes the web UI calls, and that UI served
    │   ├── catalogs.rs        reading those catalogs, cached and capped
    │   ├── downloads.rs       the download queue and its own worker
    │   ├── mjpeg.rs           the picture as images, through ffmpeg
    │   ├── news.rs            that feed's memory, kept across restarts
    │   ├── remoteplay.rs      the sessions, one p5rp process each
    │   ├── exfat.rs           writing and reading those images
    │   ├── extract.rs         unpacking, through the platform's own tool
    │   ├── sequences.rs       running an autoload sequence, and the watcher
    │   ├── handlers/          one module per group of routes
    │   ├── router.rs          every route, in one place
    │   └── tests/api.rs       the API as the UI meets it
    ├── p5-server/             the binary: `p5manager`
    └── p5-mobile/             the same core as a library, started over JNI
```

## What is deliberately not in here

- **Decoding video.** ffmpeg makes the single images a browser without
  WebRTC reads; the core drives it rather than carrying a decoder.
- **Decompressing.** 7-Zip, unar, unrar and tar do that, as they do for the
  Node backend: the core chooses the tool and reads its progress. An exFAT
  image is the exception: `p5_domain::exfat` and `p5_api::exfat` write and
  read one themselves, because every way of doing it with a tool needs root.
- **Converting.** PS5 Dump Forge does that, on the console and on the host, and
  it ships builds for every platform. The core drives it instead of carrying a
  second implementation.
- **Remote Play's protocol.** `p5rp` (in `rpnative/`) holds the session, as a
  separate process. That keeps chiaki's AGPL code out of this MIT crate.

## Where it runs today

- **Docker / self-hosted and the desktop**: `p5manager`, built from `crates/p5-server`.
- **Android**: `libp5_mobile.so`, built from `crates/p5-mobile` and loaded by the
  app (`android/.../core/Core.kt`). The phone has no API of its own any more.

## In Docker

One container, which is the whole app:

```bash
docker compose up -d --build
```

`core/Dockerfile` builds the interface with node, `p5rp` with cmake and the
core with cargo, and ships only the last two: the image is Debian slim with
the programs the core drives (7-Zip, unar, unrar, tar, smbclient, ffmpeg,
iproute2), `p5rp` beside the core for Remote Play, and nothing else. No Node,
no Python, no sudo, and no loop devices - the core writes exFAT images
itself, so no `SYS_ADMIN` capability and no `/dev/loop*` passthrough. It is
930 MB against the 1.4 GB the Node image was - most of it ffmpeg and
the Debian runtime, not the core itself.

## Working on it

```bash
cargo test --workspace                                   # unit + API tests
cargo clippy --workspace --all-targets -- -D warnings    # the build's rules
cargo fmt --all

# run it with the real interface (build it first: cd frontend && npm run build)
cargo run -p p5-server -- --port 3001 --web ../frontend/dist --payloads /data/payloads

# the phone's library, with the NDK that android/ already uses
NDK=$ANDROID_HOME/ndk/27.2.12479018/toolchains/llvm/prebuilt/linux-x86_64
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NDK/bin/aarch64-linux-android26-clang \
CC_aarch64_linux_android=$NDK/bin/aarch64-linux-android26-clang \
AR_aarch64_linux_android=$NDK/bin/llvm-ar \
  cargo build --release -p p5-mobile --target aarch64-linux-android
```

`p5manager` reads `PORT`, `P5M_DB_DIR` / `DATA_DIR`, `P5M_WEB_DIR`,
`P5M_FORGE_ELF`, `P5M_VENDORED_DIR` and `P5M_PAYLOADS_DIR` / `USER_DATA_DIR` -
the same names the compose file sets, and the ones the Node backend used, so
an existing installation needs no new configuration.

## The port is done

Every route the web UI calls is served here, and the Node backend is gone
(`git log` has it, and `PORT-TODO.md` has what each phase covered). What is
left of Node in the repository is the marketplace's own maintainer tooling in
`scripts/`, which is not part of the app.

`GET /api/capabilities` is still what the web UI reads to decide which
sections to show, and anything under `/api` this core does not know answers
`501` rather than looking like a broken route.
