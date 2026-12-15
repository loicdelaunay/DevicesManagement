//! Tunnels : fichiers et partage d'écran entre appareils, relayés par le serveur.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use relais_files::FileArea;
use relais_net::{RecvStream, SendStream};
use relais_proto::{
    DirectoryListing, FrameAck, InputEvent, KeyframeRequest, Ping, ScreenFrame, StreamSettings,
    TunnelMessage, TunnelOpen, TunnelReply, codec, new_id, now_ms, read_message, tunnel_kind,
    tunnel_message, write_message,
};
use tokio::sync::mpsc;

use super::{Client, ClientEvent, Inner, lock};

/// Dossiers de fichiers d'un appareil.
#[derive(Debug, Clone)]
pub(super) struct FileSettings {
    pub shared: Option<PathBuf>,
    pub inbox: PathBuf,
}

/// État d'un transfert de fichier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferProgress {
    pub id: String,
    pub name: String,
    /// Appareil distant.
    pub peer: String,
    /// `true` : réception ; `false` : envoi.
    pub incoming: bool,
    pub done: u64,
    pub total: u64,
    pub finished: bool,
    pub error: Option<String>,
    /// Fichier enregistré (réception terminée).
    pub path: Option<PathBuf>,
}

/// Images ou réponse envoyées par l'appareil qui partage son écran.
pub(super) enum ScreenOut {
    Frame(ScreenFrame),
    /// Réponse à un ping du spectateur (son horloge, renvoyée telle quelle).
    Pong(i64),
    Reject(String),
}

/// Session d'écran servie par cet appareil.
pub(super) struct ScreenSession {
    tx: mpsc::Sender<ScreenOut>,
    flow: Arc<Mutex<Flow>>,
}

/// Retard toléré par défaut dans la file d'envoi, au-delà de l'aller-retour.
const DEFAULT_LATENCY: Duration = Duration::from_millis(150);
/// Durée de validité de l'aller-retour minimal mesuré (le réseau peut changer).
const MIN_RTT_WINDOW: Duration = Duration::from_secs(10);
/// Intervalle minimal entre deux demandes d'image clé à l'encodeur.
const KEYFRAME_RETRY: Duration = Duration::from_millis(100);

/// Sort d'une image confiée à [`Client::push_screen_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePush {
    /// Image mise en file d'envoi.
    Sent,
    /// Image abandonnée : réseau en retard, ou attente d'une image clé.
    Dropped,
    /// Image abandonnée : l'encodeur doit produire une image clé dès que possible
    /// (les images suivantes ne seraient pas décodables sans elle).
    KeyframeNeeded,
    /// Session terminée.
    Closed,
}

/// Contrôle de flux d'une session d'écran.
///
/// Le spectateur accuse réception de chaque image. Si la plus ancienne image
/// non accusée attend depuis plus que l'aller-retour minimal + le retard toléré,
/// le réseau ne suit plus : les images sont abandonnées à la source plutôt que
/// d'allonger la file (la latence reste bornée). En vidéo, une image perdue rend
/// les suivantes indécodables : on attend alors la prochaine image clé.
struct Flow {
    /// Le spectateur accuse réception (versions récentes).
    acks: bool,
    budget: Duration,
    next_seq: u64,
    in_flight: VecDeque<(u64, Instant)>,
    /// Aller-retour minimal récent et date de la mesure.
    min_rtt: Option<(Duration, Instant)>,
    need_keyframe: bool,
    last_request: Option<Instant>,
}

impl Flow {
    fn new(acks: bool, latency_ms: u32) -> Self {
        let mut flow = Flow {
            acks,
            budget: DEFAULT_LATENCY,
            next_seq: 0,
            in_flight: VecDeque::new(),
            min_rtt: None,
            // La première image envoyée doit être décodable seule.
            need_keyframe: true,
            last_request: None,
        };
        flow.set_latency(latency_ms);
        flow
    }

    fn set_latency(&mut self, ms: u32) {
        if ms > 0 {
            self.budget = Duration::from_millis(u64::from(ms.clamp(20, 5_000)));
        }
    }

