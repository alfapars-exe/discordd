//! Per-frame end-to-end encryption of the music bot's Opus track (plan-v2
//! section 11), as Go does it:
//!
//! - the frame format and the decrypt function of server-sdk-go v2.19.0
//!   `encryption.go` (`EncryptGCMAudioSampleCustomCipher`,
//!   `DecryptGCMAudioSampleCustomCipher`, `DecryptGCMAudioSample`);
//! - the encryptor and decryptor of `e2ee/frameencryptor.go`
//!   (`GCMFrameEncryptor`, `GCMFrameDecryptor`), with the Opus functions
//!   that `lksdk.NewFrameEncryptor` / `NewFrameDecryptor` pick;
//! - the server's key provider, `services/music_bot_e2ee.go`
//!   (`musicRoomKeyProvider`), and `prepareMusicFrameEncryptor`
//!   (`services/music_bot_connection_setup.go`).
//!
//! The frame is `TOC(1) | AES-128-GCM(key, iv, frame[1..], aad = TOC) |
//! tag(16) | iv(12) | 12 | kid`, 30 bytes longer than the Opus packet. The
//! key is `PBKDF2-HMAC-SHA256(passphrase, "LKFrameEncryptionKey", 100000,
//! 16)`. The kid on the wire is the low byte of the provider's key index,
//! which is the room's epoch modulo 256.
//!
//! Every error text is Go's. The vectors in
//! `tests/music_e2ee_go_vectors.txt` were made by Go's own functions
//! (`tools/music-e2ee-vectors_test.go`).

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::aes::Aes128;
use aes_gcm::aes::cipher::{Array, BlockCipherEncrypt};
use aes_gcm::{Aes128Gcm, KeyInit, Nonce};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

/// e2eetypes.SDKSalt.
pub const SDK_SALT: &str = "LKFrameEncryptionKey";
/// e2eetypes.PBKDFIterations.
pub const PBKDF_ITERATIONS: u32 = 100_000;
/// e2eetypes.KeySizeBytes.
pub const KEY_SIZE_BYTES: usize = 16;
/// LIVEKIT_IV_LENGTH.
pub const IV_LENGTH: usize = 12;
/// unencrypted_audio_bytes: the Opus TOC byte stays clear and is the AAD.
const UNENCRYPTED_AUDIO_BYTES: usize = 1;
/// GCM tag size.
const TAG_SIZE: usize = 16;
/// What encryption adds to a frame: tag, IV, IV length and kid.
pub const FRAME_OVERHEAD: usize = TAG_SIZE + IV_LENGTH + 2;

/// A frame key (AES-128).
pub type FrameKey = [u8; KEY_SIZE_BYTES];

// Go's error texts.
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
const ERR_INCORRECT_IV_LENGTH: &str = "incorrect iv length";
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
const ERR_ZERO_NONCE: &str = "cipher: the nonce can't have zero length";
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
const ERR_OPEN: &str = "cipher: message authentication failed";
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
const ERR_FRAME_TOO_SHORT: &str = "frame too short to decrypt";

/// PBKDF2 (RFC 8018) with HMAC-SHA256, as golang.org/x/crypto/pbkdf2.Key
/// with sha256.New.
pub fn pbkdf2_hmac_sha256(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    key_len: usize,
) -> Vec<u8> {
    let prf = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(password)
        .expect("HMAC takes a key of any length");
    let mut out = Vec::with_capacity(key_len + 32);
    let mut block_index: u32 = 1;
    while out.len() < key_len {
        let mut mac = prf.clone();
        mac.update(salt);
        mac.update(&block_index.to_be_bytes());
        let mut u: [u8; 32] = mac.finalize().into_bytes().into();
        let mut t = u;
        for _ in 1..iterations {
            let mut mac = prf.clone();
            mac.update(&u);
            u = mac.finalize().into_bytes().into();
            for (a, b) in t.iter_mut().zip(u.iter()) {
                *a ^= b;
            }
        }
        out.extend_from_slice(&t);
        block_index = block_index.wrapping_add(1);
    }
    out.truncate(key_len);
    out
}

/// The frame key of a room passphrase: `pbkdf2.Key(passphrase, SDKSalt,
/// PBKDFIterations, KeySizeBytes, sha256.New)`, as musicRoomKeyProvider.GetKey
/// and every LiveKit client derive it. An empty passphrase is accepted, as
/// GetKey accepts it.
pub fn derive_key(passphrase: &str) -> FrameKey {
    let v = pbkdf2_hmac_sha256(
        passphrase.as_bytes(),
        SDK_SALT.as_bytes(),
        PBKDF_ITERATIONS,
        KEY_SIZE_BYTES,
    );
    let mut key = [0u8; KEY_SIZE_BYTES];
    key.copy_from_slice(&v);
    key
}

/// Where the encryptor's IVs come from. Go reads 12 bytes of crypto/rand
/// for every frame; tests give fixed IVs. An error is a failure of the
/// random source: the encryptor then ends the process as Go does (see
/// [`crypto_rand_fatal`]).
pub trait IvSource: Send + Sync {
    fn fill(&self, iv: &mut [u8; IV_LENGTH]) -> Result<(), String>;
}

