//! Interface Slint de l'application Android (activité native).
//!
//! L'interface partage le client du service d'arrière-plan : elle ne fait
//! qu'afficher l'état et envoyer des actions. Les commandes reçues du serveur
//! sont exécutées par le code Kotlin, jamais par l'interface.

use std::sync::Arc;

use anyhow::Result;
use relais_core::{Client, ClientOptions, Profile};
use relais_proto::DeviceKind;
use relais_ui::{Hooks, Permission};
use serde::Deserialize;
use tokio::runtime::Handle;

use crate::bridge;
use crate::core::Core;

pub struct AndroidHooks {
    pub core: &'static Core,
}

#[derive(Deserialize)]
struct PermissionJson {
    id: String,
    title: String,
    #[serde(default)]
    description: String,
    granted: bool,
}

/// Décode la liste d'autorisations renvoyée par Kotlin.
pub fn parse_permissions(json: &str) -> Vec<Permission> {
    serde_json::from_str::<Vec<PermissionJson>>(json)
        .unwrap_or_default()
        .into_iter()
        .map(|p| Permission {
            id: p.id,
            title: p.title,
            description: p.description,
            granted: p.granted,
        })
        .collect()
}

impl Hooks for AndroidHooks {
    fn platform(&self) -> &'static str {
        "android"
    }

    fn device_kind(&self) -> DeviceKind {
        DeviceKind::Phone
    }

    fn ring(&self) {
        bridge::upcall("ring", &[]);
    }

    fn start_client(
        &self,
        _profile: &Profile,
        _options: ClientOptions,
        _runtime: &Handle,
    ) -> Result<Arc<Client>> {
        self.core.start_client()
    }

    fn stop_client(&self) {
        self.core.stop_client();
    }

    fn handles_commands(&self) -> bool {
        true
    }

    fn permissions(&self) -> Vec<Permission> {
        parse_permissions(&bridge::permissions_json())
    }

    fn request_permission(&self, id: &str) {
        bridge::upcall("openSettings", &[id]);
    }
}

/// Point d'entrée de l'activité native (appelé par android-activity).
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    use relais_ui::{AppWindow, MaterialWindowAdapter};
    use slint::ComponentHandle;

    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("Relais"),
    );
    let data_dir = app
        .internal_data_path()
        .map(|p| p.join("relais"))
        .unwrap_or_else(|| std::path::PathBuf::from("/data/local/tmp/relais"));
    if let Err(e) = slint::android::init(app) {
        // L'activité a été recréée dans un processus où Slint est déjà initialisé :
        // la plateforme ne peut pas être remplacée, on relance proprement le processus.
        log::error!("initialisation de Slint : {e} ; relance de l'interface");
        bridge::upcall("restartUi", &[]);
        return;
    }
    let core = bridge::init_core(data_dir);
    if let Err(e) = core.ensure_started() {
        log::warn!("démarrage du client : {e:#}");
    }
    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            log::error!("création de la fenêtre : {e}");
            return;
        }
    };
    ui.global::<MaterialWindowAdapter>().set_disable_hover(true);
    ui.set_default_device_name("Mon téléphone".into());
    relais_ui::bind(
        &ui,
        core.profile().clone(),
        core.handle(),
        Arc::new(AndroidHooks { core }),
    );
    if let Err(e) = ui.run() {
        log::error!("boucle de l'interface : {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_are_parsed() {
        let list = parse_permissions(
            r#"[{"id":"sms","title":"SMS","description":"Lire et envoyer","granted":false},
                {"id":"battery","title":"Batterie","granted":true}]"#,
        );
        assert_eq!(list.len(), 2);
        assert!(!list[0].granted);
        assert_eq!(list[1].description, "");
        assert!(parse_permissions("pas du json").is_empty());
    }
}
