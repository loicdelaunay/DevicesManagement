//! Tunnels : fichiers et partage d'écran entre appareils, relayés par le serveur.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use relais_files::FileArea;
use relais_net::{RecvStream, SendStream};
use relais_proto::{
    DirectoryListing, InputEvent, ScreenFrame, TunnelMessage, TunnelOpen, TunnelReply, new_id,
    read_message, tunnel_kind, tunnel_message, write_message,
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
    Reject(String),
}

/// Côté spectateur : session d'écran ouverte avec [`Client::open_screen`].
pub struct ScreenViewer {
    pub session_id: String,
    events: mpsc::Receiver<ViewerEvent>,
    input: Option<mpsc::Sender<InputEvent>>,
}

/// Ce que reçoit le spectateur.
#[derive(Debug)]
pub enum ViewerEvent {
    Frame(ScreenFrame),
    /// Fin de la session, avec la raison si elle a été refusée ou a échoué.
    Ended(Option<String>),
}

impl ScreenViewer {
    /// Prochain événement (`None` une fois la session terminée).
    pub async fn next(&mut self) -> Option<ViewerEvent> {
        self.events.recv().await
    }

    /// Envoie un geste ou une saisie à l'appareil partagé.
    pub fn send_input(&self, input: InputEvent) -> bool {
        self.input
            .as_ref()
            .is_some_and(|tx| tx.try_send(input).is_ok())
    }

    /// Émetteur de gestes, pour l'utiliser depuis un autre fil.
    pub fn input_sender(&self) -> Option<mpsc::Sender<InputEvent>> {
        self.input.clone()
    }

    /// Termine la session.
    pub fn stop(&mut self) {
        self.input = None;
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
    let (tx, mut rx) = mpsc::channel::<ScreenOut>(2);
    lock(&inner.screens).insert(session_id.clone(), tx);
    inner.emit(ClientEvent::ScreenRequested {
        session_id: session_id.clone(),
        from: open.origin.clone(),
        max_width: open.max_width,
        fps: open.fps,
    });

    let writer = async {
        while let Some(out) = rx.recv().await {
            let message = match out {
                ScreenOut::Frame(frame) => TunnelMessage {
                    body: Some(tunnel_message::Body::Frame(frame)),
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
            if let Some(tunnel_message::Body::Input(input)) = message.body {
                inner.emit(ClientEvent::ScreenInput {
                    session_id: session_id.clone(),
                    input,
                });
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

    /// Demande à voir l'écran d'un appareil (téléphone).
    pub async fn open_screen(
        &self,
        target: &str,
        max_width: u32,
        fps: u32,
    ) -> Result<ScreenViewer> {
        let open = TunnelOpen {
            max_width,
            fps,
            ..self.tunnel(target, tunnel_kind::SCREEN)
        };
        let (mut send, mut recv) = self.open_tunnel(&open).await?;
        let (events_tx, events) = mpsc::channel(2);
        let (input_tx, mut input_rx) = mpsc::channel::<InputEvent>(64);

        tokio::spawn(async move {
            let reason = loop {
                match read_message::<_, TunnelMessage>(&mut recv).await {
                    Ok(Some(TunnelMessage {
                        body: Some(tunnel_message::Body::Frame(frame)),
                    })) => {
                        if events_tx.send(ViewerEvent::Frame(frame)).await.is_err() {
                            break None;
                        }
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
            while let Some(input) = input_rx.recv().await {
                let message = TunnelMessage {
                    body: Some(tunnel_message::Body::Input(input)),
                };
                if write_message(&mut send, &message).await.is_err() {
                    return;
                }
            }
            let _ = send.finish();
        });
        Ok(ScreenViewer {
            session_id: open.tunnel_id,
            events,
            input: Some(input_tx),
        })
    }

    /// Côté appareil partagé : envoie une image. Renvoie `false` si la session
    /// n'existe plus ou si l'image précédente n'est pas encore partie (elle est
    /// alors ignorée : le débit s'adapte au réseau).
    pub fn push_screen_frame(&self, session_id: &str, frame: ScreenFrame) -> bool {
        let screens = lock(&self.inner.screens);
        match screens.get(session_id) {
            Some(tx) => match tx.try_send(ScreenOut::Frame(frame)) {
                Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => true,
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            },
            None => false,
        }
    }

    /// Côté appareil partagé : refuse ou interrompt une session avec un message.
    pub fn reject_screen(&self, session_id: &str, reason: &str) {
        let tx = lock(&self.inner.screens).get(session_id).cloned();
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
