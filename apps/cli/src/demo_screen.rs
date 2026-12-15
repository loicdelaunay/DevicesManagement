//! Écran de test animé pour simuler un téléphone en contrôle à distance.
//!
//! Comme un vrai téléphone, il envoie le meilleur format que le spectateur sait
//! décoder : vidéo AV1 (rav1e) ou H.264 (OpenH264), sinon images JPEG. Barre
//! d'état, cartes qui défilent, et un rond à l'endroit du dernier appui reçu.
//! La définition suit le réglage du spectateur (petit côté de 360 à 1080 px).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use jpeg_encoder::{ColorType, Encoder as JpegEncoder};
use openh264::encoder::{
    BitRate, Encoder as H264Encoder, EncoderConfig, FrameRate, FrameType, RateControlMode,
    UsageType,
};
use openh264::formats::{RgbSliceU8, YUVBuffer, YUVSource};
use relais_core::{Client, ClientEvent, FramePush};
use relais_proto::{ScreenFrame, StreamSettings, codec, input_event, now_ms};

/// Réglages de la session, modifiables par le spectateur.
#[derive(Clone, Copy, PartialEq)]
struct Params {
    /// Petit côté de l'image.
    short_side: u32,
    fps: u32,
    bitrate_kbps: u32,
    jpeg_quality: u8,
}

/// État partagé avec le fil d'images.
pub struct Live {
    marker: Mutex<Option<(f32, f32)>>,
    params: Mutex<Params>,
    stop: AtomicBool,
}

#[derive(Default)]
pub struct Screens {
    pub sessions: HashMap<String, Arc<Live>>,
    /// Formats que ce faux téléphone accepte de produire (tous si `None`).
    pub codecs: Option<Vec<String>>,
}

fn apply(params: &mut Params, settings: &StreamSettings) {
    if settings.max_width > 0 {
        params.short_side = settings.max_width.clamp(360, 1080);
    }
    if settings.fps > 0 {
        params.fps = settings.fps.clamp(1, 120);
    }
    if settings.bitrate_kbps > 0 {
        params.bitrate_kbps = settings.bitrate_kbps.clamp(250, 100_000);
    }
    if settings.quality > 0 {
        params.jpeg_quality = settings.quality.clamp(10, 95) as u8;
    }
}

