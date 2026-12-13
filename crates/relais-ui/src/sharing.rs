//! Notifications partagées (choix des applications sur le téléphone) et presse-papiers.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use relais_proto::{DeviceKind, SetClipboard, command};
use slint::ComponentHandle;

use crate::{AppShareItem, AppState, AppWindow, Shared, lock, show_toast, sync_model};

/// Taille maximale d'un texte de presse-papiers partagé.
const CLIPBOARD_MAX: usize = 64 * 1024;

/// Réglages de partage des notifications d'un téléphone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotificationSharing {
    /// Interrupteur général.
    pub enabled: bool,
    pub apps: Vec<SharedApp>,
}

/// Application et choix de partage de ses notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedApp {
    pub package: String,
    pub name: String,
    pub enabled: bool,
}

/// Recharge les réglages depuis la plateforme et met à jour l'interface.
pub(crate) fn refresh(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    let Some(sharing) = shared.hooks.notification_sharing() else {
        app.set_notification_sharing_available(false);
        return;
    };
    let filter = lock(&shared.view).app_filter.to_lowercase();
    app.set_notification_sharing_available(true);
    app.set_notification_sharing(sharing.enabled);
    app.set_notification_apps_total(sharing.apps.len() as i32);
    app.set_notification_apps_enabled(sharing.apps.iter().filter(|a| a.enabled).count() as i32);
    sync_model(
        app.get_notification_apps(),
        sharing
            .apps
            .iter()
            .filter(|a| {
                filter.is_empty()
                    || a.name.to_lowercase().contains(&filter)
                    || a.package.to_lowercase().contains(&filter)
            })
            .map(|a| AppShareItem {
                package: a.package.as_str().into(),
                name: a.name.as_str().into(),
                enabled: a.enabled,
            })
            .collect(),
        |m| app.set_notification_apps(m),
    );
}

/// Applique un texte reçu d'un autre appareil.
pub(crate) fn apply_remote_clipboard(shared: &Arc<Shared>, text: &str) -> Result<()> {
    lock(&shared.view).clipboard_last = Some(text.to_owned());
    shared.hooks.set_clipboard(text)
}

/// Envoie un texte au presse-papiers des appareils en ligne (hors serveur et cet appareil).
/// Renvoie le nombre d'appareils visés.
fn broadcast_clipboard(shared: &Arc<Shared>, text: &str, only_desktops: bool) -> usize {
    let Some(client) = shared.client() else {
        return 0;
    };
    let targets: Vec<String> = {
        let state = client.state();
        state
            .devices
            .iter()
            .filter(|d| d.online && d.id != state.device_id)
            .filter(|d| match DeviceKind::try_from(d.kind) {
                Ok(DeviceKind::Server) => false,
                Ok(DeviceKind::Desktop) => true,
                _ => !only_desktops,
            })
            .map(|d| d.id.clone())
            .collect()
    };
    for target in &targets {
        let _ = client.send_command(
            target,
            command::Body::SetClipboard(SetClipboard {
                text: text.to_owned(),
            }),
        );
    }
    targets.len()
}

pub(crate) fn register(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    refresh(ui, shared);

    // ---------------------------------------------------- Notifications partagées
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_set_notification_sharing(move |enabled| {
            shared.hooks.set_notification_sharing(enabled);
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &shared);
                show_toast(
                    &ui,
                    if enabled {
                        "Partage des notifications activé."
                    } else {
                        "Partage des notifications en pause."
                    },
                );
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_set_notification_app(move |package, enabled| {
            shared.hooks.set_notification_app(&package, enabled);
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &shared);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_set_all_notification_apps(move |enabled| {
            shared.hooks.set_all_notification_apps(enabled);
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &shared);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_filter_notification_apps(move |text| {
            lock(&shared.view).app_filter = text.to_string();
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &shared);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_open_notification_apps(move || {
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &shared);
            }
        });
    }

    // ---------------------------------------------------- Presse-papiers
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_set_clipboard_sync(move |enabled| {
            {
                let mut prefs = lock(&shared.prefs);
                prefs.clipboard_sync = enabled;
                prefs.save(&shared.profile);
            }
            // Ne pas renvoyer le contenu actuel à l'activation.
            lock(&shared.view).clipboard_last = shared.hooks.read_clipboard();
            watch_clipboard(&shared, enabled);
            if let Some(ui) = weak.upgrade() {
                ui.global::<AppState>().set_clipboard_sync(enabled);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_send_clipboard(move || {
            let Some(ui) = weak.upgrade() else { return };
            match shared.hooks.read_clipboard().filter(|t| !t.is_empty()) {
                None => show_toast(&ui, "Presse-papiers vide."),
                Some(text) if text.len() > CLIPBOARD_MAX => show_toast(&ui, "Texte trop long."),
                Some(text) => {
                    let n = broadcast_clipboard(&shared, &text, true);
                    show_toast(
                        &ui,
                        &if n == 0 {
                            "Aucun ordinateur en ligne.".to_owned()
                        } else {
                            format!("Presse-papiers envoyé à {n} ordinateur(s).")
                        },
                    );
                }
            }
        });
    }

    let enabled = lock(&shared.prefs).clipboard_sync;
    if enabled {
        lock(&shared.view).clipboard_last = shared.hooks.read_clipboard();
    }
    watch_clipboard(shared, enabled);
}

thread_local! {
    /// Surveillance du presse-papiers (fil de l'interface).
    static CLIPBOARD_TIMER: slint::Timer = slint::Timer::default();
}

/// Démarre ou arrête la surveillance du presse-papiers local (ordinateurs).
/// Elle n'existe que si le partage du presse-papiers est activé : sinon,
/// aucune minuterie ne tourne.
fn watch_clipboard(shared: &Arc<Shared>, enabled: bool) {
    if shared.hooks.device_kind() != DeviceKind::Desktop {
        return;
    }
    CLIPBOARD_TIMER.with(|timer| {
        if !enabled {
            timer.stop();
            return;
        }
        let shared = shared.clone();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(1500),
            move || {
                let Some(text) = shared.hooks.read_clipboard() else {
                    return;
                };
                if text.is_empty() || text.len() > CLIPBOARD_MAX {
                    return;
                }
                {
                    let mut view = lock(&shared.view);
                    if view.clipboard_last.as_deref() == Some(text.as_str()) {
                        return;
                    }
                    view.clipboard_last = Some(text.clone());
                }
                broadcast_clipboard(&shared, &text, false);
            },
        );
    });
}
