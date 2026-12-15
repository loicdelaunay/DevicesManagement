//! Connexion permanente d'un appareil au serveur.
//!
//! Le [`Client`] tourne dans une tâche tokio : il se reconnecte seul (délai
//! exponentiel), rattrape les événements manqués, envoie la boîte d'envoi
//! persistante (événements et commandes émis hors ligne) et diffuse des
//! [`ClientEvent`] à l'interface.
//!
//! Synchronisation : le client mémorise un « filigrane », le plus grand numéro
//! de séquence `n` tel que tous les événements jusqu'à `n` ont été reçus. Il
//! l'envoie dans `Hello` ; le serveur renvoie tout ce qui suit.

mod tunnels;

pub use tunnels::{
    FramePush, ScreenControl, ScreenViewer, TransferProgress, ViewerEvent, WeakScreenControl,
};

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use prost::Message;
use relais_net::{ClientConnection, ClientTls, FrameWriter, FramedStream};
use relais_proto::{
    Command, CommandResult, CreatePairingLink, DeviceStatus, Event, Frame, Hello, PROTOCOL_VERSION,
    RenameDevice, RevokeDevice, SetFeatures, UpdateInfo, command, error_code, event, frame, new_id,
    now_ms,
};
use relais_store::ClientStore;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::profile::{DeviceConfig, Profile};
use crate::state::State;

/// Paramètres de démarrage.
#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub app_version: String,
    pub platform: String,
    /// Dossier que les autres appareils peuvent parcourir et télécharger
    /// (`None` : rien n'est partagé).
    pub shared_dir: Option<PathBuf>,
    /// Dossier où arrivent les fichiers envoyés par les autres appareils
    /// (par défaut `inbox/` dans le dossier de l'appareil).
    pub inbox_dir: Option<PathBuf>,
    /// Appareil sur batterie (téléphone) : maintien de connexion espacé et
    /// reconnexions moins fréquentes quand le serveur est injoignable.
    pub low_power: bool,
    /// Fonctions que cet appareil sait faire (voir [`relais_proto::feature`]).
    pub capabilities: Vec<String>,
    /// Contrôle à distance : vidéo et gestes en direct quand les deux appareils
    /// sont sur le même réseau (sinon, et en secours, par le serveur).
    pub direct_screen: bool,
}

impl Default for ClientOptions {
    fn default() -> Self {
        ClientOptions {
            app_version: crate::app_version().to_owned(),
            platform: std::env::consts::OS.to_owned(),
            shared_dir: None,
            inbox_dir: None,
            low_power: false,
            capabilities: relais_proto::feature::ALL
                .iter()
                .map(|f| (*f).to_owned())
                .collect(),
            direct_screen: true,
        }
    }
}

/// État de la connexion au serveur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    /// Connecté et synchronisé.
    Connected,
    Disconnected,
    /// L'appareil a été révoqué : plus de reconnexion.
    Revoked,
}

/// Notifications émises vers l'interface.
#[derive(Debug, Clone)]
pub enum ClientEvent {
    Connection(ConnectionState),
    /// La liste des appareils (ou leur état) a changé.
    DevicesChanged,
    /// Les fonctions actives de cet appareil ont changé.
    FeaturesChanged,
    /// Version du serveur ou dernière version publiée connue (voir [`Client::server_info`]).
    ServerInfo,
    /// Nouvel événement synchronisé (déjà appliqué à l'état).
    Event(Event),
    /// Commande à exécuter par cet appareil ; répondre avec [`Client::report_result`].
    Command(Command),
    /// Le serveur a pris en charge une commande envoyée par cet appareil.
    CommandAck {
        command_id: String,
        delivered: bool,
    },
    /// Résultat d'une commande envoyée par cet appareil.
    CommandResult(CommandResult),
    /// Rattrapage terminé après une (re)connexion.
    Synced,
    /// Progression ou fin d'un transfert de fichier (envoi ou réception).
    Transfer(TransferProgress),
    /// Un appareil demande à voir l'écran de celui-ci : envoyer les images avec
    /// [`Client::push_screen_frame`], ou refuser avec [`Client::reject_screen`].
    ScreenRequested {
        session_id: String,
        from: String,
        /// Définition, images par seconde, qualité, débit et latence demandés (0 = défaut).
        settings: relais_proto::StreamSettings,
        /// Formats que le spectateur sait décoder, du préféré au moins bon
        /// (voir [`relais_proto::codec`]) ; toujours au moins `jpeg`.
        codecs: Vec<String>,
    },
    /// Le spectateur change les réglages de la session en cours.
    ScreenSettings {
        session_id: String,
        settings: relais_proto::StreamSettings,
    },
    /// Geste ou saisie envoyé par l'appareil qui regarde l'écran.
    ScreenInput {
        session_id: String,
        input: relais_proto::InputEvent,
    },
    /// La session d'écran est terminée (fermée par l'un ou l'autre côté).
    ScreenStopped {
        session_id: String,
    },
    /// Chemin de la session d'écran : `true` en direct (même réseau), `false`
    /// par le serveur (repli).
    ScreenPath {
        session_id: String,
        direct: bool,
    },
}

