//! Décodage du flux d'écran : JPEG, et avec la fonction `video` H.264
//! (OpenH264) et AV1 (rav1d, portage Rust de dav1d). Tous trois sont libres ;
//! AV1 est en plus libre de droits.
//!
//! Le décodeur décode toutes les images vidéo (chacune sert de référence aux
//! suivantes) mais ne convertit en pixels que celles qui seront affichées, et
//! directement à la taille d'affichage : l'interface n'a plus à réduire une
//! image de plusieurs millions de pixels à chaque dessin.

use relais_proto::{ScreenFrame, codec};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

pub(crate) type Picture = SharedPixelBuffer<Rgba8Pixel>;

/// Formats que cet appareil sait décoder, du préféré au moins bon. L'AV1
/// n'est préféré que là où son décodeur est optimisé (x86_64) ; ailleurs
/// (Mac à puce Apple), le H.264 décode plus vite.
pub(crate) fn supported_codecs() -> &'static [&'static str] {
    #[cfg(all(feature = "video", target_arch = "x86_64"))]
    {
        &[codec::AV1, codec::H264, codec::JPEG]
    }
    #[cfg(all(feature = "video", not(target_arch = "x86_64")))]
    {
        &[codec::H264, codec::AV1, codec::JPEG]
    }
    #[cfg(not(feature = "video"))]
    {
        &[codec::JPEG]
    }
}

/// Taille de sortie : l'image entière tient dans `fit` (`(0, 0)` : sans
/// limite), proportions conservées, jamais agrandie.
pub(crate) fn output_size((w, h): (usize, usize), fit: (u32, u32)) -> (usize, usize) {
    let (fw, fh) = (fit.0 as usize, fit.1 as usize);
    if fw == 0 || fh == 0 || (w <= fw && h <= fh) {
        return (w, h);
    }
    let scale = (fw as f64 / w as f64).min(fh as f64 / h as f64);
    (
        ((w as f64 * scale).round() as usize).clamp(1, w),
        ((h as f64 * scale).round() as usize).clamp(1, h),
    )
}

/// Intervalles de pixels source couverts par chaque pixel de sortie (réduction
/// par moyenne : un texte reste lisible, sans scintillement).
fn spans(src: usize, dst: usize) -> Vec<(usize, usize)> {
    (0..dst)
        .map(|d| {
            let a = d * src / dst;
            (a, ((d + 1) * src / dst).clamp(a + 1, src))
        })
        .collect()
}

