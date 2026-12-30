#!/bin/bash
# The W13 Linux run (crates/server/parity-notes/w13-linux-run.md), as run
# from Git Bash on Windows with Docker Desktop. The images named here must
# be local; the network is used for `rustup component add clippy` and inside
# the two docker builds only. OUT is a scratch directory; E2E is the shared
# test database's directory (ca/server/client certificates and pg_hba.conf,
# as the e2e harness makes them).
# Afterwards: image.sh, then contract/parity/shutdown-linux.mjs and
# linux-texts.mjs with the binaries in $OUT/rs and $OUT/go, each with
# LINUX_IMAGE set to the image its binary came from.
set -eu
: "${OUT:?OUT=scratch dir}" "${E2E:?E2E=dir with the e2e certificates}"
RUST_IMAGE=${RUST_IMAGE:-rust:1.99.1-bookworm}
PG_IMAGE=${PG_IMAGE:-hichat-e2e-pg-8edbcce1d54f61e1:fixture}
export MSYS_NO_PATHCONV=1
repo=$(git rev-parse --show-toplevel)

# 1. LF source (the Windows tree has CRLF): the docker build context, and
#    the archive build.sh unpacks.
rm -rf "$OUT/ctx" && mkdir -p "$OUT/ctx"
git -C "$repo" -c core.autocrlf=false archive HEAD | tar -x -C "$(cygpath -u "$OUT")/ctx"
git -C "$repo" -c core.autocrlf=false archive -o "$OUT/src.tar" HEAD crates/server server contract testdata
cp "$repo"/crates/server/tools/linux-run/*.sh "$OUT/"

# 2. Build, clippy and tests in the toolchain image, off the network once
#    clippy is there.
docker volume create hichat-w13-linux-cargo >/dev/null
docker run -d --name hichat-w13-linux-build -v hichat-w13-linux-cargo:/vol -v "$HOME/.cargo/registry:/hostreg:ro" -v "$OUT:/in" "$RUST_IMAGE" sleep infinity
docker exec hichat-w13-linux-build sh -c 'rustup component add clippy && mkdir -p /vol/home/registry && cp -a /hostreg/cache /hostreg/index /vol/home/registry/'
docker network disconnect bridge hichat-w13-linux-build
docker exec hichat-w13-linux-build bash /in/build.sh

# 3. The two images, and the server binary of each.
docker build -f "$OUT/ctx/Dockerfile.rust" -t hichat-w13-linux:test "$OUT/ctx"
docker build -f "$OUT/ctx/Dockerfile" -t hichat-w13-linux:go "$OUT/ctx"
for p in test:rs go:go; do
  mkdir -p "$OUT/${p##*:}"
  docker create --name hichat-w13-linux-cp "hichat-w13-linux:${p%%:*}" >/dev/null
  # The Go image keeps its server in /app, the Rust image in /usr/local/bin.
  bin=/app/hichat-server
  [ "${p##*:}" = rs ] && bin=/usr/local/bin/hichat-server
  docker cp "hichat-w13-linux-cp:$bin" "$OUT/${p##*:}/hichat-server"
  docker rm hichat-w13-linux-cp >/dev/null
done

# 4. PostgreSQL with verify-full mTLS, resolv.conf pointing at 127.0.0.1,
#    and the servers' ports published to the host (9979: the images' 7860).
docker volume create hichat-w13-linux-certs >/dev/null
docker run --rm --network none -v hichat-w13-linux-certs:/certs -v "$E2E:/src:ro" debian:bookworm-slim sh -c \
  'cp /src/ca.crt /src/client.crt /src/client.key /src/server.crt /src/server.key /src/pg_hba.conf /certs/ && chmod 644 /certs/*.crt /certs/pg_hba.conf && chmod 600 /certs/*.key'
docker run -d --name hichat-w13-linux-pg --tmpfs /var/lib/postgresql:size=3g --dns 127.0.0.1 \
  -p 127.0.0.1:9940-9959:9940-9959 -p 127.0.0.1:9979:7860 -v hichat-w13-linux-certs:/certs-src:ro \
  -e POSTGRES_USER=hichat_e2e -e POSTGRES_PASSWORD=w13local -e POSTGRES_DB=hichat_e2e_control \
  --entrypoint sh "$PG_IMAGE" -c 'mkdir -p /tls && cp /certs-src/ca.crt /certs-src/server.crt /certs-src/server.key /certs-src/pg_hba.conf /tls/ && chown postgres:postgres /tls/* && chmod 600 /tls/server.key && exec docker-entrypoint.sh postgres -c ssl=on -c ssl_ca_file=/tls/ca.crt -c ssl_cert_file=/tls/server.crt -c ssl_key_file=/tls/server.key -c hba_file=/tls/pg_hba.conf'
