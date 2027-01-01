# HiChat! single-container image with the Rust server (crates/server).
# ----------------------------------------------------------------
# The same image as ./Dockerfile, with three differences: hichat-server is the
# Rust port instead of the Go binary; it runs as uid 1000 instead of root; and
# it and hichat-pgprobe are in /usr/local/bin, owned by root, instead of /app,
# which uid 1000 owns. Production still builds ./Dockerfile; switching to this one
# is the owner's decision.
#
#   docker build -f Dockerfile.rust -t hichat-server-rust .
#
# Where the data mount belongs to root (a Hugging Face storage bucket at
# /data), build with
#   --build-arg HICHAT_RUN_UID=0
# On a Space, set HICHAT_RUN_UID=0 as a Variable: Spaces pass Variables as
# build arguments. deploy/rust-image/start.sh then still drops to uid 1000 if
# that user can write the data, and logs a warning if it has to stay root.
# Without it the container stops at start with one line saying why. See
# crates/server/parity-notes/w13-image.md.
#
# Dockerfile.rust.dockerignore is this build's context filter (BuildKit reads
# <Dockerfile>.dockerignore in place of .dockerignore).
#
# Stage 1: build the React frontend with Vite into client/dist/ (as ./Dockerfile).
# Stage 2: the Go helper programs ./Dockerfile ships next to the server
#          (pgprobe, media-exec, music-worker, js-exec). They are separate
#          programs, not part of the server port, and are built exactly as
#          ./Dockerfile builds them, so the image keeps every tool it has.
# Stage 3: the Rust server with the migrations compiled in. The client is not:
#          it is copied beside the server (HICHAT_FRONTEND_DIR, stage 4).
# Stage 4: Debian runtime, the same contents as ./Dockerfile's.

# ─── Stage 1: React (Vite) ─── (as ./Dockerfile, but without install scripts)
# Static JS/WASM is target-independent. Avoid running npm/Vite under ARM emulation.
FROM --platform=$BUILDPLATFORM node:26-alpine AS frontend
WORKDIR /app/client
COPY client/package.json client/package-lock.json ./
# No dependency runs code at install time (Sonar docker:S6505). Only core-js (a
# banner) and fsevents (macOS only) have install scripts in the lockfile.
RUN npm ci --ignore-scripts --no-audit --no-fund
COPY client ./
# Pure contracts are shared with the web build. Keep their repository-relative
# locations without shipping Electron's privileged runtime into this stage.
COPY electron/voice-overlay-contract.ts /app/electron/voice-overlay-contract.ts
COPY electron/overlay-media-contract.ts /app/electron/overlay-media-contract.ts
COPY electron/cs2-join-contract.ts /app/electron/cs2-join-contract.ts
# Root package.json carries the canonical app version (vite.config.ts reads it
# for __APP_VERSION__); see ./Dockerfile.
COPY package.json /app/package.json
# DSN-gated Sentry (see client/src/monitoring/sentry.ts): unset by default,
# so a build without --build-arg VITE_SENTRY_DSN=... stays Sentry-free.
ARG VITE_SENTRY_DSN
ENV VITE_SENTRY_DSN=${VITE_SENTRY_DSN}
# Build-time rollout switch. Runtime environment changes cannot alter Vite's
# already compiled bundle. Use the single-destination UI by default; false is rollback.
ARG VITE_UI_SHELL_V2=true
ENV VITE_UI_SHELL_V2=${VITE_UI_SHELL_V2}
RUN --mount=type=secret,id=SENTRY_AUTH_TOKEN \
    --mount=type=secret,id=SENTRY_ORG \
    --mount=type=secret,id=SENTRY_PROJECT \
    npm run build
# Output: /app/client/dist/

# ─── Stage 2: Go helper programs ───
# Same builder tag and flags as ./Dockerfile stage 2, without the Go server.
FROM golang:1.27.5-bookworm AS go-helpers
WORKDIR /app/server
COPY server/go.mod server/go.sum ./
RUN go mod download
WORKDIR /app
COPY server ./server
WORKDIR /app/server
RUN CGO_ENABLED=1 GOOS=linux go build -trimpath -ldflags="-s -w" -o /out/hichat-pgprobe ./cmd/pgprobe && \
    CGO_ENABLED=1 GOOS=linux go build -trimpath -ldflags="-s -w" -o /out/hichat-media-exec ./cmd/hichat-media-exec && \
    CGO_ENABLED=1 GOOS=linux go build -trimpath -ldflags="-s -w" -o /out/hichat-music-worker ./cmd/music-worker && \
    CGO_ENABLED=0 GOOS=linux go build -trimpath -ldflags="-s -w" -o /out/hichat-js-exec ./cmd/hichat-js-exec

