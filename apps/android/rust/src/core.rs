//! Cœur partagé du processus Android.
//!
//! Le service d'arrière-plan (Kotlin) et l'interface (activité native Slint)
//! vivent dans le même processus : ils partagent un seul runtime tokio et un
//! seul [`Client`]. Les commandes reçues du serveur sont transmises à la
//! plateforme (Kotlin) qui les exécute et renvoie le résultat.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{Context, Result};
use relais_core::{Client, ClientEvent, ClientOptions, ConnectionState, Profile};
use relais_crypto::PairingUri;
use relais_proto::DeviceKind;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::broadcast::error::RecvError;

use crate::model;

/// Ce que la plateforme (Kotlin) reçoit du cœur.
pub trait PlatformSink: Send + Sync + 'static {
    /// Commande à exécuter ; répondre avec [`Core::report_result`].
    fn on_command(&self, id: &str, kind: &str, json: &str);
    /// État de connexion : "connected", "connecting", "offline", "revoked".
    fn on_connection(&self, state: &str);
}

/// Nom d'un état de connexion pour la plateforme.
pub fn connection_name(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connected => "connected",
        ConnectionState::Connecting => "connecting",
        ConnectionState::Disconnected => "offline",
        ConnectionState::Revoked => "revoked",
    }
}

pub struct Core {
    runtime: Runtime,
    profile: Profile,
    client: Mutex<Option<Arc<Client>>>,
    sink: Arc<dyn PlatformSink>,
}

static CORE: OnceLock<Core> = OnceLock::new();

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Initialise le cœur une fois par processus (les appels suivants le renvoient).
pub fn init(data_dir: PathBuf, sink: Arc<dyn PlatformSink>) -> &'static Core {
    CORE.get_or_init(|| Core::new(data_dir, sink))
}

/// Cœur déjà initialisé.
pub fn get() -> Option<&'static Core> {
    CORE.get()
}

impl Core {
    fn new(data_dir: PathBuf, sink: Arc<dyn PlatformSink>) -> Core {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("relais-core")
            .enable_all()
            .build()
            .expect("runtime tokio");
        Core {
            runtime,
            profile: Profile::new(data_dir),
            client: Mutex::new(None),
            sink,
        }
    }

    pub fn handle(&self) -> Handle {
        self.runtime.handle().clone()
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    pub fn is_paired(&self) -> bool {
        self.profile.is_paired()
    }

    pub fn client(&self) -> Option<Arc<Client>> {
        lock(&self.client).clone()
    }

    /// Démarre le client (ou renvoie celui qui tourne déjà).
    pub fn start_client(&self) -> Result<Arc<Client>> {
        let mut slot = lock(&self.client);
        if let Some(client) = slot.as_ref() {
            return Ok(client.clone());
        }
        let options = ClientOptions {
            app_version: relais_core::app_version().to_owned(),
            platform: "android".to_owned(),
        };
        let client = {
            let _guard = self.runtime.enter();
            Arc::new(Client::start(self.profile.clone(), options)?)
        };
        self.spawn_forwarder(&client);
        *slot = Some(client.clone());
        Ok(client)
    }

    /// Démarre le client si l'appareil est appairé.
    pub fn ensure_started(&self) -> Result<Option<Arc<Client>>> {
        if !self.is_paired() {
            return Ok(None);
        }
        self.start_client().map(Some)
    }

    /// Arrête le client (dissociation).
    pub fn stop_client(&self) {
        if let Some(client) = lock(&self.client).take() {
            self.runtime.spawn(async move { client.shutdown().await });
        }
        self.sink.on_connection("offline");
    }

    fn spawn_forwarder(&self, client: &Arc<Client>) {
        let mut rx = client.subscribe();
        let sink = self.sink.clone();
        let weak = Arc::downgrade(client);
        self.runtime.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ClientEvent::Command(cmd)) => match model::command_to_platform(&cmd) {
                        Some(c) => sink.on_command(&cmd.id, c.kind, &c.json),
                        None => {
                            if let Some(client) = weak.upgrade() {
                                let _ = client.report_result(&cmd.id, Err("commande vide".into()));
                            }
                        }
                    },
                    Ok(ClientEvent::Connection(state)) => {
                        sink.on_connection(connection_name(state))
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    /// Appaire le téléphone (bloquant : à appeler hors du runtime) et démarre le client.
    /// Renvoie le code de vérification.
    pub fn pair_blocking(&self, link: &str, name: &str) -> Result<String> {
        let uri: PairingUri = link.trim().parse()?;
        let name = if name.trim().is_empty() {
            "Téléphone"
        } else {
            name.trim()
        };
        let outcome = self.runtime.block_on(relais_core::pair(
            &self.profile,
            &uri,
            name,
            DeviceKind::Phone,
            "android",
        ))?;
        self.start_client()?;
        Ok(outcome.verification_code)
    }

    /// Publie un événement venant de la plateforme. `Ok(false)` si non appairé.
    pub fn publish(&self, kind: &str, json: &str) -> Result<bool> {
        let Some(client) = self.client() else {
            return Ok(false);
        };
        let body = model::event_from_json(kind, json)
            .with_context(|| format!("événement « {kind} » invalide"))?;
        client.publish(body)?;
        Ok(true)
    }

    pub fn report_result(&self, command_id: &str, ok: bool, error: &str) -> Result<()> {
        let client = self.client().context("client arrêté")?;
        client.report_result(command_id, if ok { Ok(()) } else { Err(error.to_owned()) })
    }

    pub fn update_status(&self, json: &str) -> Result<()> {
        if let Some(client) = self.client() {
            client.update_status(model::status_from_json(json)?);
        }
        Ok(())
    }

    /// Reconnexion immédiate (réseau retrouvé, sortie de veille).
    pub fn wake(&self) {
        if let Some(client) = self.client() {
            client.wake();
        }
    }

    pub fn connection_state(&self) -> &'static str {
        self.client()
            .map(|c| connection_name(c.connection_state()))
            .unwrap_or("offline")
    }
}
