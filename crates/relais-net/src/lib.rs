//! Transport réseau de Relais : QUIC (quinn) + TLS 1.3 à authentification mutuelle.
//!
//! - Le serveur présente la chaîne `[certificat serveur, autorité de la flotte]`.
//! - Les clients épinglent l'autorité (certificat ou empreinte reçue par QR code)
//!   et ignorent le nom d'hôte réel : on peut joindre le serveur par IP, domaine ou VPN.
//! - Un client sans certificat (pas encore appairé) peut se connecter, mais le
//!   serveur ne l'autorise qu'à envoyer une demande d'appairage.

#![forbid(unsafe_code)]

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use relais_proto::{ALPN, Frame, read_frame, write_frame};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::ClientCertVerifier;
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

// ------------------------------------------------------------------ Direct (réseau local)
//
// Deux appareils de la flotte peuvent se joindre sans passer par le serveur
// (flux lourds : vidéo du contrôle à distance). Même exigence qu'avec le
// serveur : TLS 1.3, certificats des deux côtés signés par l'autorité de la
// flotte ; le client vérifie en plus que l'appareil joint est bien celui attendu.

/// Nom présenté lors d'une connexion directe (ignoré : le pair est reconnu
/// par l'identité de son certificat).
const PEER_NAME: &str = "relais-device";

/// Session interactive : coupure détectée en quelques secondes, pour revenir
/// vite au chemin par le serveur.
fn peer_transport() -> Arc<quinn::TransportConfig> {
    transport_config(Some(Duration::from_secs(1)), Duration::from_secs(5))
}

fn device_material(tls: &ClientTls) -> Result<(Vec<u8>, &ClientIdentity)> {
    match (&tls.trust, &tls.identity) {
        (TrustAnchor::Certificate(ca), Some(identity)) => Ok((ca.clone(), identity)),
        _ => bail!("appareil non appairé"),
    }
}

fn device_verifier(
    ca: &[u8],
    provider: Arc<CryptoProvider>,
) -> Result<Arc<dyn ClientCertVerifier>> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(ca.to_vec()))
        .context("certificat d'autorité invalide")?;
    WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
        .build()
        .context("vérificateur des certificats d'appareils")
}

/// Point d'écoute d'un appareil pour les connexions directes des autres
/// appareils de la flotte (certificat obligatoire). Voir [`peer_device`].
pub fn peer_endpoint(bind: SocketAddr, tls: &ClientTls) -> Result<Endpoint> {
    let (ca, identity) = device_material(tls)?;
    let provider = provider();
    let verifier = device_verifier(&ca, provider.clone())?;
    let chain = vec![
        CertificateDer::from(identity.certificate_der.clone()),
        CertificateDer::from(ca),
    ];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_pkcs8.clone()));
    let mut crypto = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)
        .context("certificat de l'appareil")?;
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let mut config =
        quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(crypto)?));
    config.transport_config(peer_transport());
    Ok(Endpoint::server(config, bind)?)
}

/// Identité (empreinte de clé) de l'appareil à l'autre bout d'une connexion directe.
pub fn peer_device(conn: &Connection) -> Option<String> {
    let der = peer_certificate(conn)?;
    relais_crypto::DeviceId::from_certificate(&der)
        .ok()
        .map(|id| id.as_str().to_owned())
}

/// Vérifie l'appareil joint : certificat signé par l'autorité de la flotte, et
/// identité attendue (sinon un autre appareil de la flotte pourrait se faire passer pour lui).
#[derive(Debug)]
struct PeerDeviceVerifier {
    chain: Arc<dyn ClientCertVerifier>,
    expected: String,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PeerDeviceVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.chain
            .verify_client_cert(end_entity, intermediates, now)?;
        let id = relais_crypto::DeviceId::from_certificate(end_entity).map_err(|_| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
        })?;
        if id.as_str() != self.expected {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForName,
            ));
        }
        Ok(ServerCertVerified::assertion())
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

