//! Protocole réseau de Relais.
//!
//! Les types sont générés depuis `proto/relais.proto`. Sur le fil, chaque
//! [`Frame`] est précédée de sa longueur encodée sur 4 octets (big-endian).

#![forbid(unsafe_code)]

use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Types générés (paquet Protobuf `relais.v1`).
#[allow(clippy::all, missing_docs)]
pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/relais.v1.rs"));
}

pub use v1::*;

/// Version du protocole annoncée dans [`Hello`].
pub const PROTOCOL_VERSION: u32 = 1;

/// Identifiant ALPN négocié sur QUIC/TLS.
pub const ALPN: &[u8] = b"relais/1";

/// Taille maximale d'une trame (les fichiers et la vidéo passent par des flux dédiés).
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// Horodatage courant en millisecondes depuis l'époque Unix.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Nouvel identifiant unique triable dans le temps (UUIDv7).
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Écrit une trame préfixée par sa longueur.
pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &Frame) -> io::Result<()> {
    let len = frame.encoded_len();
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("trame trop grande ({len} octets)"),
        ));
    }
    let mut buf = Vec::with_capacity(4 + len);
    buf.extend_from_slice(&(len as u32).to_be_bytes());
    frame
        .encode(&mut buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    writer.write_all(&buf).await?;
    writer.flush().await
}

/// Lit une trame. Renvoie `Ok(None)` si le flux est fermé proprement entre deux trames.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Frame>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("trame annoncée trop grande ({len} octets)"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Frame::decode(buf.as_slice())
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Écrit un message Protobuf quelconque préfixé par sa longueur (tunnels).
pub async fn write_message<W: AsyncWrite + Unpin + ?Sized, M: Message>(
    writer: &mut W,
    message: &M,
) -> io::Result<()> {
    let len = message.encoded_len();
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("message trop grand ({len} octets)"),
        ));
    }
    let mut buf = Vec::with_capacity(4 + len);
    buf.extend_from_slice(&(len as u32).to_be_bytes());
    message
        .encode(&mut buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    writer.write_all(&buf).await
}

/// Lit un message Protobuf préfixé par sa longueur. `Ok(None)` en fin de flux.
pub async fn read_message<R: AsyncRead + Unpin + ?Sized, M: Message + Default>(
    reader: &mut R,
) -> io::Result<Option<M>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message annoncé trop grand ({len} octets)"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    M::decode(buf.as_slice())
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Types de tunnels.
pub mod tunnel_kind {
    pub const FS_LIST: &str = "fs.list";
    pub const FS_FETCH: &str = "fs.fetch";
    pub const FS_PUSH: &str = "fs.push";
    pub const SCREEN: &str = "screen";
}

/// Formats d'image du partage d'écran (champ `codec` de [`ScreenFrame`]).
pub mod codec {
    /// Images fixes : repli universel, sans état entre les images.
    pub const JPEG: &str = "jpeg";
    /// Vidéo H.264 (flux Annex B).
    pub const H264: &str = "h264";
    /// Vidéo AV1 (OBU), libre de droits, meilleure compression.
    pub const AV1: &str = "av1";

    /// Format d'une image (`jpeg` si non précisé, comme les anciennes versions).
    pub fn of(frame: &super::ScreenFrame) -> &str {
        if frame.codec.is_empty() {
            JPEG
        } else {
            &frame.codec
        }
    }

    /// Nom affiché.
    pub fn label(codec: &str) -> &str {
        match codec {
            H264 => "H.264",
            AV1 => "AV1",
            JPEG => "JPEG",
            other => other,
        }
    }
}

impl TunnelReply {
    /// Réponse d'erreur.
    pub fn failure(error: impl Into<String>) -> Self {
        TunnelReply {
            ok: false,
            error: error.into(),
            ..Default::default()
        }
    }
}

impl Frame {
    /// Construit une trame à partir de son contenu.
    pub fn new(body: frame::Body) -> Self {
        Frame { body: Some(body) }
    }

    /// Trame d'erreur.
    pub fn error(code: u32, message: impl Into<String>) -> Self {
        Frame::new(frame::Body::Error(Error {
            code,
            message: message.into(),
        }))
    }
}

/// Codes d'erreur applicatifs transportés dans [`Error`] et à la fermeture des connexions.
/// Fonctions de synchronisation, activables séparément sur chaque appareil.
pub mod feature {
    use super::{command, event, tunnel_kind};

    pub const NOTIFICATIONS: &str = "notifications";
    pub const MESSAGES: &str = "messages";
    pub const CALLS: &str = "calls";
    pub const FILES: &str = "files";
    pub const REMOTE_CONTROL: &str = "remote_control";
    pub const CLIPBOARD: &str = "clipboard";
    /// État de l'appareil (batterie, réseau, stockage).
    pub const STATUS: &str = "status";

