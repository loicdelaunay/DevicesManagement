//! Registre des sessions connectées et routage des trames entre appareils.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use relais_net::{Connection, VarInt};
use relais_proto::{Frame, error_code};
use tokio::sync::mpsc;

/// Nombre maximal de trames en attente pour une session. Au-delà, la session
/// est fermée : le client se reconnectera et rattrapera depuis l'historique.
pub const SESSION_QUEUE: usize = 4096;

struct Entry {
    tx: mpsc::Sender<Frame>,
    conn: Connection,
    generation: u64,
    /// Fonctions coupées sur l'appareil : ses données ne lui sont pas envoyées.
    disabled: HashSet<String>,
}

/// Sessions actives, une par appareil.
#[derive(Default)]
pub struct Hub {
    sessions: Mutex<HashMap<String, Entry>>,
    generation: AtomicU64,
}

impl Hub {
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Enregistre la session d'un appareil ; une session précédente du même
    /// appareil est fermée. Renvoie le numéro de génération de la session.
    pub fn register(
        &self,
        device_id: &str,
        tx: mpsc::Sender<Frame>,
        conn: Connection,
        disabled: HashSet<String>,
    ) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let previous = self.sessions().insert(
            device_id.to_owned(),
            Entry {
                tx,
                conn,
                generation,
                disabled,
            },
        );
        if let Some(old) = previous {
            old.conn.close(
                VarInt::from_u32(error_code::REPLACED),
                b"connexion remplacee",
            );
        }
        generation
    }

    /// Retire une session si c'est toujours la génération indiquée.
    pub fn unregister(&self, device_id: &str, generation: u64) -> bool {
        let mut sessions = self.sessions();
        if sessions
            .get(device_id)
            .is_some_and(|e| e.generation == generation)
        {
            sessions.remove(device_id);
            true
        } else {
            false
        }
    }

    /// Fonctions coupées d'un appareil connecté.
    pub fn set_disabled(&self, device_id: &str, disabled: HashSet<String>) {
        if let Some(entry) = self.sessions().get_mut(device_id) {
            entry.disabled = disabled;
        }
    }

    /// La fonction est-elle coupée sur cet appareil connecté ?
    pub fn feature_disabled(&self, device_id: &str, feature: &str) -> bool {
        self.sessions()
            .get(device_id)
            .is_some_and(|e| e.disabled.contains(feature))
    }

    pub fn is_online(&self, device_id: &str) -> bool {
        self.sessions().contains_key(device_id)
    }

    pub fn online(&self) -> HashSet<String> {
        self.sessions().keys().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions().is_empty()
    }

    /// Envoie une trame à un appareil connecté. Renvoie `false` s'il est hors ligne.
    pub fn send(&self, device_id: &str, frame: Frame) -> bool {
        let sessions = self.sessions();
        let Some(entry) = sessions.get(device_id) else {
            return false;
        };
        match entry.tx.try_send(frame) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!("file d'envoi saturée pour {device_id} : fermeture de la session");
                entry
                    .conn
                    .close(VarInt::from_u32(error_code::INTERNAL), b"file saturee");
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// Diffuse une trame à toutes les sessions, sauf éventuellement une.
    pub fn broadcast(&self, frame: &Frame, except: Option<&str>) {
        let targets: Vec<String> = self
            .sessions()
            .keys()
            .filter(|id| Some(id.as_str()) != except)
            .cloned()
            .collect();
        for id in targets {
            self.send(&id, frame.clone());
        }
    }

    /// Connexion QUIC d'un appareil connecté (pour lui ouvrir un tunnel).
    pub fn connection(&self, device_id: &str) -> Option<Connection> {
        self.sessions().get(device_id).map(|e| e.conn.clone())
    }

    /// Ferme la session d'un appareil.
    pub fn close(&self, device_id: &str, code: u32, reason: &str) {
        if let Some(entry) = self.sessions().get(device_id) {
            entry.conn.close(VarInt::from_u32(code), reason.as_bytes());
        }
    }

    /// Ferme toutes les sessions.
    pub fn close_all(&self, reason: &str) {
        for entry in self.sessions().values() {
            entry.conn.close(VarInt::from_u32(0), reason.as_bytes());
        }
    }
}
