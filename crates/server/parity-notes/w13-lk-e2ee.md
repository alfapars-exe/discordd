# w13-lk-e2ee: per-frame E2EE of the music bot

Branch `server/w13-lk-e2ee`, cut from `server/w13-lk-deps` at 64d413e0.
Scope: plan-v2 section 11 (per-frame E2EE), step 4, and unit tests U1 of
section 19.1. No other part of the publisher is written here.

## Files

- `crates/server/src/music/lk/e2ee.rs`: the module.
- `crates/server/src/music/lk/mod.rs`: only `pub(crate) mod e2ee;`. The other
  leaf modules of `lk/` add their own lines here.
- `crates/server/src/music/mod.rs`: one added line, `mod lk;`, under
  `#[allow(dead_code)]`. Nothing calls the module yet, so the allow must stay
  until the wiring task uses it.
- `crates/server/tools/music-e2ee-vectors_test.go`: the Go vector program.
- `crates/server/tests/music_e2ee_go_vectors.txt`: its output (283 lines).

`Cargo.toml` and `Cargo.lock` are unchanged. The module uses only crates the
server already has:
- `aes-gcm` 0.11, and through its re-export, `aes` 0.9;
- `hmac`, `sha2`, `subtle` and `getrandom`.

## What is implemented (Go function → Rust)

**Constants.**
- `e2eetypes.SDKSalt` "LKFrameEncryptionKey", `PBKDFIterations` 100000, `KeySizeBytes` 16 and `LIVEKIT_IV_LENGTH` 12.
- `unencrypted_audio_bytes` 1: the Opus TOC byte stays in clear and is the AAD.

**`pbkdf2.Key(…, sha256.New)` → `pbkdf2_hmac_sha256`.**
- Hand-written on `hmac`.
- Any output length (more than one block).
- Any password, including an empty one.

**`musicRoomKeyProvider.GetKey`'s derivation → `derive_key(passphrase)`.**
- An empty passphrase is accepted, as GetKey accepts it. `lksdk.DeriveKeyFromString` would refuse it, but the provider does not call that.

**`EncryptGCMAudioSampleCustomCipher` → `encrypt_gcm_audio_sample_custom_cipher`.**
- Output: `TOC | ct+tag | iv(12) | 0x0C | kid`.
- The IV comes from an `IvSource`. `OsIv` (getrandom) is used in production; tests give fixed IVs.

**`DecryptGCMAudioSampleCustomCipher` and `DecryptGCMAudioSample` → `decrypt_gcm_audio_sample_custom_cipher` and `decrypt_gcm_audio_sample`.** Each step happens in Go's order:
1. A nil sample gives "nil".
2. The SIF check: `sifTrailer != nil`, not its length.
3. The IV length is read from the trailer; a negative IV start gives `incorrect iv length`.
4. A zero nonce gives `cipher: the nonce can't have zero length`.
5. GCM Open; a failure gives `cipher: message authentication failed`.
- IVs of any length 1–255 are opened as Go's `NewGCMWithNonceSize` opens them:
  - a 12-byte IV goes through aes-gcm;
  - any other length goes through a small SP 800-38D GCM (GHASH-derived J0, then CTR and GHASH), written on the AES block cipher.

**`GCMFrameEncryptor` (Opus) → `GcmFrameEncryptor`.**
- `new`: `CurrentKeyIndex`, then `GetKey`; a failure gives `get initial key: <e>`.
- `encrypt_frame`: `CurrentKeyIndex` is read on every frame.
  - The cached cipher is used when the index is unchanged.
  - Otherwise `GetKey(idx)` runs under the rotate mutex; a failure gives `get key for index <idx>: <e>`.
  - On a failure the cache is left unchanged, so the next frame retries.
  - The kid is `idx as u8`.

**`GCMFrameDecryptor` (Opus) → `GcmFrameDecryptor`.**
1. A frame shorter than 2 bytes gives `frame too short to decrypt`.
2. The SIF check, only when the trailer is non-empty.
3. The kid is the last byte, then `GetKey(kid)`; a failure gives `get key for index <kid>: <e>`.
4. The per-kid cipher cache is rebuilt when the key bytes change.
5. Then the decrypt function, with the same trailer.

**`musicRoomKeyProvider` → `MusicRoomKeyProvider`.**
- `current_key_index`:
  - the index is the epoch;
  - +256 when the key changed but the candidate equals the last index;
  - a source error keeps the last index (0 before the first success).
- `get_key`:
  - a source error gives `music room key: <e>`;
  - the cache-token rule;
  - a stale index gives `music room key index N is stale (current M)`.

**`MusicRoomKeySource` → trait `MusicRoomKeySource`.**
- It is fallible, as Go's is.
- It is implemented for `crate::voice::Voice` through `Voice::music_room_key`. That call keeps Go's side effect: it creates a fresh epoch-0 passphrase for a room the voice service has no key for.