enum Request {
    Flush,
    Status,
    Result(CommandResult),
    Admin(Frame, oneshot::Sender<Result<()>>),
    PairingLink(u32, oneshot::Sender<Result<String>>),
    Wake,
    /// Fonctions coupées modifiées : à annoncer au serveur.
    Features,
    /// Synchronisation complète (fonction réactivée).
    Resync,
    Shutdown,
}

enum SessionEnd {
    Shutdown,
    Revoked,
    Lost,
    /// Reconnexion immédiate pour une synchronisation complète.
    Resync,
}

const WATERMARK_KEY: &str = "sync_watermark";
const DISABLED_KEY: &str = "disabled_features";

struct Inner {
    config: DeviceConfig,
    options: ClientOptions,
    profile: Profile,
    store: ClientStore,
    state: Mutex<State>,
    connection: Mutex<ConnectionState>,
    events: broadcast::Sender<ClientEvent>,
    in_flight: Mutex<HashSet<String>>,
    last_status: Mutex<Option<DeviceStatus>>,
    /// Passe à `true` à l'arrêt : interrompt aussi une tentative de connexion en cours.
    stopping: watch::Sender<bool>,
    /// Connexion QUIC en cours (pour ouvrir des tunnels).
    link: Mutex<Option<relais_net::Connection>>,
    /// Dossiers partagé et de réception.
    files: Mutex<tunnels::FileSettings>,
    /// Sessions d'écran servies par cet appareil : identifiant → file des images.
    screens: Mutex<HashMap<String, tunnels::ScreenSession>>,
    /// Fonctions coupées par l'utilisateur sur cet appareil.
    disabled: Mutex<HashSet<String>>,
    /// Version du serveur et dernière version publiée qu'il connaît.
    server: Mutex<ServerInfo>,
}

