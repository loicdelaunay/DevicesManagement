//! Serveur on-premise de Relais.
//!
//! Rôles :
//! - autorité de la flotte : appairage des appareils par lien/QR code ;
//! - hub : relaie événements et commandes entre appareils, met les commandes
//!   en file pour les appareils hors ligne ;
//! - historique : conserve les événements pour la synchronisation ;
//! - appareil à part entière : publie son état (CPU, mémoire, disque) et ses
//!   propres notifications (nouvel appareil, disque plein…).

#![forbid(unsafe_code)]

pub mod config;
pub mod hub;
pub mod update;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use prost::Message;
use relais_crypto::{DeviceId, DeviceKey, FleetCa, PairingUri};
use relais_net::{Connection, Endpoint, FrameWriter, FramedStream, ServerTls, VarInt};
use relais_proto::{
    Command, CommandAck, CommandResult, DeviceInfo, DeviceKind, DeviceList, DeviceStatus, Event,
    EventAck, Frame, NotificationPosted, PROTOCOL_VERSION, PairRequest, PairResponse, PairingLink,
    SetFeatures, SyncComplete, TunnelMessage, TunnelOpen, TunnelReply, UpdateInfo, Welcome,
    command, error_code, event, feature, frame, new_id, now_ms, read_message, tunnel_kind,
    tunnel_message, write_message,
};
use relais_store::{DeviceRecord, ServerStore, StoredCommand, TokenCheck};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub use config::{Config, Paths};
use hub::Hub;

/// Version du serveur.
pub fn version() -> &'static str {
    option_env!("RELAIS_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Paramètres d'initialisation d'un nouveau serveur.
#[derive(Debug, Clone)]
pub struct InitOptions {
    pub name: String,
    pub listen: SocketAddr,
    pub public_addresses: Vec<String>,
}

/// Crée la configuration, l'autorité de la flotte et l'identité du serveur.
pub fn init(paths: &Paths, options: InitOptions) -> Result<Config> {
    if paths.is_initialized() {
        bail!(
            "le serveur est déjà initialisé dans {}",
            paths.data_dir.display()
        );
    }
    fs::create_dir_all(&paths.data_dir)
        .with_context(|| format!("création de {}", paths.data_dir.display()))?;
    let config = Config {
        name: options.name,
        listen: options.listen,
        public_addresses: options.public_addresses,
        retention_days: 90,
        command_ttl_hours: 24,
        pairing_ttl_minutes: 10,
        update_check: true,
        auto_update: true,
        update_check_hours: 12,
        update_url: relais_update::DEFAULT_API.to_owned(),
    };
    if config.public_addresses.is_empty() {
        bail!("au moins une adresse publique est requise");
    }

    let ca = FleetCa::generate(&config.name)?;
    let server_key = DeviceKey::generate()?;
    let server_cert = ca.issue_server_certificate(&server_key)?;
    config::write_file(&paths.ca_key(), ca.key_pem().as_bytes(), true)?;
    config::write_file(&paths.ca_cert(), ca.certificate_der(), false)?;
    config::write_file(&paths.server_key(), server_key.to_pem().as_bytes(), true)?;
    config::write_file(&paths.server_cert(), &server_cert.certificate_der, false)?;

    let store = ServerStore::open(&paths.database())?;
    store.upsert_device(&DeviceRecord {
        id: server_key.device_id().to_string(),
        name: config.name.clone(),
        kind: DeviceKind::Server as i32,
        platform: std::env::consts::OS.to_owned(),
        app_version: version().to_owned(),
        cert_fingerprint: relais_crypto::fingerprint(&server_cert.certificate_der),
        paired_at_ms: now_ms(),
        last_seen_ms: now_ms(),
        revoked: false,
        status: None,
        capabilities: vec![feature::FILES.to_owned(), feature::STATUS.to_owned()],
        disabled_features: Vec::new(),
    })?;
    config::write_file(&paths.config(), config.to_toml()?.as_bytes(), false)?;
    Ok(config)
}

/// Serveur chargé depuis son dossier de données.
pub struct ServerContext {
    pub paths: Paths,
    pub config: Config,
    pub store: ServerStore,
    ca: FleetCa,
    server_key: DeviceKey,
    server_cert: Vec<u8>,
    pub server_id: DeviceId,
}

impl ServerContext {
    pub fn load(paths: Paths) -> Result<Self> {
        let config = Config::load(&paths.config())?;
        let ca = FleetCa::load(
            &fs::read_to_string(paths.ca_key()).context("lecture de ca.key")?,
            fs::read(paths.ca_cert()).context("lecture de ca.der")?,
        )?;
        let server_key = DeviceKey::from_pem(
            &fs::read_to_string(paths.server_key()).context("lecture de server.key")?,
        )?;
        let server_cert = fs::read(paths.server_cert()).context("lecture de server.der")?;
        let store = ServerStore::open(&paths.database())?;
        let server_id = server_key.device_id();
        Ok(ServerContext {
            paths,
            config,
            store,
            ca,
            server_key,
            server_cert,
            server_id,
        })
    }

    /// Empreinte de l'autorité de la flotte.
    pub fn ca_fingerprint(&self) -> String {
        self.ca.fingerprint()
    }

    /// Crée un lien d'appairage à usage unique.
    pub fn create_pairing_uri(&self, ttl: Duration) -> Result<PairingUri> {
        let token = relais_crypto::random_token();
        let now = now_ms();
        self.store.create_pairing_token(
            &relais_crypto::fingerprint(token.as_bytes()),
            now,
            now + ttl.as_millis() as i64,
        )?;
        Ok(PairingUri {
            addresses: self.config.public_addresses.clone(),
            token,
            ca_fingerprint: self.ca.fingerprint(),
            server_name: self.config.name.clone(),
        })
    }
}

/// Serveur en cours d'exécution.
pub struct RunningServer {
    pub local_addr: SocketAddr,
    shared: Arc<Shared>,
    endpoint: Endpoint,
    tasks: Vec<JoinHandle<()>>,
}

impl RunningServer {
    /// Crée un lien d'appairage (équivalent de `relaisd pair`).
    pub fn create_pairing_uri(&self, ttl: Duration) -> Result<PairingUri> {
        self.shared.ctx.create_pairing_uri(ttl)
    }

    pub fn server_id(&self) -> &DeviceId {
        &self.shared.ctx.server_id
    }

    /// Appareils connectés.
    pub fn online_devices(&self) -> HashSet<String> {
        self.shared.hub.online()
    }

    /// Arrête le serveur.
    pub async fn shutdown(self) {
        self.shared.hub.close_all("arret du serveur");
        self.endpoint
            .close(VarInt::from_u32(0), b"arret du serveur");
        for task in &self.tasks {
            task.abort();
        }
        // Laisse partir les annonces de fermeture, sans attendre indéfiniment
        // une connexion dont le client a disparu.
        let _ = tokio::time::timeout(Duration::from_secs(2), self.endpoint.wait_idle()).await;
    }
}

/// Démarre le serveur : écoute QUIC, métriques et maintenance.
pub fn start(ctx: ServerContext) -> Result<RunningServer> {
    // Fonctions du serveur (aussi pour un serveur installé avant leur apparition).
    ctx.store.set_device_features(
        &ctx.server_id.to_string(),
        Some(&[feature::FILES.to_owned(), feature::STATUS.to_owned()]),
        &[],
    )?;
    let tls = ServerTls {
        ca_der: ctx.ca.certificate_der().to_vec(),
        server_cert_der: ctx.server_cert.clone(),
        server_key_pkcs8: ctx.server_key.pkcs8_der(),
    };
    let endpoint = relais_net::server_endpoint(ctx.config.listen, &tls)
        .with_context(|| format!("écoute sur {}", ctx.config.listen))?;
    let local_addr = endpoint.local_addr()?;
    let shared = Arc::new(Shared {
        hub: Hub::default(),
        pair_failures: Mutex::new(HashMap::new()),
        metrics: Mutex::new(Metrics::new(&ctx.paths.data_dir)),
        update: Mutex::new(UpdateInfo::default()),
        announced: Mutex::new(None),
        ctx,
    });

    let accept = {
        let endpoint = endpoint.clone();
        let shared = shared.clone();
        tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let shared = shared.clone();
                tokio::spawn(async move {
                    // Poignée de main bornée : un client disparu en pleine connexion
                    // n'occupe pas le serveur jusqu'au délai d'inactivité.
                    match tokio::time::timeout(HANDSHAKE_TIMEOUT, incoming).await {
                        Ok(Ok(conn)) => shared.handle_connection(conn).await,
                        Ok(Err(e)) => tracing::debug!("poignée de main échouée : {e}"),
                        Err(_) => tracing::debug!("poignée de main trop longue"),
                    }
                });
            }
        })
    };
    let metrics = tokio::spawn(metrics_loop(shared.clone()));
    let maintenance = tokio::spawn(maintenance_loop(shared.clone()));
    let updates = tokio::spawn(update_loop(shared.clone()));
    tracing::info!(
        "serveur « {} » à l'écoute sur {local_addr} (identifiant {})",
        shared.ctx.config.name,
        shared.ctx.server_id
    );
    Ok(RunningServer {
        local_addr,
        shared,
        endpoint,
        tasks: vec![accept, metrics, maintenance, updates],
    })
}