/// Go 1.27's crypto/rand.Read never returns an error: when the random
/// source fails it calls runtime fatal, which writes this line (and then a
/// goroutine trace, not reproduced) to stderr and exits with status 2.
/// Nothing is unwound and no deferred code runs, so the process ends here
/// too.
fn crypto_rand_fatal(err: &str) -> ! {
    use std::io::Write;
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(
        stderr,
        "fatal error: crypto/rand: failed to read random data (see https://go.dev/issue/66821): {err}"
    );
    let _ = stderr.flush();
    std::process::exit(2)
}

/// The operating system's random generator (Go's crypto/rand).
pub struct OsIv;

impl IvSource for OsIv {
    fn fill(&self, iv: &mut [u8; IV_LENGTH]) -> Result<(), String> {
        getrandom::fill(iv).map_err(|e| e.to_string())
    }
}

/// An AES-128 key ready for frames: Go's cached `cipher.Block`.
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9) reads `key` and `block`
pub struct FrameCipher {
    key: FrameKey,
    gcm: Aes128Gcm,
    block: Aes128,
}

impl FrameCipher {
    /// aes.NewCipher(key).
    pub fn new(key: &FrameKey) -> Self {
        FrameCipher {
            key: *key,
            gcm: Aes128Gcm::new(&Array::from(*key)),
            block: Aes128::new(&Array::from(*key)),
        }
    }

    #[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
    fn encrypt_block(&self, b: u128) -> u128 {
        let mut block = Array::from(b.to_be_bytes());
        self.block.encrypt_block(&mut block);
        u128::from_be_bytes(block.into())
    }

    /// GCM Open (`cipher.NewGCMWithNonceSize(block, len(iv)).Open`). A
    /// 12-byte IV goes through aes-gcm; any other length through
    /// [`gcm_open_any_nonce`], which follows NIST SP 800-38D as Go's generic
    /// GCM does. `None` is Go's authentication failure.
    #[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
    fn open(&self, iv: &[u8], ciphertext: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
        if iv.len() == IV_LENGTH {
            let nonce: [u8; IV_LENGTH] = iv.try_into().ok()?;
            self.gcm
                .decrypt(
                    &Nonce::from(nonce),
                    Payload {
                        msg: ciphertext,
                        aad,
                    },
                )
                .ok()
        } else {
            self.gcm_open_any_nonce(iv, ciphertext, aad)
        }
    }

    /// GCM Open for a nonce of any non-zero length.
    #[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
    fn gcm_open_any_nonce(&self, iv: &[u8], ciphertext: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
        if ciphertext.len() < TAG_SIZE {
            return None;
        }
        let (ct, tag) = ciphertext.split_at(ciphertext.len() - TAG_SIZE);
        let h = self.encrypt_block(0);
        let j0 = if iv.len() == IV_LENGTH {
            let mut b = [0u8; 16];
            b[..IV_LENGTH].copy_from_slice(iv);
            b[15] = 1;
            u128::from_be_bytes(b)
        } else {
            ghash(h, &[], iv)
        };
        let expected = (self.encrypt_block(j0) ^ ghash(h, aad, ct)).to_be_bytes();
        if !bool::from(subtle::ConstantTimeEq::ct_eq(&expected[..], tag)) {
            return None;
        }
        let mut out = Vec::with_capacity(ct.len());
        let mut counter = j0;
        for chunk in ct.chunks(16) {
            counter = inc32(counter);
            let ks = self.encrypt_block(counter).to_be_bytes();
            out.extend(chunk.iter().zip(ks.iter()).map(|(c, k)| c ^ k));
        }
        Some(out)
    }
}

/// inc32: the low 32 bits of the counter block, plus one, modulo 2^32.
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
fn inc32(x: u128) -> u128 {
    let low = (x as u32).wrapping_add(1);
    (x & !0xffff_ffffu128) | low as u128
}

/// Multiplication in GF(2^128) with GCM's bit order (SP 800-38D, algorithm 1).
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
fn gf_mul(x: u128, y: u128) -> u128 {
    const R: u128 = 0xe1 << 120;
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            z ^= v;
        }
        v = if v & 1 == 1 { (v >> 1) ^ R } else { v >> 1 };
    }
    z
}

/// GHASH_H(A, C) with zero padding and the 64-bit bit-length block.
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
fn ghash(h: u128, aad: &[u8], data: &[u8]) -> u128 {
    let mut y = 0u128;
    for part in [aad, data] {
        for chunk in part.chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            y = gf_mul(y ^ u128::from_be_bytes(b), h);
        }
    }
    let lengths = ((aad.len() as u128 * 8) << 64) | (data.len() as u128 * 8);
    gf_mul(y ^ lengths, h)
}

/// EncryptGCMAudioSampleCustomCipher: `TOC | ciphertext+tag | iv | 12 | kid`.
///
/// An empty sample gives an empty result: Go returns nil for a nil sample
/// (and crashes on a non-nil empty one, which its pump never passes: it
/// skips empty pages before WriteSample).
pub fn encrypt_gcm_audio_sample_custom_cipher(
    sample: &[u8],
    kid: u8,
    cipher: &FrameCipher,
    iv_source: &dyn IvSource,
) -> Result<Vec<u8>, String> {
    if sample.is_empty() {
        return Ok(Vec::new());
    }
    let (header, plain) = sample.split_at(UNENCRYPTED_AUDIO_BYTES);
    let mut iv = [0u8; IV_LENGTH];
    // Go's rand.Read(iv) ends the process on a failure; its
    // ErrUnableGenerateIV branch is never taken.
    if let Err(e) = iv_source.fill(&mut iv) {
        crypto_rand_fatal(&e);
    }
    let sealed = cipher
        .gcm
        .encrypt(
            &Nonce::from(iv),
            Payload {
                msg: plain,
                aad: header,
            },
        )
        // Go's Seal panics on a message over 64 GiB; unreachable here.
        .map_err(|_| "cipher: message too large for GCM".to_string())?;
    let mut out = Vec::with_capacity(sample.len() + FRAME_OVERHEAD);
    out.extend_from_slice(header);
    out.extend_from_slice(&sealed);
    out.extend_from_slice(&iv);
    out.push(IV_LENGTH as u8);
    out.push(kid);
    Ok(out)
}

