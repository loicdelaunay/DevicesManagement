//! Cœur partagé du processus Android.
//!
//! Le service d'arrière-plan (Kotlin) et l'interface (activité native Slint)
//! vivent dans le même processus : ils partagent un seul runtime tokio et un
//! seul [`Client`]. Les commandes reçues du serveur sont transmises à la
//! plateforme (Kotlin) qui les exécute et renvoie le résultat.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{Context, Result};
use relais_core::{Client, ClientEvent, ClientOptions, ConnectionState, FramePush, Profile};
use relais_crypto::PairingUri;
use relais_proto::{DeviceKind, ScreenFrame, SetClipboard, command, now_ms};
use serde_json::json;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::broadcast::error::RecvError;

use crate::model;

/// Ce que la plateforme (Kotlin) reçoit du cœur.
pub trait PlatformSink: Send + Sync + 'static {
    /// Commande à exécuter ; répondre avec [`Core::report_result`].
    fn on_command(&self, id: &str, kind: &str, json: &str);
    /// État de connexion : "connected", "connecting", "offline", "revoked".
    fn on_connection(&self, state: &str);
    /// Autre événement : `screen_request`, `screen_input`, `screen_stopped`,
    /// `file_received` (données en JSON).
    fn on_event(&self, kind: &str, json: &str);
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

/// Dossiers de fichiers choisis par la plateforme.
#[derive(Clone, Default)]
struct FileAreas {
    shared: Option<PathBuf>,
    inbox: Option<PathBuf>,
}

