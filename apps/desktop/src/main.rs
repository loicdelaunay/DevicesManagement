//! Application desktop Relais (Windows, macOS, Linux).
//!
//! - Une seule instance par session.
//! - Fermer la fenêtre la masque : l'application reste dans la zone de
//!   notification et continue de synchroniser en arrière-plan.
//! - `--hidden` : démarrage sans fenêtre (utilisé par le lancement automatique).
//! - `RELAIS_PROFILE` : dossier de données alternatif (tests, plusieurs profils).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use relais_core::Profile;
use relais_proto::DeviceKind;
use relais_ui::{AppState, AppWindow, Hooks};

mod update;
use slint::ComponentHandle;

slint::include_modules!();

const APP_NAME: &str = "Relais";

struct DesktopHooks {
    autostart: Option<auto_launch::AutoLaunch>,
    clipboard: std::sync::Mutex<Option<arboard::Clipboard>>,
    /// Icône de la zone de notification (créée après l'interface).
    tray: std::sync::Mutex<Option<slint::Weak<AppTray>>>,
}

/// Infobulle de l'icône de la zone de notification.
fn tray_status(connection: &str) -> &'static str {
    match connection {
        "connected" => "connecté",
        "connecting" => "connexion…",
        "revoked" => "appareil révoqué",
        _ => "hors ligne",
    }
}

impl DesktopHooks {
    fn new() -> Self {
        let autostart = std::env::current_exe().ok().and_then(|exe| {
            let mut builder = auto_launch::AutoLaunchBuilder::new();
            builder
                .set_app_name(APP_NAME)
                .set_app_path(&exe.to_string_lossy())
                .set_args(&["--hidden"]);
            #[cfg(target_os = "macos")]
            builder.set_macos_launch_mode(auto_launch::MacOSLaunchMode::LaunchAgent);
            builder.build().ok()
        });
        DesktopHooks {
            autostart,
            clipboard: std::sync::Mutex::new(None),
            tray: std::sync::Mutex::new(None),
        }
    }

    fn with_clipboard<T>(&self, f: impl FnOnce(&mut arboard::Clipboard) -> Option<T>) -> Option<T> {
        let mut slot = self.clipboard.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = arboard::Clipboard::new().ok();
        }
        slot.as_mut().and_then(f)
    }
}

/// Dossier partagé de l'ordinateur (visible depuis les autres appareils) : ~/Relais.
fn shared_dir() -> Option<PathBuf> {
    let dir = directories::UserDirs::new()?.home_dir().join("Relais");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Dossier de réception : Téléchargements/Relais.
fn inbox_dir() -> Option<PathBuf> {
    let dirs = directories::UserDirs::new()?;
    let base = dirs
        .download_dir()
        .map(|d| d.to_path_buf())
        .unwrap_or_else(|| dirs.home_dir().join("Downloads"));
    Some(base.join("Relais"))
}

impl Hooks for DesktopHooks {
    fn platform(&self) -> &'static str {
        std::env::consts::OS
    }

    fn device_kind(&self) -> DeviceKind {
        DeviceKind::Desktop
    }

    fn update_asset(&self, version: &str) -> Option<String> {
        update::asset(version)
    }

    fn install_update(&self, file: &std::path::Path) -> Result<()> {
        update::install(file)
    }

    fn open_url(&self, url: &str) -> Result<()> {
        update::open_url(url)
    }

    fn connection_changed(&self, state: &str) {
        let tray = self.tray.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tray) = tray.as_ref().and_then(|t| t.upgrade()) {
            tray.set_status(tray_status(state).into());
        }
    }

    fn notify(&self, title: &str, body: &str) {
        let result = notify_rust::Notification::new()
            .appname(APP_NAME)
            .summary(title)
            .body(body)
            .show();
        if let Err(e) = result {
            tracing::debug!("notification système impossible : {e}");
        }
    }

    fn set_autostart(&self, enabled: bool) -> Result<()> {
        let launcher = self
            .autostart
            .as_ref()
            .context("lancement automatique indisponible sur ce système")?;
        if enabled {
            launcher.enable()?;
        } else {
            launcher.disable()?;
        }
        Ok(())
    }

    fn file_areas(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        (shared_dir(), inbox_dir())
    }

    fn downloads_dir(&self) -> Option<PathBuf> {
        inbox_dir()
    }

    fn can_pick_files(&self) -> bool {
        true
    }

    fn pick_file(&self) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title("Envoyer un fichier")
            .pick_file()
    }

    fn on_file_received(&self, path: &std::path::Path) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.notify(
            "Fichier reçu",
            &format!(
                "{name} — {}",
                path.parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            ),
        );
    }

    fn read_clipboard(&self) -> Option<String> {
        self.with_clipboard(|c| c.get_text().ok())
    }

    fn set_clipboard(&self, text: &str) -> Result<()> {
        self.with_clipboard(|c| c.set_text(text.to_owned()).ok())
            .context("presse-papiers indisponible")
    }

    fn autostart_enabled(&self) -> bool {
        self.autostart
            .as_ref()
            .and_then(|l| l.is_enabled().ok())
            .unwrap_or(false)
    }
}

