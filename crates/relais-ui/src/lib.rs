//! Interface de Relais (Slint + Material 3 Components), partagée par
//! l'application desktop et l'application Android.
//!
//! [`bind`] relie la fenêtre au moteur client (`relais-core`) : modèles
//! affichés, actions de l'utilisateur, appairage. Ce qui dépend de la
//! plateforme (notifications système, démarrage automatique…) passe par [`Hooks`].

mod features;
mod files;
mod screen;
mod sharing;
mod updates;
mod video;

pub use sharing::{NotificationSharing, SharedApp};

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Result;
use relais_core::state::{Call, Conversation, Notification};
use relais_core::{Client, ClientEvent, ClientOptions, ConnectionState, Profile, State};
use relais_crypto::PairingUri;
use relais_proto::{
    CallAction, CallControl, CallState, DeviceInfo, DeviceKind, Dial, DismissNotification,
    ReplyNotification, RingDevice, SendSms, command, event,
};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use tokio::runtime::Handle;

slint::include_modules!();

/// Intégrations propres à chaque plateforme.
pub trait Hooks: Send + Sync + 'static {
    /// Nom de la plateforme (« windows », « macos », « android »…).
    fn platform(&self) -> &'static str;
    /// Type d'appareil déclaré à l'appairage.
    fn device_kind(&self) -> DeviceKind;
    /// Affiche une notification système.
    fn notify(&self, _title: &str, _body: &str) {}
    /// Active ou désactive le lancement au démarrage de la session.
    fn set_autostart(&self, _enabled: bool) -> Result<()> {
        Ok(())
    }
    fn autostart_enabled(&self) -> bool {
        false
    }
    /// Un appareil demande à celui-ci de sonner.
    fn ring(&self) {}
    /// Fichier publié à télécharger pour mettre à jour cette application vers
    /// `version` (`None` : pas d'installation automatique, la page de la
    /// version est ouverte à la place).
    fn update_asset(&self, _version: &str) -> Option<String> {
        None
    }

    /// Dossier de téléchargement des mises à jour.
    fn update_dir(&self) -> PathBuf {
        std::env::temp_dir().join("relais-update")
    }

    /// Installe la mise à jour téléchargée (l'application peut se fermer).
    fn install_update(&self, _file: &std::path::Path) -> Result<()> {
        anyhow::bail!("installation automatique indisponible sur cet appareil")
    }

    /// Ouvre une page web (notes et téléchargements d'une version).
    fn open_url(&self, _url: &str) -> Result<()> {
        anyhow::bail!("navigateur indisponible")
    }

    /// Fonctions que cet appareil sait faire (voir `relais_proto::feature`).
    fn capabilities(&self) -> Vec<String> {
        features::default_capabilities(self.device_kind())
    }

    /// L'état de connexion a changé : "connected", "connecting", "offline", "revoked"
    /// (appelé sur le fil de l'interface, seulement lors d'un changement).
    fn connection_changed(&self, _state: &str) {}

    /// Démarre le client. Par défaut, un client propre à l'interface ; sur
    /// Android, le client est partagé avec le service d'arrière-plan.
    fn start_client(
        &self,
        profile: &Profile,
        options: ClientOptions,
        runtime: &Handle,
    ) -> Result<Arc<Client>> {
        let _guard = runtime.enter();
        Ok(Arc::new(Client::start(profile.clone(), options)?))
    }

    /// Le client va être arrêté (dissociation de l'appareil).
    fn stop_client(&self) {}

    /// La plateforme exécute elle-même les commandes reçues (Android) :
    /// l'interface ne doit pas y répondre.
    fn handles_commands(&self) -> bool {
        false
    }

    /// Autorisations système nécessaires (vide sur desktop).
    fn permissions(&self) -> Vec<Permission> {
        Vec::new()
    }

    /// Ouvre l'écran système permettant d'accorder une autorisation.
    fn request_permission(&self, _id: &str) {}

    /// Dossiers partagé et de réception de cet appareil (`None` : valeurs par défaut).
    fn file_areas(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        (None, None)
    }

    /// Dossier où enregistrer les fichiers téléchargés (`None` : dossier de réception).
    fn downloads_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Choisit un fichier à envoyer (boîte de dialogue). `None` : annulé ou indisponible.
    fn pick_file(&self) -> Option<PathBuf> {
        None
    }

    /// La plateforme sait choisir un fichier depuis l'interface.
    fn can_pick_files(&self) -> bool {
        false
    }

    /// Un fichier vient d'être reçu (indexation, notification…).
    fn on_file_received(&self, _path: &std::path::Path) {}

    /// Lit le texte du presse-papiers.
    fn read_clipboard(&self) -> Option<String> {
        None
    }

    /// Copie un texte dans le presse-papiers.
    fn set_clipboard(&self, _text: &str) -> Result<()> {
        anyhow::bail!("presse-papiers indisponible sur cet appareil")
    }

    /// Partage des notifications de ce téléphone (`None` : sans objet).
    fn notification_sharing(&self) -> Option<NotificationSharing> {
        None
    }
    fn set_notification_sharing(&self, _enabled: bool) {}
    fn set_notification_app(&self, _package: &str, _enabled: bool) {}
    fn set_all_notification_apps(&self, _enabled: bool) {}
}