# ─── Stage 3: Rust server ───
# The toolchain .github/workflows/rust-server.yml pins (1.99.1), on the same
# Debian release as the runtime so the binary's glibc symbols exist there.
FROM rust:1.99.1-bookworm AS backend
WORKDIR /app/crates/server

# Dependency layer: fetch exactly what Cargo.lock pins (--locked fails instead
# of updating it), for the platform being built only. The stub main.rs only
# lets cargo read the package; the real sources replace it below.
COPY crates/server/Cargo.toml crates/server/Cargo.lock ./
# The patched copy that Cargo.toml puts in place of a registry crate.
COPY crates/server/vendor ./vendor
RUN mkdir src && echo 'fn main() {}' > src/main.rs && \
    cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')" && \
    rm -rf src

# build.rs compiles server/database/postgres_migrations/*.sql into the binary
# (the files Go embeds), so Go and Rust can never run different schemas.
COPY server/database/postgres_migrations /app/server/database/postgres_migrations
COPY crates/server ./

# --offline after the fetch above: the build itself downloads nothing.
# Symbols are stripped, as Go's -ldflags="-s -w" strips them. The target
# directory is removed in the same layer so it never reaches the cache.
#
# The client is not embedded here (HICHAT_EMBED_FRONTEND_DIR): its 83 MB add
# about 0.6 GB to the compiler's peak memory, and the Hugging Face builder then
# stops the build as out of memory.
RUN CARGO_PROFILE_RELEASE_STRIP=symbols \
    cargo build --release --locked --offline && \
    install -D -m 0755 target/release/hichat-server /out/hichat-server && \
    rm -rf target

# The music bot's audio is part of the server: a LiveKit client in Rust on
# webrtc-rs (crates/server/README.md). It needs no library at build or run
# time beyond what the runtime stage has; ca-certificates there is also what
# the bot checks a TURN server's certificate with.

# YouTube challenge solving requires a JS runtime. Use the official Deno
# binary image, pinned to a multiarch manifest (amd64 + arm64).
FROM denoland/deno:bin-2.9.8@sha256:b507583d3c68ba69f3ed2ce5969ae5b8b70f43421c781279c7aea06435263543 AS music-js

# ─── Stage 4: Runtime ─── (same contents as ./Dockerfile stage 3)
FROM debian:bookworm-slim
COPY --from=music-js /deno /usr/local/bin/deno

# yt-dlp pinned + checksum-verified against the release's SHA2-256SUMS, and
# huggingface_hub pinned, for the reasons ./Dockerfile gives.
ARG YT_DLP_VERSION=2026.10.21
ARG HF_HUB_VERSION=1.26.0

