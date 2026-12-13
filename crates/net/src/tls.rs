//! The stream between members: TCP, then mutual TLS 1.3 where each side proves its net key
//! as a raw public key (RFC 7250). No certificate authority is involved. A client pins the
//! key the member list gives for the daemon it dials. A daemon takes any Ed25519 key at
//! this point, because a device can bring its `added` entry over the connection itself,
//! and checks membership once the entries are in.

use std::io;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{AlwaysResolvesClientRawPublicKeys, ClientConfig};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms, ring};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer,
    UnixTime,
};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{AlwaysResolvesServerRawPublicKeys, ServerConfig};
use rustls::sign::CertifiedKey;
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::key::{PUBLIC_KEY_LEN, PublicKey, SecretKey};

/// A member's connection: its entries, then the websocket protocol.
pub const MEMBER_ALPN: &[u8] = b"tectr-net/1";
/// A device that isn't a member yet, bringing a join code's secret.
pub const JOIN_ALPN: &[u8] = b"tectr-join/1";

/// The DER of an Ed25519 SubjectPublicKeyInfo, up to the key itself.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn spki(key: &PublicKey) -> Vec<u8> {
    [&ED25519_SPKI_PREFIX[..], &key.0].concat()
}

fn key_of(spki: &[u8]) -> Option<PublicKey> {
    let key = spki.strip_prefix(&ED25519_SPKI_PREFIX[..])?;
    (key.len() == PUBLIC_KEY_LEN).then(|| PublicKey(key.try_into().expect("checked length")))
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

fn certified(key: &SecretKey, provider: &CryptoProvider) -> Arc<CertifiedKey> {
    let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.pkcs8()));
    let signing = provider
        .key_provider
        .load_private_key(der)
        .expect("ring loads every Ed25519 key");
    Arc::new(CertifiedKey::new(
        vec![CertificateDer::from(spki(&key.public()))],
        signing,
    ))
}

