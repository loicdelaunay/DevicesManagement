//! Transport réseau de Relais : QUIC (quinn) + TLS 1.3 à authentification mutuelle.
//!
//! - Le serveur présente la chaîne `[certificat serveur, autorité de la flotte]`.
//! - Les clients épinglent l'autorité (certificat ou empreinte reçue par QR code)
//!   et ignorent le nom d'hôte réel : on peut joindre le serveur par IP, domaine ou VPN.
//! - Un client sans certificat (pas encore appairé) peut se connecter, mais le
//!   serveur ne l'autorise qu'à envoyer une demande d'appairage.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use relais_proto::{ALPN, Frame, read_frame, write_frame};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};

pub use quinn::{Connection, Endpoint, RecvStream, SendStream, VarInt};

/// Délai d'inactivité accepté par le serveur. Le délai effectif d'une connexion
/// est le plus court des deux côtés : c'est donc le client qui le choisit
/// (voir [`LinkProfile`]).
pub const SERVER_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Cadence du maintien de connexion d'un client.
///
/// Seuls les clients envoient des paquets de maintien (traversée des NAT,
/// détection de coupure) ; le serveur n'en envoie jamais, pour ne pas réveiller
/// la radio des téléphones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkProfile {
    /// Ordinateur : un paquet toutes les 20 s, coupure détectée en 75 s.
    #[default]
    Standard,
    /// Téléphone : un paquet toutes les 45 s quand il est éveillé (la radio reste
    /// en veille entre deux) ; rien en veille profonde. Coupure détectée en 150 s.
    LowPower,
}

impl LinkProfile {
    pub fn keep_alive(self) -> Duration {
        match self {
            LinkProfile::Standard => Duration::from_secs(20),
            LinkProfile::LowPower => Duration::from_secs(45),
        }
    }

    pub fn idle_timeout(self) -> Duration {
        match self {
            LinkProfile::Standard => Duration::from_secs(75),
            LinkProfile::LowPower => Duration::from_secs(150),
        }
    }
}

// `ring` se compile partout sans outil externe (Windows, macOS, Android/NDK, musl).
// Passage à aws-lc-rs (échange de clés post-quantique) prévu quand la chaîne de build
// Android/Windows sera validée en CI.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn transport_config(keep_alive: Option<Duration>, idle: Duration) -> Arc<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(keep_alive);
    transport.max_idle_timeout(Some(
        idle.try_into().expect("délai d'inactivité représentable"),
    ));
    Arc::new(transport)
}

// ------------------------------------------------------------------ Serveur

/// Matériel TLS du serveur.
pub struct ServerTls {
    /// Certificat de l'autorité de la flotte (DER).
    pub ca_der: Vec<u8>,
    /// Certificat du serveur (DER), signé par l'autorité.
    pub server_cert_der: Vec<u8>,
    /// Clé privée du serveur (PKCS#8 DER).
    pub server_key_pkcs8: Vec<u8>,
}

/// Crée l'endpoint QUIC du serveur.
pub fn server_endpoint(bind: SocketAddr, tls: &ServerTls) -> Result<Endpoint> {
    let provider = provider();
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(tls.ca_der.clone()))
        .context("certificat d'autorité invalide")?;
    let client_verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .allow_unauthenticated()
            .build()
            .context("vérificateur des certificats clients")?;
    let chain = vec![
        CertificateDer::from(tls.server_cert_der.clone()),
        CertificateDer::from(tls.ca_der.clone()),
    ];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(tls.server_key_pkcs8.clone()));
    let mut crypto = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(chain, key)
        .context("certificat serveur")?;
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let mut config =
        quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(crypto)?));
    // Aucun paquet de maintien côté serveur : ce sont les clients qui en envoient.
    config.transport_config(transport_config(None, SERVER_IDLE_TIMEOUT));
    Ok(Endpoint::server(config, bind)?)
}

