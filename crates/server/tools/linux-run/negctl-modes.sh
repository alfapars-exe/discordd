#!/bin/bash
# Negative control for the file modes (src/gofs.rs): takes the two mode
# calls out and runs the tests that check modes (four are expected to fail),
# then puts them back. In the build container, after build.sh.
export CARGO_HOME=/vol/home CARGO_TARGET_DIR=/vol/target
cd /vol/src/crates/server
cp src/gofs.rs /vol/gofs.rs.keep
sed -i '/DirBuilderExt::mode/d; /OpenOptionsExt::mode/d; s/let _ = mode;/;/; s/#\[cfg(not(unix))\]/let _ = mode;/' src/gofs.rs
cargo test --release --locked --offline -- modes_are_gos an_avatar_is publish_file_renames staged_write_reports 2>&1 | grep -E "^test |panicked|^error"
cp /vol/gofs.rs.keep src/gofs.rs
