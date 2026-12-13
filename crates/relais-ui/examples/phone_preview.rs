//! Prévisualisation de l'interface téléphone sur ordinateur (développement).
//!
//! Simule les réglages propres à Android (applications dont les notifications
//! sont partagées, autorisations) pour vérifier la mise en page compacte :
//!
//! ```sh
//! RELAIS_PROFILE=./dev-data/tel-preview RELAIS_UI_PAGE=8 \
//!     cargo run -p relais-ui --example phone_preview
//! ```

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use relais_core::Profile;
use relais_proto::DeviceKind;
use relais_ui::{AppWindow, Hooks, NotificationSharing, Permission, SharedApp};
use slint::ComponentHandle;

struct PreviewHooks {
    sharing: Mutex<NotificationSharing>,
}

impl PreviewHooks {
    fn new() -> Self {
        let apps = [
            ("com.whatsapp", "WhatsApp", true),
            ("com.google.android.gm", "Gmail", true),
            ("org.telegram.messenger", "Telegram", true),
            ("com.google.android.calendar", "Agenda", true),
            ("com.instagram.android", "Instagram", false),
            ("com.spotify.music", "Spotify", false),
            ("com.android.vending", "Play Store", false),
            ("fr.banque.app", "Ma Banque", true),
            ("com.google.android.youtube", "YouTube", false),
            ("com.slack", "Slack", true),
        ];
        PreviewHooks {
            sharing: Mutex::new(NotificationSharing {
                enabled: true,
                apps: apps
                    .into_iter()
                    .map(|(package, name, enabled)| SharedApp {
                        package: package.into(),
                        name: name.into(),
                        enabled,
                    })
                    .collect(),
            }),
        }
    }
}

impl Hooks for PreviewHooks {
    fn platform(&self) -> &'static str {
        "android"
    }

    fn device_kind(&self) -> DeviceKind {
        DeviceKind::Phone
    }

    fn permissions(&self) -> Vec<Permission> {
        vec![
            Permission {
                id: "notifications".into(),
                title: "Accès aux notifications".into(),
                description: "Lire les notifications pour les afficher sur vos autres appareils."
                    .into(),
                granted: true,
            },
            Permission {
                id: "accessibility".into(),
                title: "Contrôle à distance".into(),
                description: "Service d'accessibilité Relais : gestes envoyés depuis le PC.".into(),
                granted: false,
            },
        ]
    }

    fn notification_sharing(&self) -> Option<NotificationSharing> {
        Some(self.sharing.lock().unwrap().clone())
    }

    fn set_notification_sharing(&self, enabled: bool) {
        self.sharing.lock().unwrap().enabled = enabled;
    }

    fn set_notification_app(&self, package: &str, enabled: bool) {
        let mut sharing = self.sharing.lock().unwrap();
        if let Some(app) = sharing.apps.iter_mut().find(|a| a.package == package) {
            app.enabled = enabled;
        }
    }

    fn set_all_notification_apps(&self, enabled: bool) {
        for app in &mut self.sharing.lock().unwrap().apps {
            app.enabled = enabled;
        }
    }
}

fn main() -> anyhow::Result<()> {
    let dir = std::env::var_os("RELAIS_PROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("dev-data/tel-preview"));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let ui = AppWindow::new()?;
    ui.window().set_size(slint::LogicalSize::new(412.0, 860.0));
    if let Some(page) = std::env::var("RELAIS_UI_PAGE")
        .ok()
        .and_then(|p| p.parse().ok())
    {
        ui.set_page(page);
    }
    ui.set_default_device_name("Téléphone (aperçu)".into());
    relais_ui::bind(
        &ui,
        Profile::new(&dir),
        runtime.handle().clone(),
        Arc::new(PreviewHooks::new()),
    );
    ui.run()?;
    Ok(())
}
