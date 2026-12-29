//! What a new version is and whether it is ours: the signed manifest, the
//! download and the check of the installer. update_commands.rs decides when.
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::{Client, redirect};
use ring::digest::{Context, SHA512};
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::upstream::is_loopback;
use crate::win::decode_base64;

/// The address in package.json, and the folder of the Tauri releases in it.
/// The Electron versions never look there; see implementation/desktop-move.md.
pub const ADDRESS: &str =
    "https://huggingface.co/datasets/infinayazilim/hichat-releases/resolve/main/desktop/";
const MANIFEST: &str = "update.json";
/// A signature for another program of the same owner is not one for this.
const APP: &str = "net.hichat.app";
const BUILT_IN_KEY: &str = include_str!("../update-key.pub");
const MAX_MANIFEST: usize = 64 * 1024;
const MAX_INSTALLER: u64 = 1024 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const CONNECT_LIMIT: Duration = Duration::from_secs(30);
/// Without a single byte, not for the whole download.
const SILENCE_LIMIT: Duration = Duration::from_secs(60);
/// Others may read the file, not write, replace or delete it.
const FILE_SHARE_READ: u32 = 1;

pub const NO_KEY: &str = "This build has no update key, so it cannot install updates.";

#[derive(Clone)]
pub struct Key(Vec<u8>);

impl Key {
    /// None when no key is configured.
    pub fn parse(text: &str) -> Result<Option<Self>, String> {
        let mut lines = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        let Some(line) = lines.next() else {
            return Ok(None);
        };
        match decode_base64(line) {
            Ok(key) if key.len() == 32 && lines.next().is_none() => Ok(Some(Self(key))),
            _ => Err("The update key of this build is not valid.".into()),
        }
    }

    pub fn built_in() -> Result<Option<Self>, String> {
        Self::parse(BUILT_IN_KEY)
    }
}

#[derive(Deserialize)]
struct Envelope {
    manifest: String,
    signature: String,
}

#[derive(Deserialize)]
struct Manifest {
    v: u32,
    app: String,
    version: String,
    file: String,
    size: u64,
    sha512: String,
}

/// A release whose signature has been checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: Version,
    file: String,
    pub size: u64,
    sha512: Vec<u8>,
}

impl Release {
    /// Nothing in the text is looked at before its signature is.
    pub fn open(bytes: &[u8], key: &Key) -> Result<Self, String> {
        let unusable = |_| "The update information is not readable.".to_owned();
        let envelope: Envelope = serde_json::from_slice(bytes).map_err(unusable)?;
        let forged = || "The update information is not signed by HiChat's key.".to_owned();
        let signature = decode_base64(&envelope.signature).map_err(|_| forged())?;
        UnparsedPublicKey::new(&ED25519, &key.0)
            .verify(envelope.manifest.as_bytes(), &signature)
            .map_err(|_| forged())?;
        let manifest: Manifest = serde_json::from_str(&envelope.manifest).map_err(unusable)?;
        let sha512 = decode_base64(&manifest.sha512).unwrap_or_default();
        let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
        let named = manifest.file.ends_with(".exe") && manifest.file.chars().all(plain);
        let sized = (1..=MAX_INSTALLER).contains(&manifest.size);
        if manifest.v != 1 || manifest.app != APP || !named || !sized || sha512.len() != 64 {
            return Err("The update information is not meant for this program.".into());
        }
        Ok(Self {
            version: Version::parse(&manifest.version)
                .map_err(|_| "The update has no valid version.")?,
            file: manifest.file,
            size: manifest.size,
            sha512,
        })
    }

    /// Under its version, so that two releases never share a file.
    fn path(&self, folder: &Path) -> PathBuf {
        folder.join(format!("hichat-setup-{}.exe", self.version))
    }

    /// The installer, if it is this release's to the last byte. Nobody can
    /// change it as long as the answer is held.
    pub fn hold(&self, folder: &Path) -> Result<Installer, String> {
        let path = self.path(folder);
        let changed = || "The downloaded update is damaged or was changed.".to_owned();
        let mut file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .map_err(|_| changed())?;
        let mut hash = Context::new(&SHA512);
        let mut size = 0;
        let mut buffer = vec![0; 1024 * 1024];
        loop {
            match file.read(&mut buffer).map_err(|_| changed())? {
                0 => break,
                read => {
                    size += read as u64;
                    hash.update(&buffer[..read]);
                }
            }
        }
        if size != self.size || hash.finish().as_ref() != self.sha512 {
            return Err(changed());
        }
        Ok(Installer { path, _file: file })
    }
}

/// A checked installer that is held open against changes.
pub struct Installer {
    pub path: PathBuf,
    _file: File,
}

#[derive(Clone, Copy)]
pub struct Progress {
    pub transferred: u64,
    pub total: u64,
}

/// Where releases come from.
pub struct Feed {
    client: Client,
    base: Url,
    key: Key,
    folder: PathBuf,
}

