//! Page « Contrôle à distance » : écran du téléphone, gestes, réglages du flux.
//!
//! Le téléphone envoie un flux vidéo AV1 ou H.264 (encodé par sa puce), ou des
//! images JPEG s'il ne sait pas faire mieux. Un fil dédié décode chaque image,
//! mais ne convertit en pixels et n'affiche que la plus récente d'un lot : la
//! latence n'augmente pas si l'interface prend du retard. Un ping par seconde
//! mesure l'aller-retour.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use relais_core::{Client, ViewerEvent};
use relais_proto::{
    GlobalAction, InputEvent, LongPress, ScreenFrame, StreamSettings, Swipe, Tap, Touch,
    TouchAction, codec, input_event,
};
use slint::{ComponentHandle, SharedString};

use crate::video::{Decoder, NeedKeyframe, Picture, supported_codecs};
use crate::{AppState, AppWindow, Shared, lock, show_toast};

/// Choix proposés (indices de la page Contrôle et des préférences) :
/// définition (petit côté, en pixels ; la dernière = native), images par
/// seconde, débit vidéo (kbit/s) et qualité JPEG équivalente, retard toléré.
const RESOLUTIONS: [u32; 3] = [720, 1080, 4096];
const FRAME_RATES: [u32; 3] = [30, 60, 120];
const BITRATES_KBPS: [u32; 4] = [4_000, 8_000, 16_000, 32_000];
const JPEG_QUALITIES: [u32; 4] = [50, 65, 80, 90];
const LATENCIES_MS: [u32; 3] = [40, 120, 400];

/// Mode jeu : intervalle minimal entre deux déplacements du doigt envoyés.
const TOUCH_MOVE_INTERVAL: Duration = Duration::from_millis(15);
/// Intervalle minimal entre deux demandes d'image clé après une erreur.
const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(250);

fn pick<const N: usize>(values: &[u32; N], index: i32) -> u32 {
    values[index.clamp(0, N as i32 - 1) as usize]
}

/// Réglages correspondant aux choix de l'interface.
pub(crate) fn settings_for(
    resolution: i32,
    fps: i32,
    bitrate: i32,
    latency: i32,
) -> StreamSettings {
    StreamSettings {
        max_width: pick(&RESOLUTIONS, resolution),
        fps: pick(&FRAME_RATES, fps),
        quality: pick(&JPEG_QUALITIES, bitrate),
        bitrate_kbps: pick(&BITRATES_KBPS, bitrate),
        latency_ms: pick(&LATENCIES_MS, latency),
    }
}

/// Formats demandés : 0 = automatique (le meilleur que le téléphone sait
/// encoder), 1 = H.264 (si l'AV1 pose problème sur un modèle).
pub(crate) fn codecs_for(choice: i32) -> Vec<&'static str> {
    supported_codecs()
        .iter()
        .copied()
        .filter(|c| choice == 0 || *c != codec::AV1)
        .collect()
}

/// Mode jeu : limite les déplacements envoyés (le doigt levé envoie la dernière position).
#[derive(Default)]
pub(crate) struct TouchThrottle {
    last_move: Option<Instant>,
}

fn send(shared: &Arc<Shared>, kind: input_event::Kind) {
    if let Some(control) = lock(&shared.screen_control).as_ref() {
        control.send_input(InputEvent { kind: Some(kind) });
    }
}

/// Statistiques affichées sous l'écran : format, définition, images par
/// seconde, débit, latence.
#[derive(Default)]
struct Stats {
    since: Option<Instant>,
    frames: u32,
    bytes: u64,
    latency_ms: Option<u32>,
    codec: String,
    size: (u32, u32),
}

impl Stats {
    fn frame(&mut self, frame: &ScreenFrame) {
        self.since.get_or_insert_with(Instant::now);
        self.frames += 1;
        self.bytes += frame.data.len() as u64;
        codec::of(frame).clone_into(&mut self.codec);
        self.size = (frame.width, frame.height);
    }

    /// Texte des statistiques une fois par seconde (`None` entre-temps).
    fn report(&mut self) -> Option<String> {
        let since = *self.since.get_or_insert_with(Instant::now);
        let elapsed = since.elapsed().as_secs_f64();
        if elapsed < 1.0 {
            return None;
        }
        let fps = f64::from(self.frames) / elapsed;
        let mbits = self.bytes as f64 * 8.0 / elapsed / 1_000_000.0;
        self.since = Some(Instant::now());
        self.frames = 0;
        self.bytes = 0;
        // Espaces insécables et « gluon » après la barre oblique : une valeur
        // n'est jamais coupée en fin de ligne (« 60 i/s » reste entier).
        let mut parts = Vec::new();
        if !self.codec.is_empty() {
            parts.push(codec::label(&self.codec).to_owned());
        }
        if self.size.0 > 0 {
            parts.push(format!("{}×{}", self.size.0, self.size.1));
        }
        parts.push(format!("{fps:.0}\u{a0}i/\u{2060}s"));
        parts.push(format!("{mbits:.1}\u{a0}Mbit/\u{2060}s").replace('.', ","));
        if let Some(ms) = self.latency_ms {
            parts.push(format!("latence\u{a0}{ms}\u{a0}ms"));
        }
        Some(parts.join(" · "))
    }
}