/// Décode une image JPEG en pixels RGBA, réduite pour tenir dans `fit`.
pub fn decode_jpeg(data: &[u8], fit: (u32, u32)) -> Option<Picture> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(data, options);
    let pixels = decoder.decode().ok()?;
    let (w, h) = decoder.dimensions()?;
    if pixels.len() != w * h * 4 {
        return None;
    }
    let (dw, dh) = output_size((w, h), fit);
    if (dw, dh) == (w, h) {
        return Some(SharedPixelBuffer::clone_from_slice(
            &pixels, w as u32, h as u32,
        ));
    }
    let mut out = Picture::new(dw as u32, dh as u32);
    let bytes = out.make_mut_bytes();
    let xs = spans(w, dw);
    for (dy, &(y0, y1)) in spans(h, dh).iter().enumerate() {
        for (dx, &(x0, x1)) in xs.iter().enumerate() {
            let mut sum = [0u32; 4];
            for row in y0..y1 {
                for px in pixels[(row * w + x0) * 4..(row * w + x1) * 4]
                    .as_chunks::<4>()
                    .0
                {
                    for (s, &c) in sum.iter_mut().zip(px) {
                        *s += u32::from(c);
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = (dy * dw + dx) * 4;
            for (b, s) in bytes[o..o + 4].iter_mut().zip(sum) {
                *b = (s / n) as u8;
            }
        }
    }
    Some(out)
}

/// Décodeur d'une session d'écran (le format peut changer en cours de route).
#[derive(Default)]
pub(crate) struct Decoder {
    #[cfg(feature = "video")]
    h264: Option<openh264::decoder::Decoder>,
    #[cfg(feature = "video")]
    av1: Option<av1::Av1Decoder>,
    /// Format en cours, pour repartir de zéro s'il change.
    current: String,
    /// Après une erreur, les images sont ignorées jusqu'à la prochaine image clé.
    waiting_keyframe: bool,
}

/// Le décodeur a perdu le fil : demander une image clé à l'appareil.
#[derive(Debug)]
pub(crate) struct NeedKeyframe(pub String);

impl Decoder {
    /// Décode une image. `render` : la convertir en pixels, réduite pour tenir
    /// dans cette taille (`(0, 0)` : taille réelle) ; `None` pour une image qui
    /// ne sera pas affichée (seule la dernière d'un lot l'est).
    /// `Ok(None)` : rien à afficher.
    pub(crate) fn decode(
        &mut self,
        frame: &ScreenFrame,
        render: Option<(u32, u32)>,
    ) -> Result<Option<Picture>, NeedKeyframe> {
        let format = codec::of(frame);
        if format != self.current {
            self.reset(format);
        }
        if self.waiting_keyframe && !frame.keyframe {
            return Ok(None);
        }
        let result = match format {
            codec::JPEG => {
                let Some(fit) = render else {
                    return Ok(None);
                };
                decode_jpeg(&frame.data, fit)
                    .map(Some)
                    .ok_or_else(|| "image JPEG illisible".to_owned())
            }
            #[cfg(feature = "video")]
            codec::H264 => self.decode_h264(&frame.data, render),
            #[cfg(feature = "video")]
            codec::AV1 => self.decode_av1(&frame.data, render),
            other => Err(format!("format non pris en charge : {other}")),
        };
        match result {
            Ok(picture) => {
                self.waiting_keyframe = false;
                Ok(picture)
            }
            Err(e) => {
                // État de décodage douteux : on repart de la prochaine image clé.
                self.reset(format);
                self.waiting_keyframe = true;
                Err(NeedKeyframe(e))
            }
        }
    }

    fn reset(&mut self, format: &str) {
        self.current = format.to_owned();
        self.waiting_keyframe = format != codec::JPEG;
        #[cfg(feature = "video")]
        {
            self.h264 = None;
            self.av1 = None;
        }
    }

    #[cfg(feature = "video")]
    fn decode_h264(
        &mut self,
        data: &[u8],
        render: Option<(u32, u32)>,
    ) -> Result<Option<Picture>, String> {
        use openh264::formats::YUVSource;

        if self.h264.is_none() {
            self.h264 = Some(openh264::decoder::Decoder::new().map_err(|e| e.to_string())?);
        }
        let decoder = self.h264.as_mut().expect("décodeur créé");
        let Some(yuv) = decoder.decode(data).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let Some(fit) = render else {
            return Ok(None);
        };
        let (w, h) = yuv.dimensions();
        let (dw, dh) = output_size((w, h), fit);
        let mut picture = Picture::new(dw as u32, dh as u32);
        if (dw, dh) == (w, h) {
            // Taille réelle : conversion vectorisée d'OpenH264.
            yuv.write_rgba8(picture.make_mut_bytes());
        } else {
            let (y_stride, c_stride, _) = yuv.strides();
            let planes = Planes {
                y: yuv.y(),
                u: yuv.u(),
                v: yuv.v(),
                y_stride,
                c_stride,
                size: (w, h),
            };
            yuv420_to_rgba(planes, Matrix::BT601, (dw, dh), picture.make_mut_bytes());
        }
        Ok(Some(picture))
    }

    #[cfg(feature = "video")]
    fn decode_av1(
        &mut self,
        data: &[u8],
        render: Option<(u32, u32)>,
    ) -> Result<Option<Picture>, String> {
        if self.av1.is_none() {
            self.av1 = Some(av1::Av1Decoder::new()?);
        }
        self.av1
            .as_mut()
            .expect("décodeur créé")
            .decode(data, render)
    }
}

/// Conversion YUV → RGB : coefficients de luminance et plage des valeurs.
#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "video"), allow(dead_code))]
pub(crate) struct Matrix {
    kr: f64,
    kb: f64,
    /// Plage réduite (16-235) plutôt que complète (0-255).
    limited: bool,
}

#[cfg_attr(not(feature = "video"), allow(dead_code))]
impl Matrix {
    /// Recommandation BT.601 (défaut des encodeurs Android).
    pub(crate) const BT601: Matrix = Matrix {
        kr: 0.299,
        kb: 0.114,
        limited: true,
    };
    /// Recommandation BT.709 (haute définition).
    pub(crate) const BT709: Matrix = Matrix {
        kr: 0.2126,
        kb: 0.0722,
        limited: true,
    };

    pub(crate) fn full_range(self) -> Matrix {
        Matrix {
            limited: false,
            ..self
        }
    }

    /// Décalage et multiplicateur de Y, puis coefficients de V→R, U→G, V→G,
    /// U→B, en virgule fixe sur 14 bits.
    fn fixed(self) -> (i32, i32, [i32; 4]) {
        let kg = 1.0 - self.kr - self.kb;
        let (y_off, y_scale, c_scale) = if self.limited {
            (16, 255.0 / 219.0, 255.0 / 224.0)
        } else {
            (0, 1.0, 1.0)
        };
        let f = |v: f64| (v * c_scale * 16384.0).round() as i32;
        (
            y_off,
            (y_scale * 16384.0_f64).round() as i32,
            [
                f(2.0 * (1.0 - self.kr)),
                f(2.0 * (1.0 - self.kb) * self.kb / kg),
                f(2.0 * (1.0 - self.kr) * self.kr / kg),
                f(2.0 * (1.0 - self.kb)),
            ],
        )
    }
}

/// Image YUV 4:2:0 8 bits : plans et pas (octets par ligne).
#[cfg_attr(not(feature = "video"), allow(dead_code))]
pub(crate) struct Planes<'a> {
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub y_stride: usize,
    pub c_stride: usize,
    pub size: (usize, usize),
}

fn sum(bytes: &[u8]) -> u32 {
    bytes.iter().map(|&b| u32::from(b)).sum()
}

/// Convertit une image YUV 4:2:0 en pixels RGBA de taille `(dw, dh)` (au plus
/// celle de la source) : chaque pixel de sortie est la moyenne de la zone
/// source qu'il couvre.
#[cfg_attr(not(feature = "video"), allow(dead_code))]
pub(crate) fn yuv420_to_rgba(p: Planes<'_>, m: Matrix, (dw, dh): (usize, usize), out: &mut [u8]) {
    let (w, h) = p.size;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (y_off, y_mul, [rv, gu, gv, bu]) = m.fixed();
    let clamp = |v: i32| (v >> 14).clamp(0, 255) as u8;
    let xs = spans(w, dw);
    // Zone de chrominance correspondante (deux fois moins de pixels par côté).
    let cxs: Vec<(usize, usize)> = xs
        .iter()
        .map(|&(a, b)| (a / 2, b.div_ceil(2).clamp(a / 2 + 1, cw)))
        .collect();
    for (dy, &(y0, y1)) in spans(h, dh).iter().enumerate() {
        let (cy0, cy1) = (y0 / 2, y1.div_ceil(2).clamp(y0 / 2 + 1, ch));
        let out_row = &mut out[dy * dw * 4..][..dw * 4];
        for ((px, &(x0, x1)), &(cx0, cx1)) in
            out_row.as_chunks_mut::<4>().0.iter_mut().zip(&xs).zip(&cxs)
        {
            let (yv, cu, cv) = if x1 - x0 == 1 && y1 - y0 == 1 {
                // Taille réelle : un pixel source par pixel de sortie.
                let c = y0 / 2 * p.c_stride + x0 / 2;
                (
                    i32::from(p.y[y0 * p.y_stride + x0]),
                    i32::from(p.u[c]),
                    i32::from(p.v[c]),
                )
            } else {
                let mut sy = 0;
                for row in y0..y1 {
                    sy += sum(&p.y[row * p.y_stride + x0..row * p.y_stride + x1]);
                }
                let (mut su, mut sv) = (0, 0);
                for row in cy0..cy1 {
                    let r = row * p.c_stride;
                    su += sum(&p.u[r + cx0..r + cx1]);
                    sv += sum(&p.v[r + cx0..r + cx1]);
                }
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                let cn = ((cy1 - cy0) * (cx1 - cx0)) as u32;
                ((sy / n) as i32, (su / cn) as i32, (sv / cn) as i32)
            };
            let yy = (yv - y_off) * y_mul + (1 << 13);
            let (cu, cv) = (cu - 128, cv - 128);
            px[0] = clamp(yy + rv * cv);
            px[1] = clamp(yy - gu * cu - gv * cv);
            px[2] = clamp(yy + bu * cu);
            px[3] = 255;
        }
    }
}

#[cfg(feature = "video")]
mod av1 {
    //! AV1 avec rav1d, par son interface compatible dav1d.

    use std::ptr::NonNull;

    use rav1d::include::dav1d::data::Dav1dData;
    use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
    use rav1d::include::dav1d::headers::{DAV1D_MC_BT709, DAV1D_PIXEL_LAYOUT_I420};
    use rav1d::include::dav1d::picture::Dav1dPicture;
    use rav1d::src::lib::{
        dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings,
        dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
    };

    use super::{Matrix, Picture, Planes, output_size, yuv420_to_rgba};

    pub(super) struct Av1Decoder {
        ctx: Option<Dav1dContext>,
    }

    // Le contexte n'est utilisé que par le fil de décodage qui le possède.
    unsafe impl Send for Av1Decoder {}

    fn again(code: i32) -> bool {
        code == -libc::EAGAIN
    }

    impl Av1Decoder {
        pub(super) fn new() -> Result<Self, String> {
            let mut settings = std::mem::MaybeUninit::<Dav1dSettings>::uninit();
            // SAFETY : écrit des réglages complets dans `settings`.
            let mut settings = unsafe {
                dav1d_default_settings(NonNull::new_unchecked(settings.as_mut_ptr()));
                settings.assume_init()
            };
            // Faible latence : une image en sortie pour une image en entrée.
            settings.max_frame_delay = 1;
            settings.n_threads = std::thread::available_parallelism()
                .map(|n| n.get().min(4) as i32)
                .unwrap_or(2);
            let mut ctx: Option<Dav1dContext> = None;
            // SAFETY : pointeurs valides vers des variables locales.
            let result = unsafe {
                dav1d_open(
                    Some(NonNull::from(&mut ctx)),
                    Some(NonNull::from(&mut settings)),
                )
            };
            if result.0 < 0 || ctx.is_none() {
                return Err(format!("décodeur AV1 indisponible ({})", result.0));
            }
            Ok(Av1Decoder { ctx })
        }

        pub(super) fn decode(
            &mut self,
            data: &[u8],
            render: Option<(u32, u32)>,
        ) -> Result<Option<Picture>, String> {
            let mut input = Dav1dData::default();
            // SAFETY : `dav1d_data_create` alloue `data.len()` octets, copiés ensuite.
            unsafe {
                let ptr = dav1d_data_create(Some(NonNull::from(&mut input)), data.len());
                if ptr.is_null() {
                    return Err("mémoire insuffisante".into());
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            }
            let mut latest: Option<Picture> = None;
            loop {
                // SAFETY : contexte ouvert, données créées ci-dessus.
                let sent = unsafe { dav1d_send_data(self.ctx, Some(NonNull::from(&mut input))) };
                if sent.0 < 0 && !again(sent.0) {
                    unsafe { dav1d_data_unref(Some(NonNull::from(&mut input))) };
                    return Err(format!("flux AV1 invalide ({})", sent.0));
                }
                // Images prêtes (avant de pouvoir envoyer la suite si besoin).
                loop {
                    let mut picture = Dav1dPicture::default();
                    let got =
                        unsafe { dav1d_get_picture(self.ctx, Some(NonNull::from(&mut picture))) };
                    if got.0 < 0 {
                        if again(got.0) {
                            break;
                        }
                        unsafe { dav1d_data_unref(Some(NonNull::from(&mut input))) };
                        return Err(format!("décodage AV1 ({})", got.0));
                    }
                    if let Some(fit) = render {
                        latest = convert(&picture, fit).or(latest);
                    }
                    unsafe { dav1d_picture_unref(Some(NonNull::from(&mut picture))) };
                }
                if input.sz == 0 {
                    break;
                }
            }
            Ok(latest)
        }
    }

    /// Image 8 bits 4:2:0 en pixels RGBA, réduite pour tenir dans `fit`
    /// (autres formats : non affichés).
    fn convert(picture: &Dav1dPicture, fit: (u32, u32)) -> Option<Picture> {
        let p = &picture.p;
        if p.bpc != 8 || p.layout != DAV1D_PIXEL_LAYOUT_I420 || p.w <= 0 || p.h <= 0 {
            return None;
        }
        let (w, h) = (p.w as usize, p.h as usize);
        let (ys, cs) = (picture.stride[0] as usize, picture.stride[1] as usize);
        let [Some(y), Some(u), Some(v)] = picture.data else {
            return None;
        };
        // SAFETY : plans alloués par le décodeur aux dimensions et pas annoncés.
        let (y, u, v) = unsafe {
            (
                std::slice::from_raw_parts(y.as_ptr().cast::<u8>(), ys * h),
                std::slice::from_raw_parts(u.as_ptr().cast::<u8>(), cs * h.div_ceil(2)),
                std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), cs * h.div_ceil(2)),
            )
        };
        // Couleurs annoncées par la séquence (BT.601 par défaut).
        let mut matrix = Matrix::BT601;
        if let Some(seq) = picture.seq_hdr {
            // SAFETY : en-tête de séquence valide tant que l'image est référencée.
            let seq = unsafe { seq.as_ref() };
            if seq.mtrx == DAV1D_MC_BT709 {
                matrix = Matrix::BT709;
            }
            if seq.color_range != 0 {
                matrix = matrix.full_range();
            }
        }
        let (dw, dh) = output_size((w, h), fit);
        let mut out = Picture::new(dw as u32, dh as u32);
        let planes = Planes {
            y,
            u,
            v,
            y_stride: ys,
            c_stride: cs,
            size: (w, h),
        };
        yuv420_to_rgba(planes, matrix, (dw, dh), out.make_mut_bytes());
        Some(out)
    }

    impl Drop for Av1Decoder {
        fn drop(&mut self) {
            // SAFETY : contexte ouvert par `dav1d_open`, fermé une seule fois.
            unsafe { dav1d_close(Some(NonNull::from(&mut self.ctx))) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage_jpeg() {
        assert!(decode_jpeg(b"pas une image", (0, 0)).is_none());
    }

    fn planes<'a>(y: &'a [u8], u: &'a [u8], v: &'a [u8], size: (usize, usize)) -> Planes<'a> {
        Planes {
            y,
            u,
            v,
            y_stride: size.0,
            c_stride: size.0.div_ceil(2),
            size,
        }
    }

    #[test]
    fn converts_grey_and_colours() {
        // 2 × 2 : gris moyen en plage réduite, puis rouge pur BT.601.
        let mut out = [0u8; 16];
        let grey = planes(&[126; 4], &[128], &[128], (2, 2));
        yuv420_to_rgba(grey, Matrix::BT601, (2, 2), &mut out);
        assert!(
            out.as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[0].abs_diff(128) <= 1 && px[3] == 255),
            "{out:?}"
        );
        let red = planes(&[81; 4], &[90], &[240], (2, 2));
        yuv420_to_rgba(red, Matrix::BT601, (2, 2), &mut out);
        assert!(
            out[0] >= 250 && out[1] <= 5 && out[2] <= 5,
            "{:?}",
            &out[..4]
        );
    }

    #[test]
    fn downscales_by_averaging() {
        // 4 × 2 : moitié gauche noire, moitié droite blanche (plage réduite),
        // réduite à 2 × 1 (noir, blanc) puis à 1 × 1 (gris).
        let y = [16, 16, 235, 235, 16, 16, 235, 235];
        let (u, v) = ([128; 2], [128; 2]);
        let mut out = [0u8; 8];
        yuv420_to_rgba(planes(&y, &u, &v, (4, 2)), Matrix::BT601, (2, 1), &mut out);
        assert_eq!((out[0], out[4]), (0, 255));
        let mut one = [0u8; 4];
        yuv420_to_rgba(planes(&y, &u, &v, (4, 2)), Matrix::BT601, (1, 1), &mut one);
        assert!(one[0].abs_diff(128) <= 1, "{one:?}");
    }

    #[test]
    fn output_keeps_proportions_and_never_enlarges() {
        assert_eq!(output_size((1080, 2336), (0, 0)), (1080, 2336));
        assert_eq!(output_size((1080, 2336), (2000, 4000)), (1080, 2336));
        assert_eq!(output_size((1080, 2336), (270, 584)), (270, 584));
        assert_eq!(output_size((1080, 2336), (540, 600)), (277, 600));
    }

    #[test]
    fn unknown_codec_asks_for_a_keyframe() {
        let mut decoder = Decoder::default();
        let frame = ScreenFrame {
            data: vec![1, 2, 3],
            codec: "inconnu".into(),
            keyframe: true,
            ..Default::default()
        };
        assert!(decoder.decode(&frame, Some((0, 0))).is_err());
    }

    #[cfg(feature = "video")]
    #[test]
    fn decodes_h264_from_the_reference_encoder() {
        use openh264::encoder::Encoder;
        use openh264::formats::YUVBuffer;

        let (w, h) = (64usize, 48usize);
        let mut encoder = Encoder::new().unwrap();
        let mut decoder = Decoder::default();
        let mut shown = 0;
        for i in 0..5u8 {
            let mut rgb = vec![0u8; w * h * 3];
            rgb.iter_mut()
                .enumerate()
                .for_each(|(n, b)| *b = (n as u8).wrapping_add(i * 20));
            let yuv = YUVBuffer::from_rgb8_source(openh264::formats::RgbSliceU8::new(&rgb, (w, h)));
            let packet = encoder.encode(&yuv).unwrap().to_vec();
            let frame = ScreenFrame {
                data: packet,
                codec: codec::H264.into(),
                keyframe: i == 0,
                ..Default::default()
            };
            // Une image sur deux réduite de moitié pour l'affichage.
            let fit = if i % 2 == 0 { (0, 0) } else { (32, 24) };
            if let Some(picture) = decoder.decode(&frame, Some(fit)).unwrap() {
                let expected = if i % 2 == 0 { (64, 48) } else { (32, 24) };
                assert_eq!((picture.width(), picture.height()), expected);
                shown += 1;
            }
        }
        assert_eq!(shown, 5);
    }

    #[cfg(feature = "video")]
    #[test]
    fn video_waits_for_a_keyframe() {
        let mut decoder = Decoder::default();
        let frame = ScreenFrame {
            data: vec![0, 0, 0, 1, 0x41, 0x9a],
            codec: codec::H264.into(),
            keyframe: false,
            ..Default::default()
        };
        assert!(decoder.decode(&frame, Some((0, 0))).unwrap().is_none());
    }
}

