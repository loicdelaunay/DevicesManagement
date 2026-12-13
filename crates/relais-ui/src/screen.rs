//! Page « Contrôle à distance » : écran du téléphone et gestes.

use std::sync::Arc;

use relais_core::ViewerEvent;
use relais_proto::{GlobalAction, InputEvent, LongPress, Swipe, Tap, input_event};
use slint::{ComponentHandle, Rgba8Pixel, SharedPixelBuffer, SharedString};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::{AppState, AppWindow, Shared, lock, show_toast};

/// Largeur maximale demandée au téléphone et images par seconde.
const MAX_WIDTH: u32 = 720;
const FPS: u32 = 15;

/// Décode une image JPEG en pixels RGBA.
pub fn decode_jpeg(data: &[u8]) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(data, options);
    let pixels = decoder.decode().ok()?;
    let (w, h) = decoder.dimensions()?;
    if pixels.len() != w * h * 4 {
        return None;
    }
    Some(SharedPixelBuffer::clone_from_slice(
        &pixels, w as u32, h as u32,
    ))
}

fn send(shared: &Arc<Shared>, kind: input_event::Kind) {
    if let Some(tx) = lock(&shared.screen_input).as_ref() {
        let _ = tx.try_send(InputEvent { kind: Some(kind) });
    }
}

pub(crate) fn register(ui: &AppWindow, shared: &Arc<Shared>) {
    let app = ui.global::<AppState>();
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
            app.set_screen_active(true);
            app.set_screen_has_frame(false);
            app.set_screen_status(SharedString::new());
            let weak = weak.clone();
            let shared2 = shared.clone();
            shared.runtime.spawn(async move {
                let mut viewer = match client.open_screen(&phone, MAX_WIDTH, FPS).await {
                    Ok(v) => v,
                    Err(e) => {
                        let reason = format!("{e:#}");
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                let app = ui.global::<AppState>();
                                app.set_screen_active(false);
                                app.set_screen_status(
                                    format!("Impossible de démarrer : {reason}").into(),
                                );
                            }
                        });
                        return;
                    }
                };
                *lock(&shared2.screen_input) = viewer.input_sender();
                viewer.stop(); // l'émetteur est désormais détenu par l'interface
                while let Some(event) = viewer.next().await {
                    match event {
                        ViewerEvent::Frame(frame) => {
                            let Some(buffer) = decode_jpeg(&frame.jpeg) else {
                                continue;
                            };
                            let aspect = buffer.width() as f32 / buffer.height().max(1) as f32;
                            let weak = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = weak.upgrade() {
                                    let app = ui.global::<AppState>();
                                    app.set_screen_image(slint::Image::from_rgba8(buffer));
                                    app.set_screen_aspect(aspect);
                                    app.set_screen_has_frame(true);
                                }
                            });
                        }
                        ViewerEvent::Ended(reason) => {
                            *lock(&shared2.screen_input) = None;
                            let weak = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = weak.upgrade() {
                                    let app = ui.global::<AppState>();
                                    app.set_screen_active(false);
                                    app.set_screen_has_frame(false);
                                    app.set_screen_status(
                                        reason
                                            .unwrap_or_else(|| "Session terminée.".to_owned())
                                            .into(),
                                    );
                                }
                            });
                            break;
                        }
                    }
                }
            });
        });
    }
    {
        let weak = ui.as_weak();
        let shared = shared.clone();
        app.on_screen_stop(move || {
            // Fermer l'émetteur termine la session des deux côtés.
            *lock(&shared.screen_input) = None;
            if let Some(ui) = weak.upgrade() {
                let app = ui.global::<AppState>();
                app.set_screen_active(false);
                app.set_screen_has_frame(false);
                app.set_screen_status("Session terminée.".into());
            }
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
    #[test]
    fn rejects_garbage() {
        assert!(super::decode_jpeg(b"pas une image").is_none());
    }
}
