#!/bin/bash
# Dockerfile.rust stage 3 ("backend"), step by step, in the local rust image
# (the same toolchain, 1.99.1 on bookworm), offline: `cargo fetch` gets
# --offline added, since this run may not reach the registry. The client
# dist is a two-file stand-in (Stage 1 needs node:26-alpine, not local).
set -eu
export CARGO_HOME=/vol/home
rm -rf /vol/s3 && mkdir -p /vol/s3/app/crates/server /vol/s3/src && tar -xf /in/src.tar -C /vol/s3/src
cd /vol/s3/app/crates/server
# COPY crates/server/Cargo.toml crates/server/Cargo.lock ./
cp /vol/s3/src/crates/server/Cargo.toml /vol/s3/src/crates/server/Cargo.lock ./
mkdir src && echo 'fn main() {}' > src/main.rs && \
  cargo fetch --locked --offline --target "$(rustc -vV | sed -n 's/^host: //p')" && rm -rf src
echo "fetch step: ok"
mkdir -p /vol/s3/app/server/database && cp -r /vol/s3/src/server/database/postgres_migrations /vol/s3/app/server/database/
cp -r /vol/s3/src/crates/server/. ./
mkdir -p /vol/s3/app/client/dist/assets
printf '<!doctype html><title>w13 stand-in</title>' > /vol/s3/app/client/dist/index.html
printf 'console.log("w13")' > /vol/s3/app/client/dist/assets/app.js
export CARGO_TARGET_DIR=/vol/s3/app/crates/server/target
HICHAT_EMBED_FRONTEND_DIR=/app/client/dist
HICHAT_EMBED_FRONTEND_DIR=/vol/s3/app/client/dist CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --release --locked --offline 2>&1 | tail -2
install -D -m 0755 target/release/hichat-server /in/img/hichat-server
rm -rf target
ls -la /in/img/hichat-server
