//! Named JSON records in one database file, each sealed with the vault key.
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use redb::{ReadableTable, Table, TableDefinition};
use serde::{Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

pub type Result<T> = std::result::Result<T, String>;

const TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("records");

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| "random_unavailable")?;
    Ok(bytes)
}

fn storage(error: impl std::fmt::Display) -> String {
    format!("vault_storage: {error}")
}

/// A record's name from its parts. Ids come from the server, so one that
/// contains the separator must not be able to name another record.
pub fn name(parts: &[&str]) -> Result<String> {
    if parts.iter().any(|p| p.len() > 512 || p.contains('\0')) {
        return Err("invalid_record_name".into());
    }
    Ok(parts.join("\0"))
}

pub struct Database {
    file: redb::Database,
    cipher: Aes256Gcm,
}

impl Database {
    pub fn open(path: &str, key: &[u8; 32]) -> Result<Self> {
        Ok(Self {
            file: redb::Database::create(path).map_err(storage)?,
            cipher: Aes256Gcm::new(key.into()),
        })
    }

    /// Runs one operation. What it wrote is on disk before this returns, and
    /// after an error none of it is.
    pub fn run<T>(&self, operation: impl FnOnce(&mut Records) -> Result<T>) -> Result<T> {
        let transaction = self.file.begin_write().map_err(storage)?;
        let mut records = Records {
            table: transaction.open_table(TABLE).map_err(storage)?,
            cipher: &self.cipher,
            changed: false,
        };
        let result = operation(&mut records);
        let commit = result.is_ok() && records.changed;
        drop(records);
        if commit {
            transaction.commit().map_err(storage)?;
        } else {
            transaction.abort().map_err(storage)?;
        }
        result
    }
}

pub struct Records<'a> {
    table: Table<'a, &'static str, &'static [u8]>,
    cipher: &'a Aes256Gcm,
    changed: bool,
}

impl Records<'_> {
    pub fn get<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let Some(found) = self.table.get(name).map_err(storage)? else {
            return Ok(None);
        };
        let sealed = found.value();
        if sealed.len() < 28 {
            return Err("vault_record_damaged".into());
        }
        // The name is authenticated: records cannot be swapped in the file.
        let payload = Payload {
            msg: &sealed[12..],
            aad: name.as_bytes(),
        };
        let plain = self
            .cipher
            .decrypt(Nonce::from_slice(&sealed[..12]), payload)
            .map_err(|_| "vault_record_damaged")?;
        serde_json::from_slice(&Zeroizing::new(plain))
            .map(Some)
            .map_err(|_| "vault_record_damaged".into())
    }

    pub fn put(&mut self, name: &str, value: &impl Serialize) -> Result<()> {
        let plain = Zeroizing::new(serde_json::to_vec(value).map_err(storage)?);
        let nonce = random::<12>()?;
        let payload = Payload {
            msg: &plain,
            aad: name.as_bytes(),
        };
        let mut sealed = nonce.to_vec();
        sealed.extend(
            self.cipher
                .encrypt(Nonce::from_slice(&nonce), payload)
                .map_err(|_| "vault_seal_failed")?,
        );
        self.table
            .insert(name, sealed.as_slice())
            .map_err(storage)?;
        self.changed = true;
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> Result<()> {
        if self.table.remove(name).map_err(storage)?.is_some() {
            self.changed = true;
        }
        Ok(())
    }

    /// The names that start with the prefix, in order.
    pub fn names(&self, prefix: &str) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for row in self.table.range(prefix..).map_err(storage)? {
            let (name, _) = row.map_err(storage)?;
            if !name.value().starts_with(prefix) {
                break;
            }
            names.push(name.value().to_owned());
        }
        Ok(names)
    }

    pub fn remove_all(&mut self, prefix: &str) -> Result<()> {
        for name in self.names(prefix)? {
            self.remove(&name)?;
        }
        Ok(())
    }

    pub fn all<T: DeserializeOwned>(&self, prefix: &str) -> Result<Vec<T>> {
        let mut found = Vec::new();
        for name in self.names(prefix)? {
            found.extend(self.get(&name)?);
        }
        Ok(found)
    }
}