/// Autorisation système affichée dans les paramètres (Android).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permission {
    pub id: String,
    pub title: String,
    pub description: String,
    pub granted: bool,
}

/// Préférences d'interface (`preferences.toml` dans le dossier de l'appareil).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// 0 : système, 1 : clair, 2 : sombre.
    pub theme_mode: i32,
    pub desktop_notifications: bool,
    /// Presse-papiers partagé (désactivé par défaut : il peut contenir des secrets).
    pub clipboard_sync: bool,
    /// Contrôle à distance : définition, images par seconde, débit, latence et
    /// format (indices des choix de la page Contrôle), toucher continu (mode jeu).
    pub screen_resolution: i32,
    pub screen_fps: i32,
    #[serde(alias = "screen_quality")]
    pub screen_bitrate: i32,
    pub screen_latency: i32,
    pub screen_codec: i32,
    pub screen_game_mode: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Preferences {
            theme_mode: 0,
            desktop_notifications: true,
            clipboard_sync: false,
            screen_resolution: 1,
            screen_fps: 1,
            screen_bitrate: 1,
            screen_latency: 1,
            screen_codec: 0,
            screen_game_mode: false,
        }
    }
}

impl Preferences {
    fn load(profile: &Profile) -> Self {
        std::fs::read_to_string(profile.dir().join("preferences.toml"))
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn save(&self, profile: &Profile) {
        let result = std::fs::create_dir_all(profile.dir()).and_then(|_| {
            std::fs::write(
                profile.dir().join("preferences.toml"),
                toml::to_string_pretty(self).unwrap_or_default(),
            )
        });
        if let Err(e) = result {
            tracing::warn!("enregistrement des préférences : {e}");
        }
    }
}

#[derive(Default)]
struct ViewState {
    /// Conversation ouverte : (appareil, fil).
    selected: Option<(String, String)>,
    /// Notifications masquées localement : (appareil, clé).
    hidden: HashSet<(String, String)>,
    /// Les événements reçus sont « en direct » (hors rattrapage) : on peut notifier.
    live: bool,
    /// Fichiers : appareil et dossier affichés.
    files_target: String,
    files_path: String,
    /// Transferts récents (le plus récent en premier).
    transfers: Vec<relais_core::TransferProgress>,
    /// Dernier texte du presse-papiers échangé (évite les allers-retours).
    clipboard_last: Option<String>,
    /// Filtre de recherche des applications partagées.
    app_filter: String,
    /// Dernière version trouvée par une vérification manuelle.
    checked_latest: Option<updates::Latest>,
}

struct Shared {
    profile: Profile,
    runtime: Handle,
    hooks: Arc<dyn Hooks>,
    client: Mutex<Option<Arc<Client>>>,
    view: Mutex<ViewState>,
    prefs: Mutex<Preferences>,
    refresh_pending: AtomicBool,
    /// Gestes vers l'écran du téléphone (session de contrôle en cours).
    /// Session de contrôle à distance en cours (gestes, réglages, mesures).
    screen_control: Mutex<Option<relais_core::ScreenControl>>,
    /// Mode jeu : dernier déplacement envoyé (limite le débit des gestes).
    screen_touch: Mutex<screen::TouchThrottle>,
    /// Taille affichée de l'écran du téléphone, en pixels physiques (0 : inconnue).
    screen_view: Mutex<(u32, u32)>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn client(&self) -> Option<Arc<Client>> {
        lock(&self.client).clone()
    }
}

/// Relie la fenêtre au moteur client. À appeler sur le fil de l'interface.
pub fn bind(ui: &AppWindow, profile: Profile, runtime: Handle, hooks: Arc<dyn Hooks>) {
    let prefs = Preferences::load(&profile);
    let shared = Arc::new(Shared {
        profile,
        runtime,
        hooks,
        client: Mutex::new(None),
        view: Mutex::new(ViewState::default()),
        prefs: Mutex::new(prefs.clone()),
        refresh_pending: AtomicBool::new(false),
        screen_control: Mutex::new(None),
        screen_touch: Mutex::new(screen::TouchThrottle::default()),
        screen_view: Mutex::new((0, 0)),
    });

    let state = ui.global::<AppState>();
    state.set_version(relais_core::app_version().into());
    state.set_theme_mode(prefs.theme_mode);
    state.set_desktop_notifications(prefs.desktop_notifications);
    state.set_autostart(shared.hooks.autostart_enabled());
    state.set_mobile(shared.hooks.device_kind() != DeviceKind::Desktop);
    state.set_clipboard_sync(prefs.clipboard_sync);
    state.set_can_pick_files(shared.hooks.can_pick_files());
    register_callbacks(ui, &shared);
    files::register(ui, &shared);
    features::register(ui, &shared);
    updates::register(ui, &shared);
    screen::register(ui, &shared);
    sharing::register(ui, &shared);
    refresh_permissions(ui, &shared);
    {
        // Retour au premier plan (Android) ou ouverture des paramètres : les
        // autorisations et réglages ont pu changer dans les écrans système.
        // Rien n'est vérifié périodiquement.
        let weak = ui.as_weak();
        let shared2 = shared.clone();
        state.on_platform_resumed(move || {
            if let Some(ui) = weak.upgrade() {
                refresh_permissions(&ui, &shared2);
                sharing::refresh(&ui, &shared2);
            }
        });
    }

    if shared.profile.is_paired() {
        start_client(ui, &shared);
    } else {
        state.set_paired(false);
    }
}

fn start_client(ui: &AppWindow, shared: &Arc<Shared>) {
    let (shared_dir, inbox_dir) = shared.hooks.file_areas();
    let options = ClientOptions {
        app_version: relais_core::app_version().to_owned(),
        platform: shared.hooks.platform().to_owned(),
        shared_dir,
        inbox_dir,
        low_power: shared.hooks.device_kind() == DeviceKind::Phone,
        capabilities: shared.hooks.capabilities(),
        ..ClientOptions::default()
    };
    let started = shared
        .hooks
        .start_client(&shared.profile, options, &shared.runtime);
    let client = match started {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("démarrage du client : {e:#}");
            show_toast(ui, &format!("Impossible de démarrer : {e}"));
            ui.global::<AppState>().set_paired(false);
            return;
        }
    };
    let config = client.config().clone();
    let state = ui.global::<AppState>();
    state.set_paired(true);
    state.set_server_name(config.server_name.into());
    state.set_downloads_dir(
        files::downloads_dir(shared, &client)
            .display()
            .to_string()
            .into(),
    );
    state.set_device_name(config.name.into());
    *lock(&shared.client) = Some(client.clone());

