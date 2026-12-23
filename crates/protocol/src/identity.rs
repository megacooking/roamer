//! Each side has one self-signed certificate. Its SHA-256 fingerprint is the
//! only thing the other side trusts.

use std::{fmt, fs, io, path::Path};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The SHA-256 hash of a certificate.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Fingerprint(#[serde(with = "hex")] [u8; 32]);

impl Fingerprint {
    pub fn of(certificate: &CertificateDer<'_>) -> Self {
        Self(Sha256::digest(certificate).into())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("could not make a certificate: {0}")]
    Generate(#[from] rcgen::Error),
    #[error("could not read or write {path}: {source}")]
    File { path: String, source: io::Error },
    #[error(transparent)]
    Directory(crate::files::FileError),
}

/// This side's certificate and private key.
pub struct Identity {
    certificate: CertificateDer<'static>,
    key: PrivatePkcs8KeyDer<'static>,
}

impl Identity {
    pub fn generate() -> Result<Self, IdentityError> {
        let made = rcgen::generate_simple_self_signed([crate::transport::SERVER_NAME.to_owned()])?;
        Ok(Self {
            certificate: made.cert.der().clone(),
            key: made.signing_key.serialize_der().into(),
        })
    }

    /// Loads the identity in `directory`, or makes one the first time.
    pub(crate) fn load_or_create(directory: &Path) -> Result<Self, IdentityError> {
        let path = directory.join("identity.json");
        let failed = |source| IdentityError::File {
            path: path.display().to_string(),
            source,
        };
        match fs::read(&path) {
            Ok(json) => {
                let stored: Stored = serde_json::from_slice(&json)
                    .map_err(io::Error::from)
                    .map_err(failed)?;
                Ok(Self {
                    certificate: stored.certificate.into(),
                    key: stored.key.into(),
                })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let made = Self::generate()?;
                let stored = Stored {
                    certificate: made.certificate.to_vec(),
                    key: made.key.secret_pkcs8_der().to_vec(),
                };
                let json = serde_json::to_vec(&stored)
                    .map_err(io::Error::from)
                    .map_err(failed)?;
                write_new_private(&path, &json).map_err(failed)?;
                Ok(made)
            }
            Err(error) => Err(failed(error)),
        }
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.certificate)
    }

    pub(crate) fn chain(&self) -> Vec<CertificateDer<'static>> {
        vec![self.certificate.clone()]
    }

    pub(crate) fn key(&self) -> PrivateKeyDer<'static> {
        self.key.clone_key().into()
    }
}

// Both parts are in one file, so they can never belong to different identities.
#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(with = "hex")]
    certificate: Vec<u8>,
    #[serde(with = "hex")]
    key: Vec<u8>,
}

fn write_new_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    io::Write::write_all(&mut options.open(path)?, contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_identity_survives_a_restart_and_is_private() {
        let directory = tempfile::tempdir().unwrap();
        let first = Identity::load_or_create(directory.path()).unwrap();
        let second = Identity::load_or_create(directory.path()).unwrap();
        assert_eq!(first.fingerprint(), second.fingerprint());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = fs::metadata(directory.path().join("identity.json")).unwrap();
            assert_eq!(file.permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_damaged_identity_is_an_error_and_is_not_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("identity.json");
        fs::write(&path, "{").unwrap();
        assert!(Identity::load_or_create(directory.path()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{");
    }
}