**`prepareMusicFrameEncryptor` → `prepare_music_frame_encryptor`.**
- No source gives `music room E2EE key source is unavailable`.
- Then one `CurrentKeyIndex` + `GetKey`; a failure gives `prepare music room E2EE key: <e>`.
- Then the encryptor; a failure gives `prepare music Opus frame encryption: <e>`.
- That is four source reads in all.

The track and the pump add `frame encryption: ` and `write sample: `. Those prefixes belong to `track.rs` and the pump; this module does not add them. The full stale-race text is checked in `stale_race_text`.

## Vectors and tests

The vectors are made by Go. `tools/music-e2ee-vectors_test.go` is compiled into the `services` package through `go test -overlay`, the same way as `tools/klipy_golden_test.go`. This lets it call the unexported `musicRoomKeyProvider` and `prepareMusicFrameEncryptor` as they are; nothing is copied. It ran with the repo's Go toolchain (go1.27.5) under `GOFLAGS=-mod=mod GOPROXY=off`, and every module came from the cache. The command is in the file's header.

Go's encryptions use random IVs. The Rust tests take the IV back out of each Go frame (bytes `len-14..len-2`), feed it through a queue `IvSource`, and require byte-equal output. GCM is deterministic for a given key, IV, AAD and plaintext. So equal bytes prove that Go decrypts Rust's frames, and that Rust encrypts with the same key, kid and layout.

The unit tests (`cargo test music::lk`), all passing:

- **`pbkdf2_and_room_keys_match_go`**
  - Against `pbkdf2.Key`: 7 cases, covering 1, 2 and 4096 iterations, a 40-byte and a 70-byte output, an empty password, an empty salt, and the SDK parameters.
  - Against `musicRoomKeyProvider.GetKey`, which Go checks equals `lksdk.DeriveKeyFromString`: 5 passphrases (the cross-SDK anchor, an empty one, a 43-character voice-shaped one, non-ASCII, and one longer than the SHA-256 block).
- **`seal_matches_go`**: 36 frames from `lksdk.EncryptGCMAudioSample`, with kids 0, 1, 7, 255 and 9 and two keys. Frames:
  - 1 byte (the TOC only);
  - 2 and 3 bytes;
  - 160 bytes;
  - 1170 bytes (encrypts to 1200);
  - 1200 bytes;
  - a code-3 multi-frame packet;
  - 32 bytes.

  For each: Rust's bytes equal Go's, Rust opens Go's frame, the any-length GCM path opens it too, and the result equals `DecryptGCMAudioSample`'s.
- **`open_matches_go`**: 80 cases of `DecryptGCMAudioSampleCustomCipher` and `DecryptGCMAudioSample`, with a nil, empty and 8-byte SIF trailer. Inputs:
  - nil, empty, 1 and 2 bytes;
  - an IV length of 0;
  - a short IV;
  - no room for the header, no tag, a ciphertext shorter than a tag;
  - a tampered tag, TOC and IV;
  - a changed kid, which is not authenticated and still opens;
  - trailing SIF bytes;
  - a bare SIF, and a partial SIF;
  - IVs of 1, 8, 12, 13, 16 and 255 bytes, sealed by Go's `cipher.NewGCMWithNonceSize`.
- **`scripts_match_go`**: 15 scenarios replayed step by step against Go's run of the provider, the SDK encryptor and decryptor, and `prepareMusicFrameEncryptor`. For every step, the result and the number of `MusicRoomKey` reads match. Scenarios:
  - **`index-rule`**: +256 on the same epoch with a new passphrase; epochs 256 and 512 with `GetKey(epoch % 256)`; stale indexes; a source error in both calls.
  - **`error-before-init`**: a source error before the first success keeps index 0.
  - **`cache-token`**: GetKey's cache-token branch.
  - **`prepare-*`**:
    - success, with 4 reads;
    - a source error;
    - the race on prepare's own GetKey;
    - the race on the encryptor's initial GetKey;
    - a source error on the initial key;
    - no source.
  - **`encrypt-rotation`**:
    - one read on the fast path, two on a rotation;
    - the stale race, giving `get key for index 2: music room key index 2 is stale (current 3)`, then recovery on the next frame;
    - a failing source keeps the cached key;
    - a rotation whose GetKey fails, then succeeds;
    - same-epoch rekeying (+256, kid unchanged);
    - a room recreated at epoch 0.
  - **`encrypt-kids`**: the wire kid for epochs 0, 7, 255, 256 and 300, and a new key at 300.
  - **`newenc-error`**: `get initial key: …`.
  - **`decrypt`**:
    - frames shorter than 2 bytes;
    - a bad IV length;
    - a stale kid;
    - a same-slot key change, which rebuilds the cached cipher;
    - a source error.
  - **`decrypt-sif`** and **`decrypt-empty-sif`**: see "Go behaviour kept" below.