/// Encrypted all the way. A test run gets to this computer and no further.
fn allowed(url: &Url, only_loopback: bool) -> bool {
    if only_loopback {
        is_loopback(url)
    } else {
        url.scheme() == "https"
    }
}

impl Feed {
    pub fn new(
        address: &str,
        key: Key,
        folder: PathBuf,
        only_loopback: bool,
    ) -> Result<Self, String> {
        let base = Url::parse(address).map_err(|e| e.to_string())?;
        if !allowed(&base, only_loopback) {
            return Err("The update address is not allowed.".into());
        }
        let redirects = redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > MAX_REDIRECTS || !allowed(attempt.url(), only_loopback) {
                attempt.error("redirect not allowed")
            } else {
                attempt.follow()
            }
        });
        let client = Client::builder()
            .redirect(redirects)
            .connect_timeout(CONNECT_LIMIT)
            .read_timeout(SILENCE_LIMIT)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            base,
            key,
            folder,
        })
    }

    async fn get(&self, file: &str) -> Result<reqwest::Response, String> {
        let url = self.base.join(file).map_err(|e| e.to_string())?;
        let answer = self
            .client
            .get(url)
            .header("cache-control", "no-cache")
            .send()
            .await
            .and_then(reqwest::Response::error_for_status);
        answer.map_err(|e| unreachable_text(&e))
    }

    pub async fn latest(&self) -> Result<Release, String> {
        let mut answer = self.get(MANIFEST).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(|e| unreachable_text(&e))? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_MANIFEST {
                return Err("The update information is too long.".into());
            }
        }
        Release::open(&bytes, &self.key)
    }

    /// Checked before it gets its final name; one that is there already is
    /// checked and kept.
    pub async fn download(
        &self,
        release: &Release,
        mut report: impl FnMut(Progress),
    ) -> Result<(), String> {
        let path = release.path(&self.folder);
        if path.is_file() && self.hold(release).await.is_ok() {
            return Ok(());
        }
        let failed = |e: io::Error| format!("The update could not be saved: {}", e.kind());
        tokio::fs::create_dir_all(&self.folder)
            .await
            .map_err(failed)?;
        let part = path.with_extension("part");
        let mut file = tokio::fs::File::create(&part).await.map_err(failed)?;
        let mut answer = self.get(&release.file).await?;
        let mut hash = Context::new(&SHA512);
        let mut transferred = 0;
        while let Some(chunk) = answer.chunk().await.map_err(|e| unreachable_text(&e))? {
            transferred += chunk.len() as u64;
            if transferred > release.size {
                break;
            }
            hash.update(&chunk);
            file.write_all(&chunk).await.map_err(failed)?;
            report(Progress {
                transferred,
                total: release.size,
            });
        }
        // sync_all alone would not report a failed write.
        file.flush().await.map_err(failed)?;
        file.sync_all().await.map_err(failed)?;
        // Closed for certain, which a tokio file does not promise when dropped.
        drop(file.into_std().await);
        if transferred != release.size || hash.finish().as_ref() != release.sha512 {
            let _ = tokio::fs::remove_file(&part).await;
            return Err("The downloaded update is not the one HiChat signed.".into());
        }
        tokio::fs::rename(&part, &path).await.map_err(failed)
    }

    /// Off the async threads: it reads the whole file.
    pub async fn hold(&self, release: &Release) -> Result<Installer, String> {
        let (release, folder) = (release.clone(), self.folder.clone());
        let held = tokio::task::spawn_blocking(move || release.hold(&folder)).await;
        held.map_err(|e| e.to_string())?
    }

    /// Removes installers of versions that this program is or has passed.
    pub fn tidy(&self, keep: Option<&Release>) {
        let keep = keep.map(|release| release.path(&self.folder));
        for entry in fs::read_dir(&self.folder).into_iter().flatten().flatten() {
            if Some(entry.path()) != keep {
                // One that is still running stays until the next time.
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Without the address: a redirect can carry a signed one.
fn unreachable_text(error: &reqwest::Error) -> String {
    match error.status() {
        Some(status) => format!("The update server answered {}.", status.as_u16()),
        None if error.is_redirect() => "The update server sent us to a wrong address.".into(),
        None => "The update server could not be reached.".into(),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::files::test_dir;
    use ring::digest::digest;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::{Value, json};
    use windows::Win32::Security::Cryptography::{
        CRYPT_STRING, CRYPT_STRING_BASE64, CRYPT_STRING_NOCRLF, CryptBinaryToStringW,
    };
    use windows_core::PWSTR;

    fn base64(bytes: &[u8]) -> String {
        let flags = CRYPT_STRING(CRYPT_STRING_BASE64.0 | CRYPT_STRING_NOCRLF);
        let mut units = vec![0; bytes.len() * 2 + 8];
        let mut length = u32::try_from(units.len()).expect("small");
        // SAFETY: `units` has `length` units.
        let done = unsafe {
            CryptBinaryToStringW(bytes, flags, Some(PWSTR(units.as_mut_ptr())), &mut length)
        };
        assert!(done.as_bool());
        String::from_utf16(&units[..length as usize]).expect("ascii")
    }

    fn key() -> (Ed25519KeyPair, Key) {
        let document = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new());
        let pair = Ed25519KeyPair::from_pkcs8(document.expect("key").as_ref()).expect("key");
        let public = Key(pair.public_key().as_ref().to_vec());
        (pair, public)
    }

    fn manifest(bytes: &[u8]) -> Value {
        json!({
            "v": 1, "app": APP, "version": "3.0.0", "file": "hichat-setup.exe",
            "size": bytes.len(), "sha512": base64(digest(&SHA512, bytes).as_ref()),
        })
    }

    fn signed(pair: &Ed25519KeyPair, manifest: &str) -> Vec<u8> {
        let signature = base64(pair.sign(manifest.as_bytes()).as_ref());
        json!({ "manifest": manifest, "signature": signature })
            .to_string()
            .into_bytes()
    }

    #[test]
    fn the_address_is_the_one_in_package_json() {
        let package: Value =
            serde_json::from_str(include_str!("../../../package.json")).expect("json");
        let address = package["build"]["publish"]["url"].as_str().expect("url");
        assert_eq!(ADDRESS, format!("{address}desktop/"));
        assert_eq!(package["build"]["appId"], APP);
    }

    #[test]
    fn a_key_is_one_line_of_32_bytes() {
        assert!(Key::parse("# only words\n\n").expect("valid").is_none());
        let line = base64(&[7; 32]);
        let text = format!("# words\n{line}\n");
        assert_eq!(Key::parse(&text).expect("valid").expect("key").0, [7; 32]);
        assert!(Key::parse(&format!("{line}\n{line}")).is_err());
        assert!(Key::parse(&base64(&[7; 31])).is_err());
        assert!(Key::built_in().is_ok());
    }

    #[test]
    fn only_a_signed_manifest_for_this_program_counts() {
        let (pair, public) = key();
        let good = manifest(b"installer");
        let release = Release::open(&signed(&pair, &good.to_string()), &public).expect("good");
        assert_eq!(release.version, Version::new(3, 0, 0));

        let refused = |bytes: &[u8]| Release::open(bytes, &public).expect_err("refused");
        let (stranger, _) = key();
        assert!(refused(&signed(&stranger, &good.to_string())).contains("not signed"));
        // The version is raised after signing.
        let mut envelope: Value =
            serde_json::from_slice(&signed(&pair, &good.to_string())).expect("json");
        envelope["manifest"] = json!(good.to_string().replace("3.0.0", "9.0.0"));
        assert!(refused(envelope.to_string().as_bytes()).contains("not signed"));
        for (name, value) in [
            ("v", json!(2)),
            ("app", json!("net.other")),
            ("version", json!("new")),
            ("file", json!("../hichat-setup.exe")),
            ("file", json!("https://evil/x.exe")),
            ("file", json!("setup.cmd")),
            ("size", json!(0)),
            ("size", json!(MAX_INSTALLER + 1)),
            ("sha512", json!("AAAA")),
        ] {
            let mut bad = good.clone();
            bad[name] = value;
            refused(&signed(&pair, &bad.to_string()));
        }
        refused(b"<html>");
    }

    #[test]
    fn a_changed_installer_is_not_run() {
        let folder = test_dir("update");
        let (pair, public) = key();
        let bytes = signed(&pair, &manifest(b"installer").to_string());
        let release = Release::open(&bytes, &public).expect("good");
        let path = release.path(&folder);
        assert!(release.hold(&folder).is_err(), "no file");
        for wrong in [b"Installer".as_slice(), b"installer and more", b""] {
            fs::write(&path, wrong).expect("write");
            assert!(release.hold(&folder).is_err());
        }
        fs::write(&path, b"installer").expect("write");
        let held = release.hold(&folder).expect("good");
        // Between the check and the start nobody can put another in its place.
        assert!(fs::write(&path, b"other").is_err());
        assert!(fs::remove_file(&path).is_err());
        assert_eq!(fs::read(&held.path).expect("readable"), b"installer");
        drop(held);
        fs::remove_dir_all(folder).expect("clean");
    }

    #[test]
    fn only_encrypted_addresses_and_only_this_computer_in_a_test() {
        crate::relay::install_tls_provider();
        let feed = |address: &str, test| {
            Feed::new(address, Key(vec![0; 32]), PathBuf::new(), test).is_ok()
        };
        assert!(feed(ADDRESS, false));
        assert!(!feed("http://huggingface.co/", false));
        assert!(!feed(ADDRESS, true));
        assert!(feed("http://127.0.0.1:1/", true));
    }
}
