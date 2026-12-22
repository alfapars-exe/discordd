//! What pgx does for a connection and sqlx has no option for. The patched
//! sqlx-core (vendor/README.md) calls the functions `install` gives it.

use rustls::client::ResolvesClientCert;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;
use std::sync::Arc;

/// Before the first connection; `pgconfig::connect_options` does it, and
/// every connection has its options from there.
pub fn install() {
    let _ = sqlx::__rt::CLIENT_AUTH.set(client_auth);
}

// -------------------------------------------------------- client certificate

/// The client certificate as crypto/tls sends it.
#[derive(Debug)]
struct ClientCertificate {
    key: Arc<CertifiedKey>,
    issuers: Vec<Vec<u8>>,
}

fn client_auth(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<Arc<dyn ResolvesClientCert>, rustls::Error> {
    let issuers = chain
        .iter()
        .filter_map(|c| issuer(c).map(<[u8]>::to_vec))
        .collect();
    #[allow(deprecated)] // the provider sqlx itself uses
    let provider = rustls::crypto::ring::default_provider();
    let key = Arc::new(CertifiedKey::from_der(chain, key, &provider)?);
    Ok(Arc::new(ClientCertificate { key, issuers }))
}

impl ResolvesClientCert for ClientCertificate {
    /// CertificateRequestInfo.SupportsCertificate (Go 1.27.5,
    /// crypto/tls/common.go:1571): not to a server that names the
    /// authorities it accepts when no certificate of the chain has one of
    /// them as its issuer. rustls looks at the signature schemes itself.
    fn resolve(
        &self,
        accepted: &[&[u8]],
        _: &[rustls::SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        let supported =
            accepted.is_empty() || self.issuers.iter().any(|i| accepted.contains(&&i[..]));
        supported.then(|| self.key.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// The issuer name of a certificate, as DER.
fn issuer(cert: &[u8]) -> Option<&[u8]> {
    const VERSION: u8 = 0xa0;
    let (_, certificate, _) = der_element(cert)?;
    let (_, mut fields, _) = der_element(certificate)?;
    if fields.first() == Some(&VERSION) {
        fields = der_element(fields)?.2;
    }
    let after_serial = der_element(fields)?.2;
    let after_algorithm = der_element(after_serial)?.2;
    Some(der_element(after_algorithm)?.0)
}

/// The first element of `der` whole, its contents, and what follows it.
fn der_element(der: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let first = usize::from(*der.get(1)?);
    let (length, header) = if first < 0x80 {
        (first, 2)
    } else {
        let header = 2 + (first & 0x7f);
        let bytes = der.get(2..header).filter(|b| b.len() <= 4)?;
        (
            bytes.iter().fold(0, |n, &b| n << 8 | usize::from(b)),
            header,
        )
    };
    let end = header.checked_add(length)?;
    Some((der.get(..end)?, &der[header..end], &der[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_issuer_of_a_certificate() {
        // SEQUENCE { SEQUENCE { [0] version, serial, algorithm, issuer, .. } }
        let v3 = [
            0x30, 17, 0x30, 15, 0xa0, 3, 2, 1, 2, 2, 1, 9, 0x30, 0, 0x30, 1, 7, 0x30, 0,
        ];
        assert_eq!(issuer(&v3), Some(&[0x30, 1, 7][..]));
        let v1 = [0x30, 10, 0x30, 8, 2, 1, 9, 0x30, 0, 0x30, 1, 7];
        assert_eq!(issuer(&v1), Some(&[0x30, 1, 7][..]));
        assert_eq!(issuer(&v1[..11]), None);
        assert_eq!(issuer(&[]), None);
        // The long forms of a length.
        let long = [&[4, 0x82, 1, 0][..], &[5; 256], &[6]].concat();
        let (whole, contents, rest) = der_element(&long).unwrap();
        assert_eq!((whole.len(), contents.len(), rest), (260, 256, &[6][..]));
        assert_eq!(der_element(&[4, 0x89, 1, 1, 1, 1, 1, 1, 1, 1, 1]), None);
    }
}