    fn congested(&self, now: Instant) -> bool {
        let Some(&(_, sent)) = self.in_flight.front() else {
            return false;
        };
        let base = self.min_rtt.map(|(rtt, _)| rtt).unwrap_or_default();
        now.saturating_duration_since(sent) > base + self.budget
    }

    fn ack(&mut self, seq: u64, now: Instant) {
        while let Some(&(s, sent)) = self.in_flight.front() {
            if s > seq {
                break;
            }
            self.in_flight.pop_front();
            if s == seq {
                let rtt = now.saturating_duration_since(sent);
                let renew = match self.min_rtt {
                    None => true,
                    Some((min, at)) => {
                        rtt < min || now.saturating_duration_since(at) > MIN_RTT_WINDOW
                    }
                };
                if renew {
                    self.min_rtt = Some((rtt, now));
                }
            }
        }
    }

    fn request_keyframe(&mut self) {
        self.need_keyframe = true;
        self.last_request = None;
    }

    /// Image abandonnée en attente d'une image clé : faut-il (re)demander à l'encodeur ?
    fn keyframe_due(&mut self, now: Instant) -> FramePush {
        if self
            .last_request
            .is_none_or(|t| now.saturating_duration_since(t) >= KEYFRAME_RETRY)
        {
            self.last_request = Some(now);
            FramePush::KeyframeNeeded
        } else {
            FramePush::Dropped
        }
    }

    /// Numéro attribué à l'image si elle peut partir, sinon son sort.
    fn admit(&mut self, keyframe: bool, now: Instant) -> Result<u64, FramePush> {
        if self.acks && self.congested(now) {
            // L'image perdue casse la chaîne de références : image clé ensuite.
            self.need_keyframe = true;
            return Err(FramePush::Dropped);
        }
        if self.need_keyframe && !keyframe {
            return Err(self.keyframe_due(now));
        }
        Ok(self.next_seq + 1)
    }

    fn sent(&mut self, seq: u64, keyframe: bool, now: Instant) {
        self.next_seq = seq;
        if self.acks {
            self.in_flight.push_back((seq, now));
        }
        if keyframe {
            self.need_keyframe = false;
            self.last_request = None;
        }
    }
}

/// Côté spectateur : session d'écran ouverte avec [`Client::open_screen`].
pub struct ScreenViewer {
    pub session_id: String,
    events: mpsc::Receiver<ViewerEvent>,
    control: Option<ScreenControl>,
}

/// Envoi de gestes, de réglages et de pings à l'appareil partagé, depuis
/// n'importe quel fil. La session se termine quand tous les exemplaires sont détruits.
#[derive(Clone)]
pub struct ScreenControl {
    tx: mpsc::Sender<tunnel_message::Body>,
}

impl ScreenControl {
    /// Geste ou saisie. `false` si la file est pleine ou la session terminée.
    pub fn send_input(&self, input: InputEvent) -> bool {
        self.tx.try_send(tunnel_message::Body::Input(input)).is_ok()
    }

    /// Change définition, images par seconde ou qualité en cours de session.
    pub fn set_settings(&self, settings: StreamSettings) -> bool {
        self.tx
            .try_send(tunnel_message::Body::Settings(settings))
            .is_ok()
    }

    /// Mesure de latence : la réponse arrive en [`ViewerEvent::Latency`].
    pub fn ping(&self) -> bool {
        self.tx
            .try_send(tunnel_message::Body::Ping(Ping { sent_ms: now_ms() }))
            .is_ok()
    }

    /// Le décodeur a perdu le fil (erreur) : demande une image clé.
    pub fn request_keyframe(&self) -> bool {
        self.tx
            .try_send(tunnel_message::Body::KeyframeRequest(KeyframeRequest {}))
            .is_ok()
    }

    /// Les deux commandes pilotent la même session.
    pub fn same_session(&self, other: &ScreenControl) -> bool {
        self.tx.same_channel(&other.tx)
    }

    /// Référence qui ne garde pas la session ouverte (tâches de fond).
    pub fn downgrade(&self) -> WeakScreenControl {
        WeakScreenControl {
            tx: self.tx.downgrade(),
        }
    }
}