/// Certificat présenté par le client, s'il en a présenté un (DER).
pub fn peer_certificate(conn: &Connection) -> Option<Vec<u8>> {
    let identity = conn.peer_identity()?;
    let chain = identity.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    chain.first().map(|c| c.to_vec())
}

// ------------------------------------------------------------------ Client

/// Ce que le client sait de l'autorité de la flotte.
#[derive(Clone, Debug)]
pub enum TrustAnchor {
    /// Certificat de l'autorité (après appairage).
    Certificate(Vec<u8>),
    /// Seulement son empreinte SHA-256 en hexadécimal (pendant l'appairage).
    Fingerprint(String),
}

/// Identité TLS d'un appareil appairé.
#[derive(Clone)]
pub struct ClientIdentity {
    pub certificate_der: Vec<u8>,
    pub key_pkcs8: Vec<u8>,
}

/// Configuration TLS d'un client.
#[derive(Clone)]
pub struct ClientTls {
    pub trust: TrustAnchor,
    pub identity: Option<ClientIdentity>,
}

#[derive(Debug)]
struct PinnedCaVerifier {
    trust: TrustAnchor,
    algorithms: WebPkiSupportedAlgorithms,
    provider: Arc<CryptoProvider>,
}

impl PinnedCaVerifier {
    fn anchor<'a>(
        &'a self,
        intermediates: &'a [CertificateDer<'a>],
    ) -> Result<CertificateDer<'a>, rustls::Error> {
        match &self.trust {
            TrustAnchor::Certificate(der) => Ok(CertificateDer::from(der.as_slice())),
            TrustAnchor::Fingerprint(fp) => intermediates
                .iter()
                .find(|c| relais_crypto::fingerprint(c) == *fp)
                .cloned()
                .ok_or(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::UnknownIssuer,
                )),
        }
    }
}

impl ServerCertVerifier for PinnedCaVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let anchor = self.anchor(intermediates)?;
        let mut roots = RootCertStore::empty();
        roots.add(anchor.into_owned())?;
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            self.provider.clone(),
        )
        .build()
        .map_err(|e| rustls::Error::General(e.to_string()))?;
        verifier.verify_server_cert(end_entity, &[], server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn client_config(tls: &ClientTls, profile: LinkProfile) -> Result<quinn::ClientConfig> {
    let provider = provider();
    let verifier = Arc::new(PinnedCaVerifier {
        trust: tls.trust.clone(),
        algorithms: provider.signature_verification_algorithms,
        provider: provider.clone(),
    });
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    let mut crypto = match &tls.identity {
        Some(id) => {
            let mut chain = vec![CertificateDer::from(id.certificate_der.clone())];
            if let TrustAnchor::Certificate(ca) = &tls.trust {
                chain.push(CertificateDer::from(ca.clone()));
            }
            let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(id.key_pkcs8.clone()));
            builder
                .with_client_auth_cert(chain, key)
                .context("certificat de l'appareil")?
        }
        None => builder.with_no_client_auth(),
    };
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(crypto)?));
    config.transport_config(transport_config(
        Some(profile.keep_alive()),
        profile.idle_timeout(),
    ));
    Ok(config)
}

/// Connexion cliente ; garde son endpoint en vie.
pub struct ClientConnection {
    pub endpoint: Endpoint,
    pub connection: Connection,
}

/// Résout `hôte:port` puis tente chaque adresse obtenue (profil standard).
pub async fn connect(address: &str, tls: &ClientTls) -> Result<ClientConnection> {
    connect_with(address, tls, LinkProfile::Standard).await
}

