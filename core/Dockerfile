# The app: the Rust core with the project's own React build served from it.
# One image, no Node and no Python in it - see docker-compose.yml.

# ── The interface ─────────────────────────────────────────────────────────
# vite writes it to frontend/dist.
FROM node:20-bookworm-slim AS frontend
WORKDIR /app/frontend
COPY frontend/package*.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

# ── p5rp ──────────────────────────────────────────────────────────────────
# The Remote Play helper: libchiaki in a process of its own, which is what
# keeps its AGPL code out of the MIT core. The core spawns one per session.
FROM debian:bookworm-slim AS p5rp
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates git cmake ninja-build gcc g++ pkg-config \
      libjson-c-dev libminiupnpc-dev libevent-dev libssl-dev \
      python3 python3-protobuf protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*
COPY rpnative/ /src/rpnative/
RUN cmake -S /src/rpnative -B /build -G Ninja -DCMAKE_BUILD_TYPE=Release \
 && cmake --build /build --target p5rp \
 && strip /build/p5rp

# ── The core ──────────────────────────────────────────────────────────────
FROM rust:1-bookworm AS core
WORKDIR /src
# The manifests first, so a change to the code does not refetch the whole
# dependency tree. rust-toolchain.toml is deliberately left out: it asks for
# the Android target, which an image for this machine does not need.
COPY core/Cargo.toml core/Cargo.lock ./
COPY core/crates/p5-domain/Cargo.toml crates/p5-domain/
COPY core/crates/p5-store/Cargo.toml crates/p5-store/
COPY core/crates/p5-console/Cargo.toml crates/p5-console/
COPY core/crates/p5-api/Cargo.toml crates/p5-api/
COPY core/crates/p5-server/Cargo.toml crates/p5-server/
COPY core/crates/p5-mobile/Cargo.toml crates/p5-mobile/
# Enough of a tree for `cargo fetch` to resolve the workspace.
RUN for crate in p5-domain p5-store p5-console p5-api p5-mobile; do \
        mkdir -p "crates/$crate/src" && echo "" > "crates/$crate/src/lib.rs"; \
    done \
    && mkdir -p crates/p5-server/src \
    && echo "fn main() {}" > crates/p5-server/src/main.rs \
    && cargo fetch --locked
# Compile dependencies against the stubs while this layer only depends on
# manifests and the lockfile. Source edits can then reuse these artifacts.
RUN cargo build --release --locked -p p5-server
COPY core/crates/ crates/
# The source mtimes may predate the stub build; make Cargo see the real tree.
RUN find crates -name '*.rs' -newermt '1980-01-01' -exec touch {} + \
    && cargo build --release --locked -p p5-server \
    && strip target/release/p5manager

# ── The image ─────────────────────────────────────────────────────────────
FROM debian:bookworm-slim
WORKDIR /app

# The programs the core drives rather than reimplementing: 7-Zip, unar and
# unrar for archives, tar for the rest, smbclient for Windows shares. No
# Node, no Python, no sudo, and nothing that needs a loop device - the core
# writes exFAT images itself.
RUN apt-get update && apt-get install -y --no-install-recommends \
        dumb-init ca-certificates \
        p7zip-full unar unrar-free tar smbclient \
        # The MAC of a console, so it can be woken later: one ping to fill
        # the ARP table, `ip neigh` to read it back.
        iputils-ping iproute2 \
        # ffmpeg makes the single images a browser without WebRTC reads.
        ffmpeg \
        # What p5rp links against; libchiaki itself is built into it.
        libjson-c5 libminiupnpc17 libevent-2.1-7 libssl3 \
    && rm -rf /var/lib/apt/lists/*

COPY --from=core /src/target/release/p5manager /usr/local/bin/p5manager
# Beside the core, which is where it looks for it.
COPY --from=p5rp /build/p5rp /usr/local/bin/p5rp
COPY rpnative/LICENSE /usr/local/share/p5rp/LICENSE
COPY --from=frontend /app/frontend/dist ./dist

# The payloads the app sends to a console, copied into the payloads folder
# when they are not there - the same files the Node image ships.
COPY p5managerclient/rp-get-pin/rp-get-pin.elf \
     p5managerclient/offact/offact.elf \
     p5managerclient/pkg-install/pkg-install.elf \
     p5managerclient/save-mounter/save-mounter.elf \
     p5managerclient/keepawake/keepawake.elf \
     p5managerclient/forge/ps5-dump-forge.elf ./vendored/
COPY p5managerclient/rp-get-pin-ps4/rp-get-pin-ps4.bin \
     p5managerclient/offact-ps4/offact-ps4.bin \
     p5managerclient/save-mounter-ps4/save-mounter-ps4.bin \
     p5managerclient/keepawake-ps4/keepawake-ps4.bin ./vendored/

RUN mkdir -p /app/data /data/payloads && chown -R 1000:1000 /app /data

# The same names the Node backend reads, so one compose file can swap them.
ENV PORT=3001 \
    DATA_DIR=/app/data \
    P5M_WEB_DIR=/app/dist \
    P5M_FORGE_ELF=/app/vendored/ps5-dump-forge.elf \
    P5M_PAYLOADS_DIR=/data/payloads \
    USER_DATA_DIR=/data \
    P5M_PLATFORM=docker

EXPOSE 3001

ENTRYPOINT ["dumb-init", "--"]
CMD ["p5manager"]