    // Écoute des événements du client.
    let mut rx = client.subscribe();
    let weak = ui.as_weak();
    let shared2 = shared.clone();
    shared.runtime.spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => handle_client_event(&shared2, &client, &weak, event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    schedule_refresh(&shared2, &weak)
                }
                Err(_) => break,
            }
        }
    });
    refresh(ui, shared);
}

fn schedule_refresh(shared: &Arc<Shared>, weak: &slint::Weak<AppWindow>) {
    if shared.refresh_pending.swap(true, Ordering::AcqRel) {
        return;
    }
    let shared = shared.clone();
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        shared.refresh_pending.store(false, Ordering::Release);
        if let Some(ui) = weak.upgrade() {
            refresh(&ui, &shared);
        }
    });
}

fn toast_from_any_thread(weak: &slint::Weak<AppWindow>, text: String) {
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            show_toast(&ui, &text);
        }
    });
}

fn handle_client_event(
    shared: &Arc<Shared>,
    client: &Arc<Client>,
    weak: &slint::Weak<AppWindow>,
    event: ClientEvent,
) {
    match &event {
        ClientEvent::Connection(ConnectionState::Connecting) => lock(&shared.view).live = false,
        ClientEvent::Synced => lock(&shared.view).live = true,
        ClientEvent::Event(ev) => {
            let live = lock(&shared.view).live;
            let notify = live
                && ev.origin != client.config().device_id
                && lock(&shared.prefs).desktop_notifications;
            if notify {
                let device = client.state().device_name(&ev.origin).to_owned();
                match &ev.body {
                    Some(event::Body::NotificationPosted(n)) if !n.silent && !n.ongoing => {
                        shared
                            .hooks
                            .notify(&format!("{} · {}", n.app_name, n.title), &n.text);
                    }
                    Some(event::Body::Sms(m)) if !m.outgoing => {
                        let from = if m.contact_name.is_empty() {
                            &m.address
                        } else {
                            &m.contact_name
                        };
                        shared.hooks.notify(&format!("SMS de {from}"), &m.body);
                    }
                    Some(event::Body::Call(c)) if c.state == CallState::Ringing as i32 => {
                        let from = if c.contact_name.is_empty() {
                            &c.number
                        } else {
                            &c.contact_name
                        };
                        shared
                            .hooks
                            .notify("Appel entrant", &format!("{from} appelle {device}"));
                    }
                    _ => {}
                }
            }
        }
        ClientEvent::Transfer(t) => files::on_transfer(shared, weak, t.clone()),
        // Fonctions changées (y compris depuis le téléphone : tuile, notification).
        ClientEvent::FeaturesChanged => {
            let shared = shared.clone();
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    sharing::refresh(&ui, &shared);
                }
            });
        }
        ClientEvent::Command(_) if shared.hooks.handles_commands() => {}
        ClientEvent::Command(cmd) => match &cmd.body {
            Some(command::Body::SetClipboard(c)) => {
                let outcome = sharing::apply_remote_clipboard(shared, &c.text);
                let _ = client.report_result(&cmd.id, outcome.map_err(|e| e.to_string()));
            }
            Some(command::Body::Ring(_)) => {
                let from = client.state().device_name(&cmd.origin).to_owned();
                shared.hooks.ring();
                shared
                    .hooks
                    .notify("Relais", &format!("{from} cherche cet appareil."));
                let _ = client.report_result(&cmd.id, Ok(()));
            }
            _ => {
                let _ = client.report_result(
                    &cmd.id,
                    Err("action non prise en charge par cet appareil".into()),
                );
            }
        },
        ClientEvent::CommandAck {
            delivered: false, ..
        } => {
            toast_from_any_thread(
                weak,
                "Appareil hors ligne : l'action sera exécutée à sa reconnexion.".into(),
            );
        }
        ClientEvent::CommandResult(r) if !r.ok => {
            toast_from_any_thread(weak, format!("Échec : {}", r.error));
        }
        _ => {}
    }
    schedule_refresh(shared, weak);
}

