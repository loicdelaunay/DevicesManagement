//! Mises à jour du serveur.
//!
//! - Le démon vérifie régulièrement la dernière version publiée, la diffuse aux
//!   appareils (qui proposent alors leur propre mise à jour) et, si
//!   `auto_update` est activé, demande l'installation.
//! - L'installation se fait avec `relaisd update` : par le service systemd
//!   `relaisd-update` (root), déclenché par le fichier de demande
//!   `update-request` du dossier de données, ou à la main.
//! - Paquet Debian : `dpkg -i` du nouveau paquet. Binaire de l'archive :
//!   remplacement atomique du fichier. Docker : pas d'auto-mise à jour (l'image
//!   ne change pas d'elle-même), une notification indique la commande.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use relais_update::{Release, assets};

/// Fichier écrit par le démon pour demander l'installation d'une version.
pub const REQUEST_FILE: &str = "update-request";

/// Façon dont le serveur a été installé.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    /// Paquet Debian/Ubuntu (`/usr/bin/relaisd`).
    Deb,
    /// Binaire autonome (archive, `install.sh`, installation manuelle).
    Binary(PathBuf),
    /// Conteneur : mise à jour par une nouvelle image.
    Docker,
}

/// Détecte le mode d'installation du binaire en cours d'exécution.
pub fn install_kind() -> Result<InstallKind> {
    if std::env::var_os("RELAIS_DOCKER").is_some() || Path::new("/.dockerenv").exists() {
        return Ok(InstallKind::Docker);
    }
    let exe = std::env::current_exe()
        .context("chemin du binaire introuvable")?
        .canonicalize()?;
    let packaged = exe == Path::new("/usr/bin/relaisd")
        && Command::new("dpkg-query")
            .args(["-S", "/usr/bin/relaisd"])
            .output()
            .is_ok_and(|o| o.status.success());
    Ok(if packaged {
        InstallKind::Deb
    } else {
        InstallKind::Binary(exe)
    })
}

/// Le service systemd d'installation (`relaisd-update`) est-il en place ?
pub fn systemd_updater_installed() -> bool {
    Path::new("/run/systemd/system").is_dir()
        && [
            "/etc/systemd/system/relaisd-update.path",
            "/lib/systemd/system/relaisd-update.path",
            "/usr/lib/systemd/system/relaisd-update.path",
        ]
        .iter()
        .any(|p| Path::new(p).exists())
}

/// Le processus peut-il remplacer ce fichier lui-même ?
pub fn can_replace(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else {
        return false;
    };
    let probe = dir.join(".relaisd-update-test");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Télécharge, vérifie et installe la version. `log` reçoit l'avancement.
pub fn install(release: &Release, kind: &InstallKind, log: &mut dyn FnMut(&str)) -> Result<()> {
    let base = release.download_base();
    let dir = std::env::temp_dir().join("relais-update");
    match kind {
        InstallKind::Docker => bail!(
            "installation en conteneur : mettez l'image à jour (docker compose pull && docker compose up -d)"
        ),
        InstallKind::Deb => {
            let name = assets::server_deb(&release.version);
            log(&format!("Téléchargement de {name}…"));
            let deb = relais_update::download_verified(&base, &name, &dir, &mut |_, _| {})?;
            log("Installation du paquet…");
            let status = Command::new("dpkg")
                .args(["-i", "--force-confold"])
                .arg(&deb)
                .status()
                .context("lancement de dpkg")?;
            let _ = std::fs::remove_dir_all(&dir);
            if !status.success() {
                bail!("dpkg a échoué ({status})");
            }
        }
        InstallKind::Binary(exe) => {
            let name = assets::server_tarball(&release.version);
            log(&format!("Téléchargement de {name}…"));
            let archive = relais_update::download_verified(&base, &name, &dir, &mut |_, _| {})?;
            // Nouveau binaire écrit à côté de l'ancien, puis échangé d'un coup.
            let staged = exe.with_extension("new");
            relais_update::extract_from_tar_gz(&archive, "relaisd", &staged)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
            }
            std::fs::rename(&staged, exe)
                .with_context(|| format!("remplacement de {}", exe.display()))?;
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    log(&format!("Relais {} installé.", release.version));
    Ok(())
}

/// Redémarre le service systemd `relaisd` s'il est actif. Renvoie `true` si c'est le cas.
pub fn restart_systemd_service() -> bool {
    use std::process::Stdio;
    if !Path::new("/run/systemd/system").is_dir() {
        return false;
    }
    let run = |args: &[&str]| {
        Command::new("systemctl")
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    run(&["is-active", "--quiet", "relaisd"]) && run(&["restart", "relaisd"])
}

/// Relance le processus courant avec le nouveau binaire `exe` (même PID, mêmes
/// arguments). `exe` est le chemin relevé avant le remplacement : après, Linux
/// signale l'ancien fichier comme supprimé.
#[cfg(unix)]
pub fn reexec(exe: &Path) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let err = Command::new(exe).args(std::env::args_os().skip(1)).exec();
    Err(err).context("relance du serveur")
}

#[cfg(not(unix))]
pub fn reexec(_exe: &Path) -> Result<()> {
    bail!("relance automatique non prise en charge sur ce système")
}