- **`stale_race_text`**: the full pump text `write sample: frame encryption: get key for index 2: music room key index 2 is stale (current 3)`, then recovery with kid 3.
- **`os_iv_round_trip`**: the OS IV source gives fresh IVs, a 30-byte overhead and the trailer `0c 07`.
- **`iv_failure_text`**: an IV failure gives `errors.Join`'s two-line text.

Build on this branch, all release and offline:
- `cargo build`: clean;
- `cargo test`: 463 passed, 0 failed, 1 ignored (456 before, plus these 7);
- `cargo clippy --all-targets -- -D warnings`: clean;
- `cargo fmt -- --check`: clean.

## Corrections to the plan

1. **Paths.** The task places the module at `music/lk/e2ee.rs` and the vectors at `tools/` plus `tests/*_go_vectors.txt`. The plan says `music/e2ee.rs`, `contract/vectors/music-audio/main.go` and `src/music/testdata/`. The task wins.
2. **The source can fail in Go, and Rust keeps that path.** Plan §11 says the "keep last" branch for a source error cannot be reached in Rust. In Go, `MusicRoomKey` fails with `context canceled` once `sessionsFinalized` is set at voice shutdown (`voice_e2ee.go:18`, `voice_shutdown.go:81`).
   - The Rust trait is fallible, and both of Go's branches are implemented and tested: `current_key_index` keeps the last index, and `get_key` gives `music room key: <e>`.
   - The Rust voice service has no finalized state yet, so its implementation always succeeds. If shutdown ordering needs Go's `context canceled`, the voice owner has to add it there.
3. **GetKey's source error is wrapped.** The plan does not mention `music room key: <e>` (`music_bot_e2ee.go:53`); it is implemented.
4. **prepare's texts.** The plan names only `get initial key: <e>`. Go's `prepareMusicFrameEncryptor` also gives:
   - `music room E2EE key source is unavailable`, with no prefix;
   - `prepare music room E2EE key: <e>`;
   - `prepare music Opus frame encryption: get initial key: <e>`.
   
   It makes four reads. All of this is implemented.
   - Observation, outside this task's files: `NoMedia::connect` in `music/mod.rs` returns `prepare music room E2EE key: music room E2EE key source is unavailable`. Go's text for a missing source has no prefix. The wiring task should use `prepare_music_frame_encryptor`'s text.
5. **The empty SIF trailer.** The plan's decryptor says nothing about it. `Room.SifTrailer()` returns a non-nil copy even when the join gave none. `DecryptGCMAudioSampleCustomCipher` then tests `sifTrailer != nil` and drops every frame. This is kept: `GcmFrameDecryptor::new(kp, Some(vec![]))` drops all frames, as Go's does. The test listener must pass `None` when it wants a nil trailer.

## Go behaviour kept, and where Rust cannot match

- **Go crashes where Rust returns an error.** These cases:
  - `DecryptGCMAudioSampleCustomCipher` on a 1-byte sample;
  - a sample exactly as long as its IV plus trailer (`makeslice: len out of range`);
  - a non-nil empty sample.

  Rust returns `frame too short to decrypt` (a nil or empty sample gives "nil", as Go's nil does). `DecryptFrame` already rejects anything shorter than 2 bytes, so only the IV-length case is reachable through the decryptor.
- **An empty frame.** `EncryptFrame` on a nil frame gives nil, and on a non-nil empty frame Go crashes. Rust has no nil, so an empty frame gives an empty result. Go's pump skips empty pages before `WriteSample` (`music_bot_pipeline.go:931`), so neither case is reached.
- **IV failure.** Go 1.27's `crypto/rand.Read` never returns an error, so Go cannot produce `unable to generate iv for encryption\n<e>`. Rust maps an `IvSource` error to that text.
- **Key length.** Go's `ErrIncorrectKeyLength` and `create cipher:` cannot occur: keys are `[u8; 16]` by type, and the provider only returns 16-byte keys.
- **Locking.** Go's lock-free fast path (`atomic.Pointer`) is a mutex here. Nothing outside can see the difference: every read and every result is in the same order.

## Not done

- Nothing in plan §11 is left. The wiring is other tasks' work:
  - creating the encryptor at connect step 10 from `crate::voice::get()`;
  - `AddTrackRequest.encryption = GCM` (proto.rs);
  - the `frame encryption:` / `write sample:` prefixes (track.rs and the pump);
  - the decryptor in the test listener (§17).
- The Rust → Go decrypt direction is proven by byte equality with Go's frames for the same IV. No separate Go "decrypt" run over Rust output was made.