fn show_toast(ui: &AppWindow, text: &str) {
    let state = ui.global::<AppState>();
    state.set_toast(text.into());
    let weak = ui.as_weak();
    let expected: SharedString = text.into();
    slint::Timer::single_shot(Duration::from_secs(4), move || {
        if let Some(ui) = weak.upgrade() {
            let state = ui.global::<AppState>();
            if state.get_toast() == expected {
                state.set_toast(SharedString::new());
            }
        }
    });
}

// ====================================================================== Modèles

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items)))
}

/// Remplace une liste de l'interface seulement si son contenu a changé :
/// sans changement, rien n'est recalculé ni redessiné.
fn sync_model<T: Clone + PartialEq + 'static>(
    current: ModelRc<T>,
    items: Vec<T>,
    set: impl FnOnce(ModelRc<T>),
) {
    let same = current.row_count() == items.len()
        && items
            .iter()
            .enumerate()
            .all(|(i, item)| current.row_data(i).as_ref() == Some(item));
    if !same {
        set(model(items));
    }
}

fn kind_name(kind: i32) -> &'static str {
    match DeviceKind::try_from(kind) {
        Ok(DeviceKind::Phone) => "phone",
        Ok(DeviceKind::Tablet) => "tablet",
        Ok(DeviceKind::Server) => "server",
        _ => "desktop",
    }
}

fn format_bytes(bytes: u64) -> String {
    const GB: f64 = 1_073_741_824.0;
    if bytes as f64 >= GB {
        format!("{:.0} Go", bytes as f64 / GB)
    } else {
        format!("{:.0} Mo", bytes as f64 / 1_048_576.0)
    }
}

/// Heure lisible : « 14:05 » aujourd'hui, « hier », sinon « 12/03 ».
pub fn format_time(ms: i64) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
    let today = Local::now().date_naive();
    let date = t.date_naive();
    if date == today {
        t.format("%H:%M").to_string()
    } else if Some(date) == today.pred_opt() {
        "hier".to_owned()
    } else {
        t.format("%d/%m").to_string()
    }
}

fn format_age(ms: i64) -> String {
    if ms <= 0 {
        return "jamais connecté".to_owned();
    }
    let secs = (relais_proto::now_ms() - ms).max(0) / 1000;
    match secs {
        0..=59 => "vu à l'instant".to_owned(),
        60..=3599 => format!("vu il y a {} min", secs / 60),
        3600..=86_399 => format!("vu il y a {} h", secs / 3600),
        _ => format!("vu il y a {} j", secs / 86_400),
    }
}

fn initials(name: &str) -> String {
    let letters: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .collect();
    if letters.is_empty() {
        "#".to_owned()
    } else {
        letters.to_uppercase()
    }
}

