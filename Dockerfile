# HiChat! — Hugging Face Space (Docker SDK) single-container build
# ----------------------------------------------------------------
# Stage 1: build the React frontend with Vite into client/dist/
# Stage 2: copy that dist into server/static/dist/ so go:embed picks it up,
#          then build the Go binary. CGO is enabled so we can use the
#          tursodatabase/go-libsql native driver, which is the only one that
#          handles the current Turso wire protocol correctly. The pure-Go
#          modernc.org/sqlite driver is still used for the local SQLite path.
# Stage 3: Debian runtime with the binary and music/backup dependencies.

# ─── Stage 1: React (Vite) ───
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
# Root package.json carries the canonical app version. vite.config.ts reads
# it via `readFileSync(resolve(__dirname, "../package.json"))` and inlines
# the version into the bundle as __APP_VERSION__ so client logs can be
# filtered by release. Without this copy the read throws ENOENT mid-build
# and the whole Space goes red. (vite.config.ts also falls back gracefully
# to "0.0.0" if this file is somehow missing — defense in depth.)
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

# ─── Stage 2: Go backend (embeds Stage 1 output) ───
# Debian/glibc base because go-libsql ships a prebuilt Rust C library that
# was linked against glibc (uses readdir64, fstat64, __res_init, mmap64,
# etc.). Those symbols don't exist on Alpine/musl, so the link step fails
# with "undefined reference to readdir64" if we stay on Alpine.
# server/go.mod declares `go 1.26` (dependabot 0067570); pinning the exact
# builder tag avoids a moving GOTOOLCHAIN=auto download during the build.
# 1.27.5 includes the crypto/x509 fix for GO-2026-6809/CVE-2026-111943 and the
# net/http fixes for GO-2026-7052 and CVE-2026-97044..97049;
# CI also checks the supported Go 1.26 line at its patched 1.26.12 release.
FROM golang:1.27.5-bookworm AS backend
WORKDIR /app

# Module cache layer: download what's already in go.sum. We don't run
# `go mod tidy` here because tidy needs the *.go source files to resolve
# imports.
COPY server/go.mod server/go.sum ./server/
WORKDIR /app/server
RUN go mod download

# Source code
WORKDIR /app
COPY server ./server
# Frontend bundle goes where //go:embed all:dist expects it.
COPY --from=frontend /app/client/dist ./server/static/dist

# Build pins to whatever the checked-in go.mod / go.sum already resolve
# to. We deliberately do NOT run `go mod tidy` inside the build — tidy
# can mutate go.sum by re-resolving indirect dependency versions, which
# makes byte-identical commits produce different images depending on
# when they were built. CI (.github/workflows/server-ci.yml) runs a
# tidy diff check on every PR, so the lockfile is kept honest there.
#
# CGO_ENABLED=1 is required because tursodatabase/go-libsql is a
# CGO-only Rust wrapper. GOARCH is left empty so buildx picks it up
# from the --platform flag (linux/amd64, linux/arm64).
WORKDIR /app/server
RUN CGO_ENABLED=1 GOOS=linux \
    go build -trimpath -ldflags="-s -w" -o /out/hichat-server . && \
    CGO_ENABLED=1 GOOS=linux go build -trimpath -ldflags="-s -w" -o /out/hichat-pgprobe ./cmd/pgprobe && \
    CGO_ENABLED=1 GOOS=linux go build -trimpath -ldflags="-s -w" -o /out/hichat-media-exec ./cmd/hichat-media-exec && \
    CGO_ENABLED=1 GOOS=linux go build -trimpath -ldflags="-s -w" -o /out/hichat-music-worker ./cmd/music-worker && \
    CGO_ENABLED=0 GOOS=linux go build -trimpath -ldflags="-s -w" -o /out/hichat-js-exec ./cmd/hichat-js-exec

