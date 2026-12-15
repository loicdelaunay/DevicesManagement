//! Moteur client de Relais, partagé par l'application desktop, l'application
//! Android et l'outil en ligne de commande.
//!
//! - [`profile`] : fichiers de l'appareil (clé, certificat, configuration).
//! - [`pairing`] : appairage avec le serveur à partir d'un lien `relais://pair`.
//! - [`client`] : connexion permanente, synchronisation, file d'envoi hors ligne.
//! - [`state`] : état dérivé des événements (notifications, conversations, appels).

#![forbid(unsafe_code)]

pub mod client;
pub mod pairing;
pub mod profile;
pub mod state;

pub use client::{
    Client, ClientEvent, ClientOptions, ConnectionState, FramePush, ScreenControl, ScreenViewer,
    ServerInfo, TransferProgress, ViewerEvent, WeakScreenControl,
};
pub use pairing::{PairingOutcome, pair};
pub use profile::{DeviceConfig, Profile};
pub use relais_proto as proto;
pub use state::State;

/// Version de l'application (injectée au build de release via `RELAIS_VERSION`).
pub fn app_version() -> &'static str {
    option_env!("RELAIS_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}
