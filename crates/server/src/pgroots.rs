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
use x509_parser::prelude::{
    FromDer, GeneralName, ParsedExtension, X509Certificate, X509Extension, X509Version,
};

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
            if parse(root).is_some_and(|c| root == end_entity || may_sign(&c, now)) {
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

/// Whether ParseCertificate reads this certificate at all: the pool skips
/// one it does not, and a file with no other is not a configuration.
pub fn readable(cert: &[u8]) -> bool {
    parse(cert).is_some()
}

/// The certificate, unless parseCertificate (parser.go) or x509-parser
/// refuses it. Go's refusals here are those x509-parser does not have; some
/// rare ones are missing (parity-notes/w13-pg-pem.md).
fn parse(cert: &[u8]) -> Option<X509Certificate<'_>> {
    let (rest, cert) = X509Certificate::from_der(cert).ok()?;
    let known = rest.is_empty()
        && cert.version().0 <= 2
        && cert.raw_serial().first().is_some_and(|b| b & 0x80 == 0)
        && cert.signature_algorithm == cert.tbs_certificate.signature;
    // Go reads the extensions of version 3 only.
    let extensions = cert.version() != X509Version::V3
        || cert.extensions_map().is_ok() && cert.extensions().iter().all(readable_extension);
    (known && extensions).then_some(cert)
}

/// subjectKeyIdentifier, authorityKeyIdentifier and authorityInfoAccess must
/// not be critical, and the three that decide below must be readable.
fn readable_extension(e: &X509Extension) -> bool {
    const ACCESS: &[u8] = &[0x2b, 6, 1, 5, 5, 7, 1, 1];
    let unread = matches!(e.parsed_extension(), ParsedExtension::ParseError { .. });
    match e.oid.as_bytes() {
        [0x55, 0x1d, 14 | 35] | ACCESS => !e.critical,
        [0x55, 0x1d, 15 | 19 | 37] => !unread,
        _ => true,
    }
}

/// UnhandledCriticalExtensions: whether processExtensions leaves this one
/// unhandled, which spoils the certificate if it is critical. It knows most
/// of 2.5.29, but not an alternative name or a name constraint of another
/// kind than these four.
fn unhandled(e: &X509Extension) -> bool {
    let four = |name: &GeneralName| {
        matches!(
            name,
            GeneralName::RFC822Name(_)
                | GeneralName::DNSName(_)
                | GeneralName::URI(_)
                | GeneralName::IPAddress(_)
        )
    };
    match (e.oid.as_bytes(), e.parsed_extension()) {
        ([0x55, 0x1d, 17], ParsedExtension::SubjectAlternativeName(names)) => {
            !names.general_names.iter().any(four)
        }
        ([0x55, 0x1d, 30], ParsedExtension::NameConstraints(limits)) => {
            let all = [&limits.permitted_subtrees, &limits.excluded_subtrees];
            !all.into_iter().flatten().flatten().all(|t| four(&t.base))
        }
        ([0x55, 0x1d, last], _) => !matches!(last, 15 | 19 | 31..=33 | 36 | 37 | 54),
        _ => true,
    }
}

/// Whether Go lets this certificate of the pool sign for a server at `now`.
fn may_sign(cert: &X509Certificate, now: UnixTime) -> bool {
    // isValid: both ends belong to the validity.
    let (validity, now) = (cert.validity(), i128::from(now.as_secs()));
    if now < i128::from(validity.not_before.timestamp())
        || now > i128::from(validity.not_after.timestamp())
    {
        return false;
    }
    // Only version 3 has any.
    if cert.version() != X509Version::V3 {
        return true;
    }
    if cert.extensions().iter().any(|e| e.critical && unhandled(e)) {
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