/// Comme [`connect`], avec la cadence de maintien de connexion choisie.
pub async fn connect_with(
    address: &str,
    tls: &ClientTls,
    profile: LinkProfile,
) -> Result<ClientConnection> {
    let config = client_config(tls, profile)?;
    let targets: Vec<SocketAddr> = tokio::net::lookup_host(address)
        .await
        .with_context(|| format!("résolution de {address}"))?
        .collect();
    if targets.is_empty() {
        bail!("aucune adresse pour {address}");
    }
    let mut last_error = anyhow!("connexion impossible à {address}");
    for target in targets {
        let bind: SocketAddr = if target.is_ipv4() {
            "0.0.0.0:0".parse()?
        } else {
            "[::]:0".parse()?
        };
        let endpoint = Endpoint::client(bind)?;
        let attempt = async {
            let connecting =
                endpoint.connect_with(config.clone(), target, relais_crypto::SERVER_NAME)?;
            let connection = tokio::time::timeout(Duration::from_secs(10), connecting)
                .await
                .map_err(|_| anyhow!("délai dépassé"))??;
            anyhow::Ok(connection)
        };
        match attempt.await {
            Ok(connection) => {
                return Ok(ClientConnection {
                    endpoint,
                    connection,
                });
            }
            Err(e) => last_error = e.context(format!("connexion à {target}")),
        }
    }
    Err(last_error)
}

// ------------------------------------------------------------------ Flux de trames

/// Flux bidirectionnel de [`Frame`] préfixées par leur longueur.
pub struct FramedStream {
    pub send: quinn::SendStream,
    pub recv: quinn::RecvStream,
}

impl FramedStream {
    /// Ouvre un flux (côté client).
    pub async fn open(conn: &Connection) -> Result<Self> {
        let (send, recv) = conn.open_bi().await?;
        Ok(FramedStream { send, recv })
    }

    /// Accepte un flux (côté serveur).
    pub async fn accept(conn: &Connection) -> Result<Self> {
        let (send, recv) = conn.accept_bi().await?;
        Ok(FramedStream { send, recv })
    }

    /// Envoie une trame.
    pub async fn send(&mut self, frame: &Frame) -> Result<()> {
        write_frame(&mut self.send, frame).await?;
        Ok(())
    }

    /// Reçoit une trame (`None` si le pair a fermé le flux).
    pub async fn recv(&mut self) -> Result<Option<Frame>> {
        Ok(read_frame(&mut self.recv).await?)
    }

    /// Sépare les deux moitiés pour lire et écrire depuis des tâches différentes.
    pub fn split(self) -> (FrameWriter, FrameReader) {
        (FrameWriter(self.send), FrameReader(self.recv))
    }
}

/// Moitié émettrice d'un [`FramedStream`].
pub struct FrameWriter(pub quinn::SendStream);

impl FrameWriter {
    pub async fn send(&mut self, frame: &Frame) -> Result<()> {
        write_frame(&mut self.0, frame).await?;
        Ok(())
    }
}

/// Moitié réceptrice d'un [`FramedStream`].
pub struct FrameReader(pub quinn::RecvStream);

