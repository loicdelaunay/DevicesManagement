//! Identités cryptographiques de Relais.
//!
//! - Chaque appareil possède une paire de clés ECDSA P-256 ; son [`DeviceId`]
//!   est dérivé de sa clé publique (auto-certifiant).
//! - Le serveur détient l'autorité de certification de la flotte ([`FleetCa`]) :
//!   il signe le certificat d'un appareil lors de l'appairage.
//! - L'appairage passe par un lien [`PairingUri`] (QR code ou copier-coller)
//!   qui contient l'adresse du serveur, un jeton à usage unique et l'empreinte
//!   de l'autorité, ce qui authentifie le serveur dès la première connexion.

#![forbid(unsafe_code)]

use std::fmt;
use std::str::FromStr;

use data_encoding::{BASE32_NOPAD, HEXLOWER};
use rand::RngCore;
use rcgen::{
    CertificateParams, CertificateSigningRequestParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PublicKeyData, SanType,
};
use rustls_pki_types::{CertificateDer, CertificateSigningRequestDer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

/// Nom présenté par le serveur dans son certificat. Les clients épinglent
/// l'autorité de la flotte : ils n'ont donc pas besoin de vérifier le nom
/// d'hôte réel (IP, domaine, VPN…) et utilisent toujours celui-ci.
pub const SERVER_NAME: &str = "relais-server";

/// Organisation inscrite dans les certificats.
const ORGANIZATION: &str = "Relais";

/// Erreurs de ce crate.
#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("erreur de certificat : {0}")]
    Certificate(#[from] rcgen::Error),
    #[error("certificat illisible : {0}")]
    Parse(String),
    #[error("lien d'appairage invalide : {0}")]
    InvalidPairingUri(String),
    #[error("identifiant d'appareil invalide : {0}")]
    InvalidDeviceId(String),
}

/// Résultat de ce crate.
pub type Result<T, E = CryptoError> = std::result::Result<T, E>;

/// SHA-256.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Empreinte SHA-256 en hexadécimal minuscule (64 caractères).
pub fn fingerprint(der: &[u8]) -> String {
    HEXLOWER.encode(&sha256(der))
}

/// Jeton aléatoire de 128 bits encodé en base32 (26 caractères).
pub fn random_token() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    BASE32_NOPAD.encode(&bytes)
}

/// Code de vérification à 6 chiffres affiché des deux côtés après l'appairage.
pub fn verification_code(ca_fingerprint: &str, device_id: &DeviceId) -> String {
    let digest = sha256(format!("{ca_fingerprint}:{device_id}").as_bytes());
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

// ------------------------------------------------------------------ DeviceId

/// Identifiant stable d'un appareil : 26 caractères base32 (minuscules)
/// des 16 premiers octets du SHA-256 de sa clé publique (SubjectPublicKeyInfo DER).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceId(String);

impl DeviceId {
    /// Dérive l'identifiant d'une clé publique SubjectPublicKeyInfo (DER).
    pub fn from_spki(spki_der: &[u8]) -> Self {
        let digest = sha256(spki_der);
        DeviceId(BASE32_NOPAD.encode(&digest[..16]).to_ascii_lowercase())
    }

    /// Dérive l'identifiant de la clé publique contenue dans un certificat X.509 (DER).
    pub fn from_certificate(cert_der: &[u8]) -> Result<Self> {
        let (_, cert) = x509_parser::parse_x509_certificate(cert_der)
            .map_err(|e| CryptoError::Parse(e.to_string()))?;
        Ok(Self::from_spki(cert.public_key().raw))
    }

    /// Représentation textuelle.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceId({})", self.0)
    }
}

impl FromStr for DeviceId {
    type Err = CryptoError;

    fn from_str(s: &str) -> Result<Self> {
        let valid = s.len() == 26
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b));
        if valid {
            Ok(DeviceId(s.to_owned()))
        } else {
            Err(CryptoError::InvalidDeviceId(s.to_owned()))
        }
    }
}

