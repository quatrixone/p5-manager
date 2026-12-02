# P5 Manager

Manage a homebrew-enabled PS4 or PS5 from your browser. Send payloads, browse files, manage the console library, and use Remote Play on desktop or mobile.

![License: MIT](https://img.shields.io/badge/license-MIT-green)
![Platforms: Docker and Windows](https://img.shields.io/badge/platforms-Docker%20%7C%20Windows-blue)

![Payload manager](docs/screenshots/payloads.png)

P5 Manager is an independent hobby project and is not affiliated with Sony Interactive Entertainment. It contains no console exploit or game content. Use it only with consoles and files you are authorized to use. See [LEGAL.md](LEGAL.md).

## Features

- **Console control:** wake and manage PS4 and PS5 consoles, pair Remote Play, and use the on-screen controller.
- **Input Scripts:** record, edit, and replay reusable controller button sequences.
- **Autoload:** build sequences that send payloads and perform console tasks manually or automatically when configured conditions are met.
- **Payloads:** organize, update, and send payloads to the selected console.
- **File Ops:** browse local, network, and console storage; transfer files and run supported install, download, extract, and conversion tasks.
- **Library:** view and manage titles detected by ShadowMountPlus. Available actions depend on the console.
- **Marketplace:** payloads, homebrew apps, Autoload templates and input scripts, shared between users. See [store/README.md](store/README.md).
- **Logs:** console and kernel logs, with filters.
- **Games & saves:** in File Ops, two tabs over the same list of the PS4's games.
  **Games** carries a game to the PS5: its own `app.pkg` and its update go straight from one console to
  the other, nothing passes through this computer, and the folder they land in is added to what
  ShadowMountPlus scans. A game installed from a disc keeps no package, so it cannot be carried.
  **Saves** is the save of a game - mount, back up and restore PS5 saves, download a backup as a zip,
  and move a PS4 save to the PS5. Nothing has to be started on either console: a payload mounts the PS4 save decrypted and the files go into the PS5's own save. **Let the PS5 make that save first** - start the game there, let it save once and close it; a save the console wrote itself carries the account and signature it checks, and one made from nothing is refused. Both sides are backed up before anything is written. The save mounter payloads have their own GPL-3.0 licence.
- **Mobile-ready:** responsive layout and installable PWA.

## Screenshots

| File manager | Remote Play pairing |
|---|---|
| ![Two-pane file manager](docs/screenshots/file-ops-two-panes.png) | ![Remote Play pairing settings](docs/screenshots/ps-control-pairing.png) |

| Payloads | Settings on mobile |
|---|---|
| ![Payload manager](docs/screenshots/payloads.png) | <img src="docs/screenshots/settings-mobile.png" alt="Settings on a phone" width="260" /> |

## Requirements

- A PS4 or PS5 with a compatible homebrew setup, on the same network as P5 Manager.
- **PS5:** system software 13.60 or lower. **PS4:** a system software version supported by your homebrew setup.
- **Docker on Linux** (recommended) or **Windows 10/11** (portable package).
- Remote Play pairing requires a console account.

## Install

### Docker

```bash
git clone https://github.com/quatrixone/p5-manager.git
cd p5-manager
docker compose up -d
```

Open `http://<server-address>:3001`. One container runs the whole app: the core, the interface and the Remote Play helper. To update, run `git pull && docker compose pull && docker compose up -d --remove-orphans`.

### Windows

The app is now one Rust binary, and the packaged Windows zip is being rebuilt
around it - until it is published again, build it from a checkout: install
[Rust](https://rustup.rs) and Node, run `npm ci && npm run build` in
`frontend/`, then `cargo build --release -p p5-server` in `core/`, and start
`core/target/release/p5manager.exe --web ../../frontend/dist`. Remote Play also
needs `p5rp.exe` beside it (see [`rpnative/README.md`](rpnative/README.md)).
Allow network access through Windows Firewall when prompted.

## First steps

1. Open **Settings → Profiles** and add your console, or use **Find consoles**.
2. Pair Remote Play once under **Console → PS Remote Play Settings**.
3. Choose the console profile, then send a payload or browse files.

The app can update itself from a release: it fetches the new binary, checks it against the checksum published beside it and restarts. If a release needs a newer image, run `docker compose pull && docker compose up -d` from the project directory.

## PS5 Autoload: User's Guide DNS

The **PS5: Jailbreak when the loader is down** template opens the User's Guide through Remote Play, waits for the payload loader on port `9021`, then sends `kstuff.elf` and `shadowmountplus.elf`. For this to work, the User's Guide must open a compatible jailbreak page instead of Sony's manual.

1. On the PS5, open **Settings → Network → Settings → Set Up Internet Connection**. Select your connection, press **Options**, then choose **Advanced Settings → DNS Settings → Manual**.
2. Set **Primary DNS** to a trusted DNS service that redirects `manuals.playstation.net` to your jailbreak host. `45.56.67.85` is one example used by the project author; it may not work for every setup.
3. Open **Settings → Guide & Tips, Health and Safety, and Other Information → User's Guide** manually once and confirm the jailbreak page starts the loader.
4. Pair Remote Play, then open **Autoload**, load the template, choose your PS5 profile, and save it.

The DNS provider handles the console's DNS requests and may block PlayStation Network. Use a provider you trust, and restore automatic DNS when you need PSN. The template presses buttons through Remote Play, so pairing and a working jailbreak page are required.

## Development

The app is the Rust core in `core/` and the React interface in `frontend/`.
Remote Play needs the `p5rp` helper; build it once from the repository root.
On Debian or Ubuntu, install its build dependencies first:

```bash
sudo apt-get update
sudo apt-get install -y build-essential cmake ninja-build pkg-config \
  libjson-c-dev libminiupnpc-dev libevent-dev libssl-dev \
  python3-protobuf protobuf-compiler
cmake -S rpnative -B build-rp -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build build-rp --target p5rp
```

Then the interface, and the core serving the API:

```bash
cd frontend && npm ci && npm run dev
```

```bash
cd core
P5RP_BIN="$PWD/../build-rp/p5rp" \
  cargo run -p p5-server -- --port 3001 --payloads /data/payloads
```

Open the interface at `http://localhost:3000`; vite forwards the API to the
core on port `3001`. For one process that serves both, build the interface
(`cd frontend && npm run build`) and point the core at it with
`--web ../frontend/dist`.

Before a pull request, run the core's own checks - the same three CI runs:

```bash
cd core
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

and the interface's tests with `npm test` in `frontend/`. For Windows helper
builds and contribution guidance, see [`rpnative/README.md`](rpnative/README.md)
and [CONTRIBUTING.md](CONTRIBUTING.md).

## Credits and licences

P5 Manager builds on work from [chiaki-ng](https://github.com/streetpea/chiaki-ng), [ShadowMountPlus](https://github.com/drakmor/ShadowMountPlus), [zftpd](https://github.com/seregonwar/zftpd), [kstuff-lite](https://github.com/EchoStretch/kstuff-lite), [LZ4 Compression](https://theghostonline.dev/theghostonline/PS5-LZ4-Compression), and other homebrew developers. The Remote Play helper in [`rpnative/`](rpnative/) is licensed under AGPL-3.0. See [LEGAL.md](LEGAL.md) for third-party notices and intended use.

The application is MIT-licensed; some bundled components have separate licences. See [LICENSE](LICENSE) and [LEGAL.md](LEGAL.md).