// ====================================================================== État partagé

/// Fenêtre de limitation des échecs d'appairage par adresse IP.
const PAIR_FAILURE_WINDOW: Duration = Duration::from_secs(600);
const PAIR_FAILURE_LIMIT: usize = 10;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CATCH_UP_BATCH: usize = 500;

struct Shared {
    ctx: ServerContext,
    hub: Hub,
    pair_failures: Mutex<HashMap<IpAddr, Vec<Instant>>>,
    metrics: Mutex<Metrics>,
    /// Dernière version publiée connue (vide tant qu'elle n'a pas été vérifiée).
    update: Mutex<UpdateInfo>,
    /// Version plus récente déjà signalée (une seule notification par version).
    announced: Mutex<Option<String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn sanitize_name(name: &str, fallback: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect::<String>()
        .trim()
        .to_owned();
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned
    }
}

impl Shared {
    fn server_id(&self) -> &str {
        self.ctx.server_id.as_str()
    }

    /// Liste des appareils avec leur présence et leur dernier état.
    fn device_list(&self) -> Result<Vec<DeviceInfo>> {
        let online = self.hub.online();
        let server_status = lock(&self.metrics).status.clone();
        let now = now_ms();
        Ok(self
            .ctx
            .store
            .devices()?
            .into_iter()
            .map(|d| {
                let is_server = d.id == self.server_id();
                DeviceInfo {
                    online: is_server || online.contains(&d.id),
                    last_seen_ms: if is_server { now } else { d.last_seen_ms },
                    status: if is_server {
                        Some(server_status.clone())
                    } else {
                        d.status
                            .as_deref()
                            .and_then(|b| DeviceStatus::decode(b).ok())
                    },
                    app_version: if is_server {
                        version().to_owned()
                    } else {
                        d.app_version
                    },
                    id: d.id,
                    name: d.name,
                    kind: d.kind,
                    platform: d.platform,
                    paired_at_ms: d.paired_at_ms,
                    capabilities: d.capabilities,
                    disabled_features: d.disabled_features,
                }
            })
            .collect())
    }

    /// La fonction est-elle coupée sur l'appareil (connecté ou non) ?
    fn target_disabled(&self, device_id: &str, name: &str) -> Result<bool> {
        Ok(self
            .ctx
            .store
            .device(device_id)?
            .is_some_and(|d| d.disabled_features.iter().any(|f| f == name)))
    }

