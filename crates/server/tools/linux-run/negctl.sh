#!/bin/bash
# Negative control for gohttp::transport::tests::a_reset_names_both_ends:
# puts back the address lookup at error time and runs the test (expected
# to fail on Linux). In the build container, as build.sh.
export CARGO_HOME=/vol/home CARGO_TARGET_DIR=/vol/target-neg
rm -rf /vol/neg && mkdir -p /vol/neg && tar -xf /in/src.tar -C /vol/neg
cd /vol/neg/crates/server
sed -i 's/let Some((local, peer)) = self.addrs else {/let (Ok(local), Ok(peer)) = (self.sock.local_addr(), self.sock.peer_addr()) else {/' src/gohttp/transport.rs
grep -n "self.sock.peer_addr()) else" src/gohttp/transport.rs
cargo test --release --locked --offline a_reset_names_both_ends 2>&1 | grep -E "^test |panicked|test result" 
rm -rf /vol/target-neg /vol/neg