/// Ce que le serveur annonce de lui-même à la connexion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerInfo {
    /// `true` une fois que le serveur a répondu (sinon rien n'est encore connu).
    pub reported: bool,
    /// Version du serveur (vide : antérieure à 0.3.0).
    pub version: String,
    /// Dernière version publiée de Relais (vide : inconnue).
    pub latest_version: String,
    pub release_page: String,
    pub download_base: String,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn emit(&self, event: ClientEvent) {
        let _ = self.events.send(event);
    }

    fn set_connection(&self, state: ConnectionState) {
        let changed = {
            let mut current = lock(&self.connection);
            let changed = *current != state;
            *current = state;
            changed
        };
        if changed {
            self.emit(ClientEvent::Connection(state));
        }
    }

    fn watermark(&self) -> u64 {
        self.store
            .get(WATERMARK_KEY)
            .ok()
            .flatten()
            .and_then(|v| v.try_into().ok().map(u64::from_be_bytes))
            .unwrap_or(0)
    }

    fn set_watermark(&self, value: u64) -> Result<()> {
        self.store.set(WATERMARK_KEY, &value.to_be_bytes())
    }

    /// Avance le filigrane tant que les événements suivants sont présents.
    fn advance_watermark(&self) -> Result<()> {
        let mut wm = self.watermark();
        let start = wm;
        while self.store.has_event(wm + 1)? {
            wm += 1;
        }
        if wm != start {
            self.set_watermark(wm)?;
        }
        Ok(())
    }

    /// Mémorise ce que le serveur annonce ; prévient l'interface si cela change.
    fn set_server_info(&self, version: String, update: UpdateInfo) {
        let info = ServerInfo {
            reported: true,
            version,
            latest_version: update.version,
            release_page: update.release_page,
            download_base: update.download_base,
        };
        let changed = {
            let mut current = lock(&self.server);
            let changed = *current != info;
            *current = info;
            changed
        };
        if changed {
            self.emit(ClientEvent::ServerInfo);
        }
    }

    /// La fonction est-elle active sur cet appareil ?
    fn feature_enabled(&self, name: &str) -> bool {
        !lock(&self.disabled).contains(name)
    }

    /// L'événement relève-t-il d'une fonction coupée ?
    fn event_disabled(&self, event: &Event) -> bool {
        event
            .body
            .as_ref()
            .and_then(relais_proto::feature::of_event)
            .is_some_and(|f| !self.feature_enabled(f))
    }

    /// Fonctions coupées, triées (pour le serveur).
    fn disabled_list(&self) -> Vec<String> {
        let mut list: Vec<String> = lock(&self.disabled).iter().cloned().collect();
        list.sort();
        list
    }

    /// Reconstruit l'état depuis le cache local, sans les fonctions coupées.
    fn rebuild_state(&self) -> Result<()> {
        let mut state = State {
            device_id: self.config.device_id.clone(),
            devices: lock(&self.state).devices.clone(),
            ..Default::default()
        };
        for stored in self.store.events()? {
            if let Ok(event) = Event::decode(stored.payload.as_slice())
                && !self.event_disabled(&event)
            {
                state.apply(&event);
            }
        }
        *lock(&self.state) = state;
        Ok(())
    }

    /// Enregistre et applique un événement reçu. Renvoie `true` s'il était nouveau.
    fn record_event(&self, event: Event) -> Result<bool> {
        if event.seq == 0 {
            bail!("événement sans numéro de séquence");
        }
        let fresh = self.store.insert_event(event.seq, &event.encode_to_vec())?;
        self.advance_watermark()?;
        if fresh && !self.event_disabled(&event) {
            lock(&self.state).apply(&event);
            self.emit(ClientEvent::Event(event));
        }
        Ok(fresh)
    }

    fn enqueue(&self, id: &str, frame: &Frame) -> Result<()> {
        self.store.outbox_push(id, now_ms(), &frame.encode_to_vec())
    }
}