    fn broadcast_devices(&self) {
        match self.device_list() {
            Ok(devices) => self.hub.broadcast(
                &Frame::new(frame::Body::Devices(DeviceList { devices })),
                None,
            ),
            Err(e) => tracing::error!("liste des appareils : {e:#}"),
        }
    }

    /// Publie une notification émise par le serveur lui-même.
    fn notify(&self, key: &str, title: &str, text: &str) {
        let now = now_ms();
        let mut event = Event {
            id: new_id(),
            origin: self.server_id().to_owned(),
            timestamp_ms: now,
            seq: 0,
            body: Some(event::Body::NotificationPosted(NotificationPosted {
                key: key.to_owned(),
                app_package: "relais.server".to_owned(),
                app_name: "Relais".to_owned(),
                title: title.to_owned(),
                text: text.to_owned(),
                posted_ms: now,
                ..Default::default()
            })),
        };
        match self
            .ctx
            .store
            .append_event(&event.id, &event.origin, now, &event.encode_to_vec())
        {
            Ok((seq, _)) => {
                event.seq = seq;
                self.hub
                    .broadcast(&Frame::new(frame::Body::Event(event)), None);
            }
            Err(e) => tracing::error!("notification serveur : {e:#}"),
        }
    }

    async fn handle_connection(self: Arc<Self>, conn: Connection) {
        let remote = conn.remote_address();
        let result = match relais_net::peer_certificate(&conn) {
            None => self.handle_pairing(&conn, remote).await,
            Some(cert) => self.handle_device(&conn, cert).await,
        };
        if let Err(e) = result {
            tracing::debug!("session {remote} terminée : {e:#}");
        }
    }

    // ------------------------------------------------------------------ Appairage

    fn pairing_blocked(&self, ip: IpAddr) -> bool {
        let mut failures = lock(&self.pair_failures);
        let list = failures.entry(ip).or_default();
        list.retain(|t| t.elapsed() < PAIR_FAILURE_WINDOW);
        list.len() >= PAIR_FAILURE_LIMIT
    }

    fn record_pairing_failure(&self, ip: IpAddr) {
        lock(&self.pair_failures)
            .entry(ip)
            .or_default()
            .push(Instant::now());
    }

