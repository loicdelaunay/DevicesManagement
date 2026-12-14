//! Paramètres › Synchronisation : fonctions activables sur cet appareil.

use std::sync::Arc;

use relais_proto::{DeviceInfo, DeviceKind, feature};
use slint::ComponentHandle;

use crate::{AppState, AppWindow, FeatureItem, Shared, show_toast, sync_model};

/// Fonctions qu'un appareil de ce type sait faire.
pub(crate) fn default_capabilities(kind: DeviceKind) -> Vec<String> {
    let names: &[&str] = match kind {
        DeviceKind::Phone | DeviceKind::Tablet => &feature::ALL,
        // Un ordinateur reçoit et pilote ; il n'a pas d'état de batterie à partager.
        _ => &[
            feature::NOTIFICATIONS,
            feature::MESSAGES,
            feature::CALLS,
            feature::FILES,
            feature::REMOTE_CONTROL,
            feature::CLIPBOARD,
        ],
    };
    names.iter().map(|n| (*n).to_owned()).collect()
}

/// Ce que fait la fonction sur cet appareil (émetteur ou récepteur).
fn description(name: &str, phone: bool) -> &'static str {
    match (name, phone) {
        (feature::NOTIFICATIONS, true) => {
            "Envoyer les notifications de ce téléphone (applications choisies plus bas)."
        }
        (feature::NOTIFICATIONS, false) => "Recevoir et afficher les notifications du téléphone.",
        (feature::MESSAGES, true) => {
            "Envoyer les SMS de ce téléphone et en envoyer depuis l'ordinateur."
        }
        (feature::MESSAGES, false) => "Recevoir les conversations SMS et y répondre.",
        (feature::CALLS, true) => "Signaler les appels et les gérer depuis l'ordinateur.",
        (feature::CALLS, false) => "Recevoir les appels et le journal d'appels.",
        (feature::FILES, true) => {
            "Laisser vos ordinateurs parcourir ce téléphone et lui envoyer des fichiers."
        }
        (feature::FILES, false) => {
            "Partager le dossier Relais de cet ordinateur et recevoir des fichiers."
        }
        (feature::REMOTE_CONTROL, true) => {
            "Autoriser l'affichage et le pilotage de l'écran (accord à chaque session)."
        }
        (feature::REMOTE_CONTROL, false) => "Afficher et piloter l'écran du téléphone.",
        (feature::CLIPBOARD, _) => "Recevoir le texte copié sur vos autres appareils.",
        (feature::STATUS, _) => "Partager la batterie, le réseau et le stockage.",
        _ => "",
    }
}

/// Fonctions synchronisées et coupées d'un appareil, pour sa carte (page Appareils).
pub(crate) fn device_summary(d: &DeviceInfo) -> (String, String) {
    let on: Vec<&str> = d
        .capabilities
        .iter()
        .filter(|c| !d.disabled_features.contains(c))
        .map(|c| feature::label(c))
        .collect();
    let off: Vec<&str> = d
        .disabled_features
        .iter()
        .map(|c| feature::label(c))
        .collect();
    (on.join(", "), off.join(", "))
}

pub(crate) fn refresh(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    let Some(client) = shared.client() else {
        return;
    };
    let phone = matches!(
        shared.hooks.device_kind(),
        DeviceKind::Phone | DeviceKind::Tablet
    );
    let items: Vec<FeatureItem> = client
        .capabilities()
        .iter()
        .map(|name| FeatureItem {
            id: name.as_str().into(),
            title: feature::label(name).into(),
            description: description(name, phone).into(),
            enabled: client.feature_enabled(name),
        })
        .collect();
    sync_model(app.get_sync_features(), items, |m| app.set_sync_features(m));
    app.set_feature_notifications(client.feature_enabled(feature::NOTIFICATIONS));
    app.set_feature_messages(client.feature_enabled(feature::MESSAGES));
    app.set_feature_calls(client.feature_enabled(feature::CALLS));
    app.set_feature_files(client.feature_enabled(feature::FILES));
    app.set_feature_remote_control(client.feature_enabled(feature::REMOTE_CONTROL));
    app.set_feature_clipboard(client.feature_enabled(feature::CLIPBOARD));
    // Le téléphone accepte-t-il le contrôle à distance ?
    let state = client.state();
    let phone_remote = state
        .devices
        .iter()
        .filter(|d| d.kind == DeviceKind::Phone as i32 && d.id != state.device_id)
        .all(|d| {
            !d.disabled_features
                .iter()
                .any(|f| f == feature::REMOTE_CONTROL)
        });
    app.set_phone_remote_control(phone_remote);
}

pub(crate) fn register(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    let weak = ui.as_weak();
    let shared = shared.clone();
    app.on_set_feature(move |id, enabled| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(client) = shared.client() else {
            return;
        };
        match client.set_feature(&id, enabled) {
            Ok(()) => {
                let label = feature::label(&id);
                show_toast(
                    &ui,
                    &if enabled {
                        format!("{label} : synchronisation activée.")
                    } else {
                        format!("{label} : synchronisation coupée.")
                    },
                );
            }
            Err(e) => show_toast(&ui, &format!("Réglage impossible : {e:#}")),
        }
        crate::refresh(&ui, &shared);
        crate::sharing::refresh(&ui, &shared);
    });
}
