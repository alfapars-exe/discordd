#!/bin/bash
# The W13 Linux run's setup (crates/server/parity-notes/w13-linux-run.md), as
# run from Git Bash on Windows with Docker Desktop. Nothing is pulled: the
# images named here must be local. OUT is the scratch directory the other
# scripts here read as /in; E2E is the shared test database's directory
# (ca/server/client certificates and pg_hba.conf, as the e2e harness makes).
# Afterwards: contract/parity/linux-docker.mjs, shutdown-linux.mjs and
# linux-texts.mjs, with the Linux binaries from steps 4 and 5.
set -eu
: "${OUT:?OUT=scratch dir}" "${E2E:?E2E=dir with the e2e certificates}"
RUST_IMAGE=${RUST_IMAGE:-9181b56c2a21}   # rust 1.99.1-bookworm, untagged
GO_IMAGE=${GO_IMAGE:-golang@sha256:4fa7c968ba93f1635670522dbb01a2c78150443e1385746924566079f36570ea} # 1.27.4
PG_IMAGE=${PG_IMAGE:-hichat-e2e-pg-8edbcce1d54f61e1:fixture}
export MSYS_NO_PATHCONV=1
repo=$(git rev-parse --show-toplevel)

# 1. LF source for the containers (the Windows tree has CRLF).
git -C "$repo" -c core.autocrlf=false archive -o "$OUT/src.tar" HEAD crates/server server contract testdata

# 2. Cargo registry for offline builds.
docker volume create hichat-w13-linux-cargo >/dev/null
docker run --rm --network none -v hichat-w13-linux-cargo:/vol -v "$HOME/.cargo/registry:/hostreg:ro" \
  "$RUST_IMAGE" sh -c 'mkdir -p /vol/home/registry && cp -a /hostreg/cache /hostreg/index /vol/home/registry/'

# 3. PostgreSQL with verify-full mTLS, resolv.conf pointing at 127.0.0.1,
#    and the ports the servers listen on published to the host.
docker volume create hichat-w13-linux-certs >/dev/null
docker run --rm --network none -v hichat-w13-linux-certs:/certs -v "$E2E:/src:ro" debian:bookworm-slim sh -c \
  'cp /src/ca.crt /src/client.crt /src/client.key /src/server.crt /src/server.key /src/pg_hba.conf /certs/ && chmod 644 /certs/*.crt /certs/pg_hba.conf && chmod 600 /certs/*.key'
docker run -d --name hichat-w13-linux-pg --tmpfs /var/lib/postgresql:size=3g --dns 127.0.0.1 \
  -p 127.0.0.1:9940-9959:9940-9959 -v hichat-w13-linux-certs:/certs-src:ro \
  -e POSTGRES_USER=hichat_e2e -e POSTGRES_PASSWORD=w13local -e POSTGRES_DB=hichat_e2e_control \
  --entrypoint sh "$PG_IMAGE" -c 'mkdir -p /tls && cp /certs-src/ca.crt /certs-src/server.crt /certs-src/server.key /certs-src/pg_hba.conf /tls/ && chown postgres:postgres /tls/* && chmod 600 /tls/server.key && exec docker-entrypoint.sh postgres -c ssl=on -c ssl_ca_file=/tls/ca.crt -c ssl_cert_file=/tls/server.crt -c ssl_key_file=/tls/server.key -c hba_file=/tls/pg_hba.conf'

# 4. Rust: build, test, clippy (build.sh); the binary is /vol/target/release.
docker run --rm --network none -v hichat-w13-linux-cargo:/vol -v "$OUT:/in:ro" "$RUST_IMAGE" bash /in/build.sh
mkdir -p "$OUT/rs" && docker run --rm --network none -v hichat-w13-linux-cargo:/vol -v "$OUT:/in" "$RUST_IMAGE" \
  cp /vol/target/release/hichat-server /in/rs/hichat-server

# 5. Go for Linux, offline, plain `go build` as hichat-go.exe is built.
mkdir -p "$OUT/go"
docker run --rm --network none -v "$HOME/go/pkg/mod:/gomod:ro" -v "$OUT:/in" -e GOMODCACHE=/gomod -e GOPROXY=off \
  -e GOFLAGS=-buildvcs=false -e CGO_ENABLED=0 -e GOTOOLCHAIN=local "$GO_IMAGE" \
  bash -c 'mkdir -p /s && tar -xf /in/src.tar -C /s server && cd /s/server && go build -o /in/go/hichat-server .'
