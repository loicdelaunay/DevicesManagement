//! Stockage SQLite de Relais.
//!
//! - [`ServerStore`] : annuaire des appareils, jetons d'appairage, journal
//!   d'événements (historique) et file des commandes en attente.
//! - [`ClientStore`] : cache local des événements, curseur de synchronisation,
//!   boîte d'envoi hors ligne et commandes déjà exécutées (idempotence).
//!
//! Les contenus (événements, commandes) sont stockés sous forme d'octets
//! Protobuf : ce crate ne dépend pas du protocole.

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

fn open_connection(path: Option<&Path>) -> Result<Connection> {
    let conn = match path {
        Some(p) => {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("création de {}", dir.display()))?;
            }
            Connection::open(p).with_context(|| format!("ouverture de {}", p.display()))?
        }
        None => Connection::open_in_memory()?,
    };
    conn.busy_timeout(Duration::from_secs(5))?;
    if path.is_some() {
        conn.pragma_update(None, "journal_mode", "WAL")?;
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(conn)
}

/// Applique les migrations manquantes (numérotées à partir de 1, suivies par `user_version`).
fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, sql) in migrations.iter().enumerate() {
        let version = i as i64 + 1;
        if version <= current {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(sql)
            .with_context(|| format!("migration {version}"))?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(())
}

// ====================================================================== Serveur

const SERVER_MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE devices (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    kind            INTEGER NOT NULL,
    platform        TEXT NOT NULL DEFAULT '',
    app_version     TEXT NOT NULL DEFAULT '',
    cert_fingerprint TEXT NOT NULL DEFAULT '',
    paired_at_ms    INTEGER NOT NULL,
    last_seen_ms    INTEGER NOT NULL DEFAULT 0,
    revoked         INTEGER NOT NULL DEFAULT 0,
    status          BLOB
);
CREATE TABLE pairing_tokens (
    token_hash  TEXT PRIMARY KEY,
    created_ms  INTEGER NOT NULL,
    expires_ms  INTEGER NOT NULL,
    used_ms     INTEGER,
    used_by     TEXT
);
CREATE TABLE events (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    id          TEXT NOT NULL UNIQUE,
    origin      TEXT NOT NULL,
    ts_ms       INTEGER NOT NULL,
    payload     BLOB NOT NULL
);
CREATE INDEX events_ts ON events(ts_ms);
CREATE TABLE commands (
    id          TEXT PRIMARY KEY,
    origin      TEXT NOT NULL,
    target      TEXT NOT NULL,
    created_ms  INTEGER NOT NULL,
    payload     BLOB NOT NULL,
    state       INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX commands_target ON commands(target, state);
"#,
    r#"
ALTER TABLE devices ADD COLUMN capabilities TEXT NOT NULL DEFAULT '';
ALTER TABLE devices ADD COLUMN disabled_features TEXT NOT NULL DEFAULT '';
"#,
];

/// Appareil connu du serveur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRecord {
    pub id: String,
    pub name: String,
    pub kind: i32,
    pub platform: String,
    pub app_version: String,
    pub cert_fingerprint: String,
    pub paired_at_ms: i64,
    pub last_seen_ms: i64,
    pub revoked: bool,
    /// Dernier `DeviceStatus` reçu (Protobuf).
    pub status: Option<Vec<u8>>,
    /// Fonctions que l'appareil sait faire (vide : inconnues).
    pub capabilities: Vec<String>,
    /// Fonctions coupées sur l'appareil.
    pub disabled_features: Vec<String>,
}

fn join_list(items: &[String]) -> String {
    items.join(",")
}

fn split_list(text: String) -> Vec<String> {
    text.split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Événement historisé.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEvent {
    pub seq: u64,
    pub payload: Vec<u8>,
}

/// Commande en attente de livraison ou d'exécution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCommand {
    pub id: String,
    pub origin: String,
    pub target: String,
    pub created_ms: i64,
    pub payload: Vec<u8>,
}

