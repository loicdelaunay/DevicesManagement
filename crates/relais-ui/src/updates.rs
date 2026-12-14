//! Versions et mises à jour de l'application.
//!
//! - Bannière si le serveur n'a pas la même version que l'application (serveur
//!   plus ancien : le mettre à jour ; plus récent : mettre l'application à jour).
//! - Proposition de mise à jour quand le serveur (ou une vérification manuelle)
//!   signale une version publiée plus récente : téléchargement vérifié par
//!   SHA-256, puis installation par la plateforme ([`crate::Hooks::install_update`]).

use std::cmp::Ordering;
use std::sync::Arc;

use relais_core::ServerInfo;
use slint::{ComponentHandle, SharedString};

use crate::{AppState, AppWindow, Shared, lock, show_toast};

/// Dernière version publiée connue, d'où qu'elle vienne (serveur ou vérification).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Latest {
    pub version: String,
    pub page: String,
    pub download_base: String,
}

fn app_version() -> &'static str {
    relais_core::app_version()
}

/// Message de version différente entre l'application et le serveur, et
/// `true` si c'est l'application qui est en retard.
fn mismatch(server: &ServerInfo) -> Option<(String, bool)> {
    if !server.reported {
        return None;
    }
    let app = app_version();
    if server.version.is_empty() {
        return Some((
            format!(
                "Le serveur utilise une version antérieure à 0.3.0, plus ancienne que cette \
                 application ({app}) : mettez le serveur à jour."
            ),
            false,
        ));
    }
    match relais_update::compare(&server.version, app)? {
        Ordering::Less => Some((
            format!(
                "Le serveur est en version {}, plus ancienne que cette application ({app}) : \
                 mettez le serveur à jour.",
                server.version
            ),
            false,
        )),
        Ordering::Greater => Some((
            format!(
                "Cette application ({app}) est plus ancienne que le serveur ({}) : \
                 mettez l'application à jour.",
                server.version
            ),
            true,
        )),
        Ordering::Equal => None,
    }
}

/// Dernière version connue : celle du serveur, ou d'une vérification manuelle plus récente.
fn latest(shared: &Arc<Shared>, server: &ServerInfo) -> Latest {
    let from_server = Latest {
        version: server.latest_version.clone(),
        page: server.release_page.clone(),
        download_base: server.download_base.clone(),
    };
    let checked = lock(&shared.view).checked_latest.clone();
    match checked {
        Some(c) if relais_update::is_newer(&c.version, &from_server.version) => c,
        _ => from_server,
    }
}

/// Met à jour bannière et section « Mises à jour ».
pub(crate) fn refresh(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    let server = shared.client().map(|c| c.server_info()).unwrap_or_default();
    let latest = latest(shared, &server);
    let available = relais_update::is_newer(&latest.version, app_version());
    app.set_server_version(server.version.as_str().into());
    app.set_latest_version(latest.version.as_str().into());
    app.set_update_version(if available {
        latest.version.as_str().into()
    } else {
        SharedString::new()
    });
    let (warning, app_old) = mismatch(&server).unwrap_or_default();
    app.set_version_warning(warning.into());
    app.set_version_warning_app_old(app_old);
    app.set_can_self_update(
        available
            && !latest.download_base.is_empty()
            && shared.hooks.update_asset(&latest.version).is_some(),
    );
}

