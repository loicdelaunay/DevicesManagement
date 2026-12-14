//! Configuration et fichiers du serveur.
//!
//! Dossier de données :
//!
//! | Fichier        | Contenu                                        |
//! |----------------|------------------------------------------------|
//! | `config.toml`  | configuration ([`Config`])                     |
//! | `ca.key`       | clé privée de l'autorité de la flotte (0600)   |
//! | `ca.der`       | certificat de l'autorité                       |
//! | `server.key`   | clé privée du serveur (0600)                   |
//! | `server.der`   | certificat TLS du serveur                      |
//! | `relais.db`    | base SQLite (appareils, historique, commandes) |

use std::fs;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Port UDP par défaut (QUIC).
pub const DEFAULT_PORT: u16 = 4433;

fn default_retention_days() -> u32 {
    90
}
fn default_command_ttl_hours() -> u32 {
    24
}
fn default_pairing_ttl_minutes() -> u32 {
    10
}
fn yes() -> bool {
    true
}
fn default_update_check_hours() -> u32 {
    12
}
fn default_update_url() -> String {
    relais_update::DEFAULT_API.to_owned()
}

/// Configuration du serveur (`config.toml`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Config {
    /// Nom affiché dans les applications.
    pub name: String,
    /// Adresse d'écoute QUIC (UDP).
    pub listen: SocketAddr,
    /// Adresses annoncées dans les liens d'appairage (`hôte:port`), dans l'ordre de préférence :
    /// domaine public, IP du réseau local, adresse VPN…
    pub public_addresses: Vec<String>,
    /// Durée de conservation de l'historique, en jours (0 = illimitée).
    #[serde(default = "default_retention_days")]
    pub retention_days: u32,
    /// Durée de validité d'une commande en attente (appareil cible hors ligne), en heures.
    #[serde(default = "default_command_ttl_hours")]
    pub command_ttl_hours: u32,
    /// Durée de validité d'un lien d'appairage, en minutes.
    #[serde(default = "default_pairing_ttl_minutes")]
    pub pairing_ttl_minutes: u32,
    /// Vérifier les nouvelles versions publiées (false : réseau isolé).
    #[serde(default = "yes")]
    pub update_check: bool,
    /// Installer automatiquement les nouvelles versions du serveur.
    #[serde(default = "yes")]
    pub auto_update: bool,
    /// Heures entre deux vérifications.
    #[serde(default = "default_update_check_hours")]
    pub update_check_hours: u32,
    /// Adresse de la dernière version publiée (API des releases GitHub).
    #[serde(default = "default_update_url")]
    pub update_url: String,
}

/// Emplacements des fichiers du serveur.
#[derive(Debug, Clone)]
pub struct Paths {
    pub data_dir: PathBuf,
}

impl Paths {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Paths {
            data_dir: data_dir.into(),
        }
    }

    pub fn config(&self) -> PathBuf {
        self.data_dir.join("config.toml")
    }
    pub fn ca_key(&self) -> PathBuf {
        self.data_dir.join("ca.key")
    }
    pub fn ca_cert(&self) -> PathBuf {
        self.data_dir.join("ca.der")
    }
    pub fn server_key(&self) -> PathBuf {
        self.data_dir.join("server.key")
    }
    pub fn server_cert(&self) -> PathBuf {
        self.data_dir.join("server.der")
    }
    /// Espace de fichiers du serveur (visible et alimenté depuis les appareils).
    pub fn files(&self) -> PathBuf {
        self.data_dir.join("files")
    }

    pub fn database(&self) -> PathBuf {
        self.data_dir.join("relais.db")
    }

    pub fn is_initialized(&self) -> bool {
        self.config().exists()
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| {
            format!(
                "lecture de {} (lancez d'abord `relaisd init`)",
                path.display()
            )
        })?;
        let config: Config = toml::from_str(&text)
            .with_context(|| format!("configuration invalide : {}", path.display()))?;
        if config.public_addresses.is_empty() {
            bail!("`public_addresses` doit contenir au moins une adresse");
        }
        Ok(config)
    }

    pub fn to_toml(&self) -> Result<String> {
        let body = toml::to_string_pretty(self)?;
        Ok(format!(
            "# Configuration du serveur Relais.\n\
             # `public_addresses` : adresses (hôte:port) que les appareils utilisent pour joindre\n\
             # ce serveur, par ordre de préférence. Ouvrez le port UDP correspondant.\n\n{body}"
        ))
    }
}

/// Écrit un fichier ; les fichiers privés sont restreints au propriétaire.
pub fn write_file(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).with_context(|| format!("écriture de {}", tmp.display()))?;
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = private;
    fs::rename(&tmp, path).with_context(|| format!("écriture de {}", path.display()))?;
    Ok(())
}

/// Adresse IP locale utilisée pour sortir sur le réseau (aucun paquet n'est envoyé).
pub fn detect_local_ip() -> Option<std::net::IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}
