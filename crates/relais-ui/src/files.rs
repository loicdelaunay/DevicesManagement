//! Page « Fichiers » : parcourir un autre appareil, télécharger, envoyer, transferts.

use std::path::PathBuf;
use std::sync::Arc;

use relais_core::{Client, State, TransferProgress};
use relais_proto::{DeviceKind, FileEntry};
use slint::{ComponentHandle, SharedString};

use crate::{
    AppState, AppWindow, FileItem, Shared, TargetItem, TransferItem, format_bytes, format_time,
    kind_name, lock, model, show_toast, sync_model, toast_from_any_thread,
};

/// Dossier où vont les téléchargements.
pub(crate) fn downloads_dir(shared: &Arc<Shared>, client: &Client) -> PathBuf {
    shared
        .hooks
        .downloads_dir()
        .unwrap_or_else(|| client.inbox_dir())
}

/// Appareils en ligne dont on peut parcourir les fichiers : téléphones, serveur, ordinateurs.
fn targets(state: &State) -> Vec<TargetItem> {
    let mut list: Vec<_> = state
        .devices
        .iter()
        .filter(|d| d.online && d.id != state.device_id)
        // Fichiers coupés sur l'appareil, ou fonction inconnue de lui.
        .filter(|d| {
            let files = relais_proto::feature::FILES;
            !d.disabled_features.iter().any(|f| f == files)
                && (d.capabilities.is_empty() || d.capabilities.iter().any(|f| f == files))
        })
        .collect();
    list.sort_by_key(|d| match DeviceKind::try_from(d.kind) {
        Ok(DeviceKind::Phone) => 0,
        Ok(DeviceKind::Tablet) => 1,
        Ok(DeviceKind::Server) => 2,
        _ => 3,
    });
    list.into_iter()
        .map(|d| TargetItem {
            id: d.id.as_str().into(),
            name: d.name.as_str().into(),
            kind: kind_name(d.kind).into(),
        })
        .collect()
}

pub(crate) fn refresh_targets(ui: &AppWindow, shared: &Arc<Shared>, state: &State) {
    let app = ui.global::<AppState>();
    let targets = targets(state);
    let view = lock(&shared.view);
    let name = state
        .device(&view.files_target)
        .map(|d| d.name.as_str())
        .unwrap_or_default();
    app.set_files_target(view.files_target.as_str().into());
    app.set_files_target_name(name.into());
    app.set_files_path(view.files_path.as_str().into());
    let first_load = view.files_target.is_empty() && !targets.is_empty() && ui.get_page() == 4;
    drop(view);
    sync_model(app.get_file_targets(), targets, |m| app.set_file_targets(m));
    // Page ouverte avant que la liste des appareils soit connue : charger après
    // ce rafraîchissement (l'état du client est encore verrouillé par l'appelant).
    if first_load {
        let weak = ui.as_weak();
        let shared = shared.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if let Some(ui) = weak.upgrade() {
                load(&ui, &shared);
            }
        });
    }
}

fn entry_item(dir: &str, e: &FileEntry) -> FileItem {
    let details = if e.is_dir {
        String::new()
    } else if e.modified_ms > 0 {
        format!(
            "{} · {}",
            format_bytes_precise(e.size),
            format_time(e.modified_ms)
        )
    } else {
        format_bytes_precise(e.size)
    };
    FileItem {
        name: e.name.as_str().into(),
        is_dir: e.is_dir,
        details: details.into(),
        path: if dir.is_empty() {
            e.name.as_str().into()
        } else {
            format!("{dir}/{}", e.name).into()
        },
    }
}

fn format_bytes_precise(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} o"),
        1024..=1_048_575 => format!("{:.0} Ko", bytes as f64 / 1024.0),
        _ => format_bytes(bytes),
    }
}

/// Charge le dossier courant de l'appareil choisi.
fn load(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    let Some(client) = shared.client() else {
        return;
    };
    let (target, path) = {
        let mut view = lock(&shared.view);
        if view.files_target.is_empty() {
            // Premier appareil en ligne (téléphone de préférence).
            if let Some(first) = targets(&client.state()).first() {
                view.files_target = first.id.to_string();
                view.files_path.clear();
            }
        }
        (view.files_target.clone(), view.files_path.clone())
    };
    refresh_targets(ui, shared, &client.state());
    if target.is_empty() {
        return;
    }
    app.set_files_loading(true);
    app.set_files_error(SharedString::new());
    let weak = ui.as_weak();
    shared.runtime.spawn(async move {
        let result = client.list_files(&target, &path).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let app = ui.global::<AppState>();
            // Ignore une réponse arrivée après un changement de dossier.
            if app.get_files_target() != target.as_str() || app.get_files_path() != path.as_str() {
                return;
            }
            app.set_files_loading(false);
            match result {
                Ok(listing) => {
                    app.set_files(model(
                        listing
                            .entries
                            .iter()
                            .map(|e| entry_item(&listing.path, e))
                            .collect(),
                    ));
                }
                Err(e) => {
                    app.set_files(model(Vec::new()));
                    app.set_files_error(format!("{e:#}").into());
                }
            }
        });
    });
}

