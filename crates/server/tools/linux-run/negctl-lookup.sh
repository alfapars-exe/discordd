#!/bin/bash
# Negative control for the Unix lookup gate (gohttp::transport lookup_host):
# after build.sh, with /vol/src and /vol/target in place, takes the
# isDomainName check out and runs the lookup tests (expected to fail on
# Linux: names Go refuses get the resolv.conf server, numeric ones resolve
# through glibc), then puts the check back. In the build container.
export CARGO_HOME=/vol/home CARGO_TARGET_DIR=/vol/target
cd /vol/src/crates/server
cp src/gohttp/transport.rs /vol/transport.rs.keep
sed -i 's/if host.is_empty() || (cfg!(unix) \&\& refused_before_dns(host)) {/if host.is_empty() {/' src/gohttp/transport.rs
grep -n "if host.is_empty() {" src/gohttp/transport.rs
cargo test --release --locked --offline names_go_refuses 2>&1 | grep -E "^test |panicked|left:|right:|test result"
cp /vol/transport.rs.keep src/gohttp/transport.rs
echo "== restored"; cargo test --release --locked --offline names_go_refuses 2>&1 | grep -E "^test |test result"