    async fn handle_pairing(&self, conn: &Connection, remote: SocketAddr) -> Result<()> {
        if self.pairing_blocked(remote.ip()) {
            conn.close(
                VarInt::from_u32(error_code::PAIRING_REFUSED),
                b"trop de tentatives",
            );
            bail!("appairage bloqué pour {}", remote.ip());
        }
        let mut stream =
            tokio::time::timeout(HANDSHAKE_TIMEOUT, FramedStream::accept(conn)).await??;
        let frame = tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.recv())
            .await??
            .context("flux fermé")?;
        let request = match frame.body {
            Some(frame::Body::PairRequest(r)) => r,
            _ => {
                stream
                    .send(&Frame::error(
                        error_code::UNAUTHORIZED,
                        "appareil non appairé : seule une demande d'appairage est acceptée",
                    ))
                    .await?;
                bail!("trame inattendue d'un appareil non appairé");
            }
        };
        let reply = match self.process_pairing(request) {
            Ok(response) => Frame::new(frame::Body::PairResponse(response)),
            Err(e) => {
                self.record_pairing_failure(remote.ip());
                tracing::warn!("appairage refusé depuis {} : {e}", remote.ip());
                self.notify(
                    "server:pairing-refused",
                    "Appairage refusé",
                    &format!("Tentative depuis {} : {e}", remote.ip()),
                );
                Frame::error(error_code::PAIRING_REFUSED, e.to_string())
            }
        };
        stream.send(&reply).await?;
        stream.send.finish()?;
        // Laisse le client lire la réponse et fermer.
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
        Ok(())
    }

    fn process_pairing(&self, request: PairRequest) -> Result<PairResponse> {
        let issued = self
            .ctx
            .ca
            .issue_device_certificate(&request.csr_der)
            .map_err(|_| anyhow!("demande de certificat invalide"))?;
        if issued.device_id == self.ctx.server_id {
            bail!("identifiant réservé");
        }
        let now = now_ms();
        let token_hash = relais_crypto::fingerprint(request.token.as_bytes());
        match self
            .ctx
            .store
            .consume_pairing_token(&token_hash, now, issued.device_id.as_str())?
        {
            TokenCheck::Accepted => {}
            TokenCheck::Unknown => bail!("lien d'appairage inconnu"),
            TokenCheck::Expired => bail!("lien d'appairage expiré"),
            TokenCheck::AlreadyUsed => bail!("lien d'appairage déjà utilisé"),
        }
        let kind = match DeviceKind::try_from(request.kind) {
            Ok(DeviceKind::Phone) => DeviceKind::Phone,
            Ok(DeviceKind::Tablet) => DeviceKind::Tablet,
            _ => DeviceKind::Desktop,
        };
        let name = sanitize_name(&request.name, "Appareil");
        self.ctx.store.upsert_device(&DeviceRecord {
            id: issued.device_id.to_string(),
            name: name.clone(),
            kind: kind as i32,
            platform: sanitize_name(&request.platform, ""),
            app_version: sanitize_name(&request.app_version, ""),
            cert_fingerprint: relais_crypto::fingerprint(&issued.certificate_der),
            paired_at_ms: now,
            last_seen_ms: 0,
            revoked: false,
            status: None,
            capabilities: Vec::new(),
            disabled_features: Vec::new(),
        })?;
        tracing::info!("nouvel appareil appairé : {name} ({})", issued.device_id);
        self.notify(
            &format!("server:paired:{}", issued.device_id),
            "Nouvel appareil appairé",
            &format!("« {name} » a rejoint la flotte."),
        );
        self.broadcast_devices();
        Ok(PairResponse {
            device_id: issued.device_id.to_string(),
            certificate_der: issued.certificate_der,
            ca_certificate_der: self.ctx.ca.certificate_der().to_vec(),
            server_device_id: self.server_id().to_owned(),
            server_name: self.ctx.config.name.clone(),
        })
    }

    // ------------------------------------------------------------------ Sessions

    async fn handle_device(self: &Arc<Self>, conn: &Connection, cert: Vec<u8>) -> Result<()> {
        let device_id = DeviceId::from_certificate(&cert)?.to_string();
        let authorized = self.ctx.store.device(&device_id)?.is_some_and(|d| {
            !d.revoked
                && d.cert_fingerprint == relais_crypto::fingerprint(&cert)
                && d.id != self.server_id()
        });
        if !authorized {
            conn.close(
                VarInt::from_u32(error_code::UNAUTHORIZED),
                b"appareil inconnu ou revoque",
            );
            bail!("appareil refusé : {device_id}");
        }

        let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, FramedStream::accept(conn)).await??;
        let (mut writer, mut reader) = stream.split();

        // Les flux suivants sont des tunnels (fichiers, écran).
        let tunnels = {
            let shared = self.clone();
            let conn = conn.clone();
            let origin = device_id.clone();
            tokio::spawn(async move {
                while let Ok((send, recv)) = conn.accept_bi().await {
                    let shared = shared.clone();
                    let origin = origin.clone();
                    tokio::spawn(async move {
                        if let Err(e) = shared.handle_tunnel(&origin, send, recv).await {
                            tracing::debug!("tunnel de {origin} : {e:#}");
                        }
                    });
                }
            })
        };
        let hello = match tokio::time::timeout(HANDSHAKE_TIMEOUT, reader.recv()).await?? {
            Some(Frame {
                body: Some(frame::Body::Hello(h)),
            }) => h,
            _ => bail!("Hello attendu"),
        };
        if hello.protocol_version != PROTOCOL_VERSION {
            writer
                .send(&Frame::error(
                    error_code::UNSUPPORTED_VERSION,
                    format!(
                        "protocole {} non pris en charge (serveur : {PROTOCOL_VERSION}), mettez l'application à jour",
                        hello.protocol_version
                    ),
                ))
                .await?;
            bail!("version de protocole {}", hello.protocol_version);
        }
        self.ctx.store.touch_device(
            &device_id,
            now_ms(),
            &sanitize_name(&hello.app_version, ""),
            &sanitize_name(&hello.platform, ""),
        )?;
        let capabilities = clean_features(&hello.capabilities);
        let disabled = clean_features(&hello.disabled_features);
        self.ctx.store.set_device_features(
            &device_id,
            (!capabilities.is_empty()).then_some(capabilities.as_slice()),
            &disabled,
        )?;
        let disabled: HashSet<String> = disabled.into_iter().collect();

        // Enregistrement AVANT le rattrapage : aucun événement ne peut être manqué.
        let (live_tx, mut live_rx) = mpsc::channel(hub::SESSION_QUEUE);
        let generation = self
            .hub
            .register(&device_id, live_tx, conn.clone(), disabled.clone());
        tracing::info!("appareil connecté : {device_id}");
        self.broadcast_devices();

        let result = async {
            let latest = self.ctx.store.latest_event_seq()?;
            let update = lock(&self.update).clone();
            writer
                .send(&Frame::new(frame::Body::Welcome(Welcome {
                    device_id: device_id.clone(),
                    server_device_id: self.server_id().to_owned(),
                    devices: self.device_list()?,
                    server_time_ms: now_ms(),
                    latest_event_seq: latest,
                    server_version: version().to_owned(),
                    update: Some(update),
                })))
                .await?;

            // Rattrapage de l'historique.
            let mut sent_upto = hello.last_event_seq;
            loop {
                let batch = self.ctx.store.events_after(sent_upto, CATCH_UP_BATCH)?;
                if batch.is_empty() {
                    break;
                }
                for stored in batch {
                    let mut event = Event::decode(stored.payload.as_slice())?;
                    event.seq = stored.seq;
                    sent_upto = stored.seq;
                    // Données d'une fonction coupée sur cet appareil : non transmises.
                    let skip = event
                        .body
                        .as_ref()
                        .and_then(feature::of_event)
                        .is_some_and(|f| disabled.contains(f));
                    if !skip {
                        writer.send(&Frame::new(frame::Body::Event(event))).await?;
                    }
                }
            }
            writer
                .send(&Frame::new(frame::Body::SyncComplete(SyncComplete {
                    latest_event_seq: sent_upto.max(latest),
                })))
                .await?;

            // Commandes en attente pour cet appareil.
            let mut replayed = HashSet::new();
            for stored in self.ctx.store.pending_commands(&device_id)? {
                let command = Command::decode(stored.payload.as_slice())?;
                writer.send(&Frame::new(frame::Body::Command(command))).await?;
                replayed.insert(stored.id);
            }

            // Boucle principale.
            let (in_tx, mut in_rx) = mpsc::channel::<Result<Option<Frame>>>(64);
            let reader_task = tokio::spawn(async move {
                loop {
                    let item = reader.recv().await;
                    let stop = !matches!(item, Ok(Some(_)));
                    if in_tx.send(item).await.is_err() || stop {
                        break;
                    }
                }
            });
            let outcome: Result<()> = loop {
                tokio::select! {
                    item = in_rx.recv() => match item {
                        Some(Ok(Some(frame))) => {
                            if let Err(e) = self.handle_frame(&device_id, frame, &mut writer).await {
                                break Err(e);
                            }
                        }
                        Some(Ok(None)) | None => break Ok(()),
                        Some(Err(e)) => break Err(e),
                    },
                    out = live_rx.recv() => match out {
                        Some(frame) => {
                            let skip = match &frame.body {
                                Some(frame::Body::Event(e)) => {
                                    e.seq <= sent_upto
                                        || e.body.as_ref().and_then(feature::of_event).is_some_and(
                                            |f| self.hub.feature_disabled(&device_id, f),
                                        )
                                }
                                Some(frame::Body::Command(c)) => replayed.remove(&c.id),
                                _ => false,
                            };
                            if !skip
                                && let Err(e) = writer.send(&frame).await {
                                    break Err(e);
                                }
                        }
                        None => break Ok(()),
                    },
                }
            };
            reader_task.abort();
            outcome
        }
        .await;

        tunnels.abort();
        self.hub.unregister(&device_id, generation);
        self.ctx.store.touch_device(&device_id, now_ms(), "", "")?;
        tracing::info!("appareil déconnecté : {device_id}");
        self.broadcast_devices();
        result
    }

    /// Relaie un tunnel vers l'appareil cible, ou le sert localement s'il vise le serveur.
    async fn handle_tunnel(
        &self,
        origin: &str,
        mut send: relais_net::SendStream,
        mut recv: relais_net::RecvStream,
    ) -> Result<()> {
        let mut open: TunnelOpen = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut recv))
            .await??
            .context("tunnel vide")?;
        open.origin = origin.to_owned();

        async fn fail(send: &mut relais_net::SendStream, kind: &str, error: &str) -> Result<()> {
            let reply = TunnelReply::failure(error);
            if kind == tunnel_kind::SCREEN {
                write_message(
                    send,
                    &TunnelMessage {
                        body: Some(tunnel_message::Body::Reply(reply)),
                    },
                )
                .await?;
            } else {
                write_message(send, &reply).await?;
            }
            send.finish()?;
            Ok(())
        }

        if open.target == self.server_id() {
            if open.kind == tunnel_kind::SCREEN {
                return fail(
                    &mut send,
                    &open.kind,
                    "le serveur n'a pas d'écran à partager",
                )
                .await;
            }
            let dir = self.ctx.paths.files();
            tokio::fs::create_dir_all(&dir).await?;
            let area = relais_files::FileArea::new(&dir);
            let saved = relais_files::serve_tunnel(
                &open,
                Some(&area),
                &dir,
                &mut recv,
                &mut send,
                &mut |_, _| {},
            )
            .await?;
            send.finish()?;
            if let Some(path) = saved {
                let from = self
                    .ctx
                    .store
                    .device(origin)?
                    .map(|d| d.name)
                    .unwrap_or_default();
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                tracing::info!("fichier reçu de {from} : {name}");
                self.notify(
                    &format!("server:file:{}", open.tunnel_id),
                    "Fichier reçu sur le serveur",
                    &format!("« {name} » envoyé par {from}."),
                );
            }
            return Ok(());
        }

        if let Some(name) = feature::of_tunnel(&open.kind)
            && self.target_disabled(&open.target, name)?
        {
            return fail(
                &mut send,
                &open.kind,
                &disabled_message(name, "l'appareil cible"),
            )
            .await;
        }
        // Cible absente, ou connexion en train de se fermer (arrêt, perte de réseau).
        let Some(target) = self
            .hub
            .connection(&open.target)
            .filter(|c| c.close_reason().is_none())
        else {
            return fail(&mut send, &open.kind, "appareil cible hors ligne").await;
        };
        let opened = async {
            let (mut t_send, t_recv) = target.open_bi().await?;
            write_message(&mut t_send, &open).await?;
            anyhow::Ok((t_send, t_recv))
        }
        .await;
        let Ok((mut t_send, mut t_recv)) = opened else {
            return fail(&mut send, &open.kind, "appareil cible hors ligne").await;
        };
        // Relais transparent dans les deux sens.
        let up = async {
            let _ = tokio::io::copy(&mut recv, &mut t_send).await;
            let _ = t_send.finish();
        };
        let down = async {
            // Si la cible se déconnecte avant toute réponse, le demandeur reçoit
            // « hors ligne » plutôt qu'un tunnel fermé sans explication.
            let mut first = vec![0u8; 16 * 1024];
            match t_recv.read(&mut first).await {
                Ok(Some(n)) => {
                    if send.write_all(&first[..n]).await.is_ok() {
                        let _ = tokio::io::copy(&mut t_recv, &mut send).await;
                    }
                    let _ = send.finish();
                }
                Err(_) if target.close_reason().is_some() => {
                    let _ = fail(&mut send, &open.kind, "appareil cible hors ligne").await;
                }
                _ => {
                    let _ = send.finish();
                }
            }
        };
        tokio::join!(up, down);
        Ok(())
    }

    async fn handle_frame(
        &self,
        device_id: &str,
        frame: Frame,
        writer: &mut FrameWriter,
    ) -> Result<()> {
        match frame.body {
            Some(frame::Body::Event(mut event)) => {
                if event.body.is_none() {
                    writer
                        .send(&Frame::error(error_code::BAD_REQUEST, "événement vide"))
                        .await?;
                    return Ok(());
                }
                if event.id.is_empty() || event.id.len() > 64 {
                    event.id = new_id();
                }
                event.origin = device_id.to_owned();
                event.seq = 0;
                if event.timestamp_ms <= 0 {
                    event.timestamp_ms = now_ms();
                }
                let (seq, fresh) = self.ctx.store.append_event(
                    &event.id,
                    device_id,
                    event.timestamp_ms,
                    &event.encode_to_vec(),
                )?;
                writer
                    .send(&Frame::new(frame::Body::EventAck(EventAck {
                        event_id: event.id.clone(),
                        seq,
                    })))
                    .await?;
                if fresh {
                    event.seq = seq;
                    self.hub
                        .broadcast(&Frame::new(frame::Body::Event(event)), Some(device_id));
                }
            }
            Some(frame::Body::Command(mut command)) => {
                if command.id.is_empty() || command.id.len() > 64 {
                    command.id = new_id();
                }
                command.origin = device_id.to_owned();
                if command.timestamp_ms <= 0 {
                    command.timestamp_ms = now_ms();
                }
                self.route_command(command, writer).await?;
            }
            Some(frame::Body::CommandResult(mut result)) => {
                result.executor = device_id.to_owned();
                if let Some(origin) = self
                    .ctx
                    .store
                    .complete_command(&result.command_id, device_id)?
                {
                    self.hub
                        .send(&origin, Frame::new(frame::Body::CommandResult(result)));
                }
            }
            Some(frame::Body::Status(status)) => {
                self.ctx
                    .store
                    .set_device_status(device_id, &status.encode_to_vec())?;
                self.broadcast_devices();
            }
            Some(frame::Body::SetFeatures(SetFeatures { disabled_features })) => {
                let disabled = clean_features(&disabled_features);
                self.ctx
                    .store
                    .set_device_features(device_id, None, &disabled)?;
                self.hub
                    .set_disabled(device_id, disabled.into_iter().collect());
                self.broadcast_devices();
            }
            Some(frame::Body::RenameDevice(rename)) => {
                let name = sanitize_name(&rename.name, "");
                if name.is_empty() || !self.ctx.store.rename_device(&rename.device_id, &name)? {
                    writer
                        .send(&Frame::error(
                            error_code::BAD_REQUEST,
                            "renommage impossible",
                        ))
                        .await?;
                } else {
                    self.broadcast_devices();
                }
            }
            Some(frame::Body::CreatePairingLink(request)) => {
                let minutes = match request.ttl_minutes {
                    0 => self.ctx.config.pairing_ttl_minutes,
                    m => m.min(60),
                };
                let ttl = Duration::from_secs(u64::from(minutes) * 60);
                let uri = self.ctx.create_pairing_uri(ttl)?;
                tracing::info!("lien d'appairage créé à la demande de {device_id}");
                writer
                    .send(&Frame::new(frame::Body::PairingLink(PairingLink {
                        uri: uri.to_string(),
                        expires_ms: now_ms() + ttl.as_millis() as i64,
                    })))
                    .await?;
            }
            Some(frame::Body::RevokeDevice(revoke)) => {
                if revoke.device_id == self.server_id() {
                    writer
                        .send(&Frame::error(
                            error_code::BAD_REQUEST,
                            "le serveur ne peut pas être révoqué",
                        ))
                        .await?;
                    return Ok(());
                }
                let name = self
                    .ctx
                    .store
                    .device(&revoke.device_id)?
                    .map(|d| d.name)
                    .unwrap_or_default();
                if self.ctx.store.revoke_device(&revoke.device_id)? {
                    tracing::info!("appareil révoqué : {} par {device_id}", revoke.device_id);
                    self.hub.close(
                        &revoke.device_id,
                        error_code::UNAUTHORIZED,
                        "appareil revoque",
                    );
                    self.notify(
                        &format!("server:revoked:{}", revoke.device_id),
                        "Appareil révoqué",
                        &format!("« {name} » ne peut plus se connecter."),
                    );
                    self.broadcast_devices();
                } else {
                    writer
                        .send(&Frame::error(error_code::BAD_REQUEST, "appareil inconnu"))
                        .await?;
                }
            }
            _ => {
                writer
                    .send(&Frame::error(error_code::BAD_REQUEST, "trame inattendue"))
                    .await?;
            }
        }
        Ok(())
    }

    async fn route_command(&self, command: Command, writer: &mut FrameWriter) -> Result<()> {
        let ack = |delivered| {
            Frame::new(frame::Body::CommandAck(CommandAck {
                command_id: command.id.clone(),
                delivered,
            }))
        };
        let fail = |error: &str| {
            Frame::new(frame::Body::CommandResult(CommandResult {
                command_id: command.id.clone(),
                ok: false,
                error: error.to_owned(),
                executor: command.target.clone(),
            }))
        };

        if command.target == self.server_id() {
            // Commandes adressées au serveur lui-même.
            let outcome = match &command.body {
                Some(command::Body::Ring(_)) => Ok(()),
                _ => Err("commande non prise en charge par le serveur"),
            };
            writer.send(&ack(true)).await?;
            let result = CommandResult {
                command_id: command.id.clone(),
                ok: outcome.is_ok(),
                error: outcome.err().unwrap_or_default().to_owned(),
                executor: command.target.clone(),
            };
            writer
                .send(&Frame::new(frame::Body::CommandResult(result)))
                .await?;
            return Ok(());
        }

        let target_ok = self
            .ctx
            .store
            .device(&command.target)?
            .is_some_and(|d| !d.revoked);
        if !target_ok || command.target == command.origin {
            writer.send(&ack(false)).await?;
            writer.send(&fail("appareil cible inconnu")).await?;
            return Ok(());
        }
        if let Some(name) = command.body.as_ref().and_then(feature::of_command)
            && self.target_disabled(&command.target, name)?
        {
            writer.send(&ack(false)).await?;
            writer
                .send(&fail(&disabled_message(name, "l'appareil cible")))
                .await?;
            return Ok(());
        }
        self.ctx.store.enqueue_command(&StoredCommand {
            id: command.id.clone(),
            origin: command.origin.clone(),
            target: command.target.clone(),
            created_ms: command.timestamp_ms.min(now_ms()),
            payload: command.encode_to_vec(),
        })?;
        let delivered = self.hub.send(
            &command.target,
            Frame::new(frame::Body::Command(command.clone())),
        );
        writer.send(&ack(delivered)).await?;
        Ok(())
    }
}

