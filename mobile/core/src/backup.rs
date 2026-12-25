//! Key backups under the recovery password: made and opened here, so the
//! private keys never pass through JavaScript. The same format as
//! client/src/crypto/keyBackup.ts.
use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use hichat_client_core::ratchet::{Key, KeyPair, Session};
use hichat_client_core::sender_key::SenderKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::records::{Records, Result, name, random};
use crate::vault::{self, IDENTITY, SIGNING, SignedPrekey, Trust, now, prekey_name, signed_name};

const VERSION: u32 = 1;
/// How many read iterations of a sender key the web client remembers.
const REPLAY_WINDOW: usize = 1024;

/// The key for a backup, from the recovery password. Takes about a second, so
/// it is work for a background thread, apart from the vault.
pub fn derive_key(password: &str, salt: &str, algorithm: &str) -> Result<Value> {
    let rounds = match algorithm.strip_prefix("aes-256-gcm") {
        // Backups from before the number was part of the name.
        Some("") => 1_000_000,
        Some(rest) => rest
            .strip_prefix("+pbkdf2-")
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|digits| digits.parse().ok())
            // The server names it: neither too weak nor endless.
            .filter(|rounds| (600_000..=10_000_000).contains(rounds))
            .ok_or("backup_algorithm_unsupported")?,
        None => return Err("backup_algorithm_unsupported".into()),
    };
    let salt = B64.decode(salt).map_err(|_| "backup_damaged")?;
    let key = Zeroizing::new(pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(
        password.as_bytes(),
        &salt,
        rounds,
    ));
    Ok(json!(B64.encode(key.as_slice())))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contents {
    version: u32,
    identity: Pair,
    signing: SigningPair,
    registration: Registration,
    signed_pre_keys: Vec<SignedPreKey>,
    /// Early backups have none.
    #[serde(default)]
    pre_keys: Vec<PreKey>,
    sessions: Vec<StoredSession>,
    sender_keys: Vec<StoredSenderKey>,
    trusted_identities: Vec<Trust>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_prekey_id: Option<u32>,
    #[serde(default)]
    message_cache: Vec<Message>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pair {
    #[serde(with = "plain")]
    public_key: Key,
    #[serde(with = "plain")]
    private_key: Key,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SigningPair {
    #[serde(with = "plain")]
    public_key: Key,
    #[serde(serialize_with = "plain::serialize", deserialize_with = "plain::seed")]
    private_key: Key,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    registration_id: u32,
    device_id: String,
    user_id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignedPreKey {
    id: u32,
    #[serde(flatten)]
    pair: Pair,
    signature: String,
    created_at: u64,
}

#[derive(Serialize, Deserialize)]
struct PreKey {
    id: u32,
    #[serde(flatten)]
    pair: Pair,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSession {
    user_id: String,
    device_id: String,
    /// JSON in JSON.
    state: Zeroizing<String>,
    created_at: u64,
    updated_at: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSenderKey {
    channel_id: String,
    sender_user_id: String,
    sender_device_id: String,
    distribution_id: String,
    #[serde(with = "plain")]
    chain_key: Key,
    /// Missing, or empty in older backups, when the device never had it. The
    /// chain key must not stand in for it: older messages would open wrongly.
    #[serde(
        default,
        with = "plain::optional",
        skip_serializing_if = "Option::is_none"
    )]
    initial_chain_key: Option<Key>,
    #[serde(with = "plain")]
    public_signing_key: Key,
    iteration: u32,
    created_at: u64,
    #[serde(default)]
    seen_iterations: Value,
    #[serde(default)]
    replay_floor: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    message_id: String,
    channel_id: String,
    dm_channel_id: Option<String>,
    content: String,
    timestamp: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    encrypted_source_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_keys: Option<Value>,
}

/// A key as plain base64.
mod plain {
    use super::{B64, Engine, Key, Zeroizing};
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn serialize<S: Serializer>(key: &Key, to: S) -> Result<S::Ok, S::Error> {
        Zeroizing::new(B64.encode(key.bytes())).serialize(to)
    }

    fn bytes<E: Error>(text: &str) -> Result<Zeroizing<Vec<u8>>, E> {
        B64.decode(text).map(Zeroizing::new).map_err(E::custom)
    }

    fn key<E: Error>(bytes: &[u8]) -> Result<Key, E> {
        let bytes = bytes.try_into().map_err(|_| E::custom("key length"))?;
        Ok(Key::new(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Key, D::Error> {
        key(&bytes(&Zeroizing::<String>::deserialize(from)?)?)
    }

    /// Also the long form of a signing key: the seed, then the public key.
    pub fn seed<'de, D: Deserializer<'de>>(from: D) -> Result<Key, D::Error> {
        let bytes = bytes(&Zeroizing::<String>::deserialize(from)?)?;
        key(if bytes.len() == 64 {
            &bytes[..32]
        } else {
            &bytes
        })
    }

    pub mod optional {
        use super::{Deserialize, Deserializer, Key, Serializer, Zeroizing, bytes, key};

        pub fn serialize<S: Serializer>(value: &Option<Key>, to: S) -> Result<S::Ok, S::Error> {
            match value {
                Some(key) => super::serialize(key, to),
                None => to.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Key>, D::Error> {
            let text = Zeroizing::<String>::deserialize(from)?;
            if text.is_empty() {
                return Ok(None);
            }
            key(&bytes(&text)?).map(Some)
        }
    }
}

fn cipher(key: &str) -> Result<Aes256Gcm> {
    let key = Zeroizing::new(B64.decode(key).map_err(|_| "invalid_request")?);
    Aes256Gcm::new_from_slice(&key).map_err(|_| "invalid_request".into())
}

pub fn create(records: &Records, owner: &str, key: &str) -> Result<Value> {
    let contents = Zeroizing::new(
        serde_json::to_vec(&collect(records, owner)?).map_err(|_| "backup_not_made")?,
    );
    let nonce: [u8; 12] = random()?;
    let sealed = cipher(key)?
        .encrypt(Nonce::from_slice(&nonce), contents.as_slice())
        .map_err(|_| "backup_not_made")?;
    Ok(json!({ "encryptedData": B64.encode(sealed), "nonce": B64.encode(nonce) }))
}

fn collect(records: &Records, owner: &str) -> Result<Contents> {
    let registration: Registration = records
        .get(&vault::entry("registration", "primary")?)?
        .ok_or("identity_missing")?;
    if registration.user_id != owner {
        return Err("backup_of_another_account".into());
    }
    let pair = |at| -> Result<Pair> {
        Ok(records
            .get::<KeyPair>(at)?
            .ok_or("identity_missing")?
            .into())
    };
    let signing = pair(SIGNING)?;

    let mut pre_keys = Vec::new();
    for at in records.names("prekey\0")? {
        let id = last(&at).parse().map_err(|_| "vault_record_damaged")?;
        pre_keys.extend(records.get::<KeyPair>(&at)?.map(|found| PreKey {
            id,
            pair: found.into(),
        }));
    }
    let mut sessions = Vec::new();
    for at in records.names("session\0")? {
        let parts: Vec<&str> = at.split('\0').collect();
        let (Some(state), [_, user, device]) = (records.get::<Session>(&at)?, parts.as_slice())
        else {
            return Err("vault_record_damaged".into());
        };
        sessions.push(StoredSession {
            user_id: (*user).to_owned(),
            device_id: (*device).to_owned(),
            state: Zeroizing::new(serde_json::to_string(&state).map_err(|_| "backup_not_made")?),
            created_at: now(),
            updated_at: now(),
        });
    }

    Ok(Contents {
        version: VERSION,
        identity: pair(IDENTITY)?,
        signing: SigningPair {
            public_key: signing.public_key,
            private_key: signing.private_key,
        },
        registration,
        signed_pre_keys: records
            .all::<SignedPrekey>("signedPrekey\0")?
            .into_iter()
            .map(|found| SignedPreKey {
                id: found.id,
                pair: found.pair.into(),
                signature: found.signature,
                created_at: found.created_at,
            })
            .collect(),
        pre_keys,
        sessions,
        sender_keys: records
            .all::<SenderKey>("senderKey\0")?
            .into_iter()
            .map(|found| StoredSenderKey {
                channel_id: found.channel_id,
                sender_user_id: found.sender_user_id,
                sender_device_id: found.sender_device_id,
                distribution_id: found.distribution_id,
                chain_key: found.chain_key,
                initial_chain_key: found.initial_chain_key,
                public_signing_key: found.public_signing_key,
                iteration: found.iteration,
                created_at: found.created_at,
                seen_iterations: json!(found.seen_iterations.unwrap_or_default()),
                replay_floor: json!(found.replay_floor.unwrap_or(0)),
            })
            .collect(),
        trusted_identities: records.all("trust\0")?,
        next_prekey_id: records.get(&vault::entry("metadata", "nextPrekeyId")?)?,
        message_cache: records.all(&vault::entry("messages", "")?)?,
    })
}

/// Replaces this account's keys with those of the backup, all or none. What
/// was already read here stays readable.
pub fn restore(
    records: &mut Records,
    owner: &str,
    key: &str,
    nonce: &str,
    data: &str,
) -> Result<Value> {
    let nonce = B64.decode(nonce).map_err(|_| "backup_damaged")?;
    if nonce.len() != 12 {
        return Err("backup_damaged".into());
    }
    let data = B64.decode(data).map_err(|_| "backup_damaged")?;
    let opened = cipher(key)?
        .decrypt(Nonce::from_slice(&nonce), data.as_slice())
        .map(Zeroizing::new)
        .map_err(|_| "backup_password_wrong")?;
    let contents: Contents = serde_json::from_slice(&opened).map_err(|_| "backup_damaged")?;
    if contents.version != VERSION {
        return Err("backup_damaged".into());
    }
    if contents.registration.user_id != owner {
        return Err("backup_of_another_account".into());
    }

    let messages = vault::entry("messages", "")?;
    for at in records.names("")? {
        if at != "format" && !at.starts_with(&messages) {
            records.remove(&at)?;
        }
    }
    write(records, contents)?;
    Ok(Value::Null)
}

fn write(records: &mut Records, contents: Contents) -> Result<()> {
    records.put(IDENTITY, &KeyPair::from(contents.identity))?;
    let signing = KeyPair {
        public_key: contents.signing.public_key,
        private_key: contents.signing.private_key,
    };
    records.put(SIGNING, &signing)?;

    let registration = contents.registration;
    let entries = [
        ("self_fanout_reset", json!(true)),
        ("deviceId", json!(registration.device_id)),
    ];
    for (key, value) in entries {
        records.put(&vault::entry("metadata", key)?, &value)?;
    }
    if let Some(next) = contents.next_prekey_id.filter(|next| *next > 0) {
        records.put(&vault::entry("metadata", "nextPrekeyId")?, &next)?;
    }
    records.put(
        &vault::entry("registration", "primary")?,
        &json!({
            "registrationId": registration.registration_id,
            "deviceId": registration.device_id,
            "userId": registration.user_id,
            "createdAt": now(),
        }),
    )?;

    for found in contents.signed_pre_keys {
        let kept = SignedPrekey {
            id: found.id,
            pair: found.pair.into(),
            signature: found.signature,
            created_at: found.created_at,
        };
        records.put(&signed_name(kept.id)?, &kept)?;
    }
    for found in contents.pre_keys {
        records.put(&prekey_name(found.id)?, &KeyPair::from(found.pair))?;
    }
    for found in contents.sessions {
        let state: Session = serde_json::from_str(&found.state).map_err(|_| "backup_damaged")?;
        let at = name(&["session", &found.user_id, &found.device_id])?;
        records.put(&at, &state)?;
    }
    for found in contents.sender_keys {
        let (seen, floor) = replay_window(&found.seen_iterations, &found.replay_floor);
        let at = name(&[
            "senderKey",
            &found.channel_id,
            &found.sender_user_id,
            &found.sender_device_id,
        ])?;
        let kept = SenderKey {
            channel_id: found.channel_id,
            sender_user_id: found.sender_user_id,
            sender_device_id: found.sender_device_id,
            distribution_id: found.distribution_id,
            chain_key: found.chain_key,
            initial_chain_key: found.initial_chain_key,
            public_signing_key: found.public_signing_key,
            iteration: found.iteration,
            created_at: found.created_at,
            // As in the web client: the next message goes out under a new key.
            protocol_version: None,
            recipient_fingerprint: None,
            seen_iterations: Some(seen),
            replay_floor: Some(floor),
        };
        records.put(&at, &kept)?;
    }
    for found in contents.trusted_identities {
        records.put(&name(&["trust", &found.user_id, &found.device_id])?, &found)?;
    }
    for found in contents.message_cache {
        let at = vault::entry("messages", &found.message_id)?;
        if records.get::<Value>(&at)?.is_none() {
            records.put(&at, &found)?;
        }
    }
    Ok(())
}

/// Sorted and without repeats, whatever the backup holds.
fn replay_window(seen: &Value, floor: &Value) -> (Vec<u32>, u32) {
    let number = |value: &Value| value.as_u64().and_then(|n| u32::try_from(n).ok());
    let mut floor = number(floor).unwrap_or(0);
    let mut seen: Vec<u32> = seen
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(number)
        .collect();
    seen.sort_unstable();
    seen.dedup();
    if let Some(extra) = seen.len().checked_sub(REPLAY_WINDOW).filter(|n| *n > 0) {
        floor = floor.max(seen[extra - 1].saturating_add(1));
        seen.drain(..extra);
    }
    (seen, floor)
}

fn last(at: &str) -> &str {
    at.rsplit('\0').next().unwrap_or_default()
}

impl From<KeyPair> for Pair {
    fn from(pair: KeyPair) -> Self {
        Self {
            public_key: pair.public_key,
            private_key: pair.private_key,
        }
    }
}

impl From<Pair> for KeyPair {
    fn from(pair: Pair) -> Self {
        Self {
            public_key: pair.public_key,
            private_key: pair.private_key,
        }
    }
}