fn profile_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("RELAIS_PROFILE") {
        return Ok(PathBuf::from(dir));
    }
    let dirs = directories::ProjectDirs::from("dev", "Relais", "Relais")
        .context("dossier de données introuvable")?;
    Ok(dirs.data_dir().to_path_buf())
}

fn default_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Mon ordinateur".to_owned())
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("RELAIS_LOG")
                .unwrap_or_else(|_| "info,quinn=warn".into()),
        )
        .init();
    let hidden = std::env::args().any(|a| a == "--hidden");
    let dir = profile_dir()?;

    let instance = single_instance::SingleInstance::new(&format!(
        "relais-desktop-{}",
        relais_crypto_free_hash(&dir.to_string_lossy())
    ))?;
    if !instance.is_single() {
        eprintln!("Relais est déjà lancé (voir la zone de notification).");
        return Ok(());
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("relais-net")
        .enable_all()
        .build()?;

    let ui = AppWindow::new()?;
    ui.set_default_device_name(default_device_name().into());
    // Aide au développement : page affichée au démarrage (captures d'écran, tests).
    if let Some(page) = std::env::var("RELAIS_UI_PAGE")
        .ok()
        .and_then(|p| p.parse().ok())
    {
        ui.set_page(page);
    }
    // Taille de fenêtre imposée (ex. « 412x892 » pour prévisualiser la mise en page téléphone).
    if let Some((w, h)) = std::env::var("RELAIS_UI_SIZE").ok().and_then(|s| {
        let (w, h) = s.split_once('x')?;
        Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
    }) {
        ui.window().set_size(slint::LogicalSize::new(w, h));
    }
    let hooks = Arc::new(DesktopHooks::new());
    relais_ui::bind(
        &ui,
        Profile::new(&dir),
        runtime.handle().clone(),
        hooks.clone(),
    );

    // Fermer la fenêtre = la masquer ; l'application continue en arrière-plan.
    ui.window()
        .on_close_requested(|| slint::CloseRequestResponse::HideWindow);

    let tray = AppTray::new()?;
    {
        let weak = ui.as_weak();
        tray.on_show_window(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.show();
            }
        });
    }
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    // L'infobulle de l'icône suit l'état de connexion (mise à jour sur changement).
    tray.set_status(tray_status(&ui.global::<AppState>().get_connection()).into());
    *hooks.tray.lock().unwrap_or_else(|e| e.into_inner()) = Some(tray.as_weak());

    if !hidden {
        ui.show()?;
    }
    slint::run_event_loop_until_quit()?;
    drop(tray);
    drop(ui);
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    Ok(())
}

/// Petit hachage stable (FNV-1a) pour nommer le verrou d'instance unique par profil.
fn relais_crypto_free_hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}