# YouTube challenge solving requires a JS runtime. Use the official Deno
# binary image, pinned to a multiarch manifest (amd64 + arm64).
FROM denoland/deno:bin-2.9.10@sha256:dcadea25f8b10026c9242f00d966e51563ef3adaee5d25cc9d2ae416835980c6 AS music-js

# ─── Stage 3: Runtime ───
# Stay on glibc (debian-slim) to match what go-libsql linked against. The
# image is ~30MB larger than alpine but the binary actually runs.
FROM debian:bookworm-slim
COPY --from=music-js /deno /usr/local/bin/deno

# yt-dlp pinned + checksum-verified. The previous "latest" fetch was
# both a supply-chain risk (any compromise of the yt-dlp release artifact
# would land in our image on the next rebuild) and a reproducibility
# bug (identical commits produced different images as yt-dlp shipped
# new releases). Override at build time with --build-arg YT_DLP_VERSION=...
# to take a newer version; the official SHA2-256SUMS file from the same
# release is fetched and verified, so the build fails loudly on any
# tampering instead of silently shipping an unknown binary.
#
# The official zipimport binary includes the matching EJS challenge scripts.
# Deno is enabled by yt-dlp automatically; no runtime code download is needed.
# See https://github.com/yt-dlp/yt-dlp/wiki/EJS and MUSIC_BOT.md.
ARG YT_DLP_VERSION=2026.10.21

# huggingface_hub pinned for the same reason as yt-dlp above (security scan
# 2026-07-31, finding N-16). The constraint used to be `>=0.20` with no upper
# bound, so every rebuild silently took whatever PyPI served that day —
# including the 0.x -> 1.x major bump. 1.26.0 is what an unpinned build
# resolves to today, so this pin freezes current behaviour rather than
# changing it. Override with --build-arg HF_HUB_VERSION=... to move.
#
# Note this pins the version, not the artifact: unlike the yt-dlp download
# below there is no checksum check, because `pip --require-hashes` demands
# hashes for the full transitive closure and that needs a lockfile this image
# does not have. Version pinning removes the day-to-day drift; artifact
# pinning would need a requirements.txt with hashes.
ARG HF_HUB_VERSION=1.26.0

