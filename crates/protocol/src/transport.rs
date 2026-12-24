//! QUIC with a certificate on both sides.
//!
//! There is no certificate authority. The client accepts only the certificate
//! it paired with. The agent lets any certificate connect, because a new client
//! has to be able to pair, and then checks [`peer_fingerprint`] for each request.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use quinn::{
    congestion::BbrConfig,
    crypto::rustls::{NoInitialCipherSuite, QuicClientConfig, QuicServerConfig},
};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, aws_lc_rs, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};

use crate::identity::{Fingerprint, Identity};

/// Goes into the TLS handshake. It identifies nothing: the fingerprint does.
pub const SERVER_NAME: &str = "roamer";
// Has no version in it. A TLS error could not say which versions are involved.
const ALPN: &[u8] = b"roamer";
/// How long a connection can be silent before both sides give up on it.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const KEEP_ALIVE: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
#[error("could not set up encryption: {0}")]
pub struct TransportError(String);

impl From<Error> for TransportError {
    fn from(error: Error) -> Self {
        Self(error.to_string())
    }
}

impl From<NoInitialCipherSuite> for TransportError {
    fn from(error: NoInitialCipherSuite) -> Self {
        Self(error.to_string())
    }
}

/// Which host certificate the client accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    Pinned(Fingerprint),
    /// Any certificate. Only for pairing, which then proves whose it is.
    Unknown,
}

/// Set if a host showed another certificate than the pinned one.
#[derive(Debug, Clone, Default)]
pub struct WrongHost(Arc<AtomicBool>);

impl WrongHost {
    pub fn detected(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

pub fn server_config(identity: &Identity) -> Result<quinn::ServerConfig, TransportError> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(AnyClient(provider)))
        .with_single_cert(identity.chain(), identity.key())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    // The library default is no 0-RTT, which matters: 0-RTT requests can be replayed.
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    config.transport_config(Arc::new(transport()));
    Ok(config)
}

pub fn client_config(
    identity: &Identity,
    expect: Expect,
) -> Result<(quinn::ClientConfig, WrongHost), TransportError> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let wrong_host = WrongHost::default();
    let verifier = PinnedHost {
        provider: provider.clone(),
        expect,
        wrong_host: wrong_host.clone(),
    };
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_client_auth_cert(identity.chain(), identity.key())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    config.transport_config(Arc::new(transport()));
    Ok((config, wrong_host))
}

fn transport() -> quinn::TransportConfig {
    let mut transport = quinn::TransportConfig::default();
    let idle = IDLE_TIMEOUT.try_into().expect("20 seconds fit");
    transport
        .max_idle_timeout(Some(idle))
        .keep_alive_interval(Some(KEEP_ALIVE))
        .max_concurrent_bidi_streams(64_u8.into())
        .max_concurrent_uni_streams(crate::lanes::STREAMS.into())
        // A picture can be larger than the default.
        .datagram_send_buffer_size(4 << 20)
        .datagram_receive_buffer_size(Some(4 << 20));
    // The usual one takes every lost packet for a full network and slows down. On a
    // wireless network, where packets are lost all the time, a video then stops.
    transport.congestion_controller_factory(Arc::new(BbrConfig::default()));
    transport
}

/// The certificate the other side proved to own in the handshake.
pub fn peer_fingerprint(connection: &quinn::Connection) -> Option<Fingerprint> {
    let chain = connection
        .peer_identity()?
        .downcast::<Vec<CertificateDer<'static>>>()
        .ok()?;
    chain.first().map(Fingerprint::of)
}

#[derive(Debug)]
struct PinnedHost {
    provider: Arc<CryptoProvider>,
    expect: Expect,
    wrong_host: WrongHost,
}

impl ServerCertVerifier for PinnedHost {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        match self.expect {
            Expect::Pinned(pin) if pin != Fingerprint::of(end_entity) => {
                self.wrong_host.0.store(true, Ordering::Relaxed);
                Err(CertificateError::ApplicationVerificationFailure.into())
            }
            Expect::Pinned(_) | Expect::Unknown => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("QUIC never uses TLS 1.2".into()))
    }

    // Proves that the peer owns the key. A copied certificate fails here.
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

/// Requires a certificate and proof of its key, but does not judge whose it is.
#[derive(Debug)]
struct AnyClient(Arc<CryptoProvider>);

impl ClientCertVerifier for AnyClient {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("QUIC never uses TLS 1.2".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