/// Dernière image décodée en attente d'affichage : une seule mise à jour de
/// l'interface à la fois, une image plus récente remplace celle en attente.
#[derive(Default)]
struct PendingFrame {
    image: Mutex<Option<(Picture, f32)>>,
    scheduled: AtomicBool,
}

/// `aspect` : proportions de l'image source (l'image affichée, réduite, peut
/// s'en écarter d'un pixel d'arrondi).
fn show_frame(
    weak: &slint::Weak<AppWindow>,
    pending: &Arc<PendingFrame>,
    picture: Picture,
    aspect: f32,
) {
    *lock(&pending.image) = Some((picture, aspect));
    if pending.scheduled.swap(true, Ordering::AcqRel) {
        return; // mise à jour déjà prévue : elle prendra cette image
    }
    let weak = weak.clone();
    let pending = pending.clone();
    let _ = slint::invoke_from_event_loop(move || {
        pending.scheduled.store(false, Ordering::Release);
        let Some((picture, aspect)) = lock(&pending.image).take() else {
            return;
        };
        if let Some(ui) = weak.upgrade() {
            let app = ui.global::<AppState>();
            app.set_screen_image(slint::Image::from_rgba8(picture));
            app.set_screen_aspect(aspect);
            app.set_screen_has_frame(true);
        }
    });
}

fn set_ui(weak: &slint::Weak<AppWindow>, f: impl FnOnce(&AppState<'_>) + Send + 'static) {
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            f(&ui.global::<AppState>());
        }
    });
}

/// Session complète, sur un fil dédié (le décodage ne bloque ni l'interface
/// ni le réseau).
fn run_session(
    weak: slint::Weak<AppWindow>,
    shared: Arc<Shared>,
    client: Arc<Client>,
    phone: String,
    settings: StreamSettings,
    codecs: Vec<&'static str>,
) {
    let runtime = shared.runtime.clone();
    let mut viewer = match runtime.block_on(client.open_screen(&phone, settings, &codecs)) {
        Ok(v) => v,
        Err(e) => {
            let reason = format!("{e:#}");
            set_ui(&weak, move |app| {
                app.set_screen_active(false);
                app.set_screen_status(format!("Impossible de démarrer : {reason}").into());
            });
            return;
        }
    };
    let control = viewer.control().map(|c| {
        let weak = c.downgrade();
        *lock(&shared.screen_control) = Some(c);
        weak
    });
    viewer.stop(); // la commande est désormais détenue par l'interface
    if let Some(control) = control.clone() {
        // Mesure de la latence, une fois par seconde, tant que la session dure.
        runtime.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                match control.upgrade() {
                    Some(c) if c.ping() => {}
                    _ => break,
                }
            }
        });
    }
    let pending = Arc::new(PendingFrame::default());
    let mut decoder = Decoder::default();
    let mut stats = Stats::default();
    let mut last_request: Option<Instant> = None;
    let mut ended: Option<Option<String>> = None;
    let mut batch: Vec<ScreenFrame> = Vec::new();
    let mut shown_size = (0, 0);
    while ended.is_none() {
        let Some(mut event) = runtime.block_on(viewer.next()) else {
            break;
        };
        // Images déjà arrivées : toutes décodées, seule la dernière affichée.
        batch.clear();
        loop {
            match event {
                ViewerEvent::Frame(frame) => {
                    stats.frame(&frame);
                    batch.push(frame);
                }
                ViewerEvent::Latency(ms) => stats.latency_ms = Some(ms),
                ViewerEvent::Path { direct } => {
                    set_ui(&weak, move |app| app.set_screen_direct(direct));
                }
                ViewerEvent::Ended(reason) => {
                    ended = Some(reason);
                    break;
                }
            }
            match viewer.try_next() {
                Some(next) => event = next,
                None => break,
            }
        }
        let mut latest = None;
        let count = batch.len();
        // Taille d'affichage actuelle : l'image y est réduite au décodage.
        let fit = *lock(&shared.screen_view);
        for (i, frame) in batch.iter().enumerate() {
            match decoder.decode(frame, (i + 1 == count).then_some(fit)) {
                Ok(Some(picture)) => {
                    let (w, h) = if frame.width > 0 && frame.height > 0 {
                        (frame.width, frame.height)
                    } else {
                        (picture.width(), picture.height())
                    };
                    latest = Some((picture, w as f32 / h.max(1) as f32));
                }
                Ok(None) => {}
                Err(NeedKeyframe(reason)) => {
                    tracing::debug!("écran : {reason}, image clé demandée");
                    let now = Instant::now();
                    if last_request.is_none_or(|t| now - t >= KEYFRAME_REQUEST_INTERVAL) {
                        last_request = Some(now);
                        if let Some(c) = control.as_ref().and_then(|c| c.upgrade()) {
                            c.request_keyframe();
                        }
                    }
                }
            }
        }
        if let Some((picture, aspect)) = latest {
            if shown_size != (picture.width(), picture.height()) {
                shown_size = (picture.width(), picture.height());
                tracing::debug!(
                    "écran : images affichées en {}×{} (zone {}×{})",
                    picture.width(),
                    picture.height(),
                    fit.0,
                    fit.1
                );
            }
            show_frame(&weak, &pending, picture, aspect);
        }
        if let Some(text) = stats.report() {
            set_ui(&weak, move |app| app.set_screen_stats(text.into()));
        }
    }
    // Fin de session : ne libère la commande que si c'est bien celle de cette session.
    {
        let mut current = lock(&shared.screen_control);
        let mine = control.as_ref().and_then(|w| w.upgrade());
        if let (Some(cur), Some(mine)) = (current.as_ref(), mine.as_ref())
            && cur.same_session(mine)
        {
            *current = None;
        }
    }
    let reason = ended.flatten();
    set_ui(&weak, move |app| {
        app.set_screen_active(false);
        app.set_screen_has_frame(false);
        app.set_screen_stats(SharedString::new());
        app.set_screen_status(
            reason
                .unwrap_or_else(|| "Session terminée.".to_owned())
                .into(),
        );
    });
}

