# Licence texts that no crate brings along

`node tools/licence-gate.mjs --offline --notices` writes `THIRD-PARTY-NOTICES`
from the crates' own licence files in cargo's registry and from the texts
here. `components.json` lists what is linked into the server without being a
crate of its lock file:

- `rust-std/`: the Rust standard library, taken from the pinned toolchain
  (`share/doc/rust/COPYRIGHT-library.html` and `share/doc/rust/licenses/`).
  `COPYRIGHT.txt` names the version; the gate fails when `Dockerfile.rust`
  builds with another one, and the texts are then to be taken again.
- `pion-webrtc/`, `mediatransportutil/`: Go code ported to Rust
  (`src/music/lk/ogg.rs`, `src/music/lk/xr.rs`), from the module versions named
  in those files.
- `livekit-server-sdk-go/`, `livekit-protocol/`, `gorilla-websocket/`: Go code
  that `src/music/lk/` follows closely, and the schema that
  `src/music/lk/proto_schema.rs` is generated from. Whether each file is a
  derived work is not decided here; the texts are given either way. Copied from
  the Go module cache in the versions of `server/go.mod`.
- `jackc-pgx/`, `jackc-pgpassfile/`, `rs-cors/`, `golang-jwt/`, `google-uuid/`,
  `hcloud-go/`, `resend-go/`, `twirp/`, `google-protobuf/`: the same for Go
  modules whose functions the files named in `components.json` follow. A module
  that is only matched in what it does, not in how, is not listed.
- `../LICENSE-GO-CRYPTO`: the same for `src/bcrypt.rs`. The Go standard library
  and golang.org/x/net have that very text.

A crate that ships no licence text can get one in `<name>-<version>/` or
`<name>/` here. The 15 `rtc-*` crates and `asn1-rs-impl` need none: they are
parts of a repository whose main crate is linked too and ships the texts
(`PARENTS` in the gate, which checks repository, version and licence).