/// Client connecté au serveur Relais.
pub struct Client {
    inner: Arc<Inner>,
    requests: mpsc::UnboundedSender<Request>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Client {
    /// Démarre le client d'un appareil appairé. Doit être appelé depuis un runtime tokio.
    pub fn start(profile: Profile, options: ClientOptions) -> Result<Client> {
        let config = profile.load_config()?;
        let store = ClientStore::open(&profile.database_path())?;
        let disabled: HashSet<String> = store
            .get(DISABLED_KEY)?
            .map(|v| String::from_utf8_lossy(&v).into_owned())
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();

        // Reconstruit l'état depuis le cache local (sans les fonctions coupées).
        let mut state = State {
            device_id: config.device_id.clone(),
            ..Default::default()
        };
        for stored in store.events()? {
            match Event::decode(stored.payload.as_slice()) {
                Ok(event) => {
                    let off = event
                        .body
                        .as_ref()
                        .and_then(relais_proto::feature::of_event)
                        .is_some_and(|f| disabled.contains(f));
                    if !off {
                        state.apply(&event);
                    }
                }
                Err(e) => tracing::warn!("événement {} illisible : {e}", stored.seq),
            }
        }

        let (events, _) = broadcast::channel(1024);
        let files = tunnels::FileSettings {
            shared: options.shared_dir.clone(),
            inbox: options
                .inbox_dir
                .clone()
                .unwrap_or_else(|| profile.dir().join("inbox")),
        };
        let inner = Arc::new(Inner {
            config,
            options,
            profile,
            store,
            state: Mutex::new(state),
            connection: Mutex::new(ConnectionState::Disconnected),
            events,
            in_flight: Mutex::new(HashSet::new()),
            last_status: Mutex::new(None),
            stopping: watch::channel(false).0,
            link: Mutex::new(None),
            files: Mutex::new(files),
            screens: Mutex::new(HashMap::new()),
            disabled: Mutex::new(disabled),
            server: Mutex::new(ServerInfo::default()),
        });
        let (requests, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(inner.clone(), rx));
        Ok(Client {
            inner,
            requests,
            task: Mutex::new(Some(task)),
        })
    }

    /// Configuration de l'appareil.
    pub fn config(&self) -> &DeviceConfig {
        &self.inner.config
    }

    /// Abonnement aux notifications du client.
    pub fn subscribe(&self) -> broadcast::Receiver<ClientEvent> {
        self.inner.events.subscribe()
    }

    /// Accès à l'état courant (verrou court : ne pas le garder pendant un `await`).
    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.inner.state)
    }

    pub fn connection_state(&self) -> ConnectionState {
        *lock(&self.inner.connection)
    }

    /// Publie un événement (notification, SMS, appel…). Il est conservé dans
    /// la boîte d'envoi jusqu'à l'accusé de réception du serveur.
    /// Un événement d'une fonction coupée n'est pas envoyé (identifiant vide).
    pub fn publish(&self, body: event::Body) -> Result<String> {
        if let Some(name) = relais_proto::feature::of_event(&body)
            && !self.inner.feature_enabled(name)
        {
            tracing::debug!("« {name} » coupé : événement non envoyé");
            return Ok(String::new());
        }
        let id = new_id();
        let event = Event {
            id: id.clone(),
            origin: self.inner.config.device_id.clone(),
            timestamp_ms: now_ms(),
            seq: 0,
            body: Some(body),
        };
        self.inner
            .enqueue(&id, &Frame::new(frame::Body::Event(event)))?;
        let _ = self.requests.send(Request::Flush);
        Ok(id)
    }

    /// Envoie une commande à un autre appareil (mise en file s'il est hors ligne).
    pub fn send_command(&self, target: &str, body: command::Body) -> Result<String> {
        let id = new_id();
        let command = Command {
            id: id.clone(),
            origin: self.inner.config.device_id.clone(),
            target: target.to_owned(),
            timestamp_ms: now_ms(),
            body: Some(body),
        };
        self.inner
            .enqueue(&id, &Frame::new(frame::Body::Command(command)))?;
        let _ = self.requests.send(Request::Flush);
        Ok(id)
    }

    /// Transmet le résultat d'une commande reçue via [`ClientEvent::Command`].
    pub fn report_result(&self, command_id: &str, outcome: Result<(), String>) -> Result<()> {
        let result = CommandResult {
            command_id: command_id.to_owned(),
            ok: outcome.is_ok(),
            error: outcome.err().unwrap_or_default(),
            executor: self.inner.config.device_id.clone(),
        };
        self.inner
            .store
            .record_executed_command(command_id, now_ms(), &result.encode_to_vec())?;
        lock(&self.inner.in_flight).remove(command_id);
        let _ = self.requests.send(Request::Result(result));
        Ok(())
    }

    /// Met à jour l'état de l'appareil (batterie, réseau…), renvoyé à chaque connexion.
    pub fn update_status(&self, mut status: DeviceStatus) {
        if !self.inner.feature_enabled(relais_proto::feature::STATUS) {
            return;
        }
        status.updated_ms = now_ms();
        *lock(&self.inner.last_status) = Some(status);
        let _ = self.requests.send(Request::Status);
    }

    /// Renomme un appareil de la flotte (connexion requise).
    pub async fn rename_device(&self, device_id: &str, name: &str) -> Result<()> {
        self.admin(Frame::new(frame::Body::RenameDevice(RenameDevice {
            device_id: device_id.to_owned(),
            name: name.to_owned(),
        })))
        .await
    }

    /// Révoque un appareil de la flotte (connexion requise).
    pub async fn revoke_device(&self, device_id: &str) -> Result<()> {
        self.admin(Frame::new(frame::Body::RevokeDevice(RevokeDevice {
            device_id: device_id.to_owned(),
        })))
        .await
    }

    /// Demande au serveur un lien d'appairage pour ajouter un appareil (connexion requise).
    pub async fn create_pairing_link(&self, ttl_minutes: u32) -> Result<String> {
        let (tx, rx) = oneshot::channel();
        self.requests
            .send(Request::PairingLink(ttl_minutes, tx))
            .map_err(|_| anyhow!("client arrêté"))?;
        tokio::time::timeout(Duration::from_secs(15), rx)
            .await
            .map_err(|_| anyhow!("le serveur n'a pas répondu"))?
            .map_err(|_| anyhow!("connexion interrompue"))?
    }

    async fn admin(&self, frame: Frame) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.requests
            .send(Request::Admin(frame, tx))
            .map_err(|_| anyhow!("client arrêté"))?;
        rx.await.map_err(|_| anyhow!("client arrêté"))?
    }

    /// Fonctions que cet appareil sait faire.
    pub fn capabilities(&self) -> &[String] {
        &self.inner.options.capabilities
    }

    /// La fonction est-elle active sur cet appareil ?
    pub fn feature_enabled(&self, name: &str) -> bool {
        self.inner.feature_enabled(name)
    }

    /// Active ou coupe une fonction sur cet appareil. Coupée, elle n'est plus
    /// envoyée et le serveur ne transmet plus ses données ; réactivée, les
    /// données manquées sont récupérées (synchronisation complète).
    pub fn set_feature(&self, name: &str, enabled: bool) -> Result<()> {
        let changed = {
            let mut disabled = lock(&self.inner.disabled);
            if enabled {
                disabled.remove(name)
            } else {
                disabled.insert(name.to_owned())
            }
        };
        if !changed {
            return Ok(());
        }
        let list = self.inner.disabled_list();
        self.inner
            .store
            .set(DISABLED_KEY, list.join(",").as_bytes())?;
        self.inner.rebuild_state()?;
        if !enabled && name == relais_proto::feature::STATUS {
            *lock(&self.inner.last_status) = None;
        }
        let _ = self.requests.send(Request::Features);
        // Données reçues : récupérer ce qui a été manqué pendant la coupure.
        let receives_data = [
            relais_proto::feature::NOTIFICATIONS,
            relais_proto::feature::MESSAGES,
            relais_proto::feature::CALLS,
        ]
        .contains(&name);
        if enabled && receives_data {
            self.inner.set_watermark(0)?;
            let _ = self.requests.send(Request::Resync);
        }
        self.inner.emit(ClientEvent::FeaturesChanged);
        Ok(())
    }

    /// Version du serveur et dernière version publiée qu'il connaît.
    pub fn server_info(&self) -> ServerInfo {
        lock(&self.inner.server).clone()
    }

    /// Demande une reconnexion immédiate (changement de réseau, sortie de veille…).
    pub fn wake(&self) {
        let _ = self.requests.send(Request::Wake);
    }

    /// Arrête le client et attend la fin de sa tâche.
    pub async fn shutdown(&self) {
        self.inner.stopping.send_replace(true);
        let _ = self.requests.send(Request::Shutdown);
        let task = lock(&self.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    /// Profil (dossier de données) de l'appareil.
    pub fn profile(&self) -> &Profile {
        &self.inner.profile
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.inner.stopping.send_replace(true);
        let _ = self.requests.send(Request::Shutdown);
    }
}

async fn run(inner: Arc<Inner>, mut rx: mpsc::UnboundedReceiver<Request>) {
    let mut backoff = Duration::from_secs(1);
    let mut stopping = inner.stopping.subscribe();
    loop {
        inner.set_connection(ConnectionState::Connecting);
        let started = Instant::now();
        let end = tokio::select! {
            end = session(&inner, &mut rx) => end,
            _ = stopping.wait_for(|stop| *stop) => Ok(SessionEnd::Shutdown),
        };
        match end {
            Ok(SessionEnd::Shutdown) => {
                inner.set_connection(ConnectionState::Disconnected);
                return;
            }
            Ok(SessionEnd::Revoked) => {
                tracing::warn!("cet appareil a été révoqué par le serveur");
                inner.set_connection(ConnectionState::Revoked);
                // Reste joignable pour les demandes de l'interface, sans se reconnecter.
                while let Some(req) = rx.recv().await {
                    match req {
                        Request::Shutdown => return,
                        Request::Admin(_, reply) => {
                            let _ = reply.send(Err(anyhow!("appareil révoqué")));
                        }
                        Request::PairingLink(_, reply) => {
                            let _ = reply.send(Err(anyhow!("appareil révoqué")));
                        }
                        _ => {}
                    }
                }
                return;
            }
            Ok(SessionEnd::Resync) => continue,
            Ok(SessionEnd::Lost) => tracing::info!("connexion au serveur perdue"),
            Err(e) => tracing::info!("connexion au serveur impossible : {e:#}"),
        }
        inner.set_connection(ConnectionState::Disconnected);
        if started.elapsed() > Duration::from_secs(30) {
            backoff = Duration::from_secs(1);
        }

        // Attente avant reconnexion ; les demandes de l'interface restent traitées.
        let sleep = tokio::time::sleep(backoff);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                req = rx.recv() => match req {
                    None | Some(Request::Shutdown) => return,
                    Some(Request::Wake) => break,
                    Some(Request::Admin(_, reply)) => {
                        let _ = reply.send(Err(anyhow!("hors ligne")));
                    }
                    Some(Request::PairingLink(_, reply)) => {
                        let _ = reply.send(Err(anyhow!("hors ligne")));
                    }
                    // Boîte d'envoi et état sont persistants : envoyés à la reconnexion.
                    // Les résultats de commande sont renvoyés quand le serveur relivre la commande.
                    // Annoncées au serveur dans le Hello de la prochaine connexion.
                    Some(Request::Features | Request::Resync) => {}
                    Some(Request::Flush | Request::Status | Request::Result(_)) => {}
                }
            }
        }
        // Serveur injoignable : sur batterie, on espace davantage les tentatives
        // (le retour du réseau déclenche de toute façon une reconnexion immédiate).
        let max_backoff = if inner.options.low_power { 300 } else { 60 };
        backoff = (backoff * 2).min(Duration::from_secs(max_backoff));
    }
}

