# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

P5 Manager is a self-hosted web console for PS4/PS5 homebrew: payload delivery, file ops, image conversion, Remote Play, and autoload sequences. One container: the Rust core (`core/`) serving the project's own React build, with `p5rp` beside it for Remote Play (a libchiaki helper in `rpnative/`, AGPL, in a process of its own). There is no Node and no Python in the app any more.

## Commands

```bash
# The app (Docker)
docker compose up -d --build

# The core, with the real interface (build it first)
cd frontend && npm install && npm run build
cd core && cargo run -p p5-server -- --port 3001 --web ../frontend/dist --payloads /data/payloads

# The interface on its own (port 3000, proxies /api to :3001)
cd frontend && npm run dev

# The core's own checks - all three are what CI runs
cd core && cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace

# p5rp, the Remote Play helper (the image builds it; this is for a checkout)
cmake -S rpnative -B build-rp -G Ninja && cmake --build build-rp --target p5rp
# then: P5RP_BIN=../build-rp/p5rp cargo run -p p5-server -- ...
```

## Architecture

### Rust core (`core/`) — the app

A Cargo workspace: the same crates are the self-hosted server, the desktop
engine and the server inside the Android app, and all of them serve
`frontend/dist` (the project's own React build). `core/README.md` has the
layout; `GET /api/capabilities` says what a build serves, and the web UI shows
only the sections it names (`useCapabilities` in `App.jsx`).

- `crates/p5-domain` — types and rules with no I/O: the marketplace item and its listing (`store.rs`), the catalog's encrypted download links (`catalog_links.rs`, the one place `aes-gcm` is used - a shared public key, never a vault), the settings bundle (`bundle.rs`), the DDP messages, the Remote Play pairing (`pairing.rs`) and the three steps that make one (`rp_pair.rs`), the networks to look for a console on (`lan.rs`), a console row's columns.
- `crates/p5-store` — SQLite (compiled in, so a cross build never hunts for a system libsqlite3), with the same tables and column names the web UI reads.
- `crates/p5-console` — the console itself: DDP sockets (`ddp.rs`, including the sweep "find my consoles" uses), port probes and the payload loader (`probe.rs`), PS5 Dump Forge's API, ShadowMountPlus's API (the game Library), its FTP server (`suppaftp`), and the two log listeners (UDP payload output, and the kernel log, which the core connects out to because klogsrv on the console is the server). A PS4's installed titles come out of its own `app.db`, read read-only by `p5_store::ps4_library`.
- `crates/p5-api` — the routes and the web interface, plus `sequences.rs` (autoload: the steps of a run, and the watcher that starts a sequence by itself when its console is on while the loader port stays closed - a step that is really a job goes into the queue it belongs to and the run waits for it), `downloads.rs` (the download queue and its own worker: one transfer onto this machine at a time, while a console fetching a file itself through zftpd's web API neither waits for that slot nor holds it) and `jobs.rs`: the one worker that runs queued jobs (convert, extract, upload, install, catalog). A conversion goes to Forge's job API on the console, or to its CLI here - fetched once and checked against the release checksum (`p5_domain::forge_cli`). `crates/p5-server` is the `p5manager` binary; `crates/p5-mobile` the same core as a JNI library for the phone.
- Deliberately not in the core: **SMB** (`smbclient`, driven as `p5_domain::smb` says and run by `p5_console::smb`), **decompressing** (7-Zip, unar, unrar or tar, whichever the platform has - `p5_domain::archive` picks the tool and `p5_api::extract` runs it and reads its progress), **converting** (PS5 Dump Forge does it, on the console and on the host, and ships builds for every platform) and **Remote Play's protocol** (`rpnative/p5rp`, a separate process, which keeps chiaki's AGPL out of this MIT code).
- `cargo clippy --workspace --all-targets -- -D warnings` is part of the build's rules (workspace lints ban `unwrap`/`expect`/`panic` outside tests); `.github/workflows/core.yml` runs fmt, clippy and the tests, cross-builds the phone's library and builds the binary on Linux, Windows and macOS.

Where the handlers are (`crates/p5-api/src/handlers/`), by what they serve:

- `settings.rs` — the settings, and the bundle an installation exports and imports. `backup.rs` is the older zip of everything, which Settings still offers.
- `profiles.rs`, `console.rs`, `ps5control.rs` — the consoles, their status, waking one, and finding one on the network (every address of every local network at once, plus the MAC out of this machine's ARP table).
- `payloads.rs` — the library, sending one, fetching one off GitHub, updating one from its release, and `ensure_vendored`: the payloads this project builds itself (`p5managerclient/`) put in place at startup.
- `pairing.rs` — Remote Play pairing: the account (`offact`), the code the console shows (`rp-get-pin`), and `p5rp regist`. A PS4 answers through a log file over FTP, because GoldHEN's BinLoader closes the socket without a word.
- `remoteplay.rs` + `webrtc_video.rs` + `mjpeg.rs` — the sessions (one `p5rp` per console), the picture over WebRTC (webrtc-rs), and the single-image fallback through ffmpeg.
- `queue.rs`, `transfer.rs`, `mkpfs.rs` — the job queues, the two-pane copy/move between this machine, a console and a share, and the work folder (`<USER_DATA_DIR>/mkpfs`).
- `store.rs`, `catalogs.rs`, `builtin.rs`, `builtins.rs` — the marketplace, the FPKGi hub and the catalogs a user adds, installing a package from one, and the editor for the curated lists.
- `saves.rs`, `library.rs`, `files.rs`, `local.rs`, `sources.rs`, `exfat.rs`, `logs.rs`, `update.rs` — save data, the game Library, the console's files over FTP, this machine's files, the places files come from, exFAT images, the logs, and the core's own update.

### Android app (`android/`)

- **Standalone by default**: `MainActivity` starts the **Rust core** (`core/Core.kt` → `libp5_mobile.so`, the same crates as the server and the desktop app) and points its WebView at the port it took. The core serves the project's own frontend build and answers the API; the app only unpacks `assets/web` into `filesDir/web` once per version, because the core serves a directory and an APK's assets are not one. Gradle's `buildCore`/`copyCore` cross-compile the crate with the NDK and package it, `copyWebUi` copies `frontend/dist` into the assets. `GET /api/capabilities` tells the web UI which tabs to show. `ServerStore.useServer` switches to the other mode: the WebView onto a P5 Manager instance.
- `MainActivity`'s `P5MAndroid` JS bridge is how the page reaches the phone: `openRemotePlay(ip)`, `openConsoles()`, `openAppSettings()`. `PS5Control.jsx` uses it instead of the web player when `features.remoteplay_native` is set.
- A Kotlin app (no Compose; XML layouts + `findViewById`, as `SetupActivity` does).
- **Native Remote Play** (`java/com/p5manager/app/rp/`): `ConsolesActivity` pairs with a console and lists the pairings (`RpStore`), `RemotePlayActivity` runs the session. `P5rp` executes the same `rpnative/p5rp.c` helper the core spawns - built for arm64 by Gradle's `externalNativeBuild` straight from `rpnative/CMakeLists.txt` and shipped as `libp5rp.so`, the only kind of file Android lets an app execute - and parses its records; `VideoSink` feeds MediaCodec, `AudioSink` the Opus decoder and AudioTrack, `TouchControls` and the gamepad go back in as command lines. `Ddp` finds and wakes consoles (the Kotlin twin of `p5_domain::ddp`).
- **Settings from the host** (`rp/HostImport.kt`, `SettingsActivity`): the phone takes `GET /api/settings/export` off a running instance, keeps the settings in `HostSettings` and turns each paired profile into an `RpStore` console - so a console paired in Docker needs no pairing on the phone. The regist key is stored on the host as the hex of its characters and p5rp wants the characters, which `registKeyFromHex` does (as `p5_domain::pairing::regist_key_from_hex` does in the core).
- `rpnative/CMakeLists.txt` has an `if(ANDROID)` branch: chiaki's own external-project options build OpenSSL, json-c and miniupnpc for the phone, pkg-config is switched off so nothing from the build host is linked, and libevent (which chiaki looks for with `find_package`) is built here and handed over by the shim in `rpnative/android/cmake/`.
- `.github/workflows/android-apk.yml` builds the APK; the native build needs the NDK, `cmake;3.22.1` and a host python with `protobuf` (chiaki generates its protobuf code at build time).

### Frontend (`frontend/src/`)

- **API layer** (`lib/api.js`): Centralized fetch wrapper. `api.get/post/put/patch/del` + `apiSafe` variant that swallows errors. Auto-prepends `/api` prefix. A body is only sent with a JSON content-type when there is one, which is why a handler may take an optional body.
- **Contexts**: `contexts/PlatformContext.jsx` (platform mode PS4/PS5/auto for the whole tree), `contexts/Ps5StatusContext.jsx` (one shared console status poll).
- **Hooks**: `useApi.js` (fetch helper), `useVisiblePolling.js` (visibility-gated polling).
- **Components** (`components/`): One file per tab/section. `App.jsx` wires routing and global state.
- `npm run build` writes `frontend/dist`, which is what the core serves and what the APK packs.

### Data Model

Tables: `profiles`, `payloads`, `autoload_sequences`, `logs`, `settings`, `input_scripts`, `convert_sources`, `store_sources`, `store_installs`. The schema and its migrations are in `core/crates/p5-store/src/lib.rs`.

### Key Patterns

- A handler answers with `crate::reply::ok(value)` or `fail(code, message)`, which is the `{ "error": ... }` shape the web UI already handles. Rules go in `p5-domain` with tests; sockets, files and programs go in `p5-console` or the handler.
- Frontend uses `apiSafe` for fire-and-forget polling and `api` for operations requiring error handling.
- exFAT images are written as plain files (`p5_domain::exfat` + `p5_api::exfat`), so no `CAP_SYS_ADMIN` and no loop devices.

## Environment

- `PORT` — the port it listens on (default 3001)
- `P5M_WEB_DIR` — the React build to serve
- `DATA_DIR` / `P5M_DB_DIR` — internal data directory (database; default /app/data in the image)
- `USER_DATA_DIR` — payloads, downloads and the `mkpfs` work folder (default /data); `P5M_PAYLOADS_DIR` overrides the payload folder
- `P5M_FORGE_ELF` — the PS5 Dump Forge payload to send to a console
- `P5M_VENDORED_DIR` — where the payloads this project builds itself are (else beside the binary, or `p5managerclient/` in a checkout)
- `P5RP_BIN` — where the core finds p5rp (else beside it or on the PATH)
- `P5M_WEBRTC_PORTS` (`50000-50100`), `P5M_WEBRTC_ICE` (comma-separated STUN/TURN) — WebRTC to the browser
- `RUST_LOG` — how much the core says in the log (default `info`)

## What is left of Node

Only the marketplace's own tooling, which maintainers run on this repository
and which is not part of the app: `scripts/build-store-index.mjs`,
`scripts/store-accept.mjs`, `scripts/prepare-catalog.mjs` and the three
libraries they share in `scripts/lib/`. `core/PORT-TODO.md` tracks what is
left to port.
