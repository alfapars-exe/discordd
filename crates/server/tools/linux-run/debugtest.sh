#!/bin/bash
# Needs /vol/src from build.sh.
# CI's run (.github/workflows/rust-server.yml): cargo test --locked, debug.
export CARGO_HOME=/vol/home CARGO_TARGET_DIR=/vol/target-debug
cd /vol/src/crates/server
cargo test --locked --offline > /vol/debugtest.log 2>&1; echo "debug test rc=$?"
grep -E "^test result|FAILED|panicked" /vol/debugtest.log | head
rm -rf /vol/target-debug