impl TryFrom<String> for DeviceId {
    type Error = CryptoError;

    fn try_from(s: String) -> Result<Self> {
        s.parse()
    }
}

impl From<DeviceId> for String {
    fn from(id: DeviceId) -> String {
        id.0
    }
}

// ------------------------------------------------------------------ DeviceKey

/// Paire de clés d'un appareil (ECDSA P-256).
pub struct DeviceKey {
    key: KeyPair,
}

impl DeviceKey {
    /// Génère une nouvelle paire de clés.
    pub fn generate() -> Result<Self> {
        Ok(DeviceKey {
            key: KeyPair::generate()?,
        })
    }

    /// Charge une clé PKCS#8 au format PEM.
    pub fn from_pem(pem: &str) -> Result<Self> {
        Ok(DeviceKey {
            key: KeyPair::from_pem(pem)?,
        })
    }

    /// Exporte la clé privée (PKCS#8 PEM). À stocker avec des droits restreints.
    pub fn to_pem(&self) -> String {
        self.key.serialize_pem()
    }

    /// Clé privée PKCS#8 (DER), pour rustls.
    pub fn pkcs8_der(&self) -> Vec<u8> {
        self.key.serialize_der()
    }

    /// Clé publique SubjectPublicKeyInfo (DER).
    pub fn spki_der(&self) -> Vec<u8> {
        self.key.subject_public_key_info()
    }

    /// Identifiant de l'appareil propriétaire de cette clé.
    pub fn device_id(&self) -> DeviceId {
        DeviceId::from_spki(&self.spki_der())
    }

    /// Demande de signature de certificat (PKCS#10, DER).
    pub fn certificate_request(&self, device_name: &str) -> Result<Vec<u8>> {
        let mut params = CertificateParams::default();
        params.distinguished_name = distinguished_name(device_name);
        let csr = params.serialize_request(&self.key)?;
        Ok(csr.der().to_vec())
    }
}

fn distinguished_name(common_name: &str) -> DistinguishedName {
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, common_name);
    dn.push(DnType::OrganizationName, ORGANIZATION);
    dn
}

fn leaf_params(device_id: &DeviceId, sans: Vec<SanType>, years: i64) -> CertificateParams {
    let now = OffsetDateTime::now_utc();
    let mut params = CertificateParams::default();
    params.distinguished_name = distinguished_name(device_id.as_str());
    params.not_before = now - Duration::days(1);
    params.not_after = now + Duration::days(365 * years);
    params.is_ca = IsCa::ExplicitNoCa;
    params.subject_alt_names = sans;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ClientAuth,
        ExtendedKeyUsagePurpose::ServerAuth,
    ];
    params.use_authority_key_identifier_extension = true;
    params
}

// ------------------------------------------------------------------ FleetCa

/// Certificat émis pour un appareil.
#[derive(Debug, Clone)]
pub struct IssuedCertificate {
    pub device_id: DeviceId,
    pub certificate_der: Vec<u8>,
}

/// Autorité de certification de la flotte (détenue par le serveur).
pub struct FleetCa {
    key: KeyPair,
    cert_der: Vec<u8>,
}

impl FleetCa {
    /// Crée une nouvelle autorité (valable 30 ans).
    pub fn generate(fleet_name: &str) -> Result<Self> {
        let key = KeyPair::generate()?;
        let now = OffsetDateTime::now_utc();
        let mut params = CertificateParams::default();
        params.distinguished_name = distinguished_name(&format!("Relais CA — {fleet_name}"));
        params.not_before = now - Duration::days(1);
        params.not_after = now + Duration::days(365 * 30);
        params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        let cert = params.self_signed(&key)?;
        Ok(FleetCa {
            key,
            cert_der: cert.der().to_vec(),
        })
    }

