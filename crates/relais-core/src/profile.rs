//! Fichiers d'un appareil appairé, dans un dossier de données :
//!
//! | Fichier        | Contenu                                   |
//! |----------------|-------------------------------------------|
//! | `device.toml`  | configuration ([`DeviceConfig`])          |
//! | `identity.key` | clé privée PKCS#8 PEM (droits 0600)       |
//! | `device.der`   | certificat de l'appareil                  |
//! | `ca.der`       | certificat de l'autorité de la flotte     |
//! | `client.db`    | cache SQLite                              |

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use relais_crypto::DeviceKey;
use relais_net::{ClientIdentity, ClientTls, TrustAnchor};
use serde::{Deserialize, Serialize};

/// Configuration persistée d'un appareil appairé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub device_id: String,
    pub name: String,
    /// Valeur de `DeviceKind`.
    pub kind: i32,
    pub platform: String,
    /// Adresses du serveur, essayées dans l'ordre.
    pub server_addresses: Vec<String>,
    pub server_device_id: String,
    pub server_name: String,
    pub ca_fingerprint: String,
}

/// Dossier de données d'un appareil.
#[derive(Debug, Clone)]
pub struct Profile {
    dir: PathBuf,
}

impl Profile {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Profile { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub fn database_path(&self) -> PathBuf {
        self.path("client.db")
    }

    /// L'appareil est-il appairé ?
    pub fn is_paired(&self) -> bool {
        self.path("device.toml").exists()
    }

    pub fn load_config(&self) -> Result<DeviceConfig> {
        let text = fs::read_to_string(self.path("device.toml"))
            .with_context(|| format!("appareil non appairé ({})", self.dir.display()))?;
        Ok(toml::from_str(&text)?)
    }

    pub fn save_config(&self, config: &DeviceConfig) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        write_atomic(
            &self.path("device.toml"),
            toml::to_string_pretty(config)?.as_bytes(),
            false,
        )
    }

    /// Enregistre le résultat d'un appairage.
    pub fn save_identity(
        &self,
        key: &DeviceKey,
        certificate_der: &[u8],
        ca_der: &[u8],
    ) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        write_atomic(&self.path("identity.key"), key.to_pem().as_bytes(), true)?;
        write_atomic(&self.path("device.der"), certificate_der, false)?;
        write_atomic(&self.path("ca.der"), ca_der, false)?;
        Ok(())
    }

    /// Configuration TLS pour se connecter au serveur.
    pub fn client_tls(&self) -> Result<ClientTls> {
        let key = DeviceKey::from_pem(&fs::read_to_string(self.path("identity.key"))?)?;
        Ok(ClientTls {
            trust: TrustAnchor::Certificate(fs::read(self.path("ca.der"))?),
            identity: Some(ClientIdentity {
                certificate_der: fs::read(self.path("device.der"))?,
                key_pkcs8: key.pkcs8_der(),
            }),
        })
    }

    /// Oublie l'appairage (après une révocation par exemple). Le cache est supprimé.
    pub fn forget(&self) -> Result<()> {
        for name in [
            "device.toml",
            "identity.key",
            "device.der",
            "ca.der",
            "client.db",
        ] {
            let p = self.path(name);
            if p.exists() {
                fs::remove_file(&p).with_context(|| format!("suppression de {}", p.display()))?;
            }
        }
        for suffix in ["client.db-wal", "client.db-shm"] {
            let _ = fs::remove_file(self.path(suffix));
        }
        Ok(())
    }
}

fn write_atomic(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).with_context(|| format!("écriture de {}", tmp.display()))?;
    if private {
        restrict_permissions(&tmp)?;
    }
    fs::rename(&tmp, path).with_context(|| format!("écriture de {}", path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> Result<()> {
    // Windows : le dossier de données est dans le profil utilisateur (ACL héritées).
    Ok(())
}