pub(crate) fn register(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    {
        // Vérification manuelle (bouton) : l'application interroge directement
        // les versions publiées, sans attendre le serveur.
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_check_updates(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.global::<AppState>()
                .set_update_status("Recherche d'une mise à jour…".into());
            let weak = weak.clone();
            let shared2 = shared.clone();
            shared.runtime.spawn(async move {
                let result = tokio::task::spawn_blocking(|| {
                    relais_update::fetch_latest(relais_update::DEFAULT_API)
                })
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let app = ui.global::<AppState>();
                    match result {
                        Ok(Ok(release)) => {
                            let newer = relais_update::is_newer(&release.version, app_version());
                            app.set_update_status(
                                if newer {
                                    format!("Relais {} est disponible.", release.version)
                                } else {
                                    format!("Relais {} est à jour.", app_version())
                                }
                                .into(),
                            );
                            lock(&shared2.view).checked_latest = Some(Latest {
                                download_base: release.download_base(),
                                version: release.version,
                                page: release.page,
                            });
                        }
                        Ok(Err(e)) => app.set_update_status(format!("{e:#}").into()),
                        Err(_) => app.set_update_status(SharedString::new()),
                    }
                    refresh(&ui, &shared2);
                });
            });
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_open_release_page(move || {
            let server = shared.client().map(|c| c.server_info()).unwrap_or_default();
            let page = latest(&shared, &server).page;
            let page = if page.is_empty() {
                "https://github.com/loicdelaunay/DevicesManagement/releases/latest".to_owned()
            } else {
                page
            };
            if let Err(e) = shared.hooks.open_url(&page)
                && let Some(ui) = weak.upgrade()
            {
                show_toast(&ui, &format!("Ouverture impossible : {e:#}"));
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_start_update(move || start_update(&weak, &shared));
    }
}

/// Télécharge la nouvelle version (vérifiée) et la fait installer par la plateforme.
fn start_update(weak: &slint::Weak<AppWindow>, shared: &Arc<Shared>) {
    let Some(ui) = weak.upgrade() else { return };
    let app = ui.global::<AppState>();
    if app.get_update_busy() {
        return;
    }
    let server = shared.client().map(|c| c.server_info()).unwrap_or_default();
    let latest = latest(shared, &server);
    let Some(asset) = shared.hooks.update_asset(&latest.version) else {
        // Pas d'installation automatique ici : page de téléchargement.
        app.invoke_open_release_page();
        return;
    };
    app.set_update_busy(true);
    app.set_update_progress(0.0);
    app.set_update_status(format!("Téléchargement de Relais {}…", latest.version).into());
    let dir = shared.hooks.update_dir();
    let weak = weak.clone();
    let shared2 = shared.clone();
    shared.runtime.spawn(async move {
        let progress_weak = weak.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut last = 0.0f32;
            relais_update::download_verified(
                &latest.download_base,
                &asset,
                &dir,
                &mut |done, total| {
                    if total == 0 {
                        return;
                    }
                    let p = done as f32 / total as f32;
                    if p - last >= 0.02 || done == total {
                        last = p;
                        let weak = progress_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.global::<AppState>().set_update_progress(p);
                            }
                        });
                    }
                },
            )
        })
        .await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let app = ui.global::<AppState>();
            app.set_update_busy(false);
            match result {
                Ok(Ok(file)) => {
                    app.set_update_status("Installation…".into());
                    if let Err(e) = shared2.hooks.install_update(&file) {
                        app.set_update_status(format!("Installation impossible : {e:#}").into());
                    }
                }
                Ok(Err(e)) => {
                    app.set_update_status(format!("Téléchargement impossible : {e:#}").into());
                }
                Err(_) => app.set_update_status(SharedString::new()),
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(version: &str) -> ServerInfo {
        ServerInfo {
            reported: true,
            version: version.into(),
            ..Default::default()
        }
    }

    #[test]
    fn version_mismatch_messages() {
        let app = app_version();
        assert!(mismatch(&server(app)).is_none());
        assert!(mismatch(&ServerInfo::default()).is_none());
        let (text, app_old) = mismatch(&server("99.0.0")).unwrap();
        assert!(app_old);
        assert!(text.contains("mettez l'application à jour"), "{text}");
        let (text, app_old) = mismatch(&server("0.0.1")).unwrap();
        assert!(!app_old);
        assert!(text.contains("mettez le serveur à jour"), "{text}");
        let (text, app_old) = mismatch(&server("")).unwrap();
        assert!(!app_old);
        assert!(text.contains("antérieure à 0.3.0"), "{text}");
    }
}