/// DecryptGCMAudioSampleCustomCipher. `Ok(None)` is Go's `(nil, nil)`: an
/// empty sample, or a server-injected frame (SIF) that ends with the
/// trailer. `sif_trailer` is Go's slice: `None` is nil, and `Some(&[])` is
/// a non-nil empty slice, which (as in Go) makes every frame a SIF.
///
/// Where Go crashes (a 1-byte sample; a sample exactly as long as its IV
/// and trailer), this returns `frame too short to decrypt`.
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
pub fn decrypt_gcm_audio_sample_custom_cipher(
    sample: &[u8],
    sif_trailer: Option<&[u8]>,
    cipher: &FrameCipher,
) -> Result<Option<Vec<u8>>, String> {
    if sample.is_empty() {
        return Ok(None);
    }
    if let Some(t) = sif_trailer
        && sample.len() >= t.len()
        && sample.ends_with(t)
    {
        return Ok(None);
    }
    if sample.len() < 2 {
        return Err(ERR_FRAME_TOO_SHORT.to_string());
    }
    let iv_length = sample[sample.len() - 2] as usize;
    let Some(iv_start) = (sample.len() - 2).checked_sub(iv_length) else {
        return Err(ERR_INCORRECT_IV_LENGTH.to_string());
    };
    if iv_start < UNENCRYPTED_AUDIO_BYTES {
        return Err(ERR_FRAME_TOO_SHORT.to_string());
    }
    if iv_length == 0 {
        return Err(ERR_ZERO_NONCE.to_string());
    }
    let header = &sample[..UNENCRYPTED_AUDIO_BYTES];
    let iv = &sample[iv_start..iv_start + iv_length];
    let ciphertext = &sample[UNENCRYPTED_AUDIO_BYTES..iv_start];
    let plain = cipher
        .open(iv, ciphertext, header)
        .ok_or_else(|| ERR_OPEN.to_string())?;
    let mut out = Vec::with_capacity(header.len() + plain.len());
    out.extend_from_slice(header);
    out.extend_from_slice(&plain);
    Ok(Some(out))
}

/// DecryptGCMAudioSample: the same with a key instead of a cached cipher.
/// (Go's key-length check has no counterpart: the key is 16 bytes by type.)
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
pub fn decrypt_gcm_audio_sample(
    sample: &[u8],
    key: &FrameKey,
    sif_trailer: Option<&[u8]>,
) -> Result<Option<Vec<u8>>, String> {
    if let Some(t) = sif_trailer
        && sample.len() >= t.len()
        && sample.ends_with(t)
    {
        return Ok(None);
    }
    decrypt_gcm_audio_sample_custom_cipher(sample, sif_trailer, &FrameCipher::new(key))
}

/// e2eetypes.KeyProvider.
pub trait KeyProvider: Send + Sync {
    /// GetKey: the derived key for an index.
    fn get_key(&self, index: u32) -> Result<FrameKey, String>;
    /// CurrentKeyIndex: the index to encrypt with.
    fn current_key_index(&self) -> u32;
}

/// MusicRoomKeySource: the room's passphrase and epoch, the same key the
/// voice service hands human participants (`voiceService.MusicRoomKey`).
pub trait MusicRoomKeySource: Send + Sync {
    fn music_room_key(&self, room: &str) -> Result<(String, u32), String>;
}

/// The voice service's MusicRoomKey. Reading the key of a room the voice
/// service has none for creates a fresh epoch-0 passphrase, as in Go; once
/// the voice sessions are finalized at shutdown it fails with `context
/// canceled` (voice_e2ee.go:17-20, voice_shutdown.go:81).
impl MusicRoomKeySource for crate::voice::Voice {
    fn music_room_key(&self, room: &str) -> Result<(String, u32), String> {
        crate::voice::Voice::music_room_key(self, room)
    }
}

#[derive(Default)]
struct ProviderState {
    last_index: u32,
    last_epoch: u32,
    last_passphrase: String,
    initialized: bool,
}

/// musicRoomKeyProvider: follows the room's rotations through the voice
/// service's epoch, reading the source on every call.
pub struct MusicRoomKeyProvider {
    source: Arc<dyn MusicRoomKeySource>,
    room: String,
    state: Mutex<ProviderState>,
}

impl MusicRoomKeyProvider {
    pub fn new(source: Arc<dyn MusicRoomKeySource>, room: &str) -> Self {
        MusicRoomKeyProvider {
            source,
            room: room.to_string(),
            state: Mutex::new(ProviderState::default()),
        }
    }