pub(crate) fn register(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_files_select_target(move |id| {
            {
                let mut view = lock(&shared.view);
                view.files_target = id.to_string();
                view.files_path.clear();
            }
            if let Some(ui) = weak.upgrade() {
                load(&ui, &shared);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_files_open(move |path| {
            lock(&shared.view).files_path = path.to_string();
            if let Some(ui) = weak.upgrade() {
                load(&ui, &shared);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_files_up(move || {
            {
                let mut view = lock(&shared.view);
                view.files_path = match view.files_path.rfind('/') {
                    Some(i) => view.files_path[..i].to_owned(),
                    None => String::new(),
                };
            }
            if let Some(ui) = weak.upgrade() {
                load(&ui, &shared);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_files_refresh(move || {
            if let Some(ui) = weak.upgrade() {
                load(&ui, &shared);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_files_download(move |path| {
            let Some(client) = shared.client() else {
                return;
            };
            let target = lock(&shared.view).files_target.clone();
            let dest = downloads_dir(&shared, &client);
            if let Some(ui) = weak.upgrade() {
                show_toast(
                    &ui,
                    &format!(
                        "Téléchargement de {}…",
                        path.rsplit('/').next().unwrap_or(&path)
                    ),
                );
            }
            let path = path.to_string();
            let weak = weak.clone();
            shared.runtime.spawn(async move {
                if let Err(e) = client.download_file(&target, &path, &dest).await {
                    toast_from_any_thread(&weak, format!("Téléchargement impossible : {e:#}"));
                }
            });
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_files_upload(move || {
            let Some(client) = shared.client() else {
                return;
            };
            let Some(file) = shared.hooks.pick_file() else {
                return;
            };
            let target = lock(&shared.view).files_target.clone();
            let weak = weak.clone();
            shared.runtime.spawn(async move {
                match client.upload_file(&target, &file).await {
                    Ok(name) => {
                        let to = client.state().device_name(&target).to_owned();
                        toast_from_any_thread(&weak, format!("« {name} » envoyé à {to}."));
                    }
                    Err(e) => toast_from_any_thread(&weak, format!("Envoi impossible : {e:#}")),
                }
            });
        });
    }
}

fn transfer_item(state: &State, t: &TransferProgress) -> TransferItem {
    let peer = state.device_name(&t.peer).to_owned();
    let progress = if t.total > 0 {
        t.done as f32 / t.total as f32
    } else {
        0.0
    };
    let status = match (&t.error, t.finished) {
        (Some(_), _) => "Échec".to_owned(),
        (None, true) => if t.incoming { "Reçu" } else { "Envoyé" }.to_owned(),
        (None, false) => format!("{:.0} %", progress * 100.0),
    };
    TransferItem {
        id: t.id.as_str().into(),
        name: t.name.as_str().into(),
        peer: if t.incoming {
            format!("De {peer}")
        } else {
            format!("Vers {peer}")
        }
        .into(),
        incoming: t.incoming,
        progress,
        status: status.into(),
        finished: t.finished,
        failed: t.error.is_some(),
    }
}

/// Progression d'un transfert (depuis le fil du client).
pub(crate) fn on_transfer(
    shared: &Arc<Shared>,
    weak: &slint::Weak<AppWindow>,
    t: TransferProgress,
) {
    {
        let mut view = lock(&shared.view);
        match view.transfers.iter_mut().find(|x| x.id == t.id) {
            Some(existing) => *existing = t.clone(),
            None => view.transfers.insert(0, t.clone()),
        }
        view.transfers.truncate(30);
    }
    if t.finished
        && t.incoming
        && t.error.is_none()
        && let Some(path) = &t.path
    {
        shared.hooks.on_file_received(path);
        let from = shared
            .client()
            .map(|c| c.state().device_name(&t.peer).to_owned())
            .unwrap_or_default();
        toast_from_any_thread(weak, format!("Fichier reçu de {from} : {}", t.name));
    }
    let shared = shared.clone();
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(client) = shared.client() else {
            return;
        };
        let state = client.state();
        let items = lock(&shared.view)
            .transfers
            .iter()
            .map(|t| transfer_item(&state, t))
            .collect();
        ui.global::<AppState>().set_transfers(model(items));
    });
}
