//! Checks the certificate of an FTPS server.

use std::sync::{Arc, Mutex, OnceLock};

use tokio_rustls::rustls;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::crypto::{self, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

use crate::error::CertificateProblem;
use crate::trust::{Trust, Verdict};
use crate::{Error, Result};

/// Where the verifier leaves the exact reason, which TLS itself only passes on as text.
pub(crate) type Reason = Arc<Mutex<Option<Error>>>;

#[derive(Clone)]
pub(crate) struct Checker {
    pub host: String,
    pub port: u16,
    pub trust: Arc<Trust>,
    pub reason: Reason,
    provider: Arc<CryptoProvider>,
    /// `None` if this computer has no certificate authorities at all. Then nothing is trusted by itself.
    authorities: Option<Arc<WebPkiServerVerifier>>,
}

impl std::fmt::Debug for Checker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Checker")
    }
}

impl Checker {
    pub fn new(host: &str, port: u16, trust: Arc<Trust>, extra: &[Vec<u8>]) -> Checker {
        static SYSTEM: OnceLock<RootCertStore> = OnceLock::new();
        let mut roots = SYSTEM
            .get_or_init(|| {
                let mut roots = RootCertStore::empty();
                roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
                roots
            })
            .clone();
        roots.add_parsable_certificates(extra.iter().map(|c| CertificateDer::from(c.clone())));
        let provider = Arc::new(crypto::aws_lc_rs::default_provider());
        let authorities = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build().ok();
        Checker { host: host.into(), port, trust, reason: Reason::default(), provider, authorities }
    }

    pub fn config(&self) -> Result<Arc<ClientConfig>> {
        let config = ClientConfig::builder_with_provider(self.provider.clone()).with_safe_default_protocol_versions().map_err(|e| Error::Encryption(e.to_string()))?;
        Ok(Arc::new(config.dangerous().with_custom_certificate_verifier(Arc::new(self.clone())).with_no_client_auth()))
    }
}

impl ServerCertVerifier for Checker {
    fn verify_server_cert(&self, cert: &CertificateDer<'_>, chain: &[CertificateDer<'_>], name: &ServerName<'_>, ocsp: &[u8], now: UnixTime) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let error = match &self.authorities {
            Some(authorities) => match authorities.verify_server_cert(cert, chain, name, ocsp, now) {
                Ok(ok) => return Ok(ok),
                Err(e) => e,
            },
            None => CertificateError::UnknownIssuer.into(),
        };
        // Not vouched for, but maybe the user accepted exactly this one before.
        let fingerprint = fingerprint(cert);
        let left = match self.trust.check_certificate(&self.host, self.port, &fingerprint) {
            Ok(Verdict::Known) => return Ok(ServerCertVerified::assertion()),
            Ok(verdict) => Error::UntrustedCertificate { host: self.host.clone(), port: self.port, fingerprint, reason: problem(&error), changed: verdict == Verdict::Changed },
            Err(e) => e,
        };
        *self.reason.lock().unwrap() = Some(left);
        Err(error)
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

fn problem(error: &rustls::Error) -> CertificateProblem {
    use CertificateError as E;
    match error {
        rustls::Error::InvalidCertificate(E::Expired | E::ExpiredContext { .. }) => CertificateProblem::Expired,
        rustls::Error::InvalidCertificate(E::NotValidForName | E::NotValidForNameContext { .. }) => CertificateProblem::WrongName,
        rustls::Error::InvalidCertificate(E::UnknownIssuer) => CertificateProblem::UnknownIssuer,
        // What webpki says about a certificate that a server has issued to itself.
        rustls::Error::InvalidCertificate(E::Other(e)) if e.to_string().contains("CaUsedAsEndEntity") => CertificateProblem::UnknownIssuer,
        e => CertificateProblem::Other(e.to_string()),
    }
}

/// SHA-256 in the form other programs show it, so that it can be compared: `AB:CD:…`
fn fingerprint(cert: &CertificateDer<'_>) -> String {
    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, cert);
    hash.as_ref().iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}