    fn state(&self) -> MutexGuard<'_, ProviderState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl KeyProvider for MusicRoomKeyProvider {
    /// CurrentKeyIndex. The index is the epoch, plus 256 when the key
    /// changed but the epoch equals the last index (so the encryptor's cache
    /// token changes). A source error keeps the last index.
    fn current_key_index(&self) -> u32 {
        let read = self.source.music_room_key(&self.room);
        let mut st = self.state();
        if let Ok((passphrase, epoch)) = read {
            if st.initialized && epoch == st.last_epoch && passphrase == st.last_passphrase {
                return st.last_index;
            }
            let mut candidate = epoch;
            if st.initialized
                && candidate == st.last_index
                && (epoch != st.last_epoch || passphrase != st.last_passphrase)
            {
                candidate = candidate.wrapping_add(256);
            }
            st.last_index = candidate;
            st.last_epoch = epoch;
            st.last_passphrase = passphrase;
            st.initialized = true;
        }
        st.last_index
    }

    /// GetKey. The index must be the provider's cache token, the current
    /// epoch, or the current epoch's slot (epoch % 256).
    fn get_key(&self, index: u32) -> Result<FrameKey, String> {
        let (passphrase, current) = self
            .source
            .music_room_key(&self.room)
            .map_err(|e| format!("music room key: {e}"))?;
        let cache_token = {
            let st = self.state();
            st.initialized
                && index == st.last_index
                && current == st.last_epoch
                && passphrase == st.last_passphrase
        };
        if !cache_token && index != current && (index > 255 || index != current % 256) {
            return Err(format!(
                "music room key index {index} is stale (current {current})"
            ));
        }
        Ok(derive_key(&passphrase))
    }
}

/// GCMFrameEncryptor with the Opus function: the key index is read for every
/// frame, and a changed index fetches the key again.
pub struct GcmFrameEncryptor {
    provider: Arc<dyn KeyProvider>,
    iv: Arc<dyn IvSource>,
    /// The cached (key index, cipher); the mutex is Go's rotateMu.
    state: Mutex<(u32, Arc<FrameCipher>)>,
}

impl GcmFrameEncryptor {
    /// NewGCMFrameEncryptor: the initial key, or `get initial key: <e>`.
    pub fn new(provider: Arc<dyn KeyProvider>, iv: Arc<dyn IvSource>) -> Result<Self, String> {
        let idx = provider.current_key_index();
        let key = provider
            .get_key(idx)
            .map_err(|e| format!("get initial key: {e}"))?;
        Ok(GcmFrameEncryptor {
            provider,
            iv,
            state: Mutex::new((idx, Arc::new(FrameCipher::new(&key)))),
        })
    }

    /// EncryptFrame. The kid is the index's low byte. When the index
    /// changed and its key cannot be had, the error is `get key for index
    /// <idx>: <e>` and the cached key stays, so the next frame tries again.
    /// The track adds `frame encryption: ` and the pump `write sample: `.
    pub fn encrypt_frame(&self, payload: &[u8]) -> Result<Vec<u8>, String> {
        let idx = self.provider.current_key_index();
        let cipher = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.0 != idx {
                let key = self
                    .provider
                    .get_key(idx)
                    .map_err(|e| format!("get key for index {idx}: {e}"))?;
                *st = (idx, Arc::new(FrameCipher::new(&key)));
            }
            st.1.clone()
        };
        encrypt_gcm_audio_sample_custom_cipher(payload, idx as u8, &cipher, self.iv.as_ref())
    }
}

impl super::pump::FrameEncryptor for GcmFrameEncryptor {
    fn encrypt_frame(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
        GcmFrameEncryptor::encrypt_frame(self, payload)
    }
}

/// prepareMusicFrameEncryptor: the room key is checked once (`prepare music
/// room E2EE key: <e>`), then the encryptor reads it again (`prepare music
/// Opus frame encryption: get initial key: <e>`). `None` is a service with no
/// key source.
pub fn prepare_music_frame_encryptor(
    source: Option<Arc<dyn MusicRoomKeySource>>,
    room: &str,
    iv: Arc<dyn IvSource>,
) -> Result<GcmFrameEncryptor, String> {
    let Some(source) = source else {
        return Err("music room E2EE key source is unavailable".to_string());
    };
    let provider = Arc::new(MusicRoomKeyProvider::new(source, room));
    let idx = provider.current_key_index();
    provider
        .get_key(idx)
        .map_err(|e| format!("prepare music room E2EE key: {e}"))?;
    GcmFrameEncryptor::new(provider, iv)
        .map_err(|e| format!("prepare music Opus frame encryption: {e}"))
}

/// GCMFrameDecryptor with the Opus function (for tests and the test
/// listener). The kid is read from every frame and its key fetched from the
/// provider each time; the cipher is rebuilt when that key changed.
#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
pub struct GcmFrameDecryptor {
    provider: Arc<dyn KeyProvider>,
    sif_trailer: Option<Vec<u8>>,
    cache: Mutex<HashMap<u32, Arc<FrameCipher>>>,
}

