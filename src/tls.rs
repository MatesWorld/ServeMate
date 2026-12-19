//! The server's own key and certificate, for the network.
//!
//! Other devices reach the server only over TLS (see `network.rs`). The
//! server makes its own key and a self-signed certificate on its first start
//! and keeps both in its folder; the key file is private to the user and is
//! never logged. No certificate authority vouches for it: a client pins the
//! server's key by its fingerprint, the SHA-256 of the certificate's
//! SubjectPublicKeyInfo. A new certificate for the same key keeps it.

use std::sync::Arc;

use anyhow::{Context, Result};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};

use crate::config::Home;

/// The name the certificate is for. Devices pin the key, not the name,
/// and a certificate stays as long as its key: kept from before the rename.
pub const NAME: &str = "servermate";
const KEY_FILE: &str = "tls-key.pem";
const CERTIFICATE_FILE: &str = "tls-certificate.pem";

/// What the server needs to answer the network over TLS.
pub struct Tls {
    pub acceptor: tokio_rustls::TlsAcceptor,
    /// The SHA-256 of the key's SubjectPublicKeyInfo.
    pub fingerprint: [u8; 32],
}

impl Tls {
    /// The key and certificate in `home`, made on the first start.
    pub fn open(home: &Home) -> Result<Self> {
        let key = match std::fs::read_to_string(home.file(KEY_FILE)) {
            Ok(pem) => rcgen::KeyPair::from_pem(&pem).context("the TLS key cannot be read")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let key = rcgen::KeyPair::generate().context("no TLS key could be made")?;
                home.write_private(KEY_FILE, key.serialize_pem().as_bytes())?;
                key
            }
            Err(error) => return Err(error).context("the TLS key cannot be read"),
        };
        let spki = key.public_key_der();
        let kept = std::fs::read(home.file(CERTIFICATE_FILE))
            .ok()
            .and_then(|pem| CertificateDer::from_pem_slice(&pem).ok())
            .filter(|certificate| spki_of(certificate).as_deref() == Some(&spki[..]));
        // A certificate for another key, or none: a new one, for this key.
        let certificate = match kept {
            Some(certificate) => certificate,
            None => {
                let params = rcgen::CertificateParams::new(vec![NAME.to_string()])?;
                let certificate = params.self_signed(&key)?;
                home.write_private(CERTIFICATE_FILE, certificate.pem().as_bytes())?;
                certificate.der().clone()
            }
        };
        let private = PrivateKeyDer::try_from(key.serialize_der())
            .map_err(|error| anyhow::anyhow!("the TLS key cannot be used: {error}"))?;
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], private)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(config)),
            fingerprint: Sha256::digest(&spki).into(),
        })
    }

    /// The fingerprint of the key in `home`, without making one: `None`
    /// before the server's first start.
    pub fn fingerprint_in(home: &Home) -> Result<Option<[u8; 32]>> {
        match std::fs::read_to_string(home.file(KEY_FILE)) {
            Ok(pem) => {
                let key = rcgen::KeyPair::from_pem(&pem).context("the TLS key cannot be read")?;
                Ok(Some(Sha256::digest(key.public_key_der()).into()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("the TLS key cannot be read"),
        }
    }
}

/// `bytes` as lowercase hex digits.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SubjectPublicKeyInfo of `certificate`, as DER.
fn spki_of(certificate: &CertificateDer<'_>) -> Option<Vec<u8>> {
    let parsed = rustls::server::ParsedCertificate::try_from(certificate).ok()?;
    Some(parsed.subject_public_key_info().as_ref().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_kept_and_a_new_certificate_keeps_its_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let first = Tls::open(&home).unwrap();
        let certificate = std::fs::read(home.file(CERTIFICATE_FILE)).unwrap();
        let certificate = CertificateDer::from_pem_slice(&certificate).unwrap();
        // The fingerprint is the SHA-256 of the certificate's key.
        let spki = spki_of(&certificate).unwrap();
        assert_eq!(first.fingerprint, <[u8; 32]>::from(Sha256::digest(&spki)));
        assert_eq!(Tls::fingerprint_in(&home).unwrap(), Some(first.fingerprint));
        // A lost certificate is made again, for the same key.
        std::fs::remove_file(home.file(CERTIFICATE_FILE)).unwrap();
        assert_eq!(Tls::open(&home).unwrap().fingerprint, first.fingerprint);
        assert!(home.file(CERTIFICATE_FILE).exists());
    }

    #[test]
    fn reading_the_fingerprint_makes_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        assert_eq!(Tls::fingerprint_in(&home).unwrap(), None);
        assert!(!home.file(KEY_FILE).exists());
    }

    #[test]
    fn the_worked_example_in_the_readme_holds() {
        use base64::Engine;
        let spki = base64::engine::general_purpose::STANDARD
            .decode(
                "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEaxfR8uEsQkf4vOblY6RA8ncDfYEt6zOg9KE5RdiYwpZP40Li/hp/m47n60p8D54WK84zV2sxXs7LtkBoN79R9Q==",
            )
            .unwrap();
        assert_eq!(
            hex(&Sha256::digest(&spki)),
            "5cd252fb0ce8932436faf8ccd1040981b89ee4ad6b9fe9e2a2b7e71aacb27cd3"
        );
    }
}