#[cfg(all(test, feature = "video"))]
mod av1_tests {
    use super::*;

    fn obu_types(mut data: &[u8]) -> Vec<u8> {
        let mut types = Vec::new();
        while !data.is_empty() {
            let header = data[0];
            types.push((header >> 3) & 0xf);
            let ext = usize::from(header & 0x4 != 0);
            if header & 0x2 == 0 {
                break;
            }
            let mut size = 0usize;
            let mut i = 1 + ext;
            for shift in (0..56).step_by(7) {
                let b = data[i];
                size |= usize::from(b & 0x7f) << shift;
                i += 1;
                if b & 0x80 == 0 {
                    break;
                }
            }
            data = &data[(i + size).min(data.len())..];
        }
        types
    }

    /// Flux AV1 produit par rav1e (encodeur de référence libre), décodé par rav1d.
    #[test]
    fn decodes_av1_from_rav1e() {
        let (w, h) = (64usize, 48usize);
        let enc = rav1e::config::EncoderConfig {
            width: w,
            height: h,
            low_latency: true,
            speed_settings: rav1e::config::SpeedSettings::from_preset(10),
            ..Default::default()
        };
        let mut ctx: rav1e::Context<u8> = rav1e::Config::new()
            .with_encoder_config(enc)
            .new_context()
            .unwrap();
        let mut packets = Vec::new();
        for i in 0..4u8 {
            let mut frame = ctx.new_frame();
            for (p, plane) in frame.planes.iter_mut().enumerate() {
                let (pw, ph) = if p == 0 { (w, h) } else { (w / 2, h / 2) };
                let data: Vec<u8> = (0..pw * ph)
                    .map(|n| (n as u8).wrapping_add(i * 30))
                    .collect();
                plane.copy_from_raw_u8(&data, pw, 1);
            }
            ctx.send_frame(frame).unwrap();
            while let Ok(packet) = ctx.receive_packet() {
                packets.push((
                    packet.data,
                    packet.frame_type == rav1e::prelude::FrameType::KEY,
                ));
            }
        }
        ctx.flush();
        loop {
            match ctx.receive_packet() {
                Ok(packet) => {
                    let key = packet.frame_type == rav1e::prelude::FrameType::KEY;
                    packets.push((packet.data, key));
                }
                Err(rav1e::EncoderStatus::Encoded) => {}
                Err(_) => break,
            }
        }
        assert!(packets.len() >= 4, "{} paquets", packets.len());
        // Image clé : en-tête de séquence (1) puis image (6), après le délimiteur (2).
        assert_eq!(obu_types(&packets[0].0), [2, 1, 6]);
        assert!(packets[0].1);
        let mut decoder = Decoder::default();
        let mut shown = 0;
        for (data, keyframe) in packets {
            let frame = ScreenFrame {
                data,
                codec: codec::AV1.into(),
                keyframe,
                ..Default::default()
            };
            if let Some(picture) = decoder.decode(&frame, Some((0, 0))).unwrap() {
                assert_eq!((picture.width(), picture.height()), (w as u32, h as u32));
                shown += 1;
            }
        }
        assert_eq!(shown, 4);
    }
}