// ====================================================================== Métriques

struct Metrics {
    system: Option<sysinfo::System>,
    data_dir: std::path::PathBuf,
    status: DeviceStatus,
    disk_alert: bool,
    /// Dernier état diffusé aux appareils, et quand.
    published: Option<(DeviceStatus, Instant)>,
}

/// Mesures du serveur : relevées toutes les minutes, diffusées seulement quand
/// elles changent nettement (au plus une fois toutes les 5 min, et au moins une
/// fois par heure), pour ne pas réveiller les téléphones pour rien.
const METRICS_PERIOD: Duration = Duration::from_secs(60);
const METRICS_MIN_GAP: Duration = Duration::from_secs(300);
const METRICS_MAX_GAP: Duration = Duration::from_secs(3600);

/// Différence assez nette pour mériter une diffusion.
fn significant_change(old: &DeviceStatus, new: &DeviceStatus) -> bool {
    fn ratio(part: u64, total: u64) -> f64 {
        if total == 0 {
            0.0
        } else {
            part as f64 / total as f64
        }
    }
    let cpu = (old.cpu_percent.unwrap_or(0.0) - new.cpu_percent.unwrap_or(0.0)).abs() >= 25.0;
    let memory = (ratio(old.memory_used_bytes, old.memory_total_bytes)
        - ratio(new.memory_used_bytes, new.memory_total_bytes))
    .abs()
        >= 0.10;
    let storage = (ratio(old.storage_free_bytes, old.storage_total_bytes)
        - ratio(new.storage_free_bytes, new.storage_total_bytes))
    .abs()
        >= 0.01;
    cpu || memory || storage
}

