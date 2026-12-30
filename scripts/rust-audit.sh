#!/usr/bin/env bash
# Checks the crates of the shipped Rust programs against the RustSec advisory
# database. A vulnerability fails; unmaintained, unsound and yanked crates are
# only listed. Needs cargo-audit on PATH.
#
#   bash scripts/rust-audit.sh              the server and the desktop app
#   bash scripts/rust-audit.sh --self-test  proves that a bad crate fails
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# cargo-audit skips crates that do not come from crates.io, so a crate vendored
# under crates/*/vendor would never be reported. In a copy of the lock file,
# give those crates their crates.io source back.
with_vendored_sources() { # <lock file> <vendored crate names>
  awk -v names="$2" '
    BEGIN { count = split(names, list, " "); for (i = 1; i <= count; i++) vendored[list[i]] = 1 }
    function flush(   i) {
      for (i = 1; i <= lines; i++) {
        print block[i]
        if (block[i] ~ /^version = / && (name in vendored) && !has_source)
          print "source = \"registry+https://github.com/rust-lang/crates.io-index\""
      }
      lines = 0; name = ""; has_source = 0
    }
    { sub(/\r$/, "") }
    /^\[\[package\]\]/ { flush() }
    /^name = / { name = $3; gsub(/"/, "", name) }
    /^source = / { has_source = 1 }
    { block[++lines] = $0 }
    END { flush() }
  ' "$1"
}

if [[ "${1:-}" == --self-test ]]; then
  # rustls 0.23.40 has known vulnerabilities (RUSTSEC-2026-0285 and others).
  printf 'version = 4\n\n[[package]]\nname = "rustls"\nversion = "0.23.40"\n' > "$work/bad.lock"
  mkdir "$work/found"
  with_vendored_sources "$work/bad.lock" "rustls" > "$work/found/Cargo.lock"
  status=0
  cargo-audit audit --file "$work/found/Cargo.lock" > "$work/out" 2>&1 || status=$?
  if [[ $status != 1 ]] || ! grep -q RUSTSEC-2026-0285 "$work/out"; then
    cat "$work/out"
    echo "self-test failed: a vulnerable vendored crate was not reported (exit $status)" >&2
    exit 1
  fi
  echo "self-test passed: a vulnerable vendored crate is reported"
  exit 0
fi

failed=0
for project in crates/server crates/desktop; do
  vendored=""
  for manifest in "$project"/vendor/*/Cargo.toml; do
    [[ -f "$manifest" ]] && vendored+=" $(basename "$(dirname "$manifest")")"
  done
  mkdir -p "$work/$project"
  with_vendored_sources "$project/Cargo.lock" "$vendored" > "$work/$project/Cargo.lock"
  echo "== $project (vendored:${vendored:- none})"
  cargo-audit audit --file "$work/$project/Cargo.lock" || failed=1
done
exit "$failed"