pub struct Core {
    runtime: Runtime,
    profile: Profile,
    client: Mutex<Option<Arc<Client>>>,
    files: Mutex<FileAreas>,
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
            files: Mutex::new(FileAreas::default()),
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
        let files = lock(&self.files).clone();
        let options = ClientOptions {
            app_version: relais_core::app_version().to_owned(),
            platform: "android".to_owned(),
            shared_dir: files.shared,
            inbox_dir: files.inbox,
            low_power: true,
            capabilities: relais_proto::feature::ALL
                .iter()
                .map(|f| (*f).to_owned())
                .collect(),
            direct_screen: true,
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
                    Ok(ClientEvent::FeaturesChanged) => sink.on_event("features_changed", "{}"),
                    Ok(ClientEvent::ScreenRequested {
                        session_id,
                        from,
                        settings,
                        codecs,
                    }) => {
                        let name = weak
                            .upgrade()
                            .map(|c| c.state().device_name(&from).to_owned())
                            .unwrap_or(from);
                        let data = json!({
                            "sessionId": session_id, "from": name,
                            "maxWidth": settings.max_width, "fps": settings.fps,
                            "quality": settings.quality, "bitrateKbps": settings.bitrate_kbps,
                            "codecs": codecs,
                        });
                        sink.on_event("screen_request", &data.to_string());
                    }
                    Ok(ClientEvent::ScreenSettings {
                        session_id,
                        settings,
                    }) => {
                        let data = json!({
                            "sessionId": session_id, "maxWidth": settings.max_width,
                            "fps": settings.fps, "quality": settings.quality,
                            "bitrateKbps": settings.bitrate_kbps,
                        });
                        sink.on_event("screen_settings", &data.to_string());
                    }
                    Ok(ClientEvent::ScreenInput { session_id, input }) => {
                        if let Some(data) = model::input_to_json(&input) {
                            let data = format!(
                                r#"{{"sessionId":{},"input":{data}}}"#,
                                serde_json::Value::from(session_id)
                            );
                            sink.on_event("screen_input", &data);
                        }
                    }
                    Ok(ClientEvent::ScreenPath { session_id, direct }) => {
                        let data = json!({ "sessionId": session_id, "direct": direct });
                        sink.on_event("screen_path", &data.to_string());
                    }
                    Ok(ClientEvent::ScreenStopped { session_id }) => {
                        let data = json!({ "sessionId": session_id });
                        sink.on_event("screen_stopped", &data.to_string());
                    }
                    Ok(ClientEvent::Transfer(t)) if t.incoming && t.finished => {
                        if let (None, Some(path)) = (&t.error, &t.path) {
                            let from = weak
                                .upgrade()
                                .map(|c| c.state().device_name(&t.peer).to_owned())
                                .unwrap_or_default();
                            let data = json!({
                                "path": path.to_string_lossy(), "name": t.name, "from": from,
                            });
                            sink.on_event("file_received", &data.to_string());
                        }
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

    /// La fonction est-elle active ? (`true` tant que l'appareil n'est pas appairé.)
    pub fn feature_enabled(&self, name: &str) -> bool {
        self.client().is_none_or(|c| c.feature_enabled(name))
    }

    /// Active ou coupe une fonction de synchronisation.
    pub fn set_feature(&self, name: &str, enabled: bool) -> Result<()> {
        match self.client() {
            Some(client) => {
                let _guard = self.runtime.enter();
                client.set_feature(name, enabled)
            }
            None => Ok(()),
        }
    }

    /// Dossiers partagé (parcouru par les autres appareils) et de réception.
    pub fn configure_files(&self, shared: Option<PathBuf>, inbox: PathBuf) {
        *lock(&self.files) = FileAreas {
            shared: shared.clone(),
            inbox: Some(inbox.clone()),
        };
        if let Some(client) = self.client() {
            client.set_file_areas(shared, inbox);
        }
    }

    /// Dossiers configurés (partagé, réception).
    pub fn file_areas(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        let files = lock(&self.files).clone();
        (files.shared, files.inbox)
    }

    /// Appareils en ligne vers lesquels envoyer un fichier (JSON pour Kotlin).
    pub fn devices_json(&self) -> String {
        let Some(client) = self.client() else {
            return "[]".into();
        };
        let state = client.state();
        let list: Vec<_> = state
            .devices
            .iter()
            .filter(|d| d.online && d.id != state.device_id)
            .map(|d| {
                let kind = match DeviceKind::try_from(d.kind) {
                    Ok(DeviceKind::Server) => "server",
                    Ok(DeviceKind::Phone) => "phone",
                    Ok(DeviceKind::Tablet) => "tablet",
                    _ => "desktop",
                };
                json!({ "id": d.id, "name": d.name, "kind": kind })
            })
            .collect();
        serde_json::Value::from(list).to_string()
    }

    /// Envoie un fichier à un appareil (bloquant). Renvoie le nom enregistré.
    pub fn send_file_blocking(&self, target: &str, path: &Path) -> Result<String> {
        let client = self.client().context("téléphone non connecté")?;
        self.runtime.block_on(client.upload_file(target, path))
    }

    /// Copie un texte dans le presse-papiers des ordinateurs en ligne.
    /// Renvoie le nombre d'appareils visés.
    pub fn send_clipboard(&self, text: &str) -> usize {
        let Some(client) = self.client() else {
            return 0;
        };
        let targets: Vec<String> = {
            let state = client.state();
            state
                .devices
                .iter()
                .filter(|d| d.online && d.id != state.device_id)
                .filter(|d| DeviceKind::try_from(d.kind) == Ok(DeviceKind::Desktop))
                .map(|d| d.id.clone())
                .collect()
        };
        let body = || {
            command::Body::SetClipboard(SetClipboard {
                text: text.to_owned(),
            })
        };
        targets
            .iter()
            .filter(|target| client.send_command(target, body()).is_ok())
            .count()
    }

    /// Image de l'écran (JPEG, ou unité vidéo `h264` / `av1`) pour une session
    /// en cours. Voir [`FramePush`] ; `Closed` aussi sans client.
    pub fn push_screen_frame(
        &self,
        session_id: &str,
        data: Vec<u8>,
        (width, height): (u32, u32),
        codec: &str,
        keyframe: bool,
    ) -> FramePush {
        let Some(client) = self.client() else {
            return FramePush::Closed;
        };
        client.push_screen_frame(
            session_id,
            ScreenFrame {
                data,
                width,
                height,
                timestamp_ms: now_ms(),
                codec: codec.to_owned(),
                keyframe,
                seq: 0,
            },
        )
    }

    /// Refuse ou interrompt une session d'écran avec un message pour le spectateur.
    pub fn reject_screen(&self, session_id: &str, reason: &str) {
        if let Some(client) = self.client() {
            let _guard = self.runtime.enter();
            client.reject_screen(session_id, reason);
        }
    }

    /// Termine une session d'écran.
    pub fn stop_screen(&self, session_id: &str) {
        if let Some(client) = self.client() {
            client.stop_screen(session_id);
        }
    }

    pub fn connection_state(&self) -> &'static str {
        self.client()
            .map(|c| connection_name(c.connection_state()))
            .unwrap_or("offline")
    }
}