fn device_item(d: &DeviceInfo, self_id: &str) -> DeviceItem {
    let (features_on, features_off) = features::device_summary(d);
    let mut details = Vec::new();
    let mut battery = -1;
    let mut charging = false;
    if let Some(s) = &d.status {
        if let Some(b) = s.battery_percent {
            battery = b;
            charging = s.charging;
        }
        if s.storage_total_bytes > 0 {
            details.push(SharedString::from(format!(
                "Stockage : {} libres sur {}",
                format_bytes(s.storage_free_bytes),
                format_bytes(s.storage_total_bytes)
            )));
        }
        if let Some(cpu) = s.cpu_percent {
            details.push(format!("Processeur : {cpu:.0} %").into());
        }
        if s.memory_total_bytes > 0 {
            details.push(
                format!(
                    "Mémoire : {} / {}",
                    format_bytes(s.memory_used_bytes),
                    format_bytes(s.memory_total_bytes)
                )
                .into(),
            );
        }
        if s.uptime_secs > 0 {
            let days = s.uptime_secs / 86_400;
            let hours = (s.uptime_secs % 86_400) / 3600;
            details.push(format!("En marche depuis {days} j {hours} h").into());
        }
    }
    let platform = if d.platform.is_empty() {
        "?"
    } else {
        &d.platform
    };
    DeviceItem {
        id: d.id.as_str().into(),
        name: d.name.as_str().into(),
        kind: kind_name(d.kind).into(),
        online: d.online,
        is_self: d.id == self_id,
        subtitle: format!("{platform} · version {}", d.app_version).into(),
        battery,
        charging,
        details: model(details),
        last_seen: format_age(d.last_seen_ms).into(),
        features_on: features_on.into(),
        features_off: features_off.into(),
    }
}

fn notification_item(n: &Notification, state: &State) -> NotificationItem {
    let server = state
        .device(&n.origin)
        .is_some_and(|d| d.kind == DeviceKind::Server as i32);
    NotificationItem {
        origin: n.origin.as_str().into(),
        key: n.data.key.as_str().into(),
        device: state.device_name(&n.origin).into(),
        app: if n.data.app_name.is_empty() {
            n.data.app_package.as_str().into()
        } else {
            n.data.app_name.as_str().into()
        },
        title: n.data.title.as_str().into(),
        text: n.data.text.as_str().into(),
        time: format_time(n.data.posted_ms).into(),
        reply_action: n
            .data
            .actions
            .iter()
            .find(|a| a.is_reply)
            .map(|a| a.id.as_str())
            .unwrap_or_default()
            .into(),
        from_server: server,
    }
}

fn conversation_item(c: &Conversation) -> ConversationItem {
    let last = c.last_message();
    ConversationItem {
        origin: c.origin.as_str().into(),
        thread: c.thread_id.as_str().into(),
        name: c.display_name().into(),
        address: c.address.as_str().into(),
        snippet: last
            .map(|m| {
                if m.outgoing {
                    format!("Vous : {}", m.body)
                } else {
                    m.body.clone()
                }
            })
            .unwrap_or_default()
            .into(),
        time: last
            .map(|m| format_time(m.date_ms))
            .unwrap_or_default()
            .into(),
        unread: c.unread_count() as i32,
        initials: initials(c.display_name()).into(),
    }
}

fn call_item(c: &Call) -> CallItem {
    let state = c.state();
    let (kind, status) = match state {
        CallState::Ringing => ("ringing", "Sonne…"),
        CallState::Active => ("active", "En cours"),
        CallState::Missed => ("missed", "Appel manqué"),
        CallState::Outgoing => ("outgoing", "Appel sortant"),
        CallState::Rejected => ("missed", "Refusé"),
        _ => ("incoming", "Appel entrant"),
    };
    let status = if c.data.duration_secs > 0 {
        format!(
            "{status} · {} min {:02} s",
            c.data.duration_secs / 60,
            c.data.duration_secs % 60
        )
    } else {
        status.to_owned()
    };
    let name = if c.data.contact_name.is_empty() {
        &c.data.number
    } else {
        &c.data.contact_name
    };
    CallItem {
        origin: c.origin.as_str().into(),
        call_id: c.data.call_id.as_str().into(),
        name: name.as_str().into(),
        number: c.data.number.as_str().into(),
        status: status.into(),
        time: format_time(c.data.started_ms).into(),
        kind: kind.into(),
    }
}