impl Metrics {
    fn new(data_dir: &Path) -> Self {
        Metrics {
            system: sysinfo::System::new().ok(),
            data_dir: data_dir
                .canonicalize()
                .unwrap_or_else(|_| data_dir.to_owned()),
            status: DeviceStatus::default(),
            disk_alert: false,
            published: None,
        }
    }

    fn refresh(&mut self) -> &DeviceStatus {
        let mut status = DeviceStatus {
            network: "ethernet".to_owned(),
            updated_ms: now_ms(),
            uptime_secs: sysinfo::System::uptime().unwrap_or(0),
            ..Default::default()
        };
        if let Some(system) = self.system.as_mut() {
            system.refresh_cpu_usage();
            system.refresh_memory();
            status.cpu_percent = Some(system.global_cpu_usage());
            status.memory_total_bytes = system.total_memory();
            status.memory_used_bytes = system.used_memory();
        }
        if let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() {
            // Disque qui contient le dossier de données (point de montage le plus long).
            if let Some(disk) = disks
                .iter()
                .filter(|d| self.data_dir.starts_with(d.mount_point()))
                .max_by_key(|d| d.mount_point().as_os_str().len())
            {
                status.storage_total_bytes = disk.total_space();
                status.storage_free_bytes = disk.available_space();
            }
        }
        self.status = status;
        &self.status
    }
}