    /// Recharge une autorité existante.
    pub fn load(key_pem: &str, cert_der: Vec<u8>) -> Result<Self> {
        let key = KeyPair::from_pem(key_pem)?;
        // Vérifie que le certificat est lisible.
        x509_parser::parse_x509_certificate(&cert_der)
            .map_err(|e| CryptoError::Parse(e.to_string()))?;
        Ok(FleetCa { key, cert_der })
    }

    /// Clé privée de l'autorité (PEM).
    pub fn key_pem(&self) -> String {
        self.key.serialize_pem()
    }

    /// Certificat de l'autorité (DER).
    pub fn certificate_der(&self) -> &[u8] {
        &self.cert_der
    }

    /// Empreinte SHA-256 du certificat de l'autorité (épinglée par les clients).
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.cert_der)
    }

    fn issuer(&self) -> Result<Issuer<'static, &KeyPair>> {
        Ok(Issuer::from_ca_cert_der(
            &CertificateDer::from(self.cert_der.as_slice()),
            &self.key,
        )?)
    }

    /// Signe la demande d'un appareil. Seule la clé publique de la demande est
    /// conservée : nom, usages et durée sont imposés par l'autorité.
    pub fn issue_device_certificate(&self, csr_der: &[u8]) -> Result<IssuedCertificate> {
        let mut csr = CertificateSigningRequestParams::from_der(
            &CertificateSigningRequestDer::from(csr_der),
        )?;
        let device_id = DeviceId::from_spki(&csr.public_key.subject_public_key_info());
        csr.params = leaf_params(&device_id, Vec::new(), 10);
        let cert = csr.signed_by(&self.issuer()?)?;
        Ok(IssuedCertificate {
            device_id,
            certificate_der: cert.der().to_vec(),
        })
    }

    /// Émet le certificat TLS du serveur (nom [`SERVER_NAME`]).
    pub fn issue_server_certificate(&self, server_key: &DeviceKey) -> Result<IssuedCertificate> {
        let device_id = server_key.device_id();
        let sans = vec![SanType::DnsName(SERVER_NAME.try_into()?)];
        let params = leaf_params(&device_id, sans, 10);
        let cert = params.signed_by(&server_key.key, &self.issuer()?)?;
        Ok(IssuedCertificate {
            device_id,
            certificate_der: cert.der().to_vec(),
        })
    }
}

// ------------------------------------------------------------------ PairingUri

/// Lien d'appairage : `relais://pair?addr=hôte:port&token=…&fp=…&name=…`.
///
/// Plusieurs paramètres `addr` peuvent être fournis (adresse publique, adresse LAN…).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingUri {
    pub addresses: Vec<String>,
    pub token: String,
    pub ca_fingerprint: String,
    pub server_name: String,
}

impl PairingUri {
    /// Schéma des liens d'appairage.
    pub const SCHEME: &'static str = "relais";
}

impl fmt::Display for PairingUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut url = url::Url::parse("relais://pair").map_err(|_| fmt::Error)?;
        {
            let mut q = url.query_pairs_mut();
            for addr in &self.addresses {
                q.append_pair("addr", addr);
            }
            q.append_pair("token", &self.token);
            q.append_pair("fp", &self.ca_fingerprint);
            if !self.server_name.is_empty() {
                q.append_pair("name", &self.server_name);
            }
        }
        f.write_str(url.as_str())
    }
}

impl FromStr for PairingUri {
    type Err = CryptoError;

