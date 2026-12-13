//! Écran de test animé pour simuler un téléphone en contrôle à distance.
//!
//! Chaque session reçoit des images JPEG (360 × 780) : barre d'état, carte qui
//! défile, et un rond à l'endroit du dernier appui reçu.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jpeg_encoder::{ColorType, Encoder};
use relais_core::{Client, ClientEvent};
use relais_proto::{ScreenFrame, input_event, now_ms};
use tokio::task::JoinHandle;

const W: usize = 360;
const H: usize = 780;

/// Dernier point touché (coordonnées normalisées), partagé avec la tâche d'images.
type LastTouch = Arc<Mutex<Option<(f32, f32)>>>;

#[derive(Default)]
pub struct Screens {
    sessions: HashMap<String, (JoinHandle<()>, LastTouch)>,
}

impl Screens {
    pub fn handle(&mut self, client: &Arc<Client>, event: &ClientEvent) {
        match event {
            ClientEvent::ScreenRequested {
                session_id, fps, ..
            } => {
                let marker = Arc::new(Mutex::new(None));
                let task = tokio::spawn(stream(
                    client.clone(),
                    session_id.clone(),
                    (*fps).clamp(1, 30),
                    marker.clone(),
                ));
                self.sessions.insert(session_id.clone(), (task, marker));
            }
            ClientEvent::ScreenInput { session_id, input } => {
                if let Some((_, marker)) = self.sessions.get(session_id) {
                    let point = match &input.kind {
                        Some(input_event::Kind::Tap(t)) => Some((t.x, t.y)),
                        Some(input_event::Kind::LongPress(t)) => Some((t.x, t.y)),
                        Some(input_event::Kind::Swipe(s)) => Some((s.x2, s.y2)),
                        _ => None,
                    };
                    if point.is_some() {
                        *marker.lock().unwrap() = point;
                    }
                }
            }
            ClientEvent::ScreenStopped { session_id } => {
                if let Some((task, _)) = self.sessions.remove(session_id) {
                    task.abort();
                }
            }
            _ => {}
        }
    }
}

async fn stream(
    client: Arc<Client>,
    session: String,
    fps: u32,
    marker: Arc<Mutex<Option<(f32, f32)>>>,
) {
    let mut interval = tokio::time::interval(Duration::from_millis(1000 / u64::from(fps)));
    let mut tick = 0usize;
    loop {
        interval.tick().await;
        let point = *marker.lock().unwrap();
        let jpeg = render(tick, point);
        let frame = ScreenFrame {
            jpeg,
            width: W as u32,
            height: H as u32,
            timestamp_ms: now_ms(),
        };
        if !client.push_screen_frame(&session, frame) {
            return;
        }
        tick += 1;
    }
}

fn render(tick: usize, marker: Option<(f32, f32)>) -> Vec<u8> {
    let mut px = vec![0u8; W * H * 3];
    let mut put = |x: usize, y: usize, c: [u8; 3]| {
        if x < W && y < H {
            let i = (y * W + x) * 3;
            px[i..i + 3].copy_from_slice(&c);
        }
    };
    // Fond dégradé, barre d'état, barre de navigation.
    for y in 0..H {
        for x in 0..W {
            let t = y as f32 / H as f32;
            let c = if y < 36 {
                [27, 58, 107]
            } else if y > H - 48 {
                [230, 232, 240]
            } else {
                [(216.0 - 40.0 * t) as u8, (226.0 - 30.0 * t) as u8, 255]
            };
            put(x, y, c);
        }
    }
    // Cartes qui défilent (comme une liste).
    let offset = ((tick * 4) % 120) as isize;
    for card in 0..8isize {
        let top = 60 + card * 120 - offset;
        let rows =
            |from: isize, to: isize| (from.max(40)..to.min(H as isize - 56)).map(|y| y as usize);
        for y in rows(top, top + 96) {
            for x in 20..W - 20 {
                put(x, y, [255, 255, 255]);
            }
        }
        for y in rows(top + 20, top + 36) {
            for x in 40..(100 + card as usize * 20) {
                put(x, y, [68, 94, 145]);
            }
        }
    }
    // Dernier appui reçu.
    if let Some((mx, my)) = marker {
        let (cx, cy) = ((mx * W as f32) as isize, (my * H as f32) as isize);
        for dy in -18isize..=18 {
            for dx in -18isize..=18 {
                let d2 = dx * dx + dy * dy;
                if (196..=324).contains(&d2) {
                    let (x, y) = (cx + dx, cy + dy);
                    if x >= 0 && y >= 0 {
                        put(x as usize, y as usize, [186, 26, 26]);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    let encoder = Encoder::new(&mut out, 70);
    encoder
        .encode(&px, W as u16, H as u16, ColorType::Rgb)
        .expect("encodage JPEG");
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_a_jpeg() {
        for tick in 0..40 {
            let jpeg = super::render(tick, Some((0.5, 0.5)));
            assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
        }
    }
}