/// Voir [`ScreenControl::downgrade`].
#[derive(Clone)]
pub struct WeakScreenControl {
    tx: mpsc::WeakSender<tunnel_message::Body>,
}

impl WeakScreenControl {
    /// `None` une fois la session terminée.
    pub fn upgrade(&self) -> Option<ScreenControl> {
        self.tx.upgrade().map(|tx| ScreenControl { tx })
    }
}

/// Ce que reçoit le spectateur.
#[derive(Debug)]
pub enum ViewerEvent {
    Frame(ScreenFrame),
    /// Aller-retour mesuré par un ping, en millisecondes (images en file comprises).
    Latency(u32),
    /// Fin de la session, avec la raison si elle a été refusée ou a échoué.
    Ended(Option<String>),
}

impl ScreenViewer {
    /// Prochain événement (`None` une fois la session terminée).
    pub async fn next(&mut self) -> Option<ViewerEvent> {
        self.events.recv().await
    }

    /// Événement déjà arrivé, sans attendre (pour sauter les images en retard).
    pub fn try_next(&mut self) -> Option<ViewerEvent> {
        self.events.try_recv().ok()
    }

    /// Envoie un geste ou une saisie à l'appareil partagé.
    pub fn send_input(&self, input: InputEvent) -> bool {
        self.control.as_ref().is_some_and(|c| c.send_input(input))
    }

    /// Commande de la session, pour l'utiliser depuis un autre fil.
    pub fn control(&self) -> Option<ScreenControl> {
        self.control.clone()
    }

    /// Termine la session (si aucune autre commande n'est encore détenue).
    pub fn stop(&mut self) {
        self.control = None;
    }
}

/// Limite la fréquence des événements de progression.
struct Throttle {
    last: Instant,
}

impl Throttle {
    fn new() -> Self {
        Throttle {
            last: Instant::now() - Duration::from_secs(1),
        }
    }

    fn ready(&mut self, done: u64, total: u64) -> bool {
        if done == total || self.last.elapsed() >= Duration::from_millis(150) {
            self.last = Instant::now();
            true
        } else {
            false
        }
    }
}

fn progress_emitter(
    inner: &Arc<Inner>,
    template: TransferProgress,
) -> impl FnMut(u64, u64) + Send + use<> {
    let inner = inner.clone();
    let mut throttle = Throttle::new();
    move |done, total| {
        if throttle.ready(done, total) {
            inner.emit(ClientEvent::Transfer(TransferProgress {
                done,
                total,
                ..template.clone()
            }));
        }
    }
}

/// Côté cible : tunnel ouvert par un autre appareil.
pub(super) async fn serve_incoming(inner: Arc<Inner>, mut send: SendStream, mut recv: RecvStream) {
    let open: TunnelOpen =
        match tokio::time::timeout(Duration::from_secs(15), read_message(&mut recv)).await {
            Ok(Ok(Some(open))) => open,
            _ => return,
        };
    // Fonction coupée sur cet appareil : refus explicite.
    if let Some(name) = relais_proto::feature::of_tunnel(&open.kind)
        && !inner.feature_enabled(name)
    {
        let reply = TunnelReply::failure(format!(
            "« {} » est désactivé sur l'appareil cible",
            relais_proto::feature::label(name)
        ));
        let _ = if open.kind == tunnel_kind::SCREEN {
            write_message(
                &mut send,
                &TunnelMessage {
                    body: Some(tunnel_message::Body::Reply(reply)),
                },
            )
            .await
        } else {
            write_message(&mut send, &reply).await
        };
        let _ = send.finish();
        return;
    }
    if open.kind == tunnel_kind::SCREEN {
        serve_screen(inner, open, send, recv).await;
        return;
    }

    let settings = lock(&inner.files).clone();
    let area = settings.shared.as_ref().map(FileArea::new);
    let template = TransferProgress {
        id: open.tunnel_id.clone(),
        name: relais_files::sanitize_file_name(&open.name),
        peer: open.origin.clone(),
        incoming: true,
        done: 0,
        total: open.size,
        finished: false,
        error: None,
        path: None,
    };
    let is_push = open.kind == tunnel_kind::FS_PUSH;
    let mut progress: Box<dyn FnMut(u64, u64) + Send> = if is_push {
        Box::new(progress_emitter(&inner, template.clone()))
    } else {
        Box::new(|_, _| {})
    };
    let result = relais_files::serve_tunnel(
        &open,
        area.as_ref(),
        &settings.inbox,
        &mut recv,
        &mut send,
        &mut *progress,
    )
    .await;
    let _ = send.finish();
    if is_push {
        let final_state = match result {
            Ok(path) => TransferProgress {
                done: open.size,
                finished: true,
                name: path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(template.name.clone()),
                path,
                ..template
            },
            Err(e) => TransferProgress {
                finished: true,
                error: Some(format!("{e:#}")),
                ..template
            },
        };
        inner.emit(ClientEvent::Transfer(final_state));
    } else if let Err(e) = result {
        tracing::debug!("tunnel de fichiers : {e:#}");
    }
}

