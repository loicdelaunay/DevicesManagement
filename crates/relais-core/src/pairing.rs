//! Appairage d'un appareil avec le serveur.

use anyhow::{Context, Result, anyhow, bail};
use relais_crypto::{DeviceId, DeviceKey, PairingUri};
use relais_net::{ClientTls, FramedStream, TrustAnchor};
use relais_proto::{DeviceKind, Frame, PairRequest, frame};

use crate::profile::{DeviceConfig, Profile};

/// Résultat d'un appairage réussi.
#[derive(Debug, Clone)]
pub struct PairingOutcome {
    pub config: DeviceConfig,
    /// Code à comparer avec celui affiché par le serveur / l'autre appareil.
    pub verification_code: String,
}

/// Appaire cet appareil : génère une clé, fait signer un certificat par le
/// serveur avec le jeton du lien, puis enregistre l'identité dans `profile`.
pub async fn pair(
    profile: &Profile,
    uri: &PairingUri,
    name: &str,
    kind: DeviceKind,
    platform: &str,
) -> Result<PairingOutcome> {
    let key = DeviceKey::generate()?;
    let csr = key.certificate_request(name)?;
    let tls = ClientTls {
        trust: TrustAnchor::Fingerprint(uri.ca_fingerprint.clone()),
        identity: None,
    };

    let mut last_error = anyhow!("aucune adresse dans le lien d'appairage");
    for address in &uri.addresses {
        let attempt = async {
            let conn = relais_net::connect(address, &tls).await?;
            let mut stream = FramedStream::open(&conn.connection).await?;
            stream
                .send(&Frame::new(frame::Body::PairRequest(PairRequest {
                    token: uri.token.clone(),
                    csr_der: csr.clone(),
                    name: name.to_owned(),
                    kind: kind as i32,
                    platform: platform.to_owned(),
                    app_version: crate::app_version().to_owned(),
                })))
                .await?;
            let reply = stream
                .recv()
                .await?
                .context("le serveur a fermé la connexion")?;
            conn.connection.close(0u32.into(), b"");
            match reply.body {
                Some(frame::Body::PairResponse(r)) => Ok(r),
                Some(frame::Body::Error(e)) => bail!("appairage refusé : {}", e.message),
                _ => bail!("réponse inattendue du serveur"),
            }
        };
        match attempt.await {
            Ok(response) => {
                let device_id = DeviceId::from_certificate(&response.certificate_der)?;
                if device_id != key.device_id() || response.device_id != device_id.as_str() {
                    bail!("le certificat reçu ne correspond pas à la clé de l'appareil");
                }
                if relais_crypto::fingerprint(&response.ca_certificate_der) != uri.ca_fingerprint {
                    bail!("l'autorité reçue ne correspond pas au lien d'appairage");
                }
                profile.save_identity(
                    &key,
                    &response.certificate_der,
                    &response.ca_certificate_der,
                )?;
                // L'adresse qui a fonctionné passe en premier.
                let mut addresses = vec![address.clone()];
                addresses.extend(uri.addresses.iter().filter(|a| *a != address).cloned());
                let config = DeviceConfig {
                    device_id: device_id.to_string(),
                    name: name.to_owned(),
                    kind: kind as i32,
                    platform: platform.to_owned(),
                    server_addresses: addresses,
                    server_device_id: response.server_device_id,
                    server_name: if response.server_name.is_empty() {
                        uri.server_name.clone()
                    } else {
                        response.server_name
                    },
                    ca_fingerprint: uri.ca_fingerprint.clone(),
                };
                profile.save_config(&config)?;
                return Ok(PairingOutcome {
                    verification_code: relais_crypto::verification_code(
                        &uri.ca_fingerprint,
                        &device_id,
                    ),
                    config,
                });
            }
            Err(e) => {
                tracing::warn!("appairage via {address} impossible : {e:#}");
                last_error = e;
            }
        }
    }
    Err(last_error)
}
