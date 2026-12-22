#!/bin/bash
# Runs inside the hichat-w13-linux-build container: fresh LF source from
# src.tar, registry and target on the hichat-w13-linux-cargo volume.
set -u
export CARGO_HOME=/vol/home CARGO_TARGET_DIR=/vol/target
rm -rf /vol/src && mkdir -p /vol/src && tar -xf /in/src.tar -C /vol/src
cd /vol/src/crates/server
echo "== build"; cargo build --release --locked --offline > /vol/build.log 2>&1; echo "build rc=$?"; tail -3 /vol/build.log
echo "== test"; cargo test --release --locked --offline ${TESTARGS:-} > /vol/test.log 2>&1; rc=$?; grep -E "^test result|FAILED|panicked|^failures:|^    [a-z_:]+$" /vol/test.log | head -80; echo "test rc=$rc"
echo "== clippy"; cargo clippy --release --locked --offline --all-targets -- -D warnings > /vol/clippy.log 2>&1; echo "clippy rc=$?"; tail -5 /vol/clippy.log