    fn from_str(s: &str) -> Result<Self> {
        let invalid = |m: &str| CryptoError::InvalidPairingUri(m.to_owned());
        let url = url::Url::parse(s.trim()).map_err(|e| invalid(&e.to_string()))?;
        if url.scheme() != Self::SCHEME || url.host_str() != Some("pair") {
            return Err(invalid("schéma attendu : relais://pair"));
        }
        let mut uri = PairingUri {
            addresses: Vec::new(),
            token: String::new(),
            ca_fingerprint: String::new(),
            server_name: String::new(),
        };
        for (k, v) in url.query_pairs() {
            match k.as_ref() {
                "addr" => uri.addresses.push(v.into_owned()),
                "token" => uri.token = v.into_owned(),
                "fp" => uri.ca_fingerprint = v.to_ascii_lowercase(),
                "name" => uri.server_name = v.into_owned(),
                _ => {}
            }
        }
        if uri.addresses.is_empty() {
            return Err(invalid("adresse du serveur manquante"));
        }
        if uri.token.is_empty() {
            return Err(invalid("jeton manquant"));
        }
        if uri.ca_fingerprint.len() != 64 || HEXLOWER.decode(uri.ca_fingerprint.as_bytes()).is_err()
        {
            return Err(invalid("empreinte de l'autorité invalide"));
        }
        Ok(uri)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_is_stable_and_parseable() {
        let key = DeviceKey::generate().unwrap();
        let id = key.device_id();
        assert_eq!(id.as_str().len(), 26);
        assert_eq!(id, id.as_str().parse().unwrap());
        let reloaded = DeviceKey::from_pem(&key.to_pem()).unwrap();
        assert_eq!(reloaded.device_id(), id);
        assert!("pas-un-id".parse::<DeviceId>().is_err());
    }

    #[test]
    fn ca_issues_device_certificate_bound_to_device_key() {
        let ca = FleetCa::generate("test").unwrap();
        let device = DeviceKey::generate().unwrap();
        let csr = device.certificate_request("Pixel").unwrap();
        let issued = ca.issue_device_certificate(&csr).unwrap();
        assert_eq!(issued.device_id, device.device_id());
        assert_eq!(
            DeviceId::from_certificate(&issued.certificate_der).unwrap(),
            device.device_id()
        );

        // La chaîne est vérifiable par l'autorité.
        let (_, cert) = x509_parser::parse_x509_certificate(&issued.certificate_der).unwrap();
        let (_, ca_cert) = x509_parser::parse_x509_certificate(ca.certificate_der()).unwrap();
        cert.verify_signature(Some(ca_cert.public_key())).unwrap();
    }

    #[test]
    fn ca_reloads_and_keeps_fingerprint() {
        let ca = FleetCa::generate("test").unwrap();
        let reloaded = FleetCa::load(&ca.key_pem(), ca.certificate_der().to_vec()).unwrap();
        assert_eq!(ca.fingerprint(), reloaded.fingerprint());
        let server = DeviceKey::generate().unwrap();
        let issued = reloaded.issue_server_certificate(&server).unwrap();
        assert_eq!(issued.device_id, server.device_id());
    }

    #[test]
    fn rejects_tampered_csr() {
        let ca = FleetCa::generate("test").unwrap();
        let device = DeviceKey::generate().unwrap();
        let mut csr = device.certificate_request("Pixel").unwrap();
        let last = csr.len() - 1;
        csr[last] ^= 0xff;
        assert!(ca.issue_device_certificate(&csr).is_err());
    }

    #[test]
    fn pairing_uri_roundtrip() {
        let uri = PairingUri {
            addresses: vec!["relais.example.org:4433".into(), "192.168.1.10:4433".into()],
            token: random_token(),
            ca_fingerprint: fingerprint(b"ca"),
            server_name: "Serveur maison".into(),
        };
        let text = uri.to_string();
        assert!(text.starts_with("relais://pair?"));
        assert_eq!(text.parse::<PairingUri>().unwrap(), uri);
        assert!("https://pair?addr=x".parse::<PairingUri>().is_err());
        assert!("relais://pair?token=x".parse::<PairingUri>().is_err());
    }

    #[test]
    fn verification_code_format() {
        let id = DeviceKey::generate().unwrap().device_id();
        let code = verification_code("abc", &id);
        assert_eq!(code.len(), 7);
        assert_eq!(code, verification_code("abc", &id));
    }
}