pub(crate) fn register(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
    {
        let prefs = lock(&shared.prefs);
        app.set_screen_resolution(prefs.screen_resolution);
        app.set_screen_fps(prefs.screen_fps);
        app.set_screen_bitrate(prefs.screen_bitrate);
        app.set_screen_latency(prefs.screen_latency);
        app.set_screen_codec(prefs.screen_codec);
        app.set_screen_game_mode(prefs.screen_game_mode);
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_screen_start(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(client) = shared.client() else {
                return;
            };
            let app = ui.global::<AppState>();
            let phone = app.get_phone_id().to_string();
            if phone.is_empty() {
                show_toast(&ui, "Aucun téléphone appairé.");
                return;
            }
            let (settings, codecs) = {
                let prefs = lock(&shared.prefs);
                (
                    settings_for(
                        prefs.screen_resolution,
                        prefs.screen_fps,
                        prefs.screen_bitrate,
                        prefs.screen_latency,
                    ),
                    codecs_for(prefs.screen_codec),
                )
            };
            app.set_screen_active(true);
            app.set_screen_has_frame(false);
            app.set_screen_direct(false);
            app.set_screen_status(SharedString::new());
            app.set_screen_stats(SharedString::new());
            let weak = weak.clone();
            let shared = shared.clone();
            let started = std::thread::Builder::new()
                .name("relais-ecran".into())
                .spawn(move || run_session(weak, shared, client, phone, settings, codecs));
            if started.is_err() {
                app.set_screen_active(false);
                app.set_screen_status("Impossible de démarrer la session.".into());
            }
        });
    }
    {
        // Taille affichée de l'écran du téléphone, en pixels physiques.
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_screen_view_size(move |width, height| {
            let scale = weak.upgrade().map_or(1.0, |ui| ui.window().scale_factor());
            let physical = |v: f32| (v * scale).round().max(0.0) as u32;
            *lock(&shared.screen_view) = (physical(width), physical(height));
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_screen_stop(move || {
            // Détruire la commande termine la session des deux côtés.
            *lock(&shared.screen_control) = None;
            if let Some(ui) = weak.upgrade() {
                let app = ui.global::<AppState>();
                app.set_screen_active(false);
                app.set_screen_has_frame(false);
                app.set_screen_stats(SharedString::new());
                app.set_screen_status("Session terminée.".into());
            }
        });
    }
    {
        // Définition, images par seconde, débit, latence : enregistrés, et
        // appliqués tout de suite si une session est en cours.
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_screen_set_image(move |resolution, fps, bitrate, latency| {
            {
                let mut prefs = lock(&shared.prefs);
                prefs.screen_resolution = resolution;
                prefs.screen_fps = fps;
                prefs.screen_bitrate = bitrate;
                prefs.screen_latency = latency;
                prefs.save(&shared.profile);
            }
            if let Some(control) = lock(&shared.screen_control).as_ref() {
                control.set_settings(settings_for(resolution, fps, bitrate, latency));
            }
            if let Some(ui) = weak.upgrade() {
                let app = ui.global::<AppState>();
                app.set_screen_resolution(resolution);
                app.set_screen_fps(fps);
                app.set_screen_bitrate(bitrate);
                app.set_screen_latency(latency);
            }
        });
    }
    {
        // Format : pris en compte à la prochaine session.
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_screen_set_codec(move |choice| {
            {
                let mut prefs = lock(&shared.prefs);
                prefs.screen_codec = choice;
                prefs.save(&shared.profile);
            }
            if let Some(ui) = weak.upgrade() {
                ui.global::<AppState>().set_screen_codec(choice);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_screen_set_game_mode(move |enabled| {
            {
                let mut prefs = lock(&shared.prefs);
                prefs.screen_game_mode = enabled;
                prefs.save(&shared.profile);
            }
            if let Some(ui) = weak.upgrade() {
                ui.global::<AppState>().set_screen_game_mode(enabled);
            }
        });
    }
    {
        let shared = shared.clone();
        app.on_screen_touch(move |action, x, y| {
            let action = match action {
                0 => TouchAction::TouchDown,
                1 => TouchAction::TouchMove,
                _ => TouchAction::TouchUp,
            };
            if action == TouchAction::TouchMove {
                let mut throttle = lock(&shared.screen_touch);
                let now = Instant::now();
                if throttle
                    .last_move
                    .is_some_and(|t| now.duration_since(t) < TOUCH_MOVE_INTERVAL)
                {
                    return; // le doigt levé enverra de toute façon la dernière position
                }
                throttle.last_move = Some(now);
            }
            send(
                &shared,
                input_event::Kind::Touch(Touch {
                    action: action as i32,
                    x: x.clamp(0.0, 1.0),
                    y: y.clamp(0.0, 1.0),
                }),
            );
        });
    }
    {
        let shared = shared.clone();
        app.on_screen_tap(move |x, y| send(&shared, input_event::Kind::Tap(Tap { x, y })));
    }
    {
        let shared = shared.clone();
        app.on_screen_long_press(move |x, y| {
            send(&shared, input_event::Kind::LongPress(LongPress { x, y }))
        });
    }
    {
        let shared = shared.clone();
        app.on_screen_swipe(move |x1, y1, x2, y2, duration| {
            send(
                &shared,
                input_event::Kind::Swipe(Swipe {
                    x1,
                    y1,
                    x2,
                    y2,
                    duration_ms: duration.max(50) as u32,
                }),
            )
        });
    }
    {
        let shared = shared.clone();
        app.on_screen_action(move |action| {
            let action = match action.as_str() {
                "back" => GlobalAction::Back,
                "home" => GlobalAction::Home,
                "recents" => GlobalAction::Recents,
                "notifications" => GlobalAction::Notifications,
                "lock" => GlobalAction::LockScreen,
                _ => return,
            };
            send(&shared, input_event::Kind::Global(action as i32));
        });
    }
    {
        let shared = shared.clone();
        app.on_screen_text(move |text| send(&shared, input_event::Kind::Text(text.to_string())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_choices() {
        let s = settings_for(1, 1, 0, 0);
        assert_eq!(
            (s.max_width, s.fps, s.bitrate_kbps, s.quality, s.latency_ms),
            (1080, 60, 4_000, 50, 40)
        );
        // Indices hors limites : bornés.
        let s = settings_for(-3, 9, 7, 9);
        assert_eq!(
            (s.max_width, s.fps, s.bitrate_kbps, s.latency_ms),
            (720, 120, 32_000, 400)
        );
    }

    #[test]
    fn codec_choices() {
        let auto = codecs_for(0);
        assert_eq!(auto.last(), Some(&codec::JPEG));
        assert!(!codecs_for(1).contains(&codec::AV1));
        #[cfg(all(feature = "video", target_arch = "x86_64"))]
        {
            assert_eq!(auto, [codec::AV1, codec::H264, codec::JPEG]);
            assert_eq!(codecs_for(1), [codec::H264, codec::JPEG]);
        }
    }

    #[test]
    fn stats_report_once_per_second() {
        let mut stats = Stats {
            since: Some(Instant::now() - Duration::from_secs(2)),
            ..Default::default()
        };
        let frame = ScreenFrame {
            data: vec![0; 50_000],
            width: 1080,
            height: 2400,
            codec: codec::AV1.into(),
            ..Default::default()
        };
        for _ in 0..60 {
            stats.frame(&frame);
        }
        stats.latency_ms = Some(42);
        let text = stats
            .report()
            .unwrap()
            .replace('\u{a0}', " ")
            .replace('\u{2060}', "");
        assert_eq!(
            text,
            "AV1 · 1080×2400 · 30 i/s · 12,0 Mbit/s · latence 42 ms"
        );
        assert!(stats.report().is_none());
    }
}
