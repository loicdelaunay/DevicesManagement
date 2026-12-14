//! Interface Slint de l'application Android (activité native).
//!
//! L'interface partage le client du service d'arrière-plan : elle ne fait
//! qu'afficher l'état et envoyer des actions. Les commandes reçues du serveur
//! sont exécutées par le code Kotlin, jamais par l'interface.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use relais_core::{Client, ClientOptions, Profile};
use relais_proto::DeviceKind;
use relais_ui::{Hooks, NotificationSharing, Permission, SharedApp};
use serde::Deserialize;
use serde_json::json;
use tokio::runtime::Handle;

use crate::bridge;
use crate::core::Core;

/// Fenêtre de l'interface, pour la prévenir d'un retour au premier plan.
static WINDOW: Mutex<Option<slint::Weak<relais_ui::AppWindow>>> = Mutex::new(None);

/// L'activité revient au premier plan : l'interface relit les autorisations
/// et réglages (accordés entre-temps dans les écrans système).
pub fn resumed() {
    let weak = WINDOW.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(weak) = weak {
        let _ = weak.upgrade_in_event_loop(|ui| {
            use slint::ComponentHandle;
            ui.global::<relais_ui::AppState>().invoke_platform_resumed();
        });
    }
}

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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedAppJson {
    package: String,
    #[serde(default)]
    name: String,
    enabled: bool,
}

#[derive(Deserialize)]
struct SharingJson {
    enabled: bool,
    #[serde(default)]
    apps: Vec<SharedAppJson>,
}

/// Décode les réglages de partage des notifications renvoyés par Kotlin.
pub fn parse_sharing(json: &str) -> Option<NotificationSharing> {
    let parsed: SharingJson = serde_json::from_str(json).ok()?;
    Some(NotificationSharing {
        enabled: parsed.enabled,
        apps: parsed
            .apps
            .into_iter()
            .map(|a| SharedApp {
                name: if a.name.is_empty() {
                    a.package.clone()
                } else {
                    a.name
                },
                package: a.package,
                enabled: a.enabled,
            })
            .collect(),
    })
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

    fn file_areas(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        self.core.file_areas()
    }

    fn downloads_dir(&self) -> Option<PathBuf> {
        self.core.file_areas().1
    }

    // Les fichiers reçus sont signalés à Kotlin par le cœur (indexation, notification).

    fn read_clipboard(&self) -> Option<String> {
        bridge::query("clipboard", "").filter(|t| !t.is_empty())
    }

    fn set_clipboard(&self, text: &str) -> Result<()> {
        bridge::upcall(
            "onEvent",
            &["set_clipboard", &json!({ "text": text }).to_string()],
        );
        Ok(())
    }

    fn update_asset(&self, version: &str) -> Option<String> {
        Some(relais_update::assets::android_apk(version))
    }

    fn update_dir(&self) -> PathBuf {
        bridge::query("cache_dir", "")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("updates")
    }

    /// Installation par PackageInstaller (Kotlin) : Android demande confirmation.
    fn install_update(&self, file: &std::path::Path) -> Result<()> {
        let data = json!({ "path": file.to_string_lossy() }).to_string();
        bridge::upcall("onEvent", &["install_update", &data]);
        Ok(())
    }

    fn open_url(&self, url: &str) -> Result<()> {
        bridge::upcall("onEvent", &["open_url", &json!({ "url": url }).to_string()]);
        Ok(())
    }

    fn notification_sharing(&self) -> Option<NotificationSharing> {
        parse_sharing(&bridge::query("notification_sharing", "")?)
    }

    fn set_notification_sharing(&self, enabled: bool) {
        let data = json!({ "enabled": enabled }).to_string();
        bridge::upcall("onEvent", &["set_notification_sharing", &data]);
    }

    fn set_notification_app(&self, package: &str, enabled: bool) {
        let data = json!({ "package": package, "enabled": enabled }).to_string();
        bridge::upcall("onEvent", &["set_notification_app", &data]);
    }

    fn set_all_notification_apps(&self, enabled: bool) {
        let data = json!({ "enabled": enabled }).to_string();
        bridge::upcall("onEvent", &["set_all_notification_apps", &data]);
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
    *WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = Some(ui.as_weak());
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

    #[test]
    fn sharing_is_parsed() {
        let sharing = parse_sharing(
            r#"{"enabled":false,"apps":[{"package":"com.whatsapp","name":"WhatsApp","enabled":true},
                {"package":"org.sans.nom","enabled":false}]}"#,
        )
        .unwrap();
        assert!(!sharing.enabled);
        assert_eq!(sharing.apps.len(), 2);
        assert_eq!(sharing.apps[1].name, "org.sans.nom");
        assert!(parse_sharing("[]").is_none());
    }
}