impl FrameReader {
    pub async fn recv(&mut self) -> Result<Option<Frame>> {
        Ok(read_frame(&mut self.0).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use relais_crypto::{DeviceId, DeviceKey, FleetCa};
    use relais_proto::{Hello, frame};

    struct Fixture {
        ca: FleetCa,
        endpoint: Endpoint,
        addr: String,
    }

    fn fixture() -> Fixture {
        let ca = FleetCa::generate("test").unwrap();
        let server_key = DeviceKey::generate().unwrap();
        let server_cert = ca.issue_server_certificate(&server_key).unwrap();
        let tls = ServerTls {
            ca_der: ca.certificate_der().to_vec(),
            server_cert_der: server_cert.certificate_der,
            server_key_pkcs8: server_key.pkcs8_der(),
        };
        let endpoint = server_endpoint("127.0.0.1:0".parse().unwrap(), &tls).unwrap();
        let addr = endpoint.local_addr().unwrap().to_string();
        Fixture { ca, endpoint, addr }
    }

    fn hello() -> Frame {
        Frame::new(frame::Body::Hello(Hello {
            protocol_version: 1,
            ..Default::default()
        }))
    }

    #[tokio::test]
    async fn mutual_tls_identifies_device() {
        let f = fixture();
        let device = DeviceKey::generate().unwrap();
        let issued =
            f.ca.issue_device_certificate(&device.certificate_request("test").unwrap())
                .unwrap();

        let server = f.endpoint.clone();
        let server_task = tokio::spawn(async move {
            let conn = server.accept().await.unwrap().await.unwrap();
            let cert = peer_certificate(&conn).expect("certificat client");
            let mut stream = FramedStream::accept(&conn).await.unwrap();
            let frame = stream.recv().await.unwrap().unwrap();
            stream.send(&frame).await.unwrap();
            stream.send.finish().unwrap();
            conn.closed().await;
            DeviceId::from_certificate(&cert).unwrap()
        });

        let tls = ClientTls {
            trust: TrustAnchor::Certificate(f.ca.certificate_der().to_vec()),
            identity: Some(ClientIdentity {
                certificate_der: issued.certificate_der,
                key_pkcs8: device.pkcs8_der(),
            }),
        };
        let client = connect(&f.addr, &tls).await.unwrap();
        let mut stream = FramedStream::open(&client.connection).await.unwrap();
        stream.send(&hello()).await.unwrap();
        assert_eq!(stream.recv().await.unwrap().unwrap(), hello());
        client.connection.close(0u32.into(), b"");
        assert_eq!(server_task.await.unwrap(), device.device_id());
    }

    #[tokio::test]
    async fn unpaired_client_can_connect_with_fingerprint() {
        let f = fixture();
        let server = f.endpoint.clone();
        let server_task = tokio::spawn(async move {
            let conn = server.accept().await.unwrap().await.unwrap();
            peer_certificate(&conn).is_none()
        });
        let tls = ClientTls {
            trust: TrustAnchor::Fingerprint(f.ca.fingerprint()),
            identity: None,
        };
        let client = connect(&f.addr, &tls).await.unwrap();
        assert!(server_task.await.unwrap());
        client.connection.close(0u32.into(), b"");
    }

    #[tokio::test]
    async fn rejects_server_with_wrong_authority() {
        let f = fixture();
        let other = FleetCa::generate("autre").unwrap();
        let server = f.endpoint.clone();
        tokio::spawn(async move {
            if let Some(incoming) = server.accept().await {
                let _ = incoming.await;
            }
        });
        let tls = ClientTls {
            trust: TrustAnchor::Fingerprint(other.fingerprint()),
            identity: None,
        };
        assert!(connect(&f.addr, &tls).await.is_err());
    }

    #[tokio::test]
    async fn rejects_client_certificate_from_other_authority() {
        let f = fixture();
        let other = FleetCa::generate("autre").unwrap();
        let device = DeviceKey::generate().unwrap();
        let issued = other
            .issue_device_certificate(&device.certificate_request("x").unwrap())
            .unwrap();
        let server = f.endpoint.clone();
        tokio::spawn(async move {
            if let Some(incoming) = server.accept().await
                && let Ok(conn) = incoming.await
            {
                let _ = FramedStream::accept(&conn).await;
            }
        });
        let tls = ClientTls {
            trust: TrustAnchor::Certificate(f.ca.certificate_der().to_vec()),
            identity: Some(ClientIdentity {
                certificate_der: issued.certificate_der,
                key_pkcs8: device.pkcs8_der(),
            }),
        };
        // En TLS 1.3 le refus du certificat client peut n'apparaître qu'au premier échange.
        let result = async {
            let client = connect(&f.addr, &tls).await?;
            let mut stream = FramedStream::open(&client.connection).await?;
            stream.send(&hello()).await?;
            stream.recv().await
        }
        .await;
        assert!(result.is_err() || result.unwrap().is_none());
    }
}
