//! The listener's key ring: 256 slots, a frame's last byte says which one.
//!
//! The room key is only in the slot the server named, so a frame decrypts
//! only if the bot used that key id and derived the same key. A second,
//! separate store keeps every key ever given, for the per-packet record: a
//! frame that arrives just before its key is told apart from a wrong one
//! later, and is never played.

use crate::lk::e2ee::{FrameCipher, KeyProvider, decrypt_gcm_audio_sample_custom_cipher};
pub use crate::lk::e2ee::{FrameKey, GcmFrameDecryptor, GcmFrameEncryptor, OsIv, derive_key};
use std::sync::{Mutex, MutexGuard};

/// What a slot holds when it must not decrypt the room's audio.
pub const NOT_THE_KEY: &str = "not the room key";

struct Slots {
    ring: Vec<Option<FrameKey>>,
    current: u32,
    /// (slot, cipher) of every room key given, newest last.
    given: Vec<(u8, FrameCipher)>,
}

pub struct KeyRing(Mutex<Slots>);

fn slot(index: u32) -> usize {
    index as usize % 256
}

impl KeyRing {
    /// `key` in the slot of `index`; slot 0 gets `other` unless it is that
    /// slot.
    pub fn new(other: FrameKey, key: FrameKey, index: u32) -> KeyRing {
        let mut ring = vec![None; 256];
        ring[0] = Some(other);
        let r = KeyRing(Mutex::new(Slots {
            ring,
            current: index,
            given: Vec::new(),
        }));
        r.set(key, index, &[], other);
        r
    }

    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A rotated key; the slots of `clear` get `other` and decrypt nothing
    /// any more.
    pub fn set(&self, key: FrameKey, index: u32, clear: &[u32], other: FrameKey) {
        let mut s = self.slots();
        s.ring[slot(index)] = Some(key);
        s.current = index;
        s.given.push((slot(index) as u8, FrameCipher::new(&key)));
        for old in clear {
            if slot(*old) != slot(index) {
                s.ring[slot(*old)] = Some(other);
            }
        }
    }

    pub fn holds(&self, kid: u8) -> bool {
        self.slots().ring[usize::from(kid)].is_some()
    }

    /// A frame with any key ever given for its kid: for the record only.
    pub fn open_for_record(&self, frame: &[u8]) -> Option<Vec<u8>> {
        let kid = *frame.last()?;
        self.slots()
            .given
            .iter()
            .rev()
            .filter(|(k, _)| *k == kid)
            .find_map(|(_, c)| decrypt_gcm_audio_sample_custom_cipher(frame, None, c).ok()?)
    }
}

impl KeyProvider for KeyRing {
    fn get_key(&self, index: u32) -> Result<FrameKey, String> {
        self.slots().ring[slot(index)].ok_or_else(|| "no key in this slot".to_string())
    }

    fn current_key_index(&self) -> u32 {
        self.slots().current
    }
}
