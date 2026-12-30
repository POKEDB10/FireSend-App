//! Certificates. One signed by an authority this PC trusts is fine; any other (a NAS that signed its own) is asked
//! about and pinned like an SSH host key, in the same list ("Known hosts").

use super::{RemoteError, Result};
use crate::app_db::{self, canonical_host_key_id};
use crate::host_key_policy::{self as policy, ReceivedKey, Verdict};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub const KEY_TYPE: &str = "tls-certificate";

/// `--hostkey` of the command line: any other certificate is refused, also one that an authority vouches for.
pub(super) static WANTED: OnceLock<String> = OnceLock::new();

#[derive(Clone)]
pub struct Tls {
    pub config: ClientConfig,
    /// TLS 1.2 only, for FTPS: see `Ftp::login`.
    pub config12: ClientConfig,
    refused: Arc<Mutex<Option<String>>>,
}

#[derive(Debug)]
struct Verifier {
    signed: Arc<WebPkiServerVerifier>,
    db_path: PathBuf,
    host_id: String,
    wanted: Option<String>,
    refused: Arc<Mutex<Option<String>>>,
}

/// shortcut: ring has no post-quantum key exchange, move to aws-lc-rs when reqwest does (it needs a C compiler and NASM).
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

impl Tls {
    pub fn new(db_path: &Path, host: &str, port: u16) -> Result<Self> {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        Self::with_roots(db_path, host, port, roots)
    }

    fn with_roots(db_path: &Path, host: &str, port: u16, roots: RootCertStore) -> Result<Self> {
        let bad = |err: String| RemoteError::Refused(format!("Could not set up TLS: {err}"));
        let provider = provider();
        let signed = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider)).build().map_err(|err| bad(err.to_string()))?;
        let refused = Arc::new(Mutex::new(None));
        let verifier = Verifier { signed, db_path: db_path.to_owned(), host_id: canonical_host_key_id(host, port), wanted: WANTED.get().cloned(), refused: Arc::clone(&refused) };
        let verifier = Arc::new(verifier);
        let config = |versions| {
            let builder = ClientConfig::builder_with_provider(Arc::clone(&provider)).with_protocol_versions(versions).map_err(|err| bad(err.to_string()))?;
            Ok(builder.dangerous().with_custom_certificate_verifier(Arc::clone(&verifier) as Arc<dyn ServerCertVerifier>).with_no_client_auth())
        };
        Ok(Self { config: config(rustls::DEFAULT_VERSIONS)?, config12: config(&[&rustls::version::TLS12])?, refused })
    }

    /// Why the last certificate was refused; the page shows it as the question whether to trust this server.
    pub fn refusal(&self) -> Option<RemoteError> {
        self.refused.lock().ok()?.take().map(RemoteError::Certificate)
    }
}

impl Verifier {
    /// A certificate no authority vouches for: only the exact one the user said yes to.
    fn pinned(&self, cert: &[u8], why: &Error) -> std::result::Result<(), String> {
        let sha256 = hex::encode(Sha256::digest(cert));
        let received = ReceivedKey { key_type: KEY_TYPE, sha256: &sha256, md5: None };
        let rows = policy::load_pin_rows(&self.db_path, &self.host_id)?;
        let verdict = policy::check(&policy::pins_of(&rows), None, &received);
        match &verdict {
            Verdict::Accept | Verdict::AcceptLegacy { .. } => policy::record(&self.db_path, &self.host_id, &verdict, &received),
            Verdict::Unknown => {
                policy::remember_unknown(&self.host_id, &received);
                Err(crate::ssh::host_key_unknown_error(&self.host_id, &sha256))
            }
            Verdict::Mismatch { .. } => {
                let text = format!("HOST_KEY_MISMATCH: the certificate of {} is not the one you trusted ({why})", self.host_id);
                Err(policy::mismatch_error(&self.host_id, &rows, &received, text))
            }
            Verdict::Refused(text) => Err(text.clone()),
        }
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(&self, cert: &CertificateDer<'_>, chain: &[CertificateDer<'_>], name: &ServerName<'_>, ocsp: &[u8], now: UnixTime) -> std::result::Result<ServerCertVerified, Error> {
        let shown = hex::encode(Sha256::digest(cert));
        let allowed = match self.wanted.as_deref().filter(|wanted| !policy::fingerprint_matches(wanted, &shown)) {
            Some(_) => Err(format!("The certificate of {} is {shown}, not the --hostkey given.", self.host_id)),
            None => match self.signed.verify_server_cert(cert, chain, name, ocsp, now) {
                Ok(verified) => return Ok(verified),
                Err(why) => self.pinned(cert, &why),
            },
        };
        allowed.map(|()| ServerCertVerified::assertion()).map_err(|refusal| {
            if let Ok(mut slot) = self.refused.lock() {
                *slot = Some(refusal);
            }
            Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
        })
    }

    // The server must still prove that it holds the certificate's key, pinned or not.
    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, signature: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, Error> {
        self.signed.verify_tls12_signature(message, cert, signature)
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, signature: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, Error> {
        self.signed.verify_tls13_signature(message, cert, signature)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.signed.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First unknown, then trusted by the user, then another certificate at the same place.
    #[test]
    fn an_unsigned_certificate_is_asked_about_once_and_a_changed_one_is_refused() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("tls.sqlite");
        app_db::init(&db).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        let provider = provider();
        let mut verifier = Verifier {
            signed: WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider).build().unwrap(),
            db_path: db.clone(),
            host_id: canonical_host_key_id("nas-tls-test", 5006),
            wanted: None,
            refused: Arc::default(),
        };
        fn show(verifier: &Verifier, cert: &'static [u8]) -> std::result::Result<ServerCertVerified, Error> {
            verifier.verify_server_cert(&CertificateDer::from(cert), &[], &ServerName::try_from("nas-tls-test").unwrap(), &[], UnixTime::now())
        }
        let ask = |cert| show(&verifier, cert);
        assert!(ask(b"one").is_err());
        let refusal = verifier.refused.lock().unwrap().take().unwrap();
        assert!(refusal.contains("HOST_KEY_UNKNOWN") && refusal.contains(KEY_TYPE), "{refusal}");
        policy::trust(&db, &verifier.host_id, &hex::encode(Sha256::digest(b"one"))).unwrap();
        assert!(ask(b"one").is_ok());
        assert!(ask(b"two").is_err());
        assert!(verifier.refused.lock().unwrap().take().unwrap().contains(policy::MISMATCH));
        // With --hostkey the trusted one is refused, too, when it is another.
        verifier.wanted = Some(hex::encode(Sha256::digest(b"two")));
        assert!(show(&verifier, b"one").is_err());
        assert!(verifier.refused.lock().unwrap().take().unwrap().contains("--hostkey"));
        verifier.wanted = Some(hex::encode(Sha256::digest(b"one")));
        assert!(show(&verifier, b"one").is_ok());
    }
}