    /// Toutes les fonctions, dans l'ordre d'affichage.
    pub const ALL: [&str; 7] = [
        NOTIFICATIONS,
        MESSAGES,
        CALLS,
        FILES,
        REMOTE_CONTROL,
        CLIPBOARD,
        STATUS,
    ];

    /// Fonction dont relève un événement.
    pub fn of_event(body: &event::Body) -> Option<&'static str> {
        match body {
            event::Body::NotificationPosted(_) | event::Body::NotificationRemoved(_) => {
                Some(NOTIFICATIONS)
            }
            event::Body::Sms(_) => Some(MESSAGES),
            event::Body::Call(_) => Some(CALLS),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// Fonction dont relève une commande (`None` : toujours acceptée, ex. faire sonner).
    pub fn of_command(body: &command::Body) -> Option<&'static str> {
        match body {
            command::Body::SendSms(_) => Some(MESSAGES),
            command::Body::DismissNotification(_)
            | command::Body::NotificationAction(_)
            | command::Body::ReplyNotification(_) => Some(NOTIFICATIONS),
            command::Body::CallControl(_) | command::Body::Dial(_) => Some(CALLS),
            command::Body::SetClipboard(_) => Some(CLIPBOARD),
            command::Body::Ring(_) => None,
        }
    }

    /// Fonction dont relève un tunnel (fichiers, écran).
    pub fn of_tunnel(kind: &str) -> Option<&'static str> {
        match kind {
            tunnel_kind::FS_LIST | tunnel_kind::FS_FETCH | tunnel_kind::FS_PUSH => Some(FILES),
            tunnel_kind::SCREEN => Some(REMOTE_CONTROL),
            _ => None,
        }
    }

    /// Nom affiché d'une fonction.
    pub fn label(name: &str) -> &str {
        match name {
            NOTIFICATIONS => "Notifications",
            MESSAGES => "Messages",
            CALLS => "Appels",
            FILES => "Fichiers",
            REMOTE_CONTROL => "Contrôle à distance",
            CLIPBOARD => "Presse-papiers",
            STATUS => "État de l'appareil",
            other => other,
        }
    }
}

pub mod error_code {
    /// Requête invalide ou inattendue.
    pub const BAD_REQUEST: u32 = 1;
    /// Jeton d'appairage invalide, expiré ou déjà utilisé.
    pub const PAIRING_REFUSED: u32 = 2;
    /// Appareil inconnu ou révoqué.
    pub const UNAUTHORIZED: u32 = 3;
    /// Version de protocole non prise en charge.
    pub const UNSUPPORTED_VERSION: u32 = 4;
    /// Erreur interne du serveur.
    pub const INTERNAL: u32 = 5;
    /// Connexion remplacée par une nouvelle connexion du même appareil.
    pub const REPLACED: u32 = 6;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_of_events_commands_and_tunnels() {
        let sms = event::Body::Sms(SmsMessage::default());
        assert_eq!(feature::of_event(&sms), Some(feature::MESSAGES));
        let ring = command::Body::Ring(RingDevice::default());
        assert_eq!(feature::of_command(&ring), None);
        let clip = command::Body::SetClipboard(SetClipboard::default());
        assert_eq!(feature::of_command(&clip), Some(feature::CLIPBOARD));
        assert_eq!(
            feature::of_tunnel(tunnel_kind::SCREEN),
            Some(feature::REMOTE_CONTROL)
        );
        assert_eq!(feature::of_tunnel("inconnu"), None);
        assert_eq!(feature::label(feature::FILES), "Fichiers");
    }

    #[tokio::test]
    async fn frame_roundtrip() {
        let frame = Frame::new(frame::Body::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            app_version: "0.1.0".into(),
            platform: "test".into(),
            last_event_seq: 42,
            capabilities: vec![feature::FILES.into()],
            disabled_features: vec![],
        }));
        let mut buf = Vec::new();
        write_frame(&mut buf, &frame).await.unwrap();
        let mut reader = buf.as_slice();
        let decoded = read_frame(&mut reader).await.unwrap().unwrap();
        assert_eq!(decoded, frame);
        assert!(read_frame(&mut reader).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rejects_oversized_length() {
        let bytes = (u32::MAX).to_be_bytes();
        let mut reader = &bytes[..];
        assert!(read_frame(&mut reader).await.is_err());
    }

    #[test]
    fn ids_are_unique_and_sortable() {
        let a = new_id();
        let b = new_id();
        assert_ne!(a, b);
        assert!(a < b);
    }
}