async fn connect_any(
    addresses: &[String],
    tls: &ClientTls,
    profile: relais_net::LinkProfile,
) -> Result<ClientConnection> {
    let mut last = anyhow!("aucune adresse de serveur configurée");
    for address in addresses {
        match relais_net::connect_with(address, tls, profile).await {
            Ok(c) => return Ok(c),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn closed_by_revocation(conn: &relais_net::Connection) -> bool {
    matches!(
        conn.close_reason(),
        Some(quinn::ConnectionError::ApplicationClosed(close))
            if close.error_code == relais_net::VarInt::from_u32(error_code::UNAUTHORIZED)
    )
}

async fn session(
    inner: &Arc<Inner>,
    rx: &mut mpsc::UnboundedReceiver<Request>,
) -> Result<SessionEnd> {
    let tls = inner.profile.client_tls()?;
    let profile = if inner.options.low_power {
        relais_net::LinkProfile::LowPower
    } else {
        relais_net::LinkProfile::Standard
    };
    let conn = connect_any(&inner.config.server_addresses, &tls, profile).await?;
    let mut stream = FramedStream::open(&conn.connection).await?;
    stream
        .send(&Frame::new(frame::Body::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            app_version: inner.options.app_version.clone(),
            platform: inner.options.platform.clone(),
            last_event_seq: inner.watermark(),
            capabilities: inner.options.capabilities.clone(),
            disabled_features: inner.disabled_list(),
        })))
        .await?;
    let (mut writer, mut reader) = stream.split();

    // Tunnels entrants (fichiers, écran) ouverts par d'autres appareils via le serveur.
    *lock(&inner.link) = Some(conn.connection.clone());
    let tunnel_acceptor = {
        let inner = inner.clone();
        let connection = conn.connection.clone();
        tokio::spawn(async move {
            while let Ok((send, recv)) = connection.accept_bi().await {
                tokio::spawn(tunnels::serve_incoming(inner.clone(), send, recv));
            }
        })
    };

    let (in_tx, mut in_rx) = mpsc::channel::<Result<Frame>>(256);
    let reader_task = tokio::spawn(async move {
        loop {
            let item = match reader.recv().await {
                Ok(Some(frame)) => Ok(frame),
                Ok(None) => Err(anyhow!("flux fermé par le serveur")),
                Err(e) => Err(e),
            };
            let stop = item.is_err();
            if in_tx.send(item).await.is_err() || stop {
                break;
            }
        }
    });

    let teardown = SessionTeardown {
        inner: inner.clone(),
        connection: conn.connection.clone(),
        endpoint: conn.endpoint.clone(),
        tasks: vec![reader_task, tunnel_acceptor],
    };

    let mut ctx = Session {
        inner: inner.clone(),
        synced: false,
        sent: HashSet::new(),
        pending_link: None,
    };
    let end = loop {
        tokio::select! {
            item = in_rx.recv() => match item {
                Some(Ok(frame)) => {
                    if let Some(end) = ctx.handle_frame(frame, &mut writer).await? {
                        break end;
                    }
                }
                Some(Err(e)) => {
                    if closed_by_revocation(&conn.connection) {
                        break SessionEnd::Revoked;
                    }
                    tracing::debug!("lecture interrompue : {e:#}");
                    break SessionEnd::Lost;
                }
                None => break SessionEnd::Lost,
            },
            req = rx.recv() => match req {
                None | Some(Request::Shutdown) => {
                    conn.connection.close(0u32.into(), b"au revoir");
                    break SessionEnd::Shutdown;
                }
                Some(Request::Flush) => if ctx.synced { ctx.flush(&mut writer).await? },
                Some(Request::Status) => if ctx.synced { ctx.send_status(&mut writer).await? },
                Some(Request::Result(r)) => {
                    writer.send(&Frame::new(frame::Body::CommandResult(r))).await?;
                }
                Some(Request::Admin(frame, reply)) => {
                    let _ = reply.send(writer.send(&frame).await);
                }
                Some(Request::PairingLink(ttl_minutes, reply)) => {
                    let frame = Frame::new(frame::Body::CreatePairingLink(CreatePairingLink { ttl_minutes }));
                    match writer.send(&frame).await {
                        Ok(()) => ctx.pending_link = Some(reply),
                        Err(e) => {
                            let _ = reply.send(Err(e));
                        }
                    }
                }
                Some(Request::Wake) => {}
                Some(Request::Features) => {
                    writer
                        .send(&Frame::new(frame::Body::SetFeatures(SetFeatures {
                            disabled_features: inner.disabled_list(),
                        })))
                        .await?;
                }
                Some(Request::Resync) => break SessionEnd::Resync,
            }
        }
    };
    drop(teardown);
    Ok(end)
}

/// Fin de session, quelle qu'en soit la cause (y compris l'abandon de la session
/// lors d'un arrêt) : tâches arrêtées, connexion fermée. Sans cela, une connexion
/// abandonnée resterait ouverte (maintien de connexion compris) et continuerait
/// de servir des fichiers après l'arrêt du client.
struct SessionTeardown {
    inner: Arc<Inner>,
    connection: relais_net::Connection,
    endpoint: relais_net::Endpoint,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for SessionTeardown {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        *lock(&self.inner.link) = None;
        self.connection.close(0u32.into(), b"au revoir");
        // Laisse partir l'annonce de fermeture au serveur (1 s au plus), qui sait
        // alors tout de suite que l'appareil est hors ligne.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let endpoint = self.endpoint.clone();
            runtime.spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
            });
        }
    }
}