/// Côté appareil partagé : session d'écran demandée par un spectateur.
async fn serve_screen(
    inner: Arc<Inner>,
    open: TunnelOpen,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let session_id = open.tunnel_id.clone();
    // Les spectateurs récents annoncent leurs formats et accusent réception :
    // la file peut alors être plus longue, le retard étant mesuré.
    let acks = !open.codecs.is_empty();
    let (tx, mut rx) = mpsc::channel::<ScreenOut>(if acks { 8 } else { 2 });
    let pong_tx = tx.clone();
    let flow = Arc::new(Mutex::new(Flow::new(acks, open.latency_ms)));
    lock(&inner.screens).insert(
        session_id.clone(),
        ScreenSession {
            tx,
            flow: flow.clone(),
        },
    );
    let mut codecs = open.codecs.clone();
    if !codecs.iter().any(|c| c == codec::JPEG) {
        codecs.push(codec::JPEG.to_owned());
    }
    inner.emit(ClientEvent::ScreenRequested {
        session_id: session_id.clone(),
        from: open.origin.clone(),
        settings: StreamSettings {
            max_width: open.max_width,
            fps: open.fps,
            quality: open.quality,
            bitrate_kbps: open.bitrate_kbps,
            latency_ms: open.latency_ms,
        },
        codecs,
    });

    let writer = async {
        while let Some(out) = rx.recv().await {
            let message = match out {
                ScreenOut::Frame(frame) => TunnelMessage {
                    body: Some(tunnel_message::Body::Frame(frame)),
                },
                ScreenOut::Pong(sent_ms) => TunnelMessage {
                    body: Some(tunnel_message::Body::Pong(Ping { sent_ms })),
                },
                ScreenOut::Reject(reason) => {
                    let _ = write_message(
                        &mut send,
                        &TunnelMessage {
                            body: Some(tunnel_message::Body::Reply(TunnelReply::failure(reason))),
                        },
                    )
                    .await;
                    break;
                }
            };
            if write_message(&mut send, &message).await.is_err() {
                break;
            }
        }
        let _ = send.finish();
    };
    let reader = async {
        while let Ok(Some(message)) = read_message::<_, TunnelMessage>(&mut recv).await {
            match message.body {
                Some(tunnel_message::Body::Input(input)) => inner.emit(ClientEvent::ScreenInput {
                    session_id: session_id.clone(),
                    input,
                }),
                Some(tunnel_message::Body::Settings(settings)) => {
                    lock(&flow).set_latency(settings.latency_ms);
                    inner.emit(ClientEvent::ScreenSettings {
                        session_id: session_id.clone(),
                        settings,
                    })
                }
                Some(tunnel_message::Body::Ack(ack)) => lock(&flow).ack(ack.seq, Instant::now()),
                Some(tunnel_message::Body::KeyframeRequest(_)) => lock(&flow).request_keyframe(),
                // Répondu dans l'ordre des images déjà en file : mesure la latence réelle.
                Some(tunnel_message::Body::Ping(ping)) => {
                    let _ = pong_tx.send(ScreenOut::Pong(ping.sent_ms)).await;
                }
                _ => {}
            }
        }
    };
    // La session se termine dès qu'un des deux sens s'arrête.
    tokio::select! {
        _ = writer => {}
        _ = reader => {}
    }
    lock(&inner.screens).remove(&session_id);
    inner.emit(ClientEvent::ScreenStopped { session_id });
}