/// Connexion directe à l'appareil `device_id` (voir [`peer_endpoint`]), depuis
/// `endpoint` (créé avec `Endpoint::client`).
pub async fn connect_peer(
    endpoint: &Endpoint,
    address: SocketAddr,
    tls: &ClientTls,
    device_id: &str,
    timeout: Duration,
) -> Result<Connection> {
    let (ca, identity) = device_material(tls)?;
    let provider = provider();
    let verifier = Arc::new(PeerDeviceVerifier {
        chain: device_verifier(&ca, provider.clone())?,
        expected: device_id.to_owned(),
        algorithms: provider.signature_verification_algorithms,
    });
    let chain = vec![
        CertificateDer::from(identity.certificate_der.clone()),
        CertificateDer::from(ca),
    ];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_pkcs8.clone()));
    let mut crypto = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(chain, key)
        .context("certificat de l'appareil")?;
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(crypto)?));
    config.transport_config(peer_transport());
    let connecting = endpoint.connect_with(config, address, PEER_NAME)?;
    tokio::time::timeout(timeout, connecting)
        .await
        .map_err(|_| anyhow!("délai dépassé"))?
        .with_context(|| format!("connexion directe à {address}"))
}

/// Adresses IPv4 de cet appareil où d'autres appareils peuvent le joindre
/// directement : réseau local d'abord, puis autres (VPN…), puis boucle locale
/// (même machine).
pub fn local_addresses(port: u16) -> Vec<SocketAddr> {
    let mut addresses: Vec<IpAddr> = if_addrs::get_if_addrs()
        .map(|list| list.into_iter().map(|i| i.ip()).collect())
        .unwrap_or_default();
    addresses.retain(|ip| match ip {
        IpAddr::V4(v4) => !v4.is_unspecified() && !v4.is_link_local() && !v4.is_multicast(),
        IpAddr::V6(_) => false,
    });
    addresses.sort_by_key(|ip| match ip {
        IpAddr::V4(v4) if v4.is_private() => 0,
        IpAddr::V4(v4) if v4.is_loopback() => 2,
        _ => 1,
    });
    addresses.dedup();
    addresses
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect()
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

    fn device_tls(ca: &FleetCa, name: &str) -> (ClientTls, String) {
        let key = DeviceKey::generate().unwrap();
        let issued = ca
            .issue_device_certificate(&key.certificate_request(name).unwrap())
            .unwrap();
        let tls = ClientTls {
            trust: TrustAnchor::Certificate(ca.certificate_der().to_vec()),
            identity: Some(ClientIdentity {
                certificate_der: issued.certificate_der,
                key_pkcs8: key.pkcs8_der(),
            }),
        };
        (tls, key.device_id().as_str().to_owned())
    }

    #[tokio::test]
    async fn devices_connect_directly() {
        let ca = FleetCa::generate("test").unwrap();
        let (phone_tls, phone_id) = device_tls(&ca, "téléphone");
        let (pc_tls, pc_id) = device_tls(&ca, "pc");
        let listener = peer_endpoint("127.0.0.1:0".parse().unwrap(), &phone_tls).unwrap();
        let addr = listener.local_addr().unwrap();
        let accept = tokio::spawn(async move {
            let conn = listener.accept().await.unwrap().await.unwrap();
            let who = peer_device(&conn).unwrap();
            let mut stream = FramedStream::accept(&conn).await.unwrap();
            let frame = stream.recv().await.unwrap().unwrap();
            stream.send(&frame).await.unwrap();
            conn.closed().await;
            who
        });
        let endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let conn = connect_peer(&endpoint, addr, &pc_tls, &phone_id, Duration::from_secs(5))
            .await
            .unwrap();
        let mut stream = FramedStream::open(&conn).await.unwrap();
        stream.send(&hello()).await.unwrap();
        assert_eq!(stream.recv().await.unwrap().unwrap(), hello());
        conn.close(0u32.into(), b"");
        assert_eq!(accept.await.unwrap(), pc_id);
    }

    #[tokio::test]
    async fn direct_connection_checks_the_expected_device() {
        let ca = FleetCa::generate("test").unwrap();
        let (phone_tls, _) = device_tls(&ca, "téléphone");
        let (pc_tls, _) = device_tls(&ca, "pc");
        let (_, other_id) = device_tls(&ca, "autre");
        let listener = peer_endpoint("127.0.0.1:0".parse().unwrap(), &phone_tls).unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Some(incoming) = listener.accept().await {
                let _ = incoming.await;
            }
        });
        let endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        // L'appareil qui répond n'est pas celui attendu : refusé.
        let result =
            connect_peer(&endpoint, addr, &pc_tls, &other_id, Duration::from_secs(5)).await;
        assert!(result.is_err());
    }

    #[test]
    fn local_addresses_put_loopback_last() {
        let list = local_addresses(4433);
        assert!(list.iter().all(|a| a.port() == 4433 && a.is_ipv4()));
        if let Some(pos) = list.iter().position(|a| a.ip().is_loopback()) {
            assert!(list[pos..].iter().all(|a| a.ip().is_loopback()));
        }
    }
}