fn verify(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<HandshakeSignatureValid, rustls::Error> {
    if key_of(cert.as_ref()).is_none() || dss.scheme != SignatureScheme::ED25519 {
        return Err(rustls::Error::General("only Ed25519 keys".to_owned()));
    }
    rustls::crypto::verify_tls13_signature_with_raw_key(
        message,
        &SubjectPublicKeyInfoDer::from(cert.as_ref()),
        dss,
        algorithms,
    )
}

/// The daemon's side: any Ed25519 key, proven by the handshake.
#[derive(Debug)]
struct AnyKey(WebPkiSupportedAlgorithms);

impl ClientCertVerifier for AnyKey {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        match (key_of(end_entity.as_ref()), intermediates) {
            (Some(_), []) => Ok(ClientCertVerified::assertion()),
            _ => Err(rustls::Error::General("not an Ed25519 key".to_owned())),
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("only TLS 1.3".to_owned()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify(message, cert, dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

/// The client's side: only the key the member list gives for the daemon it dials.
#[derive(Debug)]
struct Pinned(PublicKey, WebPkiSupportedAlgorithms);

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match (key_of(end_entity.as_ref()), intermediates) {
            (Some(key), []) if key == self.0 => Ok(ServerCertVerified::assertion()),
            _ => Err(rustls::Error::General(
                "the device proved a different key".to_owned(),
            )),
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("only TLS 1.3".to_owned()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify(message, cert, dss, &self.1)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

/// What a daemon accepts connections with, for both ALPNs.
pub fn acceptor(key: &SecretKey) -> TlsAcceptor {
    let provider = provider();
    let algorithms = provider.signature_verification_algorithms;
    let mut config = ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("ring supports TLS 1.3")
        .with_client_cert_verifier(Arc::new(AnyKey(algorithms)))
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(certified(
            key, &provider,
        ))));
    config.alpn_protocols = vec![MEMBER_ALPN.to_vec(), JOIN_ALPN.to_vec()];
    // Every connection proves its key afresh, so nothing is kept to resume with.
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    TlsAcceptor::from(Arc::new(config))
}

/// A connection a daemon accepted, with the key the other side proved and what it's for.
pub struct Accepted<S> {
    pub stream: tokio_rustls::server::TlsStream<S>,
    pub peer: PublicKey,
    pub join: bool,
}

pub async fn accept<S: AsyncRead + AsyncWrite + Unpin>(
    acceptor: &TlsAcceptor,
    stream: S,
) -> io::Result<Accepted<S>> {
    let stream = acceptor.accept(stream).await?;
    let (_, connection) = stream.get_ref();
    let peer = connection
        .peer_certificates()
        .and_then(|certs| certs.first())
        .and_then(|cert| key_of(cert.as_ref()))
        .ok_or_else(|| io::Error::other("the client proved no key"))?;
    let join = connection.alpn_protocol() == Some(JOIN_ALPN);
    Ok(Accepted { stream, peer, join })
}

/// Connects as `key` to the daemon that has to prove `daemon`.
pub async fn connect<S: AsyncRead + AsyncWrite + Unpin>(
    key: &SecretKey,
    daemon: PublicKey,
    alpn: &[u8],
    stream: S,
) -> io::Result<tokio_rustls::client::TlsStream<S>> {
    let provider = provider();
    let algorithms = provider.signature_verification_algorithms;
    let mut config = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("ring supports TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned(daemon, algorithms)))
        .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(certified(
            key, &provider,
        ))));
    config.alpn_protocols = vec![alpn.to_vec()];
    config.enable_sni = false;
    config.resumption = rustls::client::Resumption::disabled();
    let name = ServerName::try_from("tectr").expect("a valid name");
    TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    async fn pair(
        server: &SecretKey,
        client: &SecretKey,
        pinned: PublicKey,
        alpn: &[u8],
    ) -> (io::Result<Accepted<TcpStream>>, io::Result<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acceptor = acceptor(server);
        let server = async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut accepted = accept(&acceptor, tcp).await?;
            let mut hello = [0; 5];
            accepted.stream.read_exact(&mut hello).await?;
            assert_eq!(&hello, b"hello");
            accepted.stream.write_all(b"there").await?;
            accepted.stream.flush().await?;
            Ok(accepted)
        };
        let client = async move {
            let tcp = TcpStream::connect(addr).await?;
            let mut stream = connect(client, pinned, alpn, tcp).await?;
            stream.write_all(b"hello").await?;
            stream.flush().await?;
            let mut there = [0; 5];
            stream.read_exact(&mut there).await?;
            assert_eq!(&there, b"there");
            Ok(())
        };
        tokio::join!(server, client)
    }

    #[tokio::test]
    async fn both_sides_learn_the_key_the_other_proved() {
        let daemon = SecretKey::generate();
        let phone = SecretKey::generate();
        let (accepted, connected) = pair(&daemon, &phone, daemon.public(), MEMBER_ALPN).await;
        connected.unwrap();
        let accepted = accepted.unwrap();
        assert_eq!(accepted.peer, phone.public());
        assert!(!accepted.join);

        let (accepted, connected) = pair(&daemon, &phone, daemon.public(), JOIN_ALPN).await;
        connected.unwrap();
        assert!(accepted.unwrap().join);
    }

    #[tokio::test]
    async fn a_client_refuses_a_daemon_with_another_key() {
        let daemon = SecretKey::generate();
        let impostor = SecretKey::generate();
        let (accepted, connected) = pair(
            &impostor,
            &SecretKey::generate(),
            daemon.public(),
            MEMBER_ALPN,
        )
        .await;
        let error = connected.unwrap_err();
        assert!(error.to_string().contains("different key"), "{error}");
        assert!(accepted.is_err());
    }

    #[tokio::test]
    async fn an_unknown_protocol_is_refused() {
        let daemon = SecretKey::generate();
        let (accepted, connected) = pair(
            &daemon,
            &SecretKey::generate(),
            daemon.public(),
            b"http/1.1",
        )
        .await;
        assert!(connected.is_err());
        assert!(accepted.is_err());
    }
}