impl Client {
    /// Change les dossiers partagé et de réception (ex. après l'octroi d'une autorisation).
    pub fn set_file_areas(&self, shared: Option<PathBuf>, inbox: PathBuf) {
        *lock(&self.inner.files) = FileSettings { shared, inbox };
    }

    /// Dossier de réception actuel.
    pub fn inbox_dir(&self) -> PathBuf {
        lock(&self.inner.files).inbox.clone()
    }

    async fn open_tunnel(&self, open: &TunnelOpen) -> Result<(SendStream, RecvStream)> {
        let connection = lock(&self.inner.link)
            .clone()
            .context("pas de connexion au serveur")?;
        let (mut send, recv) = connection.open_bi().await?;
        write_message(&mut send, open).await?;
        Ok((send, recv))
    }

    fn tunnel(&self, target: &str, kind: &str) -> TunnelOpen {
        TunnelOpen {
            tunnel_id: new_id(),
            target: target.to_owned(),
            kind: kind.to_owned(),
            ..Default::default()
        }
    }

    /// Contenu d'un dossier partagé par un autre appareil (ou le serveur).
    pub async fn list_files(&self, target: &str, path: &str) -> Result<DirectoryListing> {
        let open = TunnelOpen {
            path: path.to_owned(),
            ..self.tunnel(target, tunnel_kind::FS_LIST)
        };
        let (mut send, mut recv) = self.open_tunnel(&open).await?;
        let _ = send.finish();
        relais_files::request_list(&mut recv).await
    }

    /// Télécharge un fichier d'un autre appareil dans `dest_dir`.
    /// La progression est diffusée en [`ClientEvent::Transfer`].
    pub async fn download_file(
        &self,
        target: &str,
        path: &str,
        dest_dir: &Path,
    ) -> Result<PathBuf> {
        let open = TunnelOpen {
            path: path.to_owned(),
            ..self.tunnel(target, tunnel_kind::FS_FETCH)
        };
        let template = TransferProgress {
            id: open.tunnel_id.clone(),
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            peer: target.to_owned(),
            incoming: true,
            done: 0,
            total: 0,
            finished: false,
            error: None,
            path: None,
        };
        let result = async {
            let (mut send, mut recv) = self.open_tunnel(&open).await?;
            let _ = send.finish();
            let mut progress = progress_emitter(&self.inner, template.clone());
            relais_files::request_fetch(&mut recv, dest_dir, &mut progress).await
        }
        .await;
        self.inner.emit(ClientEvent::Transfer(TransferProgress {
            finished: true,
            error: result.as_ref().err().map(|e| format!("{e:#}")),
            path: result.as_ref().ok().cloned(),
            ..template
        }));
        result
    }

    /// Envoie un fichier à un autre appareil (ou au serveur). Renvoie le nom
    /// sous lequel il a été enregistré.
    pub async fn upload_file(&self, target: &str, file: &Path) -> Result<String> {
        let open = relais_files::push_open(target, &new_id(), file).await?;
        let template = TransferProgress {
            id: open.tunnel_id.clone(),
            name: open.name.clone(),
            peer: target.to_owned(),
            incoming: false,
            done: 0,
            total: open.size,
            finished: false,
            error: None,
            path: Some(file.to_path_buf()),
        };
        let result = async {
            let (mut send, mut recv) = self.open_tunnel(&open).await?;
            let mut progress = progress_emitter(&self.inner, template.clone());
            let name =
                relais_files::request_push(&mut send, &mut recv, file, open.size, &mut progress)
                    .await?;
            let _ = send.finish();
            anyhow::Ok(name)
        }
        .await;
        self.inner.emit(ClientEvent::Transfer(TransferProgress {
            done: if result.is_ok() { open.size } else { 0 },
            finished: true,
            error: result.as_ref().err().map(|e| format!("{e:#}")),
            ..template
        }));
        result
    }

