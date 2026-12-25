//! One account's keys and what can be done with them.
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ed25519_dalek::{Signer, SigningKey};
use hichat_client_core::ratchet::{self, Key, KeyPair, Session, key};
use hichat_client_core::sender_key::{self, SenderKey};
use hichat_client_core::x3dh::{self, Bundle, PreKeyInfo, pair};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::backup;
use crate::records::{Database, Records, Result, name, random};

pub const IDENTITY: &str = "identity";
pub const SIGNING: &str = "signing";
/// How many one-time prekeys the web client makes for a new device.
const FIRST_PREKEYS: u32 = 100;
const DISTRIBUTION_VERSION: u32 = 2;
const ROTATION_MESSAGES: u32 = 100;
const ROTATION_MS: u64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Deserialize)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Request {
    /// Makes a new device's keys. Answers with the public parts.
    Generate,
    MorePrekeys {
        start: u32,
        count: u32,
    },
    RotateSignedPrekey {
        id: u32,
    },
    SignedPrekeys,
    DeleteSignedPrekey {
        id: u32,
    },
    /// This device's public keys, or null.
    Identity,

    StartSession {
        user: String,
        device: String,
        bundle: Bundle,
    },
    Encrypt {
        user: String,
        device: String,
        text: String,
    },
    Decrypt {
        user: String,
        device: String,
        wire: ratchet::Wire,
    },
    HasSession {
        user: String,
        device: String,
    },
    DeleteSession {
        user: String,
        device: String,
    },
    /// Of one user, or all of them.
    DeleteSessions {
        user: Option<String>,
    },

    CreateDistribution {
        channel: String,
        user: String,
        device: String,
        fingerprint: Option<String>,
    },
    InstallDistribution {
        channel: String,
        user: String,
        device: String,
        distribution: Distribution,
    },
    EncryptGroup {
        channel: String,
        user: String,
        device: String,
        text: String,
    },
    DecryptGroup {
        channel: String,
        user: String,
        device: String,
        message: sender_key::Wire,
        /// Read again: keeps the replay window as it is.
        history: bool,
    },
    /// A sender key without its secrets, or null.
    SenderKey {
        channel: String,
        user: String,
        device: String,
    },
    /// The next message must go out under a new distribution.
    ForgetRecipients {
        channel: String,
        user: String,
        device: String,
    },
    DeleteSenderKeys {
        channel: String,
    },

    /// Of one user, or all of them.
    Trusted {
        user: Option<String>,
    },
    SetVerified {
        user: String,
        device: String,
        verified: bool,
    },

    /// This account's keys, sealed with a key from `deriveBackupKey`.
    CreateBackup {
        owner: String,
        key: String,
    },
    RestoreBackup {
        owner: String,
        key: String,
        nonce: String,
        data: String,
    },

    Get {
        store: String,
        key: String,
    },
    Put {
        store: String,
        entries: Vec<(String, Value)>,
    },
    Delete {
        store: String,
        key: String,
    },
    /// The entries whose keys start with the prefix.
    Entries {
        store: String,
        prefix: String,
    },
    /// Removes everything, then writes these entries.
    Clear {
        store: String,
        entries: Vec<(String, Value)>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Distribution {
    distribution_id: String,
    chain_key: String,
    public_signing_key: String,
    iteration: u32,
    version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedPrekey {
    pub id: u32,
    pub pair: KeyPair,
    pub signature: String,
    pub created_at: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trust {
    pub user_id: String,
    pub device_id: String,
    identity_key: String,
    first_seen: u64,
    verified: bool,
}

pub struct Vault {
    database: Database,
}

impl Vault {
    pub fn open(path: &str, key: &[u8; 32]) -> Result<Self> {
        let database = Database::open(path, key)?;
        // Fails now rather than at the first message when the key is not the
        // one this file was written with.
        database.run(|records| match records.get::<String>("format")? {
            Some(format) if format == "1" => Ok(()),
            Some(_) => Err("vault_format_unknown".into()),
            None if records.names("")?.is_empty() => records.put("format", &"1"),
            None => Err("vault_record_damaged".into()),
        })?;
        Ok(Self { database })
    }

    pub fn call(&self, request: &str) -> Result<Value> {
        // Request texts are not echoed: they hold messages.
        let request: Request = serde_json::from_str(request).map_err(|_| "invalid_request")?;
        self.database.run(|records| answer(records, request))
    }
}

fn answer(records: &mut Records, request: Request) -> Result<Value> {
    match request {
        Request::Generate => generate(records),
        Request::MorePrekeys { start, count } => Ok(json!(more_prekeys(records, start, count)?)),
        Request::RotateSignedPrekey { id } => signed_prekey(records, id),
        Request::SignedPrekeys => {
            let keys = records.all::<SignedPrekey>("signedPrekey\0")?;
            Ok(keys.iter().map(public_prekey).collect())
        }
        Request::DeleteSignedPrekey { id } => done(records.remove(&signed_name(id)?)),
        Request::Identity => {
            let Some(identity) = records.get::<KeyPair>(IDENTITY)? else {
                return Ok(Value::Null);
            };
            let signing = records.get::<KeyPair>(SIGNING)?;
            Ok(json!({
                "identityKey": text(&identity.public_key),
                "signingKey": signing.map(|s| text(&s.public_key)),
            }))
        }

        Request::StartSession {
            user,
            device,
            bundle,
        } => start_session(records, &user, &device, &bundle),
        Request::Encrypt {
            user,
            device,
            text: plain,
        } => {
            let at = name(&["session", &user, &device])?;
            let session: Session = records.get(&at)?.ok_or("session_missing")?;
            let (next, mut wire) = ratchet::encrypt(&session, plain.as_bytes(), random()?)?;
            let first = name(&["prekeyInfo", &user, &device])?;
            if let Some(info) = records.get::<PreKeyInfo>(&first)? {
                wire.r#type = 3;
                wire.pre_key_info = Some(info);
                records.remove(&first)?;
            }
            records.put(&at, &next)?;
            Ok(json!(wire))
        }
        Request::Decrypt { user, device, wire } => decrypt(records, &user, &device, wire),
        Request::HasSession { user, device } => Ok(json!(
            records
                .get::<Session>(&name(&["session", &user, &device])?)?
                .is_some()
        )),
        Request::DeleteSession { user, device } => {
            done(records.remove(&name(&["session", &user, &device])?))
        }
        Request::DeleteSessions { user } => {
            done(records.remove_all(&of_user("session", user.as_deref())?))
        }

        Request::CreateDistribution {
            channel,
            user,
            device,
            fingerprint,
        } => {
            let chain_key = Key::new(random()?);
            let seed = Key::new(random()?);
            let signing = SigningKey::from_bytes(seed.bytes());
            let id: [u8; 16] = random()?;
            let made = SenderKey {
                channel_id: channel.clone(),
                sender_user_id: user.clone(),
                sender_device_id: device.clone(),
                distribution_id: id.iter().map(|byte| format!("{byte:02x}")).collect(),
                initial_chain_key: Some(chain_key.clone()),
                chain_key,
                public_signing_key: Key::new(signing.verifying_key().to_bytes()),
                iteration: 0,
                created_at: now(),
                protocol_version: Some(DISTRIBUTION_VERSION),
                recipient_fingerprint: fingerprint,
                seen_iterations: None,
                replay_floor: None,
            };
            records.put(&name(&["senderKey", &channel, &user, &device])?, &made)?;
            records.put(&name(&["senderSeed", &channel, &user, &device])?, &seed)?;
            // Sealed for each recipient device by the caller's next request.
            Ok(json!(Distribution {
                distribution_id: made.distribution_id.clone(),
                chain_key: text(&made.chain_key),
                public_signing_key: text(&made.public_signing_key),
                iteration: 0,
                version: DISTRIBUTION_VERSION,
            }))
        }
        Request::InstallDistribution {
            channel,
            user,
            device,
            distribution,
        } => {
            let at = name(&["senderKey", &channel, &user, &device])?;
            let chain_key = key(&distribution.chain_key)?;
            if let Some(mut known) = records.get::<SenderKey>(&at)?
                && known.distribution_id == distribution.distribution_id
            {
                // The same one again must not reset what was already read.
                if known.initial_chain_key.is_none() {
                    known.initial_chain_key = Some(chain_key);
                    records.put(&at, &known)?;
                }
                return Ok(Value::Null);
            }
            let installed = SenderKey {
                channel_id: channel,
                sender_user_id: user,
                sender_device_id: device,
                distribution_id: distribution.distribution_id,
                initial_chain_key: Some(chain_key.clone()),
                chain_key,
                public_signing_key: key(&distribution.public_signing_key)?,
                iteration: distribution.iteration,
                created_at: now(),
                protocol_version: Some(DISTRIBUTION_VERSION),
                recipient_fingerprint: None,
                seen_iterations: None,
                replay_floor: None,
            };
            done(records.put(&at, &installed))
        }
        Request::EncryptGroup {
            channel,
            user,
            device,
            text,
        } => {
            let at = name(&["senderKey", &channel, &user, &device])?;
            let state: SenderKey = records.get(&at)?.ok_or("sender_key_missing")?;
            let seed: Key = records
                .get(&name(&["senderSeed", &channel, &user, &device])?)?
                .ok_or("sender_signing_key_missing")?;
            let (next, wire) =
                sender_key::encrypt(&state, &seed, text.as_bytes(), random()?, now())?;
            records.put(&at, &next)?;
            Ok(json!(wire))
        }
        Request::DecryptGroup {
            channel,
            user,
            device,
            message,
            history,
        } => {
            let at = name(&["senderKey", &channel, &user, &device])?;
            let state: SenderKey = records.get(&at)?.ok_or("sender_key_missing")?;
            if history {
                return Ok(json!(plain(&sender_key::decrypt_history(
                    &state, &message
                )?)));
            }
            let (next, opened) = sender_key::decrypt(&state, &message)?;
            records.put(&at, &next)?;
            Ok(json!(plain(&opened)))
        }
        Request::SenderKey {
            channel,
            user,
            device,
        } => {
            let Some(found) =
                records.get::<SenderKey>(&name(&["senderKey", &channel, &user, &device])?)?
            else {
                return Ok(Value::Null);
            };
            let seed = name(&["senderSeed", &channel, &user, &device])?;
            Ok(json!({
                "distributionId": found.distribution_id,
                "iteration": found.iteration,
                "createdAt": found.created_at,
                "protocolVersion": found.protocol_version,
                "recipientFingerprint": found.recipient_fingerprint,
                "publicSigningKey": text(&found.public_signing_key),
                "hasAnchor": found.initial_chain_key.is_some(),
                "canSend": found.protocol_version == Some(DISTRIBUTION_VERSION)
                    && found.iteration < ROTATION_MESSAGES
                    && now().saturating_sub(found.created_at) <= ROTATION_MS
                    && records.get::<Key>(&seed)?.is_some(),
            }))
        }
        Request::ForgetRecipients {
            channel,
            user,
            device,
        } => {
            let at = name(&["senderKey", &channel, &user, &device])?;
            if let Some(mut found) = records.get::<SenderKey>(&at)? {
                found.recipient_fingerprint = None;
                records.put(&at, &found)?;
            }
            Ok(Value::Null)
        }
        Request::DeleteSenderKeys { channel } => {
            records.remove_all(&name(&["senderKey", &channel, ""])?)?;
            done(records.remove_all(&name(&["senderSeed", &channel, ""])?))
        }

        Request::Trusted { user } => Ok(json!(
            records.all::<Trust>(&of_user("trust", user.as_deref())?)?
        )),
        Request::SetVerified {
            user,
            device,
            verified,
        } => {
            let at = name(&["trust", &user, &device])?;
            let Some(mut trust) = records.get::<Trust>(&at)? else {
                return Ok(json!(false));
            };
            trust.verified = verified;
            records.put(&at, &trust)?;
            Ok(json!(true))
        }

        Request::CreateBackup { owner, key } => backup::create(records, &owner, &key),
        Request::RestoreBackup {
            owner,
            key,
            nonce,
            data,
        } => backup::restore(records, &owner, &key, &nonce, &data),

        Request::Get { store, key } => {
            Ok(records.get(&entry(&store, &key)?)?.unwrap_or(Value::Null))
        }
        Request::Put { store, entries } => done(put(records, &store, entries)),
        Request::Delete { store, key } => done(records.remove(&entry(&store, &key)?)),
        Request::Entries { store, prefix } => {
            let start = entry(&store, "")?;
            let mut found = Vec::new();
            for at in records.names(&entry(&store, &prefix)?)? {
                let value: Option<Value> = records.get(&at)?;
                found.push(json!([at[start.len()..], value]));
            }
            Ok(json!(found))
        }
        Request::Clear { store, entries } => {
            records.remove_all("")?;
            records.put("format", &"1")?;
            done(put(records, &store, entries))
        }
    }
}

fn done(result: Result<()>) -> Result<Value> {
    result.map(|()| Value::Null)
}

/// Where the app's own records are, apart from every key above.
pub fn entry(store: &str, key: &str) -> Result<String> {
    if store.is_empty() {
        return Err("invalid_record_name".into());
    }
    name(&["app", store, key])
}

fn put(records: &mut Records, store: &str, entries: Vec<(String, Value)>) -> Result<()> {
    for (key, value) in entries {
        records.put(&entry(store, &key)?, &value)?;
    }
    Ok(())
}

fn of_user(kind: &str, user: Option<&str>) -> Result<String> {
    match user {
        Some(user) => name(&[kind, user, ""]),
        None => name(&[kind, ""]),
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

fn text(key: &Key) -> String {
    B64.encode(key.bytes())
}

fn plain(bytes: &Zeroizing<Vec<u8>>) -> String {
    // As the web client's TextDecoder: a byte order mark is not text.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

fn new_pair() -> Result<KeyPair> {
    Ok(pair(*Zeroizing::new(random()?)))
}

pub fn signed_name(id: u32) -> Result<String> {
    name(&["signedPrekey", &format!("{id:010}")])
}

pub fn prekey_name(id: u32) -> Result<String> {
    name(&["prekey", &format!("{id:010}")])
}

fn public_prekey(key: &SignedPrekey) -> Value {
    json!({
        "id": key.id,
        "publicKey": text(&key.pair.public_key),
        "signature": key.signature,
        "createdAt": key.created_at,
    })
}

fn generate(records: &mut Records) -> Result<Value> {
    let identity = new_pair()?;
    let seed = Key::new(random()?);
    let signing = KeyPair {
        public_key: Key::new(
            SigningKey::from_bytes(seed.bytes())
                .verifying_key()
                .to_bytes(),
        ),
        private_key: seed,
    };
    records.put(IDENTITY, &identity)?;
    records.put(SIGNING, &signing)?;
    let signed = signed_prekey(records, 1)?;
    Ok(json!({
        "identityPublicKey": text(&identity.public_key),
        "signingPublicKey": text(&signing.public_key),
        "signedPreKey": signed,
        "oneTimePreKeys": more_prekeys(records, 1, FIRST_PREKEYS)?,
        "registrationId": u16::from_le_bytes(random()?),
    }))
}

fn signed_prekey(records: &mut Records, id: u32) -> Result<Value> {
    let signing: KeyPair = records.get(SIGNING)?.ok_or("signing_key_missing")?;
    let made = new_pair()?;
    let signature =
        SigningKey::from_bytes(signing.private_key.bytes()).sign(made.public_key.bytes());
    let made = SignedPrekey {
        id,
        pair: made,
        signature: B64.encode(signature.to_bytes()),
        created_at: now(),
    };
    records.put(&signed_name(id)?, &made)?;
    Ok(public_prekey(&made))
}

fn more_prekeys(records: &mut Records, start: u32, count: u32) -> Result<Vec<Value>> {
    let end = start.checked_add(count).filter(|_| count <= 1000);
    let mut public = Vec::new();
    for id in start..end.ok_or("invalid_prekey_range")? {
        let made = new_pair()?;
        records.put(&prekey_name(id)?, &made)?;
        public.push(json!({ "id": id, "publicKey": text(&made.public_key) }));
    }
    Ok(public)
}

/// Remembers a device's identity key. Answers with the earlier one if it
/// changed: the user is warned, and the new one starts out unverified.
fn trust(
    records: &mut Records,
    user: &str,
    device: &str,
    identity: &str,
) -> Result<Option<String>> {
    let at = name(&["trust", user, device])?;
    let known = records.get::<Trust>(&at)?;
    let previous = known
        .as_ref()
        .filter(|trust| trust.identity_key != identity)
        .map(|trust| trust.identity_key.clone());
    let trust = Trust {
        user_id: user.to_owned(),
        device_id: device.to_owned(),
        identity_key: identity.to_owned(),
        first_seen: known.as_ref().map_or_else(now, |trust| trust.first_seen),
        verified: previous.is_none() && known.is_some_and(|trust| trust.verified),
    };
    records.put(&at, &trust)?;
    Ok(previous)
}

fn start_session(
    records: &mut Records,
    user: &str,
    device: &str,
    bundle: &Bundle,
) -> Result<Value> {
    let identity: KeyPair = records.get(IDENTITY)?.ok_or("identity_missing")?;
    let registration: Option<Value> = records.get(&entry("registration", "primary")?)?;
    let registration_id = registration
        .and_then(|data| data["registrationId"].as_u64())
        .and_then(|id| u32::try_from(id).ok())
        .unwrap_or(0);
    let private = Zeroizing::new(random()?);
    let (session, info) = x3dh::initiate(&identity, registration_id, bundle, *private)?;
    let previous = trust(records, user, device, &bundle.identity_key)?;
    records.put(&name(&["prekeyInfo", user, device])?, &info)?;
    records.put(&name(&["session", user, device])?, &session)?;
    Ok(json!({ "previousIdentity": previous }))
}

fn decrypt(
    records: &mut Records,
    user: &str,
    device: &str,
    mut wire: ratchet::Wire,
) -> Result<Value> {
    let at = name(&["session", user, device])?;
    let private = Zeroizing::new(random()?);
    let mut previous = None;
    let (next, opened) = if let (3, Some(info)) = (wire.r#type, &wire.pre_key_info) {
        // Always a new session, as in the web client: a device's copy of its
        // own messages comes this way each time.
        let identity: KeyPair = records.get(IDENTITY)?.ok_or("identity_missing")?;
        let signed: SignedPrekey = records
            .get(&signed_name(info.signed_prekey_id)?)?
            .ok_or("signed_prekey_missing")?;
        let one_time: Option<KeyPair> = match info.one_time_prekey_id {
            Some(id) => records.get(&prekey_name(id)?)?,
            None => None,
        };
        let opened =
            x3dh::open_initial(&identity, &signed.pair, one_time.as_ref(), &wire, *private)?;
        // Only a message that opened may change whom this device trusts.
        previous = trust(records, user, device, &info.identity_key)?;
        opened
    } else {
        wire.r#type = 2;
        let session: Session = records.get(&at)?.ok_or("session_missing")?;
        ratchet::decrypt(&session, &wire, *private)?
    };
    records.put(&at, &next)?;
    Ok(json!({ "text": plain(&opened), "previousIdentity": previous }))
}
