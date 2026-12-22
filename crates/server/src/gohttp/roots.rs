//! The certificate roots of an outbound TLS connection, as crypto/x509's
//! SystemCertPool finds them in Go 1.27.5 (root.go, root_linux.go):
//!
//! - `SSL_CERT_FILE` names the bundle file, `SSL_CERT_DIR` the directories
//!   (separated like PATH); either one, when set, is honoured on every
//!   platform.
//! - Without them, Linux reads the first bundle that exists of Go's list
//!   (Debian's `/etc/ssl/certs/ca-certificates.crt` first) and every file of
//!   `/etc/ssl/certs` and `/etc/pki/tls/certs`.
//! - Without them on Windows and macOS Go asks the platform verifier. This
//!   crate links no platform verifier, so there it falls back to the Mozilla
//!   set in webpki-roots (development machines only; the production image is
//!   Debian).
//!
//! A system without any readable root leaves the pool empty, and every
//! handshake then fails, as it does in Go.

use rustls::pki_types::CertificateDer;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

const CERT_FILES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

const CERT_DIRECTORIES: &[&str] = &["/etc/ssl/certs", "/etc/pki/tls/certs"];

/// CertPool.AppendCertsFromPEM: every `CERTIFICATE` block without headers.
pub fn certs_from_pem(data: &[u8]) -> Vec<CertificateDer<'static>> {
    use base64::Engine;
    const BEGIN: &str = "-----BEGIN ";
    const TAIL: &str = "-----";
    let text = String::from_utf8_lossy(data);
    let mut out = Vec::new();
    let mut lines = text.lines().map(str::trim_end);
    while let Some(line) = lines.next() {
        let Some(kind) = line
            .trim_start()
            .strip_prefix(BEGIN)
            .and_then(|r| r.strip_suffix(TAIL))
        else {
            continue;
        };
        let end = format!("-----END {kind}-----");
        let mut b64 = String::new();
        let mut headers = false;
        let mut closed = false;
        for body in lines.by_ref() {
            let body = body.trim();
            if body == end {
                closed = true;
                break;
            }
            if body.contains(':') {
                headers = true;
                continue;
            }
            b64.push_str(body);
        }
        if !closed || kind != "CERTIFICATE" || headers {
            continue;
        }
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) {
            out.push(CertificateDer::from(der));
        }
    }
    out
}

/// loadOnDiskRoots: the certificates of the bundle file and directories.
fn on_disk(
    cert_file: &str,
    cert_dir: &str,
    files: &[&str],
    dirs: &[&str],
) -> Vec<CertificateDer<'static>> {
    let mut out = Vec::new();
    let files: Vec<PathBuf> = if cert_file.is_empty() {
        files.iter().map(PathBuf::from).collect()
    } else {
        vec![PathBuf::from(cert_file)]
    };
    for file in files {
        if let Ok(data) = std::fs::read(&file) {
            out.extend(certs_from_pem(&data));
            break;
        }
    }
    let dirs: Vec<PathBuf> = if cert_dir.is_empty() {
        dirs.iter().map(PathBuf::from).collect()
    } else {
        std::env::split_paths(cert_dir).collect()
    };
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        names.sort();
        for path in names {
            if points_within(&path) {
                continue;
            }
            if let Ok(data) = std::fs::read(&path) {
                out.extend(certs_from_pem(&data));
            }
        }
    }
    out
}

/// readUniqueDirectoryEntries: a symlink to a file of the same directory is
/// skipped (it would add the same certificate twice).
fn points_within(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    match std::fs::read_link(path) {
        Ok(target) => !target.to_string_lossy().contains('/'),
        Err(_) => false,
    }
}

fn load() -> rustls::RootCertStore {
    let file = std::env::var("SSL_CERT_FILE").unwrap_or_default();
    let dir = std::env::var("SSL_CERT_DIR").unwrap_or_default();
    let mut store = rustls::RootCertStore::empty();
    let platform_store = cfg!(any(windows, target_os = "macos", target_os = "ios"));
    if platform_store && file.is_empty() && dir.is_empty() {
        store.roots = webpki_roots::TLS_SERVER_ROOTS.to_vec();
        return store;
    }
    let (files, dirs): (&[&str], &[&str]) = if platform_store {
        (&[], &[])
    } else {
        (CERT_FILES, CERT_DIRECTORIES)
    };
    // A certificate webpki cannot use as a trust anchor is skipped, as Go
    // skips one it cannot parse.
    store.add_parsable_certificates(on_disk(&file, &dir, files, dirs));
    store
}

/// The process's root pool, loaded once (x509's systemRoots).
pub fn system() -> Arc<rustls::RootCertStore> {
    static ROOTS: OnceLock<Arc<rustls::RootCertStore>> = OnceLock::new();
    ROOTS.get_or_init(|| Arc::new(load())).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pem_blocks() {
        let pem = b"junk\n-----BEGIN CERTIFICATE-----\nAQID\nBAU=\n-----END CERTIFICATE-----\n-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n-----BEGIN CERTIFICATE-----\nProc-Type: 4\n\nAAAA\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\n!!\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nBgc=\n";
        let certs = certs_from_pem(pem);
        assert_eq!(certs.len(), 1);
        assert_eq!(certs[0].as_ref(), &[1, 2, 3, 4, 5]);
    }

    #[test]
    fn bundle_file_and_directories() {
        let dir = std::env::temp_dir().join(format!("hichat-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("d1")).unwrap();
        let block =
            |b: &str| format!("-----BEGIN CERTIFICATE-----\n{b}\n-----END CERTIFICATE-----\n");
        std::fs::write(dir.join("bundle.pem"), block("AQ==") + &block("Ag==")).unwrap();
        std::fs::write(dir.join("d1").join("a.pem"), block("Aw==")).unwrap();
        std::fs::write(dir.join("d1").join("b.txt"), "not a certificate").unwrap();
        let file = dir.join("bundle.pem");
        let got = on_disk(
            file.to_str().unwrap(),
            dir.join("d1").to_str().unwrap(),
            &[],
            &[],
        );
        let bytes: Vec<&[u8]> = got.iter().map(|c| c.as_ref()).collect();
        assert_eq!(bytes, vec![&[1u8][..], &[2], &[3]]);
        // Without SSL_CERT_FILE the first existing file of the list is read.
        let missing = dir.join("missing.pem");
        let got = on_disk(
            "",
            "",
            &[missing.to_str().unwrap(), file.to_str().unwrap()],
            &[],
        );
        assert_eq!(got.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