    /// Demande à voir l'écran d'un appareil (téléphone). `codecs` : formats que
    /// le spectateur sait décoder, du préféré au moins bon (voir [`codec`]) ;
    /// l'appareil choisit le premier qu'il sait produire, sinon JPEG.
    pub async fn open_screen(
        &self,
        target: &str,
        settings: StreamSettings,
        codecs: &[&str],
    ) -> Result<ScreenViewer> {
        let mut codecs: Vec<String> = codecs.iter().map(|c| (*c).to_owned()).collect();
        if !codecs.iter().any(|c| c == codec::JPEG) {
            codecs.push(codec::JPEG.to_owned());
        }
        let open = TunnelOpen {
            max_width: settings.max_width,
            fps: settings.fps,
            quality: settings.quality,
            bitrate_kbps: settings.bitrate_kbps,
            latency_ms: settings.latency_ms,
            codecs,
            ..self.tunnel(target, tunnel_kind::SCREEN)
        };
        let (mut send, mut recv) = self.open_tunnel(&open).await?;
        // File courte : le spectateur saute les images en retard (voir `try_next`).
        let (events_tx, events) = mpsc::channel(4);
        let (control_tx, mut control_rx) = mpsc::channel::<tunnel_message::Body>(128);
        // Accusés de réception : référence faible, pour que la session se
        // termine quand l'interface lâche sa commande.
        let acks = control_tx.downgrade();

        tokio::spawn(async move {
            let reason = loop {
                match read_message::<_, TunnelMessage>(&mut recv).await {
                    Ok(Some(TunnelMessage {
                        body: Some(tunnel_message::Body::Frame(frame)),
                    })) => {
                        let seq = frame.seq;
                        if events_tx.send(ViewerEvent::Frame(frame)).await.is_err() {
                            break None;
                        }
                        // Accusé une fois l'image remise au décodeur : un décodage
                        // trop lent compte aussi comme du retard.
                        if seq > 0
                            && let Some(tx) = acks.upgrade()
                        {
                            let _ = tx.try_send(tunnel_message::Body::Ack(FrameAck { seq }));
                        }
                    }
                    Ok(Some(TunnelMessage {
                        body: Some(tunnel_message::Body::Pong(pong)),
                    })) => {
                        let rtt = (now_ms() - pong.sent_ms).clamp(0, i64::from(u32::MAX)) as u32;
                        let _ = events_tx.try_send(ViewerEvent::Latency(rtt));
                    }
                    Ok(Some(TunnelMessage {
                        body: Some(tunnel_message::Body::Reply(reply)),
                    })) if !reply.ok => break Some(reply.error),
                    Ok(Some(_)) => {}
                    Ok(None) => break None,
                    Err(e) => break Some(e.to_string()),
                }
            };
            let _ = events_tx.send(ViewerEvent::Ended(reason)).await;
        });
        tokio::spawn(async move {
            while let Some(body) = control_rx.recv().await {
                let message = TunnelMessage { body: Some(body) };
                if write_message(&mut send, &message).await.is_err() {
                    return;
                }
            }
            let _ = send.finish();
        });
        Ok(ScreenViewer {
            session_id: open.tunnel_id,
            events,
            control: Some(ScreenControl { tx: control_tx }),
        })
    }

    /// Côté appareil partagé : envoie une image (JPEG ou unité vidéo, voir
    /// [`ScreenFrame`]). Si le réseau prend du retard, l'image est abandonnée ;
    /// [`FramePush::KeyframeNeeded`] demande alors une image clé à l'encodeur.
    pub fn push_screen_frame(&self, session_id: &str, mut frame: ScreenFrame) -> FramePush {
        let screens = lock(&self.inner.screens);
        let Some(session) = screens.get(session_id) else {
            return FramePush::Closed;
        };
        let now = Instant::now();
        let keyframe = frame.keyframe || codec::of(&frame) == codec::JPEG;
        frame.keyframe = keyframe;
        let mut flow = lock(&session.flow);
        let seq = match flow.admit(keyframe, now) {
            Ok(seq) => seq,
            Err(outcome) => return outcome,
        };
        frame.seq = seq;
        match session.tx.try_send(ScreenOut::Frame(frame)) {
            Ok(()) => {
                flow.sent(seq, keyframe, now);
                FramePush::Sent
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                flow.need_keyframe = true;
                FramePush::Dropped
            }
            Err(mpsc::error::TrySendError::Closed(_)) => FramePush::Closed,
        }
    }

