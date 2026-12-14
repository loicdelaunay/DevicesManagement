//! Installation des mises à jour de l'application de bureau.
//!
//! Le fichier est déjà téléchargé et vérifié (SHA-256) par `relais-ui`. Après
//! l'installation, l'application se ferme et une nouvelle instance est lancée.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use relais_update::assets;

fn current_exe() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.canonicalize()?)
}

/// Le dossier du binaire est-il modifiable par l'utilisateur ?
#[cfg(target_os = "linux")]
fn writable_dir(dir: &Path) -> bool {
    let probe = dir.join(".relais-update-test");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Paquet `.app` contenant le binaire (macOS).
#[cfg(target_os = "macos")]
fn app_bundle() -> Option<PathBuf> {
    let exe = current_exe().ok()?;
    let bundle = exe.parent()?.parent()?.parent()?.to_path_buf();
    (bundle.extension().and_then(|e| e.to_str()) == Some("app")).then_some(bundle)
}

/// Fichier à télécharger pour cette installation (`None` : page de téléchargement).
pub fn asset(version: &str) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        // Installée par l'installateur (désinstalleur Inno Setup à côté du binaire) ;
        // la version portable se met à jour à la main.
        let exe = current_exe().ok()?;
        exe.parent()?
            .join("unins000.exe")
            .exists()
            .then(|| assets::windows_setup(version))
    }
    #[cfg(target_os = "macos")]
    {
        app_bundle().map(|_| assets::macos_dmg(version))
    }
    #[cfg(target_os = "linux")]
    {
        let exe = current_exe().ok()?;
        Some(if writable_dir(exe.parent()?) {
            assets::linux_tarball(version)
        } else {
            assets::linux_deb(version)
        })
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = version;
        None
    }
}

/// Lance la commande une seconde après la fermeture de cette instance
/// (une seule instance à la fois).
#[cfg(unix)]
fn relaunch_later(command: &[&std::ffi::OsStr]) -> Result<()> {
    Command::new("sh")
        .args(["-c", "sleep 1; exec \"$@\"", "sh"])
        .args(command)
        .spawn()
        .context("relance de Relais")?;
    Ok(())
}

/// Installe le fichier téléchargé, puis ferme l'application (elle est relancée).
pub fn install(file: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        // Installation silencieuse ; l'installateur relance Relais à la fin.
        Command::new(file)
            .args([
                "/SILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/CLOSEAPPLICATIONS",
            ])
            .spawn()
            .context("lancement de l'installateur")?;
        let _ = slint::quit_event_loop();
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let bundle = app_bundle().context("application hors de son paquet .app")?;
        let mount = std::env::temp_dir().join("relais-update-dmg");
        let _ = std::fs::create_dir_all(&mount);
        let status = Command::new("hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-noautoopen",
                "-quiet",
                "-mountpoint",
            ])
            .arg(&mount)
            .arg(file)
            .status()?;
        if !status.success() {
            anyhow::bail!("ouverture de l'image disque impossible");
        }
        let parent = bundle.parent().context("dossier de l'application")?;
        let staged = parent.join("Relais.app.new");
        let old = parent.join("Relais.app.old");
        let _ = std::fs::remove_dir_all(&staged);
        let copied = Command::new("ditto")
            .arg(mount.join("Relais.app"))
            .arg(&staged)
            .status();
        let _ = Command::new("hdiutil")
            .args(["detach", "-quiet"])
            .arg(&mount)
            .status();
        if !copied.is_ok_and(|s| s.success()) {
            anyhow::bail!("copie de la nouvelle version impossible");
        }
        let _ = std::fs::remove_dir_all(&old);
        std::fs::rename(&bundle, &old)?;
        std::fs::rename(&staged, &bundle)?;
        let _ = std::fs::remove_dir_all(&old);
        relaunch_later(&["open".as_ref(), bundle.as_os_str()])?;
        let _ = slint::quit_event_loop();
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let exe = current_exe()?;
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.ends_with(".deb") {
            // Installation système : pkexec demande le mot de passe administrateur.
            let file = file.to_path_buf();
            std::thread::spawn(move || {
                let ok = Command::new("pkexec")
                    .args(["dpkg", "-i"])
                    .arg(&file)
                    .status()
                    .is_ok_and(|s| s.success());
                if ok {
                    let _ = relaunch_later(&[exe.as_os_str()]);
                    let _ = slint::invoke_from_event_loop(|| {
                        let _ = slint::quit_event_loop();
                    });
                } else {
                    // Sans pkexec : le gestionnaire de logiciels du bureau ouvre le paquet.
                    let _ = Command::new("xdg-open").arg(&file).spawn();
                }
            });
            return Ok(());
        }
        let staged = exe.with_extension("new");
        relais_update::extract_from_tar_gz(file, "relais-desktop", &staged)?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&staged, &exe)?;
        relaunch_later(&[exe.as_os_str()])?;
        let _ = slint::quit_event_loop();
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = file;
        anyhow::bail!("installation automatique indisponible sur ce système")
    }
}

/// Ouvre une adresse dans le navigateur.
pub fn open_url(url: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", ""]).arg(url);
        c
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    command.spawn().context("ouverture du navigateur")?;
    Ok(())
}