# Package list, version floors and install steps are ./Dockerfile's; keep
# the two in step.
RUN set -eux; \
    apt-get update; \
    # Take Debian security fixes for packages already in the base image.
    apt-get upgrade -y --no-install-recommends; \
    # sqlite3 CLI for the backup service's `VACUUM INTO`; python3-pip for hf.
    apt-get install -y --no-install-recommends \
      ca-certificates tzdata ffmpeg python3 python3-pip sqlite3 \
      curl wget openssl libssl3 \
      bash procps \
      git git-lfs; \
    # Fail closed if a stale mirror would retain CVE-2026-84782.
    dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libssl3)" ge '3.0.22-1~deb12u2'; \
    dpkg --compare-versions "$(dpkg-query -W -f='${Version}' openssl)" ge '3.0.22-1~deb12u2'; \
    # Same for the expat DoS fixes (CVE-2026-113351, -115506, -117610,
    # -118370, -137992).
    dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libexpat1)" ge '2.5.0-1+deb12u6'; \
    # hf CLI for backup snapshots to the configured HF Storage Bucket.
    # --only-binary :all: refuses source distributions (Sonar docker:S8541).
    pip3 install --no-cache-dir --break-system-packages --only-binary :all: "huggingface_hub==${HF_HUB_VERSION}"; \
    BASE="https://github.com/yt-dlp/yt-dlp/releases/download/${YT_DLP_VERSION}"; \
    # GitHub redirects a release download to another host; no hop may leave
    # HTTPS (Sonar docker:S6506).
    curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL "${BASE}/yt-dlp" -o /usr/local/bin/yt-dlp; \
    curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL "${BASE}/SHA2-256SUMS" -o /tmp/yt-dlp-sums; \
    EXPECTED=$(grep -E '  yt-dlp$' /tmp/yt-dlp-sums | awk '{print $1}'); \
    if [ -z "$EXPECTED" ]; then echo "yt-dlp checksum not found in SHA2-256SUMS"; exit 1; fi; \
    echo "${EXPECTED}  /usr/local/bin/yt-dlp" | sha256sum -c -; \
    chmod +x /usr/local/bin/yt-dlp; \
    rm /tmp/yt-dlp-sums; \
    rm -rf /var/lib/apt/lists/*
# curl stays: the HEALTHCHECK below calls it.

# Fail the build if any required CLI is not executable.
RUN yt-dlp --version && deno --version && ffmpeg -version | head -1 && python3 --version && \
    sqlite3 --version && hf --version
# Exercise the actual encoder offline; --version does not prove libopus is present.
RUN ffmpeg -hide_banner -loglevel error -f lavfi -i anullsrc=r=48000:cl=stereo \
      -t 0.1 -c:a libopus -f ogg /tmp/hichat-music-smoke.ogg && \
    test -s /tmp/hichat-music-smoke.ogg && rm /tmp/hichat-music-smoke.ogg

# No program is in /app: uid 1000 owns that directory (below), and with
# HICHAT_RUN_UID=0 root may run these. A compromised server must not be able to
# leave a file there that root executes after a restart.
WORKDIR /app
COPY --from=backend /out/hichat-server /usr/local/bin/hichat-server
# The web client, owned by root and read-only for the server.
COPY --from=frontend /app/client/dist /usr/share/hichat/client
# The licences of everything linked into it (tools/licence-gate.mjs keeps the
# file current and CI checks it).
COPY crates/server/THIRD-PARTY-NOTICES /usr/share/doc/hichat-server/THIRD-PARTY-NOTICES
COPY --from=go-helpers /out/hichat-pgprobe /usr/local/bin/hichat-pgprobe
COPY --from=go-helpers /out/hichat-media-exec /usr/local/bin/hichat-media-exec
COPY --from=go-helpers /out/hichat-music-worker /usr/local/bin/hichat-music-worker
COPY --from=go-helpers /out/hichat-js-exec /usr/local/bin/hichat-js-exec
# Validate the PostgreSQL TLS endpoint before accepting a new production
# image when the secrets are mounted (HF); other builds skip it. See ./Dockerfile.
RUN --mount=type=secret,id=DATABASE_URL \
    --mount=type=secret,id=HICHAT_PG_CA_PEM \
    --mount=type=secret,id=HICHAT_PG_CERT_PEM \
    --mount=type=secret,id=HICHAT_PG_KEY_PEM \
    /usr/local/bin/hichat-pgprobe --build-preflight

# The user the server runs as, with a home for the caches of hf, yt-dlp and
# deno. A fresh named volume at /data takes its ownership from here; a bind
# mount or a storage bucket brings its own. HF Spaces Dev Mode needs /app
# owned by uid 1000; it is empty here and only the working directory.
RUN useradd --create-home --uid 1000 --shell /usr/sbin/nologin hichat && \
    mkdir -p /data/uploads /data/exports /data/landing && \
    chown -R 1000:1000 /data /app

# Owned by root, like the server: with HICHAT_RUN_UID=0 root runs it.
COPY --chmod=0755 deploy/rust-image/start.sh /usr/local/bin/hichat-start

# HF Space defaults to port 7860 (the value of $PORT inside the container).
ENV SERVER_HOST=0.0.0.0 \
    SERVER_PORT=7860 \
    UPLOAD_DIR=/data/uploads \
    DATA_EXPORT_DIR=/data/exports \
    DATABASE_PATH=/data/hichat.db \
    HICHAT_FRONTEND_DIR=/usr/share/hichat/client

EXPOSE 7860

# Liveness only, as ./Dockerfile explains: /api/health answers 200 while HTTP
# is up; dependency health is in its body and /api/ready is the strict probe.
HEALTHCHECK --interval=30s --timeout=5s --start-period=60s --retries=3 \
    CMD curl -fsS http://localhost:${SERVER_PORT}/api/health || exit 1

# Last, so that every build step above still runs as root (the preflight reads
# root-only secret mounts). 0 keeps root for a root-owned data mount; see the
# top of this file.
ARG HICHAT_RUN_UID=1000
USER ${HICHAT_RUN_UID}

# CMD (not ENTRYPOINT): HF Spaces Dev Mode starts and restarts the app as a
# sub-process (see ./Dockerfile). hichat-start checks the data directories and
# then execs the server, which stays PID 1 and gets the stop signal itself.
CMD ["/usr/local/bin/hichat-start", "/usr/local/bin/hichat-server"]
