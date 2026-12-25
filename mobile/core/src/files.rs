//! Attachments: a file in, a file out. Their bytes never pass through
//! JavaScript. The same format as client/src/crypto/fileEncryption.ts.
use std::fs;
use std::io::Read;

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::backup;
use crate::records::{Result, random};

/// The web client refuses larger files too; everything is held in memory.
const LIMIT: u64 = 64 * 1024 * 1024;
const TAG: u64 = 16;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum Request {
    /// Encrypts with a new key, which the answer holds for the message.
    SealFile { source: String, target: String },
    /// Writes the target only if it is the file that was sent.
    OpenFile {
        source: String,
        target: String,
        key: String,
        iv: String,
        digest: String,
    },
    DeriveBackupKey {
        password: Zeroizing<String>,
        salt: String,
        algorithm: String,
    },
}

pub fn work(request: &str) -> Result<Value> {
    match serde_json::from_str(request).map_err(|_| "invalid_request")? {
        Request::DeriveBackupKey {
            password,
            salt,
            algorithm,
        } => backup::derive_key(&password, &salt, &algorithm),
        Request::SealFile { source, target } => {
            let mut bytes = read(&source, LIMIT)?;
            let size = bytes.len();
            let digest = hex(&bytes);
            let key = Zeroizing::new(random::<32>()?);
            let iv: [u8; 12] = random()?;
            Aes256Gcm::new((&*key).into())
                .encrypt_in_place(Nonce::from_slice(&iv), b"", &mut *bytes)
                .map_err(|_| "file_encryption_failed")?;
            fs::write(&target, &*bytes).map_err(|_| "file_not_written")?;
            Ok(json!({
                "key": B64.encode(key.as_slice()),
                "iv": B64.encode(iv),
                "size": size,
                "digest": digest,
            }))
        }
        Request::OpenFile {
            source,
            target,
            key,
            iv,
            digest,
        } => {
            let key = Zeroizing::new(B64.decode(key).map_err(|_| "invalid_file_key")?);
            let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| "invalid_file_key")?;
            let iv = B64.decode(iv).map_err(|_| "invalid_file_key")?;
            if iv.len() != 12 {
                return Err("invalid_file_key".into());
            }
            let mut bytes = read(&source, LIMIT + TAG)?;
            cipher
                .decrypt_in_place(Nonce::from_slice(&iv), b"", &mut *bytes)
                .map_err(|_| "file_damaged")?;
            if hex(&bytes) != digest {
                return Err("file_damaged".into());
            }
            fs::write(&target, &*bytes).map_err(|_| "file_not_written")?;
            Ok(json!({ "size": bytes.len() }))
        }
    }
}

fn read(path: &str, limit: u64) -> Result<Zeroizing<Vec<u8>>> {
    let file = fs::File::open(path).map_err(|_| "file_not_readable")?;
    let size = file.metadata().map_err(|_| "file_not_readable")?.len();
    if size > limit {
        return Err("file_too_large".into());
    }
    // Room for the tag, so that no copy of the content is left behind.
    let mut bytes = Zeroizing::new(Vec::with_capacity((size + TAG + 1) as usize));
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "file_not_readable")?;
    if bytes.len() as u64 > limit {
        return Err("file_too_large".into());
    }
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let folder =
                std::env::temp_dir().join(format!("hichat-files-{name}-{}", std::process::id()));
            fs::create_dir_all(&folder).expect("a folder");
            Self(folder)
        }
        fn path(&self, name: &str) -> String {
            self.0.join(name).to_str().expect("text").to_owned()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn seal(folder: &Folder, content: &[u8]) -> Value {
        fs::write(folder.path("plain"), content).expect("written");
        let request = json!({
            "op": "sealFile", "source": folder.path("plain"), "target": folder.path("sealed"),
        });
        work(&request.to_string()).expect("sealed")
    }

    fn open(folder: &Folder, sealed: &Value) -> Result<Value> {
        let request = json!({
            "op": "openFile", "source": folder.path("sealed"), "target": folder.path("opened"),
            "key": sealed["key"], "iv": sealed["iv"], "digest": sealed["digest"],
        });
        work(&request.to_string())
    }

    #[test]
    fn a_file_comes_back_as_it_was() {
        let folder = Folder::new("back");
        for content in [&b""[..], b"merhaba", &[7; 100_000]] {
            let sealed = seal(&folder, content);
            assert_eq!(sealed["size"], content.len());
            let bytes = fs::read(folder.path("sealed")).expect("there");
            assert_eq!(bytes.len(), content.len() + 16);
            assert!(content.is_empty() || !bytes.starts_with(content));
            open(&folder, &sealed).expect("opened");
            assert_eq!(fs::read(folder.path("opened")).expect("there"), content);
        }
    }

    #[test]
    fn a_changed_file_is_not_written() {
        let folder = Folder::new("changed");
        let mut sealed = seal(&folder, b"merhaba");
        sealed["digest"] = json!("00");
        assert_eq!(open(&folder, &sealed), Err("file_damaged".into()));
        let sealed = seal(&folder, b"merhaba");
        let mut bytes = fs::read(folder.path("sealed")).expect("there");
        bytes[0] ^= 1;
        fs::write(folder.path("sealed"), bytes).expect("written");
        assert_eq!(open(&folder, &sealed), Err("file_damaged".into()));
        assert!(!PathBuf::from(folder.path("opened")).exists());
    }

    #[test]
    fn a_file_over_the_limit_is_refused() {
        let folder = Folder::new("limit");
        let file = fs::File::create(folder.path("plain")).expect("a file");
        file.set_len(LIMIT + 1).expect("a size");
        let request = json!({
            "op": "sealFile", "source": folder.path("plain"), "target": folder.path("sealed"),
        });
        assert_eq!(work(&request.to_string()), Err("file_too_large".into()));
    }
}