struct Session {
    inner: Arc<Inner>,
    synced: bool,
    /// Entrées de la boîte d'envoi déjà envoyées pendant cette session.
    sent: HashSet<String>,
    /// Demande de lien d'appairage en attente de réponse.
    pending_link: Option<oneshot::Sender<Result<String>>>,
}

impl Session {
    async fn flush(&mut self, writer: &mut FrameWriter) -> Result<()> {
        for (id, bytes) in self.inner.store.outbox()? {
            if self.sent.contains(&id) {
                continue;
            }
            let frame = Frame::decode(bytes.as_slice()).context("boîte d'envoi corrompue")?;
            writer.send(&frame).await?;
            self.sent.insert(id);
        }
        Ok(())
    }

    async fn send_status(&mut self, writer: &mut FrameWriter) -> Result<()> {
        let status = lock(&self.inner.last_status).clone();
        if let Some(status) = status {
            writer
                .send(&Frame::new(frame::Body::Status(status)))
                .await?;
        }
        Ok(())
    }

    async fn handle_frame(
        &mut self,
        frame: Frame,
        writer: &mut FrameWriter,
    ) -> Result<Option<SessionEnd>> {
        let inner = &self.inner;
        match frame.body {
            Some(frame::Body::Welcome(w)) => {
                if w.latest_event_seq < inner.watermark() {
                    // L'historique du serveur a été réinitialisé : on repart de zéro.
                    tracing::warn!(
                        "historique du serveur réinitialisé : resynchronisation complète"
                    );
                    inner.store.clear_events()?;
                    inner.set_watermark(0)?;
                    *lock(&inner.state) = State {
                        device_id: inner.config.device_id.clone(),
                        ..Default::default()
                    };
                    return Ok(Some(SessionEnd::Resync));
                }
                {
                    let mut state = lock(&inner.state);
                    state.device_id = w.device_id;
                    state.devices = w.devices;
                }
                inner.emit(ClientEvent::DevicesChanged);
                inner.set_server_info(w.server_version, w.update.unwrap_or_default());
            }
            Some(frame::Body::Event(event)) => {
                inner.record_event(event)?;
            }
            Some(frame::Body::SyncComplete(s)) => {
                if s.latest_event_seq > inner.watermark() {
                    inner.set_watermark(s.latest_event_seq)?;
                }
                self.synced = true;
                inner.set_connection(ConnectionState::Connected);
                inner.emit(ClientEvent::Synced);
                self.flush(writer).await?;
                self.send_status(writer).await?;
            }
            Some(frame::Body::EventAck(ack)) => {
                let pending = inner
                    .store
                    .outbox()?
                    .into_iter()
                    .find(|(id, _)| *id == ack.event_id);
                if let Some((id, bytes)) = pending {
                    if let Ok(Frame {
                        body: Some(frame::Body::Event(mut event)),
                    }) = Frame::decode(bytes.as_slice())
                    {
                        event.seq = ack.seq;
                        event.origin = inner.config.device_id.clone();
                        inner.record_event(event)?;
                    }
                    inner.store.outbox_remove(&id)?;
                }
            }
            Some(frame::Body::Command(cmd)) => {
                if let Some(result) = inner.store.executed_command(&cmd.id)? {
                    // Déjà exécutée : on renvoie le résultat sans la rejouer.
                    let result = CommandResult::decode(result.as_slice())?;
                    writer
                        .send(&Frame::new(frame::Body::CommandResult(result)))
                        .await?;
                } else if let Some(name) = cmd
                    .body
                    .as_ref()
                    .and_then(relais_proto::feature::of_command)
                    .filter(|f| !inner.feature_enabled(f))
                {
                    // Fonction coupée sur cet appareil : refus immédiat, sans exécution.
                    let result = CommandResult {
                        command_id: cmd.id.clone(),
                        ok: false,
                        error: format!(
                            "« {} » est désactivé sur cet appareil",
                            relais_proto::feature::label(name)
                        ),
                        executor: inner.config.device_id.clone(),
                    };
                    writer
                        .send(&Frame::new(frame::Body::CommandResult(result)))
                        .await?;
                } else if lock(&inner.in_flight).insert(cmd.id.clone()) {
                    inner.emit(ClientEvent::Command(cmd));
                }
            }
            Some(frame::Body::CommandAck(ack)) => {
                inner.store.outbox_remove(&ack.command_id)?;
                inner.emit(ClientEvent::CommandAck {
                    command_id: ack.command_id,
                    delivered: ack.delivered,
                });
            }
            Some(frame::Body::CommandResult(result)) => {
                inner.emit(ClientEvent::CommandResult(result));
            }
            Some(frame::Body::PairingLink(link)) => {
                if let Some(reply) = self.pending_link.take() {
                    let _ = reply.send(Ok(link.uri));
                }
            }
            Some(frame::Body::UpdateInfo(update)) => {
                let version = lock(&inner.server).version.clone();
                inner.set_server_info(version, update);
            }
            Some(frame::Body::Devices(list)) => {
                lock(&inner.state).devices = list.devices;
                inner.emit(ClientEvent::DevicesChanged);
            }
            Some(frame::Body::Error(e)) => {
                if e.code == error_code::UNAUTHORIZED {
                    return Ok(Some(SessionEnd::Revoked));
                }
                tracing::warn!("erreur du serveur ({}) : {}", e.code, e.message);
            }
            _ => tracing::debug!("trame inattendue ignorée"),
        }
        Ok(None)
    }
}
