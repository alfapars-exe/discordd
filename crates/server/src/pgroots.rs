//! The certificate of the database server, checked as Go checks it: which
//! certificates of sslrootcert may vouch for it. webpki takes a name and a
//! key from a trusted certificate and looks at nothing else; crypto/x509
//! (Go 1.27.5, verify.go, x509.go) holds them to the rules below. The path
//! itself, the host name and the signatures stay webpki's.

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, Error, RootCertStore, SignatureScheme};
use std::sync::Arc;
use x509_parser::prelude::{FromDer, X509Certificate, X509Version};

/// What sqlx's handshake checks the server's certificate with when the
/// configuration gives a CA (vendor/README.md).
pub fn server_auth(roots: Vec<CertificateDer<'static>>) -> Arc<dyn ServerCertVerifier> {
    #[allow(deprecated)] // the provider sqlx itself uses
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(Authorities { roots, provider })
}

#[derive(Debug)]
struct Authorities {
    roots: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Authorities {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let mut store = RootCertStore::empty();
        for root in &self.roots {
            // Verify: a server certificate that is itself in the pool needs
            // no authority, so the rules for one do not apply to it.
            if root == end_entity || may_sign(root, now) {
                let _ = store.add(root.clone());
            }
        }
        if store.is_empty() {
            return Err(CertificateError::UnknownIssuer.into());
        }
        WebPkiServerVerifier::builder_with_provider(Arc::new(store), self.provider.clone())
            .build()
            .map_err(|e| Error::General(e.to_string()))?
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The extensions processExtensions knows, all under 2.5.29. A critical one
/// it does not know spoils the certificate (isValid), and so does a critical
/// subjectKeyIdentifier (14), which it refuses to parse.
const KNOWN: &[u8] = &[15, 17, 19, 30, 31, 32, 33, 35, 36, 37, 54];

/// Whether Go lets this certificate of the pool sign for a server at `now`.
/// One the parser cannot read does not: its limits are not known.
fn may_sign(root: &[u8], now: UnixTime) -> bool {
    let Ok(([], cert)) = X509Certificate::from_der(root) else {
        return false;
    };
    // isValid: both ends belong to the validity.
    let (validity, now) = (cert.validity(), i128::from(now.as_secs()));
    if now < i128::from(validity.not_before.timestamp())
        || now > i128::from(validity.not_after.timestamp())
    {
        return false;
    }
    // Go reads the extensions of version 3 only.
    if cert.version() != X509Version::V3 {
        return true;
    }
    let known = |oid: &[u8]| matches!(oid, [0x55, 0x1d, last] if KNOWN.contains(last));
    if cert
        .extensions()
        .iter()
        .any(|e| e.critical && !known(e.oid.as_bytes()))
    {
        return false;
    }
    // CheckSignatureFrom. It says itself that a keyUsage without any bit is
    // as good as none.
    let ca = matches!(cert.basic_constraints(), Ok(Some(b)) if b.value.ca);
    let signs = match cert.key_usage() {
        Ok(usage) => usage.is_none_or(|u| u.value.flags == 0 || u.value.key_cert_sign()),
        Err(_) => false,
    };
    // checkChainForKeyUsage, for ExtKeyUsageServerAuth. An empty list
    // excludes nothing, a list of unknown usages does.
    let serves = match cert.extended_key_usage() {
        Ok(None) => true,
        Ok(Some(e)) => {
            let e = e.value;
            let others = e.client_auth
                || e.code_signing
                || e.email_protection
                || e.time_stamping
                || e.ocsp_signing
                || !e.other.is_empty();
            e.any || e.server_auth || !others
        }
        Err(_) => false,
    };
    ca && signs && serves
}
