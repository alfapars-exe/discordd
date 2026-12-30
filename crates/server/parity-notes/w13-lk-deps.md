# w13-lk-deps: publisher dependencies and the licence gate

Branch `server/w13-lk-deps`, cut from `server/phase2-contracts` at 3942f5c6.
Scope: plan-v2 step 1 (dependencies, section 15.2), the step 1 checks (15.3), and
step 3 (the licence gate, 15.4). No publisher code is written. This branch has no
livekit crates, so the removal half of step 1 does not apply.

## What is implemented

- `crates/server/Cargo.toml`: the five direct dependencies of 15.2, exactly as the
  table says:
  - `webrtc = { version = "=0.21.5", features = ["turn-tls"] }`, with default
    features (`runtime-tokio`, `crypto-ring`) left on;
  - `rtc = { version = "=0.21.5", default-features = false }`. Its `crypto-ring` and
    `turn-tls` arrive through webrtc's `crypto-ring = ["rtc/crypto-ring"]` and
    `turn-tls = ["rtc/turn-tls"]` (webrtc-0.21.5/Cargo.toml `[features]`);
  - `async-trait = "0.1"`;
  - `tokio-rustls = { version = "0.26.6", default-features = false, features = ["ring", "tls12"] }`;
  - `tokio-tungstenite = { version = "0.29", default-features = false }`.

  Nothing uses them yet. No `music/lk/` directory and no `mod lk;` line were
  added, because this task names no `lk/` files. The first task that writes `lk/`
  adds `mod lk;` under `#[allow(dead_code)]` until the module is wired.
- `crates/server/tools/licence-gate.mjs`: the gate of 15.4 with its self-tests
  (Node only, no npm packages).
- `.github/workflows/rust-server.yml`: one new step, "Licence gate", placed after
  `gen-routes --check` and before `cargo fmt` and `cargo clippy`. The workflow has
  no separate build step, and clippy is the first compile.
- Notice texts: `crates/server/THIRD-PARTY-NOTICES`, written by the gate's
  `--notices` and checked by its rule 4 (since step 15; see the end).

## Step 1 proof (all release, offline, on this machine)

- `cargo build --release --offline`: clean. Binary size before was 24,326,144
  bytes; after, 24,342,528 bytes. The crates are not used yet, so almost none of
  their code is linked.
- `cargo test --release --offline`: `456 passed; 0 failed; 1 ignored`. That is
  the same count as before the change.
- `cargo clippy --release --offline --all-targets -- -D warnings`: clean.
- `cargo fmt -- --check`: clean.
- `cargo tree --offline --locked -i <name> --target all -e normal,build,dev`
  prints `error: package ID specification '<name>' did not match any packages`
  for every one of these: aws-lc-sys, aws-lc-rs, openssl, openssl-sys,
  native-tls, webrtc-sys, libwebrtc, livekit, livekit-api, livekit-protocol,
  livekit-runtime, opus and audiopus_sys.
- Cargo.lock goes from 234 to 309 packages. The exact diff, `name@version`:
  - removed: `aes@0.9.3`
  - added (76):
    aes@0.9.4 asn1-rs@0.7.2 asn1-rs-derive@0.6.0 asn1-rs-impl@0.2.0
    async-broadcast@0.7.2 async-channel@2.5.0 async-trait@0.1.92 bit-vec@0.9.1
    bytecheck@0.8.3 bytecheck_derive@0.8.3 ccm@0.6.1 cfg_aliases@0.2.2
    concurrent-queue@2.5.0 crc32c@0.6.9 deranged@0.5.9 der-parser@10.0.0
    event-listener-strategy@0.5.4 futures@0.3.34 futures-executor@0.3.34
    futures-macro@0.3.34 lazy_static@1.5.1 memoffset@0.9.1 minimal-lexical@0.2.1
    munge@0.4.7 munge_macro@0.4.7 nix@0.31.4 nom@7.1.3 num-bigint@0.4.8
    num-conv@0.2.2 num-integer@0.1.47 oid-registry@0.8.1 pem@4.0.1 powerfmt@0.2.1
    ptr_meta@0.3.2 ptr_meta_derive@0.3.2 quinn-udp@0.6.3 rancor@0.1.3
    rcgen@0.14.12 rend@0.5.4 rkyv@0.8.18 rkyv_derive@0.8.18 rtc@0.21.5
    rtc-crypto@0.21.5 rtc-datachannel@0.21.5 rtc-dtls@0.21.5 rtc-ice@0.21.5
    rtc-interceptor@0.21.5 rtc-mdns@0.21.5 rtc-media@0.21.5 rtc-rtcp@0.21.5
    rtc-rtp@0.21.5 rtc-sctp@0.21.5 rtc-sdp@0.21.5 rtc-shared@0.21.5
    rtc-srtp@0.21.5 rtc-stun@0.21.5 rtc-turn@0.21.5 rustc_version@0.4.1
    rustc-hash@2.1.5 rusticata-macros@4.1.0 sansio@1.0.1 semver@1.0.28
    simdutf8@0.1.5 substring@1.4.5 synstructure@0.13.2 time@0.3.55
    time-core@0.1.9 time-macros@0.2.32 tokio-rustls@0.26.6 unicase@2.10.0
    webrtc@0.21.5 winapi@0.3.9 winapi-i686-pc-windows-gnu@0.4.0
    winapi-x86_64-pc-windows-gnu@0.4.0 x509-parser@0.18.1 yasna@0.6.0
  - The 74 crates of 15.3, plus synstructure 0.13.2, give exactly the 75 new
    names. aes 0.9.3 to 0.9.4 is the one bump. Nothing else changed, and no
    webpki-roots 0.26.