async fn metrics_loop(shared: Arc<Shared>) {
    let mut interval = tokio::time::interval(METRICS_PERIOD);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let (status, alert, publish) = {
            let mut metrics = lock(&shared.metrics);
            let status = metrics.refresh().clone();
            let publish = match &metrics.published {
                None => true,
                Some((old, at)) => {
                    at.elapsed() >= METRICS_MAX_GAP
                        || (at.elapsed() >= METRICS_MIN_GAP && significant_change(old, &status))
                }
            };
            if publish {
                metrics.published = Some((status.clone(), Instant::now()));
            }
            let free_ratio = if status.storage_total_bytes > 0 {
                status.storage_free_bytes as f64 / status.storage_total_bytes as f64
            } else {
                1.0
            };
            let alert = if free_ratio < 0.10 && !metrics.disk_alert {
                metrics.disk_alert = true;
                Some(free_ratio)
            } else {
                if free_ratio > 0.15 {
                    metrics.disk_alert = false;
                }
                None
            };
            (status, alert, publish)
        };
        if publish
            && let Err(e) = shared
                .ctx
                .store
                .set_device_status(shared.server_id(), &status.encode_to_vec())
        {
            tracing::warn!("enregistrement de l'état du serveur : {e:#}");
        }
        if let Some(ratio) = alert {
            shared.notify(
                "server:disk",
                "Espace disque faible",
                &format!(
                    "Il reste {:.0} % d'espace libre pour les données.",
                    ratio * 100.0
                ),
            );
        }
        // Révocations faites hors du démon (`relaisd revoke`).
        for id in shared.hub.online() {
            if shared
                .ctx
                .store
                .device(&id)
                .ok()
                .flatten()
                .is_none_or(|d| d.revoked)
            {
                shared
                    .hub
                    .close(&id, error_code::UNAUTHORIZED, "appareil revoque");
            }
        }
        if publish && !shared.hub.is_empty() {
            shared.broadcast_devices();
        }
    }
}