    /// Côté appareil partagé : refuse ou interrompt une session avec un message.
    pub fn reject_screen(&self, session_id: &str, reason: &str) {
        let tx = lock(&self.inner.screens)
            .get(session_id)
            .map(|s| s.tx.clone());
        if let Some(tx) = tx {
            let reason = reason.to_owned();
            tokio::spawn(async move {
                let _ = tx.send(ScreenOut::Reject(reason)).await;
            });
        }
    }

    /// Côté appareil partagé : termine une session.
    pub fn stop_screen(&self, session_id: &str) {
        lock(&self.inner.screens).remove(session_id);
    }

    /// Sessions d'écran en cours servies par cet appareil.
    pub fn screen_sessions(&self) -> Vec<String> {
        lock(&self.inner.screens).keys().cloned().collect()
    }
}

#[cfg(test)]
mod flow_tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn waits_for_a_keyframe_first() {
        let t0 = Instant::now();
        let mut flow = Flow::new(true, 100);
        assert_eq!(flow.admit(false, t0), Err(FramePush::KeyframeNeeded));
        // Pas de nouvelle demande tout de suite.
        assert_eq!(flow.admit(false, t0 + 10 * MS), Err(FramePush::Dropped));
        assert_eq!(
            flow.admit(false, t0 + 120 * MS),
            Err(FramePush::KeyframeNeeded)
        );
        assert_eq!(flow.admit(true, t0 + 130 * MS), Ok(1));
        flow.sent(1, true, t0 + 130 * MS);
        assert_eq!(flow.admit(false, t0 + 140 * MS), Ok(2));
    }

    #[test]
    fn drops_when_the_queue_lags_then_recovers_with_a_keyframe() {
        let t0 = Instant::now();
        let mut flow = Flow::new(true, 100);
        let mut now = t0;
        // Réseau fluide : aller-retour de 20 ms.
        for seq in 1..=5u64 {
            assert_eq!(flow.admit(seq == 1, now), Ok(seq));
            flow.sent(seq, seq == 1, now);
            flow.ack(seq, now + 20 * MS);
            now += 16 * MS;
        }
        // Plus aucun accusé : la file grossit jusqu'à dépasser 20 + 100 ms.
        let mut seq = 6;
        loop {
            match flow.admit(false, now) {
                Ok(s) => {
                    assert_eq!(s, seq);
                    flow.sent(s, false, now);
                    seq += 1;
                }
                Err(outcome) => {
                    assert_eq!(outcome, FramePush::Dropped);
                    break;
                }
            }
            now += 16 * MS;
        }
        assert!(now.duration_since(t0) < Duration::from_millis(250));
        // Les accusés reviennent : on redemande une image clé, puis tout repart.
        flow.ack(seq - 1, now);
        assert_eq!(flow.admit(false, now), Err(FramePush::KeyframeNeeded));
        assert_eq!(flow.admit(true, now + 16 * MS), Ok(seq));
    }

    #[test]
    fn old_viewers_are_not_throttled_by_acks() {
        let t0 = Instant::now();
        let mut flow = Flow::new(false, 0);
        for seq in 1..=50u64 {
            let now = t0 + Duration::from_secs(seq);
            assert_eq!(flow.admit(true, now), Ok(seq));
            flow.sent(seq, true, now);
        }
        assert!(flow.in_flight.is_empty());
    }

    #[test]
    fn viewer_can_ask_for_a_keyframe() {
        let t0 = Instant::now();
        let mut flow = Flow::new(true, 0);
        flow.sent(1, true, t0);
        flow.ack(1, t0 + MS);
        flow.request_keyframe();
        assert_eq!(
            flow.admit(false, t0 + 2 * MS),
            Err(FramePush::KeyframeNeeded)
        );
    }
}