impl Screens {
    pub fn handle(&mut self, client: &Arc<Client>, event: &ClientEvent) {
        match event {
            ClientEvent::ScreenRequested {
                session_id,
                settings,
                codecs,
                ..
            } => {
                let mut params = Params {
                    short_side: 360,
                    fps: 30,
                    bitrate_kbps: 4_000,
                    jpeg_quality: 70,
                };
                apply(&mut params, settings);
                // Premier format demandé que ce téléphone sait produire.
                let format = codecs
                    .iter()
                    .find(|c| {
                        [codec::AV1, codec::H264, codec::JPEG].contains(&c.as_str())
                            && self
                                .codecs
                                .as_ref()
                                .is_none_or(|allowed| allowed.contains(c))
                    })
                    .cloned()
                    .unwrap_or_else(|| codec::JPEG.to_owned());
                println!("[écran] format choisi : {}", codec::label(&format));
                let live = Arc::new(Live {
                    marker: Mutex::new(None),
                    params: Mutex::new(params),
                    stop: AtomicBool::new(false),
                });
                let (client, session, shared) = (client.clone(), session_id.clone(), live.clone());
                let started =
                    std::thread::Builder::new()
                        .name("demo-ecran".into())
                        .spawn(move || {
                            if let Err(e) = stream(&client, &session, &shared, &format) {
                                eprintln!("[écran] {e:#}");
                                client.reject_screen(&session, &format!("{e:#}"));
                            }
                        });
                if started.is_ok() {
                    self.sessions.insert(session_id.clone(), live);
                }
            }
            ClientEvent::ScreenSettings {
                session_id,
                settings,
            } => {
                if let Some(live) = self.sessions.get(session_id) {
                    apply(&mut live.params.lock().unwrap(), settings);
                }
            }
            ClientEvent::ScreenInput { session_id, input } => {
                if let Some(live) = self.sessions.get(session_id) {
                    let point = match &input.kind {
                        Some(input_event::Kind::Tap(t)) => Some((t.x, t.y)),
                        Some(input_event::Kind::LongPress(t)) => Some((t.x, t.y)),
                        Some(input_event::Kind::Swipe(s)) => Some((s.x2, s.y2)),
                        Some(input_event::Kind::Touch(t)) => Some((t.x, t.y)),
                        _ => None,
                    };
                    if point.is_some() {
                        *live.marker.lock().unwrap() = point;
                    }
                }
            }
            ClientEvent::ScreenStopped { session_id } => {
                if let Some(live) = self.sessions.remove(session_id) {
                    live.stop.store(true, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
}

/// Encodeur en cours (recréé quand la définition ou le débit changent).
enum Encoder {
    Jpeg(u8),
    H264(Box<H264Encoder>),
    Av1(Box<rav1e::Context<u8>>),
}

impl Encoder {
    fn new(format: &str, (w, h): (usize, usize), params: &Params) -> Result<Encoder> {
        Ok(match format {
            codec::H264 => {
                let config = EncoderConfig::new()
                    .usage_type(UsageType::ScreenContentRealTime)
                    .rate_control_mode(RateControlMode::Bitrate)
                    .bitrate(BitRate::from_bps(params.bitrate_kbps * 1000))
                    .max_frame_rate(FrameRate::from_hz(params.fps as f32))
                    .adaptive_quantization(false)
                    .background_detection(false)
                    .skip_frames(true);
                let api = openh264::OpenH264API::from_source();
                Encoder::H264(Box::new(
                    H264Encoder::with_api_config(api, config).context("encodeur H.264")?,
                ))
            }
            codec::AV1 => {
                // Le moins d'images en attente possible (rav1e en garde tout de
                // même 4 : acceptable pour ce simulateur).
                let mut speed = rav1e::config::SpeedSettings::from_preset(10);
                speed.rdo_lookahead_frames = 1;
                speed.scene_detection_mode = rav1e::prelude::SceneDetectionSpeed::None;
                let enc = rav1e::config::EncoderConfig {
                    width: w,
                    height: h,
                    time_base: rav1e::data::Rational::new(1, u64::from(params.fps)),
                    bitrate: (params.bitrate_kbps * 1000) as i32,
                    low_latency: true,
                    min_key_frame_interval: 0,
                    max_key_frame_interval: 600,
                    speed_settings: speed,
                    ..Default::default()
                };
                let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
                let ctx = rav1e::Config::new()
                    .with_encoder_config(enc)
                    .with_threads(threads)
                    .new_context()
                    .map_err(|e| anyhow::anyhow!("encodeur AV1 : {e}"))?;
                Encoder::Av1(Box::new(ctx))
            }
            _ => Encoder::Jpeg(params.jpeg_quality),
        })
    }

    /// Encode une image RGB ; renvoie les données et si c'est une image clé.
    fn encode(
        &mut self,
        rgb: &[u8],
        (w, h): (usize, usize),
        force_key: bool,
    ) -> Result<Option<(Vec<u8>, bool)>> {
        match self {
            Encoder::Jpeg(quality) => {
                let mut out = Vec::new();
                JpegEncoder::new(&mut out, *quality)
                    .encode(rgb, w as u16, h as u16, ColorType::Rgb)
                    .context("encodage JPEG")?;
                Ok(Some((out, true)))
            }
            Encoder::H264(encoder) => {
                if force_key {
                    encoder.force_intra_frame();
                }
                let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(rgb, (w, h)));
                let stream = encoder.encode(&yuv).context("encodage H.264")?;
                let key = matches!(stream.frame_type(), FrameType::IDR | FrameType::I);
                let data = stream.to_vec();
                Ok((!data.is_empty()).then_some((data, key)))
            }
            Encoder::Av1(ctx) => {
                let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(rgb, (w, h)));
                let mut frame = ctx.new_frame();
                let cw = w.div_ceil(2);
                frame.planes[0].copy_from_raw_u8(yuv.y(), w, 1);
                frame.planes[1].copy_from_raw_u8(yuv.u(), cw, 1);
                frame.planes[2].copy_from_raw_u8(yuv.v(), cw, 1);
                let params = rav1e::prelude::FrameParameters {
                    frame_type_override: if force_key {
                        rav1e::prelude::FrameTypeOverride::Key
                    } else {
                        rav1e::prelude::FrameTypeOverride::No
                    },
                    ..Default::default()
                };
                ctx.send_frame((frame, params))
                    .map_err(|e| anyhow::anyhow!("encodage AV1 : {e}"))?;
                let mut out: Option<(Vec<u8>, bool)> = None;
                loop {
                    match ctx.receive_packet() {
                        Ok(packet) => {
                            let key = packet.frame_type == rav1e::prelude::FrameType::KEY;
                            let entry = out.get_or_insert_with(|| (Vec::new(), false));
                            entry.0.extend_from_slice(&packet.data);
                            entry.1 |= key;
                        }
                        Err(rav1e::EncoderStatus::Encoded) => continue,
                        Err(rav1e::EncoderStatus::NeedMoreData) => break,
                        Err(e) => return Err(anyhow::anyhow!("encodage AV1 : {e}")),
                    }
                }
                Ok(out)
            }
        }
    }
}

/// Dimensions de l'image pour un petit côté donné (multiples de 8, proportions
/// d'un téléphone : 360 × 780).
fn frame_size(short_side: u32) -> (usize, usize) {
    let w = (short_side as usize).clamp(64, 1080) / 8 * 8;
    (w, (w * 780 / 360) / 8 * 8)
}

fn stream(client: &Client, session: &str, live: &Live, format: &str) -> Result<()> {
    let mut params = *live.params.lock().unwrap();
    let mut size = frame_size(params.short_side);
    let mut encoder = Encoder::new(format, size, &params)?;
    let mut force_key = true;
    let mut tick = 0usize;
    let mut next = Instant::now();
    while !live.stop.load(Ordering::Relaxed) {
        let current = *live.params.lock().unwrap();
        if current != params {
            params = current;
            size = frame_size(params.short_side);
            encoder = Encoder::new(format, size, &params)?;
            force_key = true;
        }
        next += Duration::from_secs_f64(1.0 / f64::from(params.fps.max(1)));
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now; // en retard : pas de rattrapage en rafale
        }
        let marker = *live.marker.lock().unwrap();
        let rgb = render(tick, marker, size);
        tick += 1;
        let Some((data, keyframe)) = encoder.encode(&rgb, size, force_key)? else {
            continue;
        };
        force_key = false;
        let frame = ScreenFrame {
            data,
            width: size.0 as u32,
            height: size.1 as u32,
            timestamp_ms: now_ms(),
            codec: format.to_owned(),
            keyframe,
            seq: 0,
        };
        match client.push_screen_frame(session, frame) {
            FramePush::Closed => return Ok(()),
            FramePush::KeyframeNeeded => force_key = true,
            FramePush::Sent | FramePush::Dropped => {}
        }
    }
    Ok(())
}

/// Image RGB animée de `w × h` pixels.
fn render(tick: usize, marker: Option<(f32, f32)>, (w, h): (usize, usize)) -> Vec<u8> {
    let mut px = vec![0u8; w * h * 3];
    let s = |v: usize| v * w / 360; // échelle par rapport à 360 px de large
    let mut fill = |x0: usize, y0: usize, x1: usize, y1: usize, c: [u8; 3]| {
        for y in y0.min(h)..y1.min(h) {
            for x in x0.min(w)..x1.min(w) {
                let i = (y * w + x) * 3;
                px[i..i + 3].copy_from_slice(&c);
            }
        }
    };
    // Fond dégradé, barre d'état, barre de navigation.
    for y in 0..h {
        let t = y as f32 / h as f32;
        fill(
            0,
            y,
            w,
            y + 1,
            [(216.0 - 40.0 * t) as u8, (226.0 - 30.0 * t) as u8, 255],
        );
    }
    fill(0, 0, w, s(36), [27, 58, 107]);
    fill(0, h - s(48), w, h, [230, 232, 240]);
    // Cartes qui défilent (comme une liste).
    let offset = s((tick * 4) % 120) as isize;
    let (top_limit, bottom_limit) = (s(40) as isize, (h - s(56)) as isize);
    for card in 0..9isize {
        let top = s(60) as isize + card * s(120) as isize - offset;
        let clip = |a: isize, b: isize| {
            (
                a.max(top_limit).max(0) as usize,
                b.min(bottom_limit).max(0) as usize,
            )
        };
        let (y0, y1) = clip(top, top + s(96) as isize);
        fill(s(20), y0, w - s(20), y1, [255, 255, 255]);
        let (y0, y1) = clip(top + s(20) as isize, top + s(36) as isize);
        fill(s(40), y0, s(100 + card as usize * 20), y1, [68, 94, 145]);
    }
    // Dernier appui reçu.
    if let Some((mx, my)) = marker {
        let (cx, cy) = ((mx * w as f32) as isize, (my * h as f32) as isize);
        let r = s(18) as isize;
        let inner = (r - s(4) as isize).pow(2);
        for dy in -r..=r {
            for dx in -r..=r {
                let d2 = dx * dx + dy * dy;
                let (x, y) = (cx + dx, cy + dy);
                if d2 >= inner && d2 <= r * r && x >= 0 && y >= 0 {
                    let (x, y) = (x as usize, y as usize);
                    if x < w && y < h {
                        let i = (y * w + x) * 3;
                        px[i..i + 3].copy_from_slice(&[186, 26, 26]);
                    }
                }
            }
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> Params {
        Params {
            short_side: 360,
            fps: 30,
            bitrate_kbps: 2_000,
            jpeg_quality: 70,
        }
    }

    #[test]
    fn sizes_are_multiples_of_eight() {
        assert_eq!(frame_size(360), (360, 776));
        assert_eq!(frame_size(4096), (1080, 2336));
    }

    #[test]
    fn encodes_every_format() {
        let size = frame_size(360);
        for format in [codec::JPEG, codec::H264, codec::AV1] {
            let mut encoder = Encoder::new(format, size, &params()).unwrap();
            let mut keys = 0;
            let mut frames = 0;
            // rav1e garde 4 images d'avance (encodeur logiciel du simulateur ;
            // les encodeurs matériels des téléphones rendent chaque image aussitôt).
            for tick in 0..8 {
                let rgb = render(tick, Some((0.5, 0.5)), size);
                if let Some((data, key)) = encoder.encode(&rgb, size, tick == 0).unwrap() {
                    assert!(!data.is_empty());
                    frames += 1;
                    keys += usize::from(key);
                }
            }
            assert!(frames >= 4, "{format} : {frames} images");
            assert!(keys >= 1, "{format} : aucune image clé");
        }
    }
}