fn refresh(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    let Some(client) = shared.client() else {
        return;
    };
    let connection = match client.connection_state() {
        ConnectionState::Connected => "connected",
        ConnectionState::Connecting => "connecting",
        ConnectionState::Disconnected => "offline",
        ConnectionState::Revoked => "revoked",
    };
    if app.get_connection() != connection {
        app.set_connection(connection.into());
        shared.hooks.connection_changed(connection);
    }

    let state = client.state();
    let view = lock(&shared.view);

    // Appareils (le serveur en fait partie), téléphone piloté.
    let devices: Vec<DeviceItem> = state
        .devices
        .iter()
        .map(|d| device_item(d, &state.device_id))
        .collect();
    let phone = state
        .devices
        .iter()
        .filter(|d| d.kind == DeviceKind::Phone as i32)
        .max_by_key(|d| (d.online, d.last_seen_ms));
    app.set_phone_id(phone.map(|p| p.id.as_str()).unwrap_or_default().into());
    app.set_phone_name(phone.map(|p| p.name.as_str()).unwrap_or_default().into());
    app.set_phone_online(phone.is_some_and(|p| p.online));
    app.set_phone_battery(
        phone
            .and_then(|p| p.status.as_ref())
            .and_then(|s| s.battery_percent)
            .unwrap_or(-1),
    );
    sync_model(app.get_devices(), devices, |m| app.set_devices(m));

    // Notifications.
    let notifications: Vec<NotificationItem> = state
        .notifications_sorted()
        .into_iter()
        .filter(|n| {
            !view
                .hidden
                .contains(&(n.origin.clone(), n.data.key.clone()))
        })
        .map(|n| notification_item(n, &state))
        .collect();
    sync_model(app.get_notifications(), notifications, |m| {
        app.set_notifications(m)
    });

    // Conversations et fil ouvert.
    let conversations = state.conversations_sorted();
    let selected = view.selected.as_ref().and_then(|(o, t)| {
        conversations
            .iter()
            .position(|c| &c.origin == o && &c.thread_id == t)
    });
    app.set_unread_count(conversations.iter().map(|c| c.unread_count() as i32).sum());
    app.set_selected_conversation(selected.map(|i| i as i32).unwrap_or(-1));
    if let Some(conv) = selected.map(|i| conversations[i]) {
        app.set_conversation_title(conv.display_name().into());
        sync_model(
            app.get_messages(),
            conv.messages
                .iter()
                .map(|m| MessageItem {
                    body: m.body.as_str().into(),
                    time: format_time(m.date_ms).into(),
                    outgoing: m.outgoing,
                })
                .collect(),
            |m| app.set_messages(m),
        );
    } else {
        sync_model(app.get_messages(), Vec::new(), |m| app.set_messages(m));
    }
    sync_model(
        app.get_conversations(),
        conversations.into_iter().map(conversation_item).collect(),
        |m| app.set_conversations(m),
    );

    // Appels.
    let calls = state.calls_sorted();
    app.set_missed_calls(
        calls
            .iter()
            .filter(|c| c.state() == CallState::Missed)
            .count() as i32,
    );
    let current = calls
        .iter()
        .find(|c| matches!(c.state(), CallState::Ringing | CallState::Active));
    app.set_has_ringing_call(current.is_some());
    if let Some(c) = current {
        app.set_ringing_call(call_item(c));
    }
    sync_model(
        app.get_calls(),
        calls.into_iter().map(call_item).collect(),
        |m| app.set_calls(m),
    );
    drop(view);
    files::refresh_targets(ui, shared, &state);
    drop(state);
    features::refresh(ui, shared);
    updates::refresh(ui, shared);
}

// ====================================================================== Actions

fn with_client(ui: &AppWindow, shared: &Arc<Shared>, f: impl FnOnce(&Client) -> Result<String>) {
    let Some(client) = shared.client() else {
        show_toast(ui, "Pas encore connecté au serveur.");
        return;
    };
    if let Err(e) = f(&client) {
        show_toast(ui, &format!("Erreur : {e}"));
    }
}