- **Build scripts of the new crates.** I read all of them. None downloads,
  spawns a compiler or compiles C, and no new crate has a `links` key. Only two
  crates in the lock have one: ring and wasm-bindgen-shared. No new crate has
  `cc`, `cmake`, `bindgen` or `pkg-config` among its build-dependencies.
  - crc32c: writes CRC tables to `OUT_DIR` and reads the rustc version
    (rustc_version).
  - memoffset and substring: autocfg rustc-version probes.
  - nix and quinn-udp: `cfg_aliases!` only.
  - oid-registry: generates `oid_db.rs` from its bundled `assets/oid_db.txt`.
  - winapi: on `*-windows-*` it emits `rustc-link-lib=dylib=<system lib>` for
    the Windows SDK import libraries it uses. With MSVC no prefix is added.
  - winapi-*-pc-windows-gnu: adds `lib/` to the link search path only on the
    matching `-gnu` target.
  - The only C file in the new crates is nix's `test/test_kmod/hello_mod/hello.c`,
    a test that is never built.

## The licence gate (`tools/licence-gate.mjs`)

**Input.** For each shipped triple (`x86_64-unknown-linux-gnu`,
`x86_64-pc-windows-msvc`), the gate runs `cargo metadata --locked [--offline]
--format-version 1 --filter-platform <triple>` in crates/server.

**Shipped set.** A breadth-first walk of `resolve.nodes` from `resolve.root`. It
follows only edges that have a `dep_kinds` entry of kind `null` (normal).
- A crate reached by both a build edge and a normal edge counts as shipped.
- The root (hichat-server, AGPL-3.0-only) is not checked.
- Proc-macro crates on normal edges are counted, although they are not linked.
  This is deliberately conservative.

**Rules** (any failure exits 1):
1. **Licence expression.** SPDX with `OR`, `AND`, `WITH` and parentheses.
   - `WITH` binds tighter than `AND`, which binds tighter than `OR`. The legacy
     `/` means OR.
   - Operators must be upper case. Anything that does not parse fails (for
     example `MIT or Apache-2.0`).
   - An OR group passes if any alternative is allowed. An AND group passes only
     if every part is. A `WITH` term passes only if `id WITH exception` is itself
     on the list.
   - Allowed: MIT, Apache-2.0, `Apache-2.0 WITH LLVM-exception`, BSD-2-Clause,
     BSD-3-Clause, ISC, Zlib, Unicode-3.0, CDLA-Permissive-2.0, BSL-1.0 and 0BSD.
     That is exactly 15.4's list.
   - Not allowed: everything copyleft (GPL, LGPL, AGPL, MPL, EPL, CDDL) and
     everything unknown.
2. **Missing licence.** A shipped crate with no `license` field fails, unless
   `crates/server/third-party/licence-overrides.toml` has an entry for it:
   - the format is `[name]`, `licence = "..."`, `source = "..."`;
   - the override licence is then checked by rule 1.

   That file does not exist yet, because no shipped crate needs it.
3. **Forbidden names and links.** These checks cover the normal **and build**
   graph of each triple. That is stricter than 15.4's "shipped graph": a
   build-only aws-lc-sys would still compile C on the build machine.
   - Forbidden: aws-lc-sys, aws-lc-rs, openssl-sys, openssl, native-tls,
     webrtc-sys, livekit, libwebrtc, opus, audiopus_sys and opus2.
     `native-tls` was added to 15.4's list, as this task asks.
   - Any `links` key outside {ring = `ring_core_0_17_14_`,
     wasm-bindgen-shared = `wasm_bindgen`} fails.
4. **Rule 4 of 15.4 (NOTICES equality)**: `THIRD-PARTY-NOTICES` must be what
   `--notices` would write. Part of the default run, so of CI; `--check` does
   only this.