/// Résultat de la consommation d'un jeton d'appairage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenCheck {
    Accepted,
    Unknown,
    Expired,
    AlreadyUsed,
}

/// Stockage du serveur. Les accès sont sérialisés par un verrou : les requêtes
/// sont courtes et l'ordre des écritures garantit la cohérence des numéros de séquence.
pub struct ServerStore {
    conn: Mutex<Connection>,
}

const DEVICE_COLUMNS: &str = "id, name, kind, platform, app_version, cert_fingerprint, \
                              paired_at_ms, last_seen_ms, revoked, status, capabilities, \
                              disabled_features";

fn device_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DeviceRecord> {
    Ok(DeviceRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        platform: r.get(3)?,
        app_version: r.get(4)?,
        cert_fingerprint: r.get(5)?,
        paired_at_ms: r.get(6)?,
        last_seen_ms: r.get(7)?,
        revoked: r.get::<_, i64>(8)? != 0,
        status: r.get(9)?,
        capabilities: split_list(r.get(10)?),
        disabled_features: split_list(r.get(11)?),
    })
}

impl ServerStore {
    /// Ouvre (ou crée) la base du serveur.
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(open_connection(Some(path))?)
    }

    /// Base en mémoire (tests).
    pub fn open_in_memory() -> Result<Self> {
        Self::init(open_connection(None)?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        migrate(&mut conn, SERVER_MIGRATIONS)?;
        Ok(ServerStore {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---------------------------------------------------------- Appareils

    /// Ajoute un appareil ou réactive un appareil révoqué qui se ré-appaire.
    pub fn upsert_device(&self, d: &DeviceRecord) -> Result<()> {
        self.conn().execute(
            "INSERT INTO devices (id, name, kind, platform, app_version, cert_fingerprint, \
             paired_at_ms, last_seen_ms, revoked, status) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, kind = excluded.kind, \
             platform = excluded.platform, app_version = excluded.app_version, \
             cert_fingerprint = excluded.cert_fingerprint, paired_at_ms = excluded.paired_at_ms, \
             revoked = excluded.revoked",
            params![
                d.id,
                d.name,
                d.kind,
                d.platform,
                d.app_version,
                d.cert_fingerprint,
                d.paired_at_ms,
                d.last_seen_ms,
                d.revoked as i64,
                d.status,
            ],
        )?;
        Ok(())
    }

    pub fn device(&self, id: &str) -> Result<Option<DeviceRecord>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {DEVICE_COLUMNS} FROM devices WHERE id = ?1"),
                params![id],
                device_from_row,
            )
            .optional()?)
    }

    /// Appareils non révoqués, triés par date d'appairage.
    pub fn devices(&self) -> Result<Vec<DeviceRecord>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {DEVICE_COLUMNS} FROM devices WHERE revoked = 0 ORDER BY paired_at_ms"
        ))?;
        let rows = stmt.query_map([], device_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn rename_device(&self, id: &str, name: &str) -> Result<bool> {
        Ok(self.conn().execute(
            "UPDATE devices SET name = ?2 WHERE id = ?1 AND revoked = 0",
            params![id, name],
        )? > 0)
    }

    pub fn revoke_device(&self, id: &str) -> Result<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE devices SET revoked = 1 WHERE id = ?1 AND revoked = 0",
            params![id],
        )?;
        conn.execute("DELETE FROM commands WHERE target = ?1", params![id])?;
        Ok(changed > 0)
    }

    pub fn touch_device(
        &self,
        id: &str,
        last_seen_ms: i64,
        app_version: &str,
        platform: &str,
    ) -> Result<()> {
        self.conn().execute(
            "UPDATE devices SET last_seen_ms = ?2, \
             app_version = CASE WHEN ?3 = '' THEN app_version ELSE ?3 END, \
             platform = CASE WHEN ?4 = '' THEN platform ELSE ?4 END WHERE id = ?1",
            params![id, last_seen_ms, app_version, platform],
        )?;
        Ok(())
    }

    /// Capacités et fonctions coupées annoncées par l'appareil.
    pub fn set_device_features(
        &self,
        id: &str,
        capabilities: Option<&[String]>,
        disabled: &[String],
    ) -> Result<()> {
        let conn = self.conn();
        if let Some(capabilities) = capabilities {
            conn.execute(
                "UPDATE devices SET capabilities = ?2 WHERE id = ?1",
                params![id, join_list(capabilities)],
            )?;
        }
        conn.execute(
            "UPDATE devices SET disabled_features = ?2 WHERE id = ?1",
            params![id, join_list(disabled)],
        )?;
        Ok(())
    }

    pub fn set_device_status(&self, id: &str, status: &[u8]) -> Result<()> {
        self.conn().execute(
            "UPDATE devices SET status = ?2 WHERE id = ?1",
            params![id, status],
        )?;
        Ok(())
    }

    // ---------------------------------------------------------- Appairage

    pub fn create_pairing_token(
        &self,
        token_hash: &str,
        now_ms: i64,
        expires_ms: i64,
    ) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM pairing_tokens WHERE expires_ms < ?1",
            params![now_ms - 86_400_000],
        )?;
        conn.execute(
            "INSERT INTO pairing_tokens (token_hash, created_ms, expires_ms) VALUES (?1, ?2, ?3)",
            params![token_hash, now_ms, expires_ms],
        )?;
        Ok(())
    }

    /// Consomme un jeton (usage unique) de façon atomique.
    pub fn consume_pairing_token(
        &self,
        token_hash: &str,
        now_ms: i64,
        device_id: &str,
    ) -> Result<TokenCheck> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row: Option<(i64, Option<i64>)> = tx
            .query_row(
                "SELECT expires_ms, used_ms FROM pairing_tokens WHERE token_hash = ?1",
                params![token_hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let check = match row {
            None => TokenCheck::Unknown,
            Some((_, Some(_))) => TokenCheck::AlreadyUsed,
            Some((expires, None)) if expires < now_ms => TokenCheck::Expired,
            Some(_) => {
                tx.execute(
                    "UPDATE pairing_tokens SET used_ms = ?2, used_by = ?3 WHERE token_hash = ?1",
                    params![token_hash, now_ms, device_id],
                )?;
                TokenCheck::Accepted
            }
        };
        tx.commit()?;
        Ok(check)
    }

    // ---------------------------------------------------------- Événements

    /// Ajoute un événement et renvoie son numéro de séquence. Idempotent :
    /// un événement déjà reçu (même identifiant) renvoie son numéro existant
    /// et `false`.
    pub fn append_event(
        &self,
        id: &str,
        origin: &str,
        ts_ms: i64,
        payload: &[u8],
    ) -> Result<(u64, bool)> {
        let conn = self.conn();
        if let Some(seq) = conn
            .query_row("SELECT seq FROM events WHERE id = ?1", params![id], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
        {
            return Ok((seq as u64, false));
        }
        conn.execute(
            "INSERT INTO events (id, origin, ts_ms, payload) VALUES (?1, ?2, ?3, ?4)",
            params![id, origin, ts_ms, payload],
        )?;
        Ok((conn.last_insert_rowid() as u64, true))
    }

    /// Événements de numéro strictement supérieur à `after`, dans l'ordre.
    pub fn events_after(&self, after: u64, limit: usize) -> Result<Vec<StoredEvent>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT seq, payload FROM events WHERE seq > ?1 ORDER BY seq LIMIT ?2")?;
        let rows = stmt.query_map(params![after as i64, limit as i64], |r| {
            Ok(StoredEvent {
                seq: r.get::<_, i64>(0)? as u64,
                payload: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn latest_event_seq(&self) -> Result<u64> {
        Ok(self
            .conn()
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| {
                r.get::<_, i64>(0)
            })? as u64)
    }

    /// Supprime l'historique antérieur à `before_ms`. Renvoie le nombre d'événements supprimés.
    pub fn prune_events(&self, before_ms: i64) -> Result<usize> {
        Ok(self
            .conn()
            .execute("DELETE FROM events WHERE ts_ms < ?1", params![before_ms])?)
    }

    // ---------------------------------------------------------- Commandes

    pub fn enqueue_command(&self, cmd: &StoredCommand) -> Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO commands (id, origin, target, created_ms, payload) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![cmd.id, cmd.origin, cmd.target, cmd.created_ms, cmd.payload],
        )?;
        Ok(())
    }

    /// Commandes non terminées destinées à `target` (à (re)livrer à la connexion).
    pub fn pending_commands(&self, target: &str) -> Result<Vec<StoredCommand>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, origin, target, created_ms, payload FROM commands \
             WHERE target = ?1 AND state = 0 ORDER BY created_ms",
        )?;
        let rows = stmt.query_map(params![target], |r| {
            Ok(StoredCommand {
                id: r.get(0)?,
                origin: r.get(1)?,
                target: r.get(2)?,
                created_ms: r.get(3)?,
                payload: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Marque une commande terminée ; renvoie son émetteur si elle existait
    /// et avait bien `executor` pour cible.
    pub fn complete_command(&self, id: &str, executor: &str) -> Result<Option<String>> {
        let conn = self.conn();
        let origin: Option<String> = conn
            .query_row(
                "SELECT origin FROM commands WHERE id = ?1 AND target = ?2",
                params![id, executor],
                |r| r.get(0),
            )
            .optional()?;
        if origin.is_some() {
            conn.execute("DELETE FROM commands WHERE id = ?1", params![id])?;
        }
        Ok(origin)
    }

    /// Retire les commandes trop anciennes ; renvoie `(id, émetteur)` pour prévenir les émetteurs.
    pub fn expire_commands(&self, before_ms: i64) -> Result<Vec<(String, String)>> {
        let conn = self.conn();
        let expired = {
            let mut stmt = conn.prepare("SELECT id, origin FROM commands WHERE created_ms < ?1")?;
            let rows = stmt.query_map(params![before_ms], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?
        };
        conn.execute(
            "DELETE FROM commands WHERE created_ms < ?1",
            params![before_ms],
        )?;
        Ok(expired)
    }
}

// ====================================================================== Client

const CLIENT_MIGRATIONS: &[&str] = &[r#"
CREATE TABLE kv (
    key     TEXT PRIMARY KEY,
    value   BLOB NOT NULL
);
CREATE TABLE events (
    seq     INTEGER PRIMARY KEY,
    payload BLOB NOT NULL
);
CREATE TABLE outbox (
    id          TEXT PRIMARY KEY,
    created_ms  INTEGER NOT NULL,
    frame       BLOB NOT NULL
);
CREATE TABLE executed_commands (
    id          TEXT PRIMARY KEY,
    executed_ms INTEGER NOT NULL,
    result      BLOB NOT NULL
);
"#];

/// Stockage local d'un appareil client.
pub struct ClientStore {
    conn: Mutex<Connection>,
}

impl ClientStore {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(open_connection(Some(path))?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(open_connection(None)?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        migrate(&mut conn, CLIENT_MIGRATIONS)?;
        Ok(ClientStore {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn()
            .query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set(&self, key: &str, value: &[u8]) -> Result<()> {
        self.conn().execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Dernier numéro de séquence d'événement reçu.
    pub fn last_event_seq(&self) -> Result<u64> {
        Ok(self
            .conn()
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| {
                r.get::<_, i64>(0)
            })? as u64)
    }

    /// Enregistre un événement reçu ; renvoie `false` s'il était déjà connu.
    pub fn insert_event(&self, seq: u64, payload: &[u8]) -> Result<bool> {
        Ok(self.conn().execute(
            "INSERT OR IGNORE INTO events (seq, payload) VALUES (?1, ?2)",
            params![seq as i64, payload],
        )? > 0)
    }

    pub fn has_event(&self, seq: u64) -> Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM events WHERE seq = ?1",
                params![seq as i64],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Tous les événements en cache, dans l'ordre (reconstruction de l'état au démarrage).
    pub fn events(&self) -> Result<Vec<StoredEvent>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT seq, payload FROM events ORDER BY seq")?;
        let rows = stmt.query_map([], |r| {
            Ok(StoredEvent {
                seq: r.get::<_, i64>(0)? as u64,
                payload: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Vide le cache des événements (le serveur a été réinitialisé).
    pub fn clear_events(&self) -> Result<()> {
        self.conn().execute("DELETE FROM events", [])?;
        Ok(())
    }

    /// Ajoute une trame à envoyer dès que la connexion est disponible.
    pub fn outbox_push(&self, id: &str, created_ms: i64, frame: &[u8]) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO outbox (id, created_ms, frame) VALUES (?1, ?2, ?3)",
            params![id, created_ms, frame],
        )?;
        Ok(())
    }

    /// Trames en attente, de la plus ancienne à la plus récente.
    pub fn outbox(&self) -> Result<Vec<(String, Vec<u8>)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id, frame FROM outbox ORDER BY created_ms, rowid")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn outbox_remove(&self, id: &str) -> Result<()> {
        self.conn()
            .execute("DELETE FROM outbox WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Résultat d'une commande déjà exécutée (pour ne pas la rejouer).
    pub fn executed_command(&self, id: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT result FROM executed_commands WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn record_executed_command(&self, id: &str, executed_ms: i64, result: &[u8]) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO executed_commands (id, executed_ms, result) VALUES (?1, ?2, ?3)",
            params![id, executed_ms, result],
        )?;
        // On garde une semaine d'historique pour l'idempotence.
        conn.execute(
            "DELETE FROM executed_commands WHERE executed_ms < ?1",
            params![executed_ms - 7 * 86_400_000],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str) -> DeviceRecord {
        DeviceRecord {
            id: id.into(),
            name: "Pixel".into(),
            kind: 1,
            platform: "android".into(),
            app_version: "0.1.0".into(),
            cert_fingerprint: "fp".into(),
            paired_at_ms: 1,
            last_seen_ms: 0,
            revoked: false,
            status: None,
            capabilities: Vec::new(),
            disabled_features: Vec::new(),
        }
    }

    #[test]
    fn device_features_are_stored() {
        let s = ServerStore::open_in_memory().unwrap();
        s.upsert_device(&device("a")).unwrap();
        assert!(s.device("a").unwrap().unwrap().capabilities.is_empty());
        let caps = vec!["notifications".to_owned(), "files".to_owned()];
        s.set_device_features("a", Some(&caps), &["files".to_owned()])
            .unwrap();
        let d = s.device("a").unwrap().unwrap();
        assert_eq!(d.capabilities, caps);
        assert_eq!(d.disabled_features, vec!["files".to_owned()]);
        // Sans capacités : seules les fonctions coupées changent.
        s.set_device_features("a", None, &[]).unwrap();
        let d = s.device("a").unwrap().unwrap();
        assert_eq!(d.capabilities, caps);
        assert!(d.disabled_features.is_empty());
    }

    #[test]
    fn devices_lifecycle() {
        let s = ServerStore::open_in_memory().unwrap();
        s.upsert_device(&device("a")).unwrap();
        assert_eq!(s.devices().unwrap().len(), 1);
        assert!(s.rename_device("a", "Téléphone").unwrap());
        assert_eq!(s.device("a").unwrap().unwrap().name, "Téléphone");
        s.touch_device("a", 99, "0.2.0", "").unwrap();
        let d = s.device("a").unwrap().unwrap();
        assert_eq!(
            (d.last_seen_ms, d.app_version.as_str(), d.platform.as_str()),
            (99, "0.2.0", "android")
        );
        assert!(s.revoke_device("a").unwrap());
        assert!(s.devices().unwrap().is_empty());
        assert!(s.device("a").unwrap().unwrap().revoked);
        // Ré-appairage.
        s.upsert_device(&device("a")).unwrap();
        assert!(!s.device("a").unwrap().unwrap().revoked);
    }

    #[test]
    fn pairing_tokens_are_single_use_and_expire() {
        let s = ServerStore::open_in_memory().unwrap();
        s.create_pairing_token("h1", 0, 1000).unwrap();
        s.create_pairing_token("h2", 0, 1000).unwrap();
        assert_eq!(
            s.consume_pairing_token("h1", 10, "a").unwrap(),
            TokenCheck::Accepted
        );
        assert_eq!(
            s.consume_pairing_token("h1", 20, "b").unwrap(),
            TokenCheck::AlreadyUsed
        );
        assert_eq!(
            s.consume_pairing_token("h2", 2000, "b").unwrap(),
            TokenCheck::Expired
        );
        assert_eq!(
            s.consume_pairing_token("zz", 0, "b").unwrap(),
            TokenCheck::Unknown
        );
    }

    #[test]
    fn events_are_idempotent_and_ordered() {
        let s = ServerStore::open_in_memory().unwrap();
        assert_eq!(s.append_event("e1", "a", 10, b"1").unwrap(), (1, true));
        assert_eq!(s.append_event("e2", "a", 20, b"2").unwrap(), (2, true));
        assert_eq!(s.append_event("e1", "a", 10, b"1").unwrap(), (1, false));
        assert_eq!(s.latest_event_seq().unwrap(), 2);
        let after = s.events_after(1, 10).unwrap();
        assert_eq!(
            after,
            vec![StoredEvent {
                seq: 2,
                payload: b"2".to_vec()
            }]
        );
        assert_eq!(s.prune_events(15).unwrap(), 1);
        assert_eq!(s.events_after(0, 10).unwrap().len(), 1);
    }

    #[test]
    fn commands_queue() {
        let s = ServerStore::open_in_memory().unwrap();
        let cmd = StoredCommand {
            id: "c1".into(),
            origin: "pc".into(),
            target: "phone".into(),
            created_ms: 5,
            payload: b"x".to_vec(),
        };
        s.enqueue_command(&cmd).unwrap();
        s.enqueue_command(&cmd).unwrap();
        assert_eq!(s.pending_commands("phone").unwrap(), vec![cmd.clone()]);
        assert_eq!(s.complete_command("c1", "intrus").unwrap(), None);
        assert_eq!(
            s.complete_command("c1", "phone").unwrap(),
            Some("pc".into())
        );
        assert!(s.pending_commands("phone").unwrap().is_empty());
        s.enqueue_command(&StoredCommand {
            id: "c2".into(),
            ..cmd
        })
        .unwrap();
        assert_eq!(
            s.expire_commands(10).unwrap(),
            vec![("c2".into(), "pc".into())]
        );
    }

    #[test]
    fn server_store_persists_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.db");
        {
            let s = ServerStore::open(&path).unwrap();
            s.upsert_device(&device("a")).unwrap();
        }
        let s = ServerStore::open(&path).unwrap();
        assert!(s.device("a").unwrap().is_some());
    }

    #[test]
    fn client_store() {
        let c = ClientStore::open_in_memory().unwrap();
        assert!(c.insert_event(3, b"c").unwrap());
        assert!(!c.insert_event(3, b"c").unwrap());
        c.insert_event(1, b"a").unwrap();
        assert_eq!(c.last_event_seq().unwrap(), 3);
        assert_eq!(c.events().unwrap()[0].seq, 1);

        c.set("k", b"v").unwrap();
        c.set("k", b"w").unwrap();
        assert_eq!(c.get("k").unwrap(), Some(b"w".to_vec()));

        c.outbox_push("o1", 1, b"f1").unwrap();
        c.outbox_push("o2", 2, b"f2").unwrap();
        assert_eq!(c.outbox().unwrap().len(), 2);
        c.outbox_remove("o1").unwrap();
        assert_eq!(
            c.outbox().unwrap(),
            vec![("o2".to_string(), b"f2".to_vec())]
        );

        c.record_executed_command("cmd", 100, b"ok").unwrap();
        assert_eq!(c.executed_command("cmd").unwrap(), Some(b"ok".to_vec()));
    }
}