#[allow(dead_code)] // the decryptor: the pure-Rust listener (plan-v2 step 9)
impl GcmFrameDecryptor {
    /// NewFrameDecryptor(kp, CodecOpus, sifTrailer). `None` is a nil trailer.
    /// LiveKit's `Room.SifTrailer()` always returns a non-nil copy, which is
    /// `Some(vec![])` when the join gave none: then every frame is dropped.
    pub fn new(provider: Arc<dyn KeyProvider>, sif_trailer: Option<Vec<u8>>) -> Self {
        GcmFrameDecryptor {
            provider,
            sif_trailer,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// DecryptFrame. `Ok(None)` is a server-injected frame to drop.
    pub fn decrypt_frame(&self, payload: &[u8]) -> Result<Option<Vec<u8>>, String> {
        if payload.len() < 2 {
            return Err(ERR_FRAME_TOO_SHORT.to_string());
        }
        if let Some(t) = self.sif_trailer.as_deref()
            && !t.is_empty()
            && payload.len() >= t.len()
            && payload.ends_with(t)
        {
            return Ok(None);
        }
        let kid = u32::from(payload[payload.len() - 1]);
        let cipher = self.cached_cipher(kid)?;
        decrypt_gcm_audio_sample_custom_cipher(payload, self.sif_trailer.as_deref(), &cipher)
    }

    fn cached_cipher(&self, kid: u32) -> Result<Arc<FrameCipher>, String> {
        let key = self
            .provider
            .get_key(kid)
            .map_err(|e| format!("get key for index {kid}: {e}"))?;
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = cache.get(&kid)
            && c.key == key
        {
            return Ok(c.clone());
        }
        let c = Arc::new(FrameCipher::new(&key));
        cache.insert(kid, c.clone());
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const GO_VECTORS: &str = include_str!("../../../tests/music_e2ee_go_vectors.txt");

    fn unhex(s: &str) -> Vec<u8> {
        assert!(s.len().is_multiple_of(2), "odd hex {s}");
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn tohex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn key16(s: &str) -> FrameKey {
        unhex(s).try_into().unwrap()
    }

    /// An IV source that hands out queued IVs. Running out is a bug in the
    /// test, so it panics (an error would end the test process).
    #[derive(Default)]
    struct QueueIv(Mutex<VecDeque<[u8; IV_LENGTH]>>);

    impl QueueIv {
        fn push(&self, iv: &[u8]) {
            self.0.lock().unwrap().push_back(iv.try_into().unwrap());
        }
    }

    impl IvSource for QueueIv {
        fn fill(&self, iv: &mut [u8; IV_LENGTH]) -> Result<(), String> {
            *iv = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("no IV queued in the test");
            Ok(())
        }
    }

    /// A random source that fails, as the Go vector's crypto/rand.Reader.
    struct FailIv;

    impl IvSource for FailIv {
        fn fill(&self, _: &mut [u8; IV_LENGTH]) -> Result<(), String> {
            Err("injected entropy failure".to_string())
        }
    }

    /// The IV inside an encrypted frame.
    fn iv_of(frame: &[u8]) -> &[u8] {
        &frame[frame.len() - 2 - IV_LENGTH..frame.len() - 2]
    }

    /// Go's result column: ok:<hex>, nil, err:<text>, panic:<text>.
    fn show(r: &Result<Option<Vec<u8>>, String>) -> String {
        match r {
            Ok(Some(v)) => format!("ok:{}", tohex(v)),
            Ok(None) => "nil".to_string(),
            Err(e) => format!("err:{}", e.replace('\n', "\\n")),
        }
    }

    fn trailer(s: &str) -> Option<Vec<u8>> {
        match s {
            "nil" => None,
            "empty" => Some(Vec::new()),
            h => Some(unhex(h)),
        }
    }

    /// Compares one decrypt result with Go's. Where Go crashed, Rust must
    /// fail, except for a non-nil empty sample, which Rust (having no nil)
    /// treats as Go's nil sample.
    fn check_decrypt(line: &str, sample: &[u8], go: &str, got: &Result<Option<Vec<u8>>, String>) {
        if go.starts_with("panic:") {
            if sample.is_empty() {
                assert_eq!(got, &Ok(None), "{line}");
            } else {
                assert_eq!(got, &Err(ERR_FRAME_TOO_SHORT.to_string()), "{line}");
            }
        } else {
            assert_eq!(show(got), go, "{line}");
        }
    }

    #[test]
    fn pbkdf2_and_room_keys_match_go() {
        let mut seen = (0, 0);
        for line in GO_VECTORS.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f[0] {
                "pbkdf2" => {
                    let out = pbkdf2_hmac_sha256(
                        &unhex(f[1]),
                        &unhex(f[2]),
                        f[3].parse().unwrap(),
                        f[4].parse().unwrap(),
                    );
                    assert_eq!(tohex(&out), f[5], "{line}");
                    seen.0 += 1;
                }
                "derive" => {
                    let pass = String::from_utf8(unhex(f[1])).unwrap();
                    assert_eq!(tohex(&derive_key(&pass)), f[2], "{line}");
                    seen.1 += 1;
                }
                _ => {}
            }
        }
        assert_eq!(seen, (7, 5));
        // The browser/Go anchor of services/music_bot_e2ee_test.go.
        assert_eq!(
            tohex(&derive_key("hichat-cross-sdk-v1")),
            "e12cedbef126327d289b0359b8839926"
        );
    }

    /// EncryptGCMAudioSample: with Go's IV, Rust's frame is byte-equal to
    /// Go's (so Go opens Rust's frames), and Rust opens Go's frames, also
    /// through the any-length GCM path.
    #[test]
    fn seal_matches_go() {
        let mut n = 0;
        for line in GO_VECTORS.lines().filter(|l| l.starts_with("seal\t")) {
            let f: Vec<&str> = line.split('\t').collect();
            let key = key16(f[1]);
            let kid: u8 = f[2].parse().unwrap();
            let plain = unhex(f[3]);
            let frame = unhex(f[4]);
            let cipher = FrameCipher::new(&key);
            let iv = QueueIv::default();
            iv.push(iv_of(&frame));
            let ours = encrypt_gcm_audio_sample_custom_cipher(&plain, kid, &cipher, &iv).unwrap();
            assert_eq!(tohex(&ours), f[4], "{line}");
            assert_eq!(ours.len(), plain.len() + FRAME_OVERHEAD);
            let opened = decrypt_gcm_audio_sample_custom_cipher(&frame, None, &cipher);
            assert_eq!(show(&opened), f[5], "{line}");
            assert_eq!(opened.unwrap().unwrap(), plain);
            let generic = cipher
                .gcm_open_any_nonce(iv_of(&frame), &frame[1..frame.len() - 14], &frame[..1])
                .unwrap();
            assert_eq!(generic, plain[1..], "{line}");
            n += 1;
        }
        assert_eq!(n, 36);
    }

    /// DecryptGCMAudioSampleCustomCipher and DecryptGCMAudioSample on every
    /// shape a listener can be handed: short, bad IV lengths, tampering,
    /// SIF trailers (nil, empty, set), and IVs of 1, 8, 13, 16 and 255 bytes.
    #[test]
    fn open_matches_go() {
        let mut n = 0;
        for line in GO_VECTORS.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f[0] != "open" && f[0] != "openkey" {
                continue;
            }
            let key = key16(f[1]);
            let tr = trailer(f[2]);
            let sample = if f[3] == "nil" {
                Vec::new()
            } else {
                unhex(f[3])
            };
            let got = if f[0] == "open" {
                decrypt_gcm_audio_sample_custom_cipher(
                    &sample,
                    tr.as_deref(),
                    &FrameCipher::new(&key),
                )
            } else {
                decrypt_gcm_audio_sample(&sample, &key, tr.as_deref())
            };
            check_decrypt(line, &sample, f[4], &got);
            n += 1;
        }
        assert_eq!(n, 3 * 26 + 8);
    }

    /// The any-length-nonce GCM across the 32-bit counter wrap. Go picked
    /// two 16-byte IVs whose J0 ends in fffffffe and ffffffff and proved
    /// with its own GCM that the keystream wraps the low word only; the
    /// frames sealed with them are among the `open` vectors. Here: Rust's
    /// GHASH gives the same J0, inc32 wraps it as Go's counter does, and the
    /// frames open to Go's plaintext through the any-length path.
    #[test]
    fn gcm_counter_wrap_matches_go() {
        let mut n = 0;
        for line in GO_VECTORS.lines().filter(|l| l.starts_with("gcmj0\t")) {
            let f: Vec<&str> = line.split('\t').collect();
            let cipher = FrameCipher::new(&key16(f[1]));
            let iv = unhex(f[2]);
            assert_eq!(iv.len(), 16, "{line}");
            let j0 = ghash(cipher.encrypt_block(0), &[], &iv);
            assert_eq!(format!("{j0:032x}"), f[3], "{line}");
            assert!(j0 as u32 >= 0xffff_fffe, "{line}");
            let wrapped = inc32(inc32(j0));
            assert_eq!(wrapped as u32, (j0 as u32).wrapping_add(2), "{line}");
            assert_eq!(wrapped >> 32, j0 >> 32, "{line}");
            // The frame Go sealed with this IV, opened as Go opened it.
            let mut opened = 0;
            for o in GO_VECTORS.lines().filter(|l| l.starts_with("open\t")) {
                let g: Vec<&str> = o.split('\t').collect();
                if g[2] != "nil" || !g[3].contains(f[2]) {
                    continue;
                }
                let sample = unhex(g[3]);
                assert_eq!(&sample[sample.len() - 2..], &[16, 3], "{o}");
                let got = decrypt_gcm_audio_sample_custom_cipher(&sample, None, &cipher);
                assert_eq!(show(&got), g[4], "{o}");
                let want = (0..81u32)
                    .map(|i| 0x41u8.wrapping_add((i * 7) as u8))
                    .collect::<Vec<u8>>();
                assert_eq!(got.unwrap().unwrap(), want, "{o}");
                opened += 1;
            }
            assert_eq!(opened, 1, "{line}");
            n += 1;
        }
        assert_eq!(n, 2);
    }

    /// The test binary's path of a test in this module, for re-running it
    /// in a child process.
    fn this_test(name: &str) -> String {
        let module = module_path!();
        let module = module.split_once("::").map_or(module, |(_, rest)| rest);
        format!("{module}::{name}")
    }

    /// Run only as `rand_fatal_matches_go`'s child: the random source fails
    /// inside the encrypt function, which must end the process.
    #[test]
    fn rand_fatal_child() {
        if std::env::var_os("MUSIC_E2EE_RAND_FATAL_CHILD").is_none() {
            return;
        }
        let r = encrypt_gcm_audio_sample_custom_cipher(
            &[0xf8, 1, 2],
            0,
            &FrameCipher::new(&[0; 16]),
            &FailIv,
        );
        panic!("the encrypt function returned {r:?}");
    }

    /// A failing random source ends the process as Go's crypto/rand does:
    /// the same first stderr line and exit status as Go's child process.
    #[test]
    fn rand_fatal_matches_go() {
        let line = GO_VECTORS
            .lines()
            .find(|l| l.starts_with("randfatal\t"))
            .unwrap();
        let f: Vec<&str> = line.split('\t').collect();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &this_test("rand_fatal_child"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env("MUSIC_E2EE_RAND_FATAL_CHILD", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code().map(|c| c.to_string()).as_deref(),
            Some(f[1]),
            "{stderr}"
        );
        assert_eq!(stderr.lines().next(), Some(f[2]), "{stderr}");
    }

    /// The scripted source: one-shot answers first, then the standing one.
    #[derive(Default)]
    struct Script {
        queue: VecDeque<Result<(String, u32), String>>,
        standing: Option<Result<(String, u32), String>>,
        reads: usize,
    }

    #[derive(Default)]
    struct ScriptSource(Mutex<Script>);

    impl MusicRoomKeySource for ScriptSource {
        fn music_room_key(&self, room: &str) -> Result<(String, u32), String> {
            assert_eq!(room, "srv:voice");
            let mut s = self.0.lock().unwrap();
            s.reads += 1;
            match s.queue.pop_front() {
                Some(a) => a,
                None => s.standing.clone().expect("no standing answer"),
            }
        }
    }

    impl ScriptSource {
        fn take_reads(&self) -> usize {
            std::mem::take(&mut self.0.lock().unwrap().reads)
        }
    }

    fn answer(arg: &str) -> Result<(String, u32), String> {
        let (p, e) = arg.rsplit_once(':').unwrap();
        Ok((p.to_string(), e.parse().unwrap()))
    }

    fn arg_bytes(arg: &str) -> Vec<u8> {
        if arg == "-" { Vec::new() } else { unhex(arg) }
    }

    /// Encrypts like Go's step: queue Go's IV when Go succeeded, so equal
    /// bytes prove the same key, kid and layout.
    fn encrypt_step(enc: &GcmFrameEncryptor, iv: &QueueIv, input: &[u8], go: &str) -> String {
        if let Some(h) = go.strip_prefix("ok:") {
            iv.push(iv_of(&unhex(h)));
        }
        match enc.encrypt_frame(input) {
            Ok(v) if v.is_empty() => "nil".to_string(),
            Ok(v) => format!("ok:{}", tohex(&v)),
            Err(e) => format!("err:{e}"),
        }
    }

    /// Replays every scripted scenario Go ran over musicRoomKeyProvider,
    /// prepareMusicFrameEncryptor and the SDK's encryptor and decryptor:
    /// each step's result and the number of MusicRoomKey reads it made.
    #[test]
    fn scripts_match_go() {
        let mut scenarios: Vec<(String, Vec<Vec<String>>)> = Vec::new();
        for line in GO_VECTORS.lines().filter(|l| l.starts_with("script\t")) {
            let f: Vec<String> = line.split('\t').map(str::to_string).collect();
            if scenarios.last().is_none_or(|s| s.0 != f[1]) {
                scenarios.push((f[1].clone(), Vec::new()));
            }
            scenarios.last_mut().unwrap().1.push(f);
        }
        assert_eq!(scenarios.len(), 15);
        for (name, steps) in &scenarios {
            let src = Arc::new(ScriptSource::default());
            let kp = Arc::new(MusicRoomKeyProvider::new(src.clone(), "srv:voice"));
            let iv = Arc::new(QueueIv::default());
            let mut enc: Option<GcmFrameEncryptor> = None;
            let mut dec: Option<GcmFrameDecryptor> = None;
            for f in steps {
                let (op, arg, go, go_reads) = (&f[2][..], &f[3][..], &f[4][..], &f[5][..]);
                let ctx = format!("{name}: {}", f.join(" "));
                src.take_reads();
                let mut res = String::new();
                match op {
                    "set" => src.0.lock().unwrap().standing = Some(answer(arg)),
                    "seterr" => src.0.lock().unwrap().standing = Some(Err(arg.to_string())),
                    "once" => src.0.lock().unwrap().queue.push_back(answer(arg)),
                    "onceerr" => src.0.lock().unwrap().queue.push_back(Err(arg.to_string())),
                    "cur" => res = kp.current_key_index().to_string(),
                    "get" => {
                        res = match kp.get_key(arg.parse().unwrap()) {
                            Ok(k) => format!("ok:{}", tohex(&k)),
                            Err(e) => format!("err:{e}"),
                        }
                    }
                    "prepare" | "prepare-nil" => {
                        let s: Option<Arc<dyn MusicRoomKeySource>> =
                            (op == "prepare").then(|| src.clone() as Arc<dyn MusicRoomKeySource>);
                        res = match prepare_music_frame_encryptor(s, "srv:voice", iv.clone()) {
                            Ok(e) => {
                                enc = Some(e);
                                "ok".to_string()
                            }
                            Err(e) => format!("err:{e}"),
                        }
                    }
                    "newenc" => {
                        res = match GcmFrameEncryptor::new(kp.clone(), iv.clone()) {
                            Ok(e) => {
                                enc = Some(e);
                                "ok".to_string()
                            }
                            Err(e) => format!("err:{e}"),
                        }
                    }
                    "enc" => {
                        res = encrypt_step(enc.as_ref().unwrap(), &iv, &arg_bytes(arg), go);
                    }
                    "enc-empty" => {
                        // Go crashes on a non-nil empty frame; Rust has only
                        // the nil one. The reads still match.
                        assert!(go.starts_with("panic:"), "{ctx}");
                        res = encrypt_step(enc.as_ref().unwrap(), &iv, &[], go);
                        assert_eq!(res, "nil", "{ctx}");
                        res = go.to_string();
                    }
                    "newdec" => {
                        dec = Some(GcmFrameDecryptor::new(kp.clone(), trailer(arg)));
                        res = "ok".to_string();
                    }
                    "encdec" => {
                        let mut parts = go.splitn(3, '|');
                        let (go_enc, go_enc_reads, go_dec) = (
                            parts.next().unwrap(),
                            parts.next().unwrap(),
                            parts.next().unwrap(),
                        );
                        let r1 = encrypt_step(enc.as_ref().unwrap(), &iv, &unhex(arg), go_enc);
                        let reads1 = src.take_reads();
                        let frame = unhex(r1.strip_prefix("ok:").unwrap());
                        let got = dec.as_ref().unwrap().decrypt_frame(&frame);
                        check_decrypt(&ctx, &frame, go_dec, &got);
                        res = format!("{r1}|{reads1}|{go_dec}");
                        assert_eq!(reads1.to_string(), go_enc_reads, "{ctx}");
                    }
                    "dec" => {
                        let input = arg_bytes(arg);
                        let got = dec.as_ref().unwrap().decrypt_frame(&input);
                        check_decrypt(&ctx, &input, go, &got);
                        res = go.to_string();
                    }
                    other => panic!("unknown op {other}"),
                }
                assert_eq!(res, go, "{ctx}");
                assert_eq!(src.take_reads().to_string(), go_reads, "reads: {ctx}");
            }
            assert!(iv.0.lock().unwrap().is_empty(), "{name}: unused IVs");
        }
    }

    /// The stale-key race of plan-v2 section 11, spelled out: the index read
    /// sees epoch 2, GetKey sees epoch 3. The full pump text is the track's
    /// and pump's prefixes around this.
    #[test]
    fn stale_race_text() {
        let src = Arc::new(ScriptSource::default());
        src.0.lock().unwrap().standing = Some(answer("first:1"));
        let kp = Arc::new(MusicRoomKeyProvider::new(src.clone(), "srv:voice"));
        let enc = GcmFrameEncryptor::new(kp, Arc::new(OsIv)).unwrap();
        {
            let mut s = src.0.lock().unwrap();
            s.queue.push_back(answer("second:2"));
            s.queue.push_back(answer("third:3"));
            s.standing = Some(answer("third:3"));
        }
        let err = enc.encrypt_frame(&[0xf8, 1]).unwrap_err();
        assert_eq!(
            format!("write sample: frame encryption: {err}"),
            "write sample: frame encryption: get key for index 2: music room key index 2 is stale (current 3)"
        );
        // The next frame recovers with the current key.
        let out = enc.encrypt_frame(&[0xf8, 1]).unwrap();
        assert_eq!(*out.last().unwrap(), 3);
    }

    /// The OS IV source: fresh IVs, and the frames open.
    #[test]
    fn os_iv_round_trip() {
        let key = derive_key("room");
        let cipher = FrameCipher::new(&key);
        let a =
            encrypt_gcm_audio_sample_custom_cipher(&[0xf8, 1, 2, 3], 7, &cipher, &OsIv).unwrap();
        let b =
            encrypt_gcm_audio_sample_custom_cipher(&[0xf8, 1, 2, 3], 7, &cipher, &OsIv).unwrap();
        assert_ne!(iv_of(&a), iv_of(&b));
        assert_eq!(a.len(), 4 + FRAME_OVERHEAD);
        assert_eq!(&a[a.len() - 2..], &[12, 7]);
        for f in [a, b] {
            assert_eq!(
                decrypt_gcm_audio_sample(&f, &key, None).unwrap().unwrap(),
                vec![0xf8, 1, 2, 3]
            );
        }
    }

    /// The real voice service as the key source: a key before shutdown,
    /// then context.Canceled once ShutdownVoiceSessions finalized the
    /// sessions (voice_e2ee.go:17-20, voice_shutdown.go:81), which
    /// prepareMusicFrameEncryptor reports as the Go vector
    /// `prepare-source-error` shapes it.
    #[tokio::test]
    async fn voice_source_fails_after_shutdown_like_go() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .expect("lazy pool");
        let voice = Arc::new(crate::voice::Voice::new(
            pool.clone(),
            [0; 32],
            String::new(),
            String::new(),
            String::new(),
            false,
            crate::audit::Audit::start(pool.clone()),
            crate::admin::applog::AppLog::start(pool),
        ));
        let source = |v: &Arc<crate::voice::Voice>| Some(v.clone() as Arc<dyn MusicRoomKeySource>);
        let (passphrase, epoch) = voice.music_room_key("s:c").expect("a key before shutdown");
        assert_eq!(epoch, 0);
        assert!(!passphrase.is_empty());
        assert!(prepare_music_frame_encryptor(source(&voice), "s:c", Arc::new(OsIv)).is_ok());
        voice.shutdown().await;
        assert_eq!(voice.music_room_key("s:c").unwrap_err(), "context canceled");
        // A room never seen before gets no fresh key either.
        assert_eq!(
            voice.music_room_key("s:other").unwrap_err(),
            "context canceled"
        );
        let Err(err) = prepare_music_frame_encryptor(source(&voice), "s:c", Arc::new(OsIv)) else {
            panic!("prepare must fail after shutdown");
        };
        assert_eq!(
            err,
            "prepare music room E2EE key: music room key: context canceled"
        );
        assert_eq!(
            prepare_music_frame_encryptor(None, "s:c", Arc::new(OsIv))
                .err()
                .as_deref(),
            Some("music room E2EE key source is unavailable")
        );
    }
}