fn register_callbacks(ui: &AppWindow, shared: &Arc<Shared>) {
    let state = ui.global::<AppState>();

    {
        let shared = shared.clone();
        state.on_request_permission(move |id| shared.hooks.request_permission(&id));
    }

    // Appairage.
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_pair(move |link, name| {
            let Some(ui) = weak.upgrade() else { return };
            let app = ui.global::<AppState>();
            let uri: PairingUri = match link.trim().parse() {
                Ok(uri) => uri,
                Err(e) => {
                    app.set_pairing_error(e.to_string().into());
                    return;
                }
            };
            let name = if name.trim().is_empty() {
                "Ordinateur".to_owned()
            } else {
                name.trim().to_owned()
            };
            app.set_pairing_error(SharedString::new());
            app.set_pairing_busy(true);
            let weak = weak.clone();
            let shared2 = shared.clone();
            shared.runtime.spawn(async move {
                let result = relais_core::pair(
                    &shared2.profile,
                    &uri,
                    &name,
                    shared2.hooks.device_kind(),
                    shared2.hooks.platform(),
                )
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let app = ui.global::<AppState>();
                    app.set_pairing_busy(false);
                    match result {
                        Ok(outcome) => {
                            start_client(&ui, &shared2);
                            show_toast(
                                &ui,
                                &format!(
                                    "Appairé avec « {} » · code {}",
                                    outcome.config.server_name, outcome.verification_code
                                ),
                            );
                        }
                        Err(e) => app.set_pairing_error(format!("{e:#}").into()),
                    }
                });
            });
        });
    }

    // Messages.
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_select_conversation(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let app = ui.global::<AppState>();
            let key = app
                .get_conversations()
                .row_data(index as usize)
                .map(|c| (c.origin.to_string(), c.thread.to_string()));
            lock(&shared.view).selected = key;
            refresh(&ui, &shared);
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_send_message(move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let app = ui.global::<AppState>();
            let index = app.get_selected_conversation();
            let Some(conv) = (index >= 0)
                .then(|| app.get_conversations().row_data(index as usize))
                .flatten()
            else {
                return;
            };
            with_client(&ui, &shared, |c| {
                c.send_command(
                    &conv.origin,
                    command::Body::SendSms(SendSms {
                        address: conv.address.to_string(),
                        body: text.to_string(),
                        thread_id: conv.thread.to_string(),
                        sim_slot: 0,
                    }),
                )
            });
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_new_message(move |number, text| {
            let Some(ui) = weak.upgrade() else { return };
            let phone = ui.global::<AppState>().get_phone_id();
            if phone.is_empty() {
                show_toast(&ui, "Aucun téléphone appairé.");
                return;
            }
            with_client(&ui, &shared, |c| {
                c.send_command(
                    &phone,
                    command::Body::SendSms(SendSms {
                        address: number.trim().to_owned(),
                        body: text.to_string(),
                        ..Default::default()
                    }),
                )
            });
            show_toast(&ui, "SMS envoyé au téléphone.");
        });
    }

    // Notifications.
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_dismiss_notification(move |origin, key| {
            let Some(ui) = weak.upgrade() else { return };
            dismiss(&ui, &shared, origin.as_str(), key.as_str());
            refresh(&ui, &shared);
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_clear_notifications(move || {
            let Some(ui) = weak.upgrade() else { return };
            let items: Vec<(String, String)> = ui
                .global::<AppState>()
                .get_notifications()
                .iter()
                .map(|n| (n.origin.to_string(), n.key.to_string()))
                .collect();
            for (origin, key) in items {
                dismiss(&ui, &shared, &origin, &key);
            }
            refresh(&ui, &shared);
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_reply_notification(move |origin, key, action, text| {
            let Some(ui) = weak.upgrade() else { return };
            with_client(&ui, &shared, |c| {
                c.send_command(
                    &origin,
                    command::Body::ReplyNotification(ReplyNotification {
                        key: key.to_string(),
                        action_id: action.to_string(),
                        text: text.to_string(),
                    }),
                )
            });
            show_toast(&ui, "Réponse envoyée.");
        });
    }

    // Appels.
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_call_action(move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let call = ui.global::<AppState>().get_ringing_call();
            let action = match action.as_str() {
                "answer" => CallAction::Answer,
                "reject" => CallAction::Reject,
                _ => CallAction::HangUp,
            };
            with_client(&ui, &shared, |c| {
                c.send_command(
                    &call.origin,
                    command::Body::CallControl(CallControl {
                        action: action as i32,
                    }),
                )
            });
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_dial(move |number| {
            let Some(ui) = weak.upgrade() else { return };
            let phone = ui.global::<AppState>().get_phone_id();
            if phone.is_empty() {
                show_toast(&ui, "Aucun téléphone appairé.");
                return;
            }
            with_client(&ui, &shared, |c| {
                c.send_command(
                    &phone,
                    command::Body::Dial(Dial {
                        number: number.trim().to_owned(),
                        sim_slot: 0,
                    }),
                )
            });
            show_toast(
                &ui,
                &format!("Appel de {} depuis le téléphone…", number.trim()),
            );
        });
    }

    // Appareils.
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_ring_device(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            with_client(&ui, &shared, |c| {
                c.send_command(&id, command::Body::Ring(RingDevice {}))
            });
            show_toast(&ui, "Demande de sonnerie envoyée.");
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_rename_device(move |id, name| {
            admin_action(&weak, &shared, move |client| {
                Box::pin(async move { client.rename_device(&id, name.trim()).await })
            });
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_revoke_device(move |id| {
            admin_action(&weak, &shared, move |client| {
                Box::pin(async move { client.revoke_device(&id).await })
            });
        });
    }

    // Invitation d'un nouvel appareil.
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_add_device(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(client) = shared.client() else {
                show_toast(&ui, "Pas encore connecté au serveur.");
                return;
            };
            let weak = weak.clone();
            shared.runtime.spawn(async move {
                let result = client.create_pairing_link(10).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    match result {
                        Ok(link) => {
                            let app = ui.global::<AppState>();
                            app.set_pairing_qr(qr_image(&link).unwrap_or_default());
                            app.set_pairing_link(link.into());
                            app.set_pairing_link_visible(true);
                        }
                        Err(e) => show_toast(&ui, &format!("Invitation impossible : {e}")),
                    }
                });
            });
        });
    }

    // Préférences.
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_set_theme(move |mode| {
            let Some(ui) = weak.upgrade() else { return };
            ui.global::<AppState>().set_theme_mode(mode);
            let mut prefs = lock(&shared.prefs);
            prefs.theme_mode = mode;
            prefs.save(&shared.profile);
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_set_desktop_notifications(move |enabled| {
            let Some(ui) = weak.upgrade() else { return };
            ui.global::<AppState>().set_desktop_notifications(enabled);
            let mut prefs = lock(&shared.prefs);
            prefs.desktop_notifications = enabled;
            prefs.save(&shared.profile);
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_set_autostart(move |enabled| {
            let Some(ui) = weak.upgrade() else { return };
            let app = ui.global::<AppState>();
            match shared.hooks.set_autostart(enabled) {
                Ok(()) => app.set_autostart(enabled),
                Err(e) => {
                    app.set_autostart(shared.hooks.autostart_enabled());
                    show_toast(&ui, &format!("Démarrage automatique : {e}"));
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        state.on_unpair(move || {
            let Some(ui) = weak.upgrade() else { return };
            let client = lock(&shared.client).take();
            let shared2 = shared.clone();
            let weak = weak.clone();
            shared.runtime.spawn(async move {
                shared2.hooks.stop_client();
                if let Some(client) = client {
                    client.shutdown().await;
                }
                let result = shared2.profile.forget();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        let app = ui.global::<AppState>();
                        app.set_paired(false);
                        app.set_connection("offline".into());
                        if let Err(e) = result {
                            show_toast(&ui, &format!("Dissociation incomplète : {e}"));
                        }
                    }
                });
            });
            ui.global::<AppState>().set_connection("offline".into());
        });
    }
}

/// QR code (noir sur blanc, marge de 4 modules) en image Slint.
pub fn qr_image(text: &str) -> Option<slint::Image> {
    const SCALE: usize = 4;
    const QUIET: usize = 4;
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let width = code.width();
    let colors = code.to_colors();
    let size = (width + 2 * QUIET) * SCALE;
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(size as u32, size as u32);
    let pixels = buffer.make_mut_slice();
    for y in 0..size {
        for x in 0..size {
            let (mx, my) = (x / SCALE, y / SCALE);
            let dark = (QUIET..QUIET + width).contains(&mx)
                && (QUIET..QUIET + width).contains(&my)
                && colors[(my - QUIET) * width + (mx - QUIET)] == qrcode::Color::Dark;
            let v = if dark { 0 } else { 255 };
            pixels[y * size + x] = slint::Rgba8Pixel {
                r: v,
                g: v,
                b: v,
                a: 255,
            };
        }
    }
    Some(slint::Image::from_rgba8(buffer))
}

fn refresh_permissions(ui: &AppWindow, shared: &Arc<Shared>) {
    let permissions = shared.hooks.permissions();
    let app = ui.global::<AppState>();
    app.set_missing_permissions(permissions.iter().filter(|p| !p.granted).count() as i32);
    sync_model(
        app.get_permissions(),
        permissions
            .into_iter()
            .map(|p| PermissionItem {
                id: p.id.into(),
                title: p.title.into(),
                description: p.description.into(),
                granted: p.granted,
            })
            .collect(),
        |m| app.set_permissions(m),
    );
}

fn dismiss(ui: &AppWindow, shared: &Arc<Shared>, origin: &str, key: &str) {
    lock(&shared.view)
        .hidden
        .insert((origin.to_owned(), key.to_owned()));
    let Some(client) = shared.client() else {
        return;
    };
    // Les notifications du serveur sont seulement masquées ; celles d'un
    // téléphone sont aussi retirées sur le téléphone.
    let is_server = client
        .state()
        .device(origin)
        .is_some_and(|d| d.kind == DeviceKind::Server as i32);
    if !is_server
        && origin != client.config().device_id
        && let Err(e) = client.send_command(
            origin,
            command::Body::DismissNotification(DismissNotification {
                key: key.to_owned(),
            }),
        )
    {
        show_toast(ui, &format!("Erreur : {e}"));
    }
}

type AdminFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>;

fn admin_action(
    weak: &slint::Weak<AppWindow>,
    shared: &Arc<Shared>,
    action: impl FnOnce(Arc<Client>) -> AdminFuture + Send + 'static,
) {
    let Some(client) = shared.client() else {
        return;
    };
    let weak = weak.clone();
    shared.runtime.spawn(async move {
        if let Err(e) = action(client).await {
            toast_from_any_thread(&weak, format!("Échec : {e}"));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_are_computed() {
        assert_eq!(initials("Alice Martin"), "AM");
        assert_eq!(initials("+33 6 00"), "36");
        assert_eq!(initials(""), "#");
    }

    #[test]
    fn qr_code_is_square_with_quiet_zone() {
        let image = qr_image("relais://pair?addr=x:1&token=y&fp=z").unwrap();
        let size = image.size();
        assert_eq!(size.width, size.height);
        assert!(size.width >= (21 + 8) * 4);
    }

    #[test]
    fn bytes_are_human_readable() {
        assert_eq!(format_bytes(2 * 1_073_741_824), "2 Go");
        assert_eq!(format_bytes(5 * 1_048_576), "5 Mo");
    }
}