# ffmpeg + tzdata + ca-certificates from apt are still pulled "latest
# in distro" — Debian's bookworm-slim apt snapshot is reproducible
# within the lifetime of the base image tag, which is good enough for
# our threat model. The base image tag itself (debian:bookworm-slim) is
# the supply-chain boundary; operators wanting full reproducibility
# should pin to a digest (debian:bookworm-slim@sha256:...).
RUN set -eux; \
    apt-get update; \
    # Take Debian security fixes for packages already in the base image
    # (util-linux, glibc, shadow, zlib, dbus, PAM, ...): the bookworm-slim
    # tag lags the security archive, and the image scan fails on fixed CVEs.
    apt-get upgrade -y --no-install-recommends; \
    # sqlite3 CLI is consumed by the backup service for `VACUUM INTO`
    # (the snapshot must be a single, page-aligned file independent of
    # any WAL sidecar). python3-pip is needed to install the hf CLI.
    apt-get install -y --no-install-recommends \
      ca-certificates tzdata ffmpeg python3 python3-pip sqlite3 \
      curl wget openssl libssl3 \
      bash procps \
      git git-lfs; \
    # Fail closed if a stale mirror would retain CVE-2026-84782.
    dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libssl3)" ge '3.0.22-1~deb12u2'; \
    dpkg --compare-versions "$(dpkg-query -W -f='${Version}' openssl)" ge '3.0.22-1~deb12u2'; \
    # Same for the expat DoS fixes (CVE-2026-113351, -115506, -117610,
    # -118370, -137992); this line also invalidates a cached apt layer.
    dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libexpat1)" ge '2.5.0-1+deb12u6'; \
    # hf CLI for backup snapshots to the configured HF Storage Bucket.
    # `--break-system-packages` is required on Debian Bookworm (PEP 668);
    # the image is dedicated to this app so the venv ceremony would add
    # disk for no isolation gain.
    #
    # The `[hf_transfer]` extra this line used to carry was dropped: it has
    # not existed since huggingface_hub 1.0, so pip was silently ignoring it
    # and the package was never in the image. Verified against 1.26.0, whose
    # extras are all/dev/fastai/gradio/hf-xet/mcp/oauth/quality/testing/
    # torch/typing. Removing it changes nothing that was installed; it only
    # stops this line claiming to install something it does not.
    #
    # services/backup_service_util.go now sets HF_XET_HIGH_PERFORMANCE=1
    # (the dead HF_HUB_ENABLE_HF_TRANSFER=1 was swapped out — 1.x only
    # answered it with a FutureWarning and never accelerated anything).
    # This is an env-var swap, NOT a new dependency: hf_xet already ships
    # as a transitive dependency of huggingface_hub 1.26.0 (verified
    # importable in the built image on both amd64 and arm64), and
    # HF_XET_HIGH_PERFORMANCE=1 is accepted without any warning. Backup
    # uploads now take the accelerated hf_xet path.
    #
    # --only-binary :all: refuses source distributions, so no dependency can
    # run a setup.py at install time (Sonar docker:S8541). Wheels only.
    # Verified on linux/arm64 under qemu as well, because the multi-arch
    # build only runs on release tags (build-desktop.yml) and never on a PR:
    # all 15 packages resolve to wheels there too, hf imports and runs.
    pip3 install --no-cache-dir --break-system-packages --only-binary :all: "huggingface_hub==${HF_HUB_VERSION}"; \
    BASE="https://github.com/yt-dlp/yt-dlp/releases/download/${YT_DLP_VERSION}"; \
    curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL "${BASE}/yt-dlp" -o /usr/local/bin/yt-dlp; \
    curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL "${BASE}/SHA2-256SUMS" -o /tmp/yt-dlp-sums; \
    EXPECTED=$(grep -E '  yt-dlp$' /tmp/yt-dlp-sums | awk '{print $1}'); \
    if [ -z "$EXPECTED" ]; then echo "yt-dlp checksum not found in SHA2-256SUMS"; exit 1; fi; \
    echo "${EXPECTED}  /usr/local/bin/yt-dlp" | sha256sum -c -; \
    chmod +x /usr/local/bin/yt-dlp; \
    rm /tmp/yt-dlp-sums; \
    rm -rf /var/lib/apt/lists/*
# NOTE: curl was previously purged here to shrink the image, but that
# silently broke the HEALTHCHECK below (which calls curl) and blocked HF
# Spaces Dev Mode's VS Code server from starting. curl now stays.

# Sanity check — fail the image build immediately if any required CLI
# isn't actually executable. Prevents shipping a Space where the music
# bot silently fails at runtime due to a missing PATH entry, or where
# the backup service can't find `hf` / `sqlite3` and silently no-ops.
RUN yt-dlp --version && deno --version && ffmpeg -version | head -1 && python3 --version && \
    sqlite3 --version && hf --version
# Exercise the actual encoder offline; --version does not prove libopus is
# present. Network/YouTube and LiveKit are verified separately at deployment.
RUN ffmpeg -hide_banner -loglevel error -f lavfi -i anullsrc=r=48000:cl=stereo \
      -t 0.1 -c:a libopus -f ogg /tmp/hichat-music-smoke.ogg && \
    test -s /tmp/hichat-music-smoke.ogg && rm /tmp/hichat-music-smoke.ogg

WORKDIR /app
COPY --from=backend /out/hichat-server /app/hichat-server
COPY --from=backend /out/hichat-pgprobe /app/hichat-pgprobe
COPY --from=backend /out/hichat-media-exec /usr/local/bin/hichat-media-exec
COPY --from=backend /out/hichat-music-worker /usr/local/bin/hichat-music-worker
COPY --from=backend /out/hichat-js-exec /usr/local/bin/hichat-js-exec
# HF exposes existing secrets through ephemeral BuildKit mounts. Validate the
# actual PostgreSQL TLS endpoint before accepting a new production image. No
# database writes, secret ARG/ENV layer, or certificate files are retained.
# Ordinary CI/self-host builds without these mounts explicitly skip this probe.
RUN --mount=type=secret,id=DATABASE_URL \
    --mount=type=secret,id=HICHAT_PG_CA_PEM \
    --mount=type=secret,id=HICHAT_PG_CERT_PEM \
    --mount=type=secret,id=HICHAT_PG_KEY_PEM \
    /app/hichat-pgprobe --build-preflight

# HF Spaces Dev Mode requires /app to be owned by uid 1000 so the SSH
# session (which logs in as that uid) can edit files there. The container's
# main process (the Go binary) still runs as root for HF /data mount compat
# — only the directory ownership changes.
RUN chown -R 1000:1000 /app

# Default runtime is still root because the HF Spaces deployment mounts
# /data with root-owned ownership and a non-root USER would fail mkdir
# /data/uploads at first start. HF isolates the container itself, so
# root-in-container is the documented pattern there.
#
# Self-hosters should run with `--user 1000:1000` and pre-chown the
# /data volume on the host (or use a docker-compose `user:` override);
# a follow-up Dockerfile.selfhost variant will codify that.
# The Go binary will mkdir /data/uploads and /data/landing on first start.

# HF Space defaults to port 7860 (the value of $PORT inside the container).
ENV SERVER_HOST=0.0.0.0 \
    SERVER_PORT=7860 \
    UPLOAD_DIR=/data/uploads \
    DATA_EXPORT_DIR=/data/exports \
    DATABASE_PATH=/data/hichat.db

EXPOSE 7860

# HEALTHCHECK — deliberately targets /api/health, the LIVENESS endpoint, which
# always answers 200 while the HTTP layer is up. Dependency health is reported
# in that response BODY ("status": "ok" | "degraded", plus a "checks" object
# refreshed every 30s by the background readiness checker), and /api/ready is
# the strict readiness probe that answers 503.
#
# This split is intentional: Docker restarts the container when this check
# fails, and a restart cannot heal a remote-Turso outage — gating it on deep
# readiness would only produce restart flapping during a transient blip. Deep
# status belongs to monitors (which read the body or poll /api/ready), not to
# the restart gate.
# Tunables:
#   --interval=30s : how often the check fires
#   --timeout=5s   : per-check timeout (curl exits non-zero on timeout)
#   --start-period=60s : cold-start grace window. Boot-time HF Bucket restore
#                        plus DB migrations regularly exceed the old 20s on a
#                        cold Space start, which restarted a healthy boot.
#   --retries=3    : N consecutive failures = container "unhealthy"
HEALTHCHECK --interval=30s --timeout=5s --start-period=60s --retries=3 \
    CMD curl -fsS http://localhost:${SERVER_PORT}/api/health || exit 1

# --- Self-host hardening (commented out for HF Space compatibility) ---
# Uncomment for self-hosted deployments. HF Spaces requires root because
# the platform mounts /data as root-owned at first start.
#
# RUN useradd --create-home --uid 1000 --shell /sbin/nologin hichat && \
#     mkdir -p /data/uploads /data/landing && \
#     chown -R hichat:hichat /data /app
# USER hichat
# -------------------------------------------------------------------

# CMD (not ENTRYPOINT) — HF Spaces Dev Mode requires CMD so its daemon
# can start the app as a sub-process and restart it via the Refresh
# button without killing the container. For production (Dev Mode off)
# CMD behaves identically to ENTRYPOINT here since the binary takes no
# extra argv.
CMD ["/app/hichat-server"]