/// Vérifie régulièrement la dernière version publiée : la diffuse aux appareils
/// et, si `auto_update` est activé, fait installer celle du serveur.
async fn update_loop(shared: Arc<Shared>) {
    let config = &shared.ctx.config;
    if !config.update_check {
        return;
    }
    let period = Duration::from_secs(u64::from(config.update_check_hours.max(1)) * 3600);
    // Première vérification peu après le démarrage (RELAIS_UPDATE_FIRST_CHECK_SECS
    // pour les essais), puis à intervalle régulier.
    let first = std::env::var("RELAIS_UPDATE_FIRST_CHECK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    tokio::time::sleep(Duration::from_secs(first)).await;
    loop {
        check_for_update(&shared).await;
        tokio::time::sleep(period).await;
    }
}

async fn check_for_update(shared: &Arc<Shared>) {
    let url = shared.ctx.config.update_url.clone();
    let release = match tokio::task::spawn_blocking(move || relais_update::fetch_latest(&url)).await
    {
        Ok(Ok(release)) => release,
        Ok(Err(e)) => {
            tracing::info!("vérification des mises à jour impossible : {e:#}");
            return;
        }
        Err(_) => return,
    };
    let info = UpdateInfo {
        version: release.version.clone(),
        release_page: release.page.clone(),
        download_base: release.download_base(),
    };
    let changed = {
        let mut current = lock(&shared.update);
        let changed = *current != info;
        *current = info.clone();
        changed
    };
    if changed {
        // Les appareils comparent avec leur propre version et proposent la mise à jour.
        shared
            .hub
            .broadcast(&Frame::new(frame::Body::UpdateInfo(info)), None);
    }
    if !relais_update::is_newer(&release.version, version()) {
        return;
    }
    let first_time =
        lock(&shared.announced).replace(release.version.clone()) != Some(release.version.clone());
    if !first_time {
        return;
    }
    tracing::info!("nouvelle version disponible : {}", release.version);
    request_server_update(shared, release).await;
}

/// Installe (ou fait installer) la nouvelle version du serveur, selon son installation.
async fn request_server_update(shared: &Arc<Shared>, release: relais_update::Release) {
    let v = release.version.clone();
    let notify = |text: &str| {
        shared.notify(
            "server:update",
            &format!("Relais {v} est disponible pour le serveur"),
            text,
        )
    };
    let kind = match update::install_kind() {
        Ok(kind) => kind,
        Err(e) => {
            notify(&format!(
                "Mise à jour à faire à la main : relaisd update ({e:#})."
            ));
            return;
        }
    };
    if !shared.ctx.config.auto_update {
        notify("Installez-la avec « sudo relaisd update » (mise à jour automatique désactivée).");
        return;
    }
    match kind {
        update::InstallKind::Docker => {
            notify("Mettez l'image à jour : docker compose pull && docker compose up -d.")
        }
        _ if update::systemd_updater_installed() => {
            // Le service root relaisd-update surveille ce fichier et installe la version.
            let request = shared.ctx.paths.data_dir.join(update::REQUEST_FILE);
            match std::fs::write(&request, format!("{v}\n")) {
                Ok(()) => notify("Installation automatique en cours ; le serveur redémarrera."),
                Err(e) => notify(&format!(
                    "Demande d'installation impossible ({e}) : relaisd update."
                )),
            }
        }
        update::InstallKind::Binary(exe) if update::can_replace(&exe) => {
            notify("Installation automatique en cours ; le serveur redémarrera.");
            let staged = exe.clone();
            let installed = tokio::task::spawn_blocking(move || {
                update::install(
                    &release,
                    &update::InstallKind::Binary(staged),
                    &mut |line| tracing::info!("{line}"),
                )
            })
            .await;
            match installed {
                Ok(Ok(())) => {
                    tracing::info!("redémarrage sur la version {v}");
                    shared.hub.close_all("mise a jour du serveur");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if let Err(e) = update::reexec(&exe) {
                        tracing::error!("{e:#}");
                    }
                }
                Ok(Err(e)) => notify(&format!("Échec de l'installation : {e:#}.")),
                Err(_) => {}
            }
        }
        _ => notify("Installez-la avec « sudo relaisd update »."),
    }
}

async fn maintenance_loop(shared: Arc<Shared>) {
    let mut interval = tokio::time::interval(Duration::from_secs(3600));
    loop {
        interval.tick().await;
        let config = &shared.ctx.config;
        if config.retention_days > 0 {
            let before = now_ms() - i64::from(config.retention_days) * 86_400_000;
            match shared.ctx.store.prune_events(before) {
                Ok(0) => {}
                Ok(n) => tracing::info!("{n} événements anciens supprimés"),
                Err(e) => tracing::warn!("purge de l'historique : {e:#}"),
            }
        }
        let before = now_ms() - i64::from(config.command_ttl_hours) * 3_600_000;
        match shared.ctx.store.expire_commands(before) {
            Ok(expired) => {
                for (id, origin) in expired {
                    shared.hub.send(
                        &origin,
                        Frame::new(frame::Body::CommandResult(CommandResult {
                            command_id: id,
                            ok: false,
                            error: "commande expirée : l'appareil cible est resté hors ligne"
                                .to_owned(),
                            executor: String::new(),
                        })),
                    );
                }
            }
            Err(e) => tracing::warn!("expiration des commandes : {e:#}"),
        }
    }
}

/// Noms de fonctions reçus d'un appareil : connus seulement, sans doublon.
fn clean_features(names: &[String]) -> Vec<String> {
    feature::ALL
        .iter()
        .filter(|f| names.iter().any(|n| n == *f))
        .map(|f| (*f).to_owned())
        .collect()
}

/// Message d'erreur pour une fonction coupée.
pub fn disabled_message(name: &str, device: &str) -> String {
    format!("« {} » est désactivé sur {device}", feature::label(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(cpu: f32, mem_used: u64, free: u64) -> DeviceStatus {
        DeviceStatus {
            cpu_percent: Some(cpu),
            memory_total_bytes: 100,
            memory_used_bytes: mem_used,
            storage_total_bytes: 1000,
            storage_free_bytes: free,
            ..Default::default()
        }
    }

    #[test]
    fn small_metric_changes_are_not_broadcast() {
        let base = status(5.0, 40, 500);
        // Variations ordinaires d'un serveur au repos : rien à diffuser.
        assert!(!significant_change(&base, &status(12.0, 44, 497)));
        // Charge processeur, mémoire ou disque nettement différents.
        assert!(significant_change(&base, &status(60.0, 40, 500)));
        assert!(significant_change(&base, &status(5.0, 55, 500)));
        assert!(significant_change(&base, &status(5.0, 40, 480)));
    }
}