5. **Rule 5 of 15.4 (the lock check)** is a one-off for this change. It is done
   above in these notes, not in the gate.

**Platform filtering** was checked against the real metadata, and there is no
cfg evaluator. Both triples ship 270 crates.
- Linux only: signal-hook-registry, nix, errno and memoffset.
- Windows only: windows-sys, winapi, windows-link and etcetera.
- Shipped on neither triple: winapi-x86_64/i686-pc-windows-gnu, cfg_aliases,
  rustc_version, semver and autocfg.
- Which way the walk errs: cargo keeps every dep_kinds entry of an edge it
  keeps. On the Windows triple, an entry for
  `cfg(all(tokio_unstable, target_os = "linux"))` survives, for example.
  - So an edge whose only normal entry is for another target, but which another
    entry keeps, is counted as shipped.
  - This errs toward checking too much, never too little.

### Every licence expression in the lock and the decision

The lock after the change has 25 distinct strings: the 25 that 15.4 counted in
the old lock. The new crates bring no new string. 22 of them occur in the
shipped graph.

| Expression | In lock | Shipped | Decision |
|---|---|---|---|
| `MIT OR Apache-2.0` | 161 | 139 | allow |
| `MIT` | 44 | 42 | allow |
| `MIT/Apache-2.0` (legacy slash = OR; webrtc, rtc-*) | 27 | 24 | allow |
| `Apache-2.0 OR MIT` | 24 | 23 | allow |
| `Unicode-3.0` (icu_*, zerovec, ...) | 18 | 18 | allow (permissive; notice required) |
| `Unlicense OR MIT` | 4 | 4 | allow on MIT; Unlicense itself stays off the list |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 3 | 3 | allow |
| `Apache-2.0 AND ISC` (ring) | 1 | 1 | allow |
| `MIT AND BSD-3-Clause` (matchit) | 1 | 1 | allow |
| `BSD-3-Clause` (subtle) | 1 | 1 | allow |
| `BSD-3-Clause OR Apache-2.0` | 2 | 2 | allow |
| `BSD-2-Clause OR Apache-2.0 OR MIT` | 2 | 1 | allow |
| `ISC` | 2 | 2 | allow |
| `Zlib` (zlib-rs, foldhash) | 2 | 2 | allow |
| `MIT OR Apache-2.0 OR Zlib`, `MIT OR Zlib OR Apache-2.0`, `Zlib OR Apache-2.0 OR MIT` | 2 each | 2 each | allow |
| `Apache-2.0 OR ISC OR MIT` (rustls) | 1 | 1 | allow |
| `Apache-2.0 OR BSL-1.0 OR MIT` (whoami) | 1 | 1 | allow |
| `0BSD OR MIT OR Apache-2.0` (adler2) | 1 | 1 | allow |
| `Apache-2.0` (sync_wrapper) | 1 | 1 | allow |
| `CDLA-Permissive-2.0` (webpki-roots 1.0.11) | 1 | 1 | allow. It is permissive, but its text must be reproduced |
| `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` (wasi, wasip2, wit-bindgen) | 3 | 0 | wasm only, not shipped; would pass on MIT |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` (r-efi) | 2 | 0 | UEFI only, not shipped; would pass on MIT. LGPL itself is not allowed |
| `AGPL-3.0-only` (hichat-server itself) | 1 | root | not checked: it is the product's own licence |

No MPL crate is in the lock. If one appears, it fails unless it is offered in an
OR group with an allowed licence; failing it is the intended behaviour.

### Runs

- `node tools/licence-gate.mjs --offline --list` on this branch: both triples
  report `270 shipped crates, 22 distinct licence expressions, 0 failure(s)`,
  then `licence-gate: passed`, exit 0.
- **Real negative run.** I used a scratch copy of the manifest and lock (in the
  scratchpad, since deleted) with `tokio-rustls = "0.26.6"` (default features)
  and resolved offline. Exit 1 on both triples:
  - `aws-lc-rs 1.20.0: forbidden crate in the graph`
  - `aws-lc-rs 1.20.0: links = "aws_lc_rs_1_20_0_sys" is not in the reviewed set`
  - `aws-lc-sys 0.48.0: forbidden crate in the graph`
  - `aws-lc-sys 0.48.0: links = "aws_lc_0_48_0" is not in the reviewed set`
- `--self-test` (fake metadata, runs no cargo): 36 passed, 0 failed. The cases:
  - **Expressions:**
    - `MIT/Apache-2.0` passes;
    - `Apache-2.0 AND ISC` passes;
    - `(MIT OR Apache-2.0) AND Unicode-3.0`, `Unlicense OR MIT` and the
      LGPL-or-MIT form pass;
    - the LLVM-exception forms pass;
    - `GPL-2.0 WITH Classpath-exception-2.0`, `GPL-3.0`, `MPL-2.0` and
      `MIT AND GPL-3.0` fail;
    - the precedence cases: AND over OR, and WITH over AND;
    - lower-case operators, unbalanced parentheses, an empty expression and a
      dangling operator are refused.
  - **Graphs:**
    - the root's AGPL is not counted;
    - an aws-lc-sys dependency fails, and so does a build-only aws-lc-sys;
    - a GPL-3.0 crate fails;
    - a missing licence fails, and passes with a reviewed override;
    - a GPL override still fails;
    - a build-only, dev-only or build-closure GPL crate is not counted;
    - a crate on both build and normal edges is counted;
    - an other-target crate (listed in packages but with no edge after
      `--filter-platform`) is not counted;
    - an unreviewed `links` key fails, and so does ring with another `links`
      value;
    - an unparsable licence fails.
  - **Notices:** the writer writes nothing while a text is missing.
- **CI.** The step is
  `node tools/licence-gate.mjs --self-test && node tools/licence-gate.mjs`. It
  runs without `--offline`, because a fresh runner has an empty registry and
  `cargo metadata` must fetch the manifests. Locally, use `--offline`. It has not
  been run in CI yet: nothing was pushed.

## Tests and Go vectors

This task adds no Rust logic, so there is no Go-made vector file. A Rust test
here would only test cargo. The proof of the gate is its self-tests, plus the
real runs on this branch and on the aws-lc variant. The Go vector programs start
with the first `lk/` code (plan step 4).

## Plan corrections

- **15.3, licence texts.** The rtc-* crates come from **github.com/webrtc-rs/rtc**
  (their `repository` field), not from the webrtc-rs/webrtc repository.
  - All 16 rtc crates were packaged from commit
    `02962d805c232a65ea472dc2007af8bc595dd865` (`.cargo_vcs_info.json`). The
    subcrates are at `path_in_vcs` = `rtc-<name>`; `rtc` itself is at the repo
    root.
  - The `rtc-0.21.5` crate does ship that root's `LICENSE-MIT` ("Copyright (c)
    2021 WebRTC.rs") and `LICENSE-APACHE`. They are byte-identical to the ones in
    `webrtc-0.21.5`.
- **15.3, crc-catalog 2.5.0.** Already in the base lock, through sqlx/crc. It
  has no top-level licence file, but it ships `LICENSES/Apache-2.0.txt` and
  `LICENSES/MIT.txt` (REUSE layout). The notice generator reads that directory.
  The plan did not mention it.
- **15.3, winapi-*-gnu.** They are not in the shipped graph for either triple,
  so they need no notice. winapi 0.3.9 itself (MIT/Apache-2.0, through
  rtc-shared) is shipped on Windows and ships its licence files. On Linux it is
  nix and memoffset instead.
- **15.4, "25 distinct strings".** Confirmed. 22 of them are in the shipped
  graph, and the remaining three are listed above. That 25 includes the root's
  own `AGPL-3.0-only`, which the gate must skip. The plan's walk "from
  hichat-server" did not say so.
- **15.4, rule 3.** The forbidden-name and `links` checks run over normal plus
  build edges, and `native-tls` is added to the forbidden list (this task's
  list).
- **15.4, file names.** The plan names `third-party/NOTICES.txt`; this task names
  `crates/server/THIRD-PARTY-NOTICES.md`. It is `crates/server/THIRD-PARTY-NOTICES`:
  plain text, and `Dockerfile.rust.dockerignore` drops Markdown at the root.
- **Step 1, "record the binary size".** The size barely moves (+16 KiB) until
  the crates are used. The meaningful measurement comes with the publisher.

## Not done / open items

- **Notice texts: done in step 15.** One file, `crates/server/THIRD-PARTY-NOTICES`,
  for both triples (270 crates each).
  - The 15 `rtc-*` crates take the two texts of `rtc` 0.21.5, by the owner's
    decision. The gate checks that version, repository and licence are the same.
  - `asn1-rs-impl` 0.2.0 ships no text either. It is a proc-macro and its code
    is not in the binary; it is listed with the texts of `asn1-rs` 0.7.2, its
    repository's main crate, and the file says so.
  - Not crates, but linked: the Rust standard library (texts of the pinned
    toolchain, `third-party/rust-std/`; the gate compares its version with
    `Dockerfile.rust`'s) and the Go code ported by hand (pion, mediatransportutil,
    x/crypto). The toolchain's file names `addr2line` and `object` without their
    texts; `third-party/rust-std/COPYRIGHT.txt` says so.
- Plan step 2 (removing libwebrtc plumbing) does not apply to this branch.
- No `music/lk/` code, and no `mod lk;`.
