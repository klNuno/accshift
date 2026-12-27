//! The deal step's `<video autoplay loop muted>`: `trade-offer.webm` and
//! `no-thanks.webm`, packed into minimal `VP9C` containers (frame timings kept)
//! and decoded one frame at a time as the clock reaches it.
//!
//! WebView2 draws a video frame through the compositor with plain bilinear
//! sampling (no mipmaps), so a frame is resampled the same way to the
//! element's snapped box in device pixels, then drawn there 1:1.

use std::sync::{Arc, Mutex};

use egui::{vec2, Color32, ColorImage, Context, Id, Painter, Rect, TextureOptions, Vec2};

use super::vp9::Vp9Clip;
use crate::ui::paint::{self, Corners};
use crate::ui::snap;

/// How often a clip plays before it stops on its last image: 11 s of the
/// deal's, as long as its title takes to turn red.
const LOOPS: u64 = 5;

/// Which clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Clip {
    /// `trade-offer.webm`.
    TradeOffer,
    /// `no-thanks.webm`.
    NoThanks,
}

impl Clip {
    fn bytes(self) -> &'static [u8] {
        match self {
            Clip::TradeOffer => include_bytes!("../../../../assets/onboarding/trade-offer.vp9"),
            Clip::NoThanks => include_bytes!("../../../../assets/onboarding/no-thanks.vp9"),
        }
    }

    /// The intrinsic size, CSS px: what `width: auto` and `max-height`
    /// work from.
    pub fn size(self) -> Vec2 {
        match self {
            Clip::TradeOffer => vec2(220.0, 239.0),
            Clip::NoThanks => vec2(350.0, 373.0),
        }
    }
}

/// One playing clip: the decoder, the frame on screen, its texture.
struct Player {
    decoder: Vp9Clip<'static>,
    width: usize,
    height: usize,
    /// RGB24 of the decoded frame.
    frame: Vec<u8>,
    /// Index of the decoded frame, `None` before the first.
    index: Option<u32>,
    /// When the decoded frame starts and stops showing, ms into the loop.
    start: u64,
    end: u64,
    /// The frame index and device size the texture was made for.
    texture: Option<(u32, [usize; 2], egui::TextureHandle)>,
}

impl Player {
    fn new(clip: Clip) -> Option<Self> {
        let decoder = Vp9Clip::new(clip.bytes()).ok()?;
        let (width, height) = decoder.dimensions();
        Some(Self {
            decoder,
            width,
            height,
            frame: vec![0; width * height * 3],
            index: None,
            start: 0,
            end: 0,
            texture: None,
        })
    }

    fn rewind(&mut self) {
        self.decoder.reset();
        self.index = None;
        self.start = 0;
        self.end = 0;
    }

    /// Decodes up to the frame showing `ms` after the clip started. Frames
    /// only move forward; a new loop starts over from the first.
    fn seek(&mut self, ms: u64) {
        let total = self.decoder.loop_duration().max(1);
        let local = ms % total;
        if self.index.is_some() && local < self.start {
            self.rewind();
        }
        while self.index.is_none() || local >= self.end {
            match self.decoder.read_frame_rgb(&mut self.frame) {
                Ok(duration) => {
                    self.index = Some(self.index.map_or(0, |i| i + 1));
                    self.start = self.end;
                    self.end += u64::from(duration.max(1));
                }
                Err(_) => {
                    if self.index.is_none() {
                        return;
                    }
                    if !self.decoder.at_end() {
                        // A damaged frame: the last good one stays until
                        // the next loop.
                        self.end = total;
                        return;
                    }
                    self.rewind();
                }
            }
        }
    }

    /// The decoded frame resampled bilinearly to `size` device pixels.
    fn resample(&self, size: [usize; 2]) -> ColorImage {
        let channels = self.frame.len() / (self.width * self.height).max(1);
        let (sw, sh) = (self.width as isize, self.height as isize);
        let at = |x: isize, y: isize| -> [f32; 4] {
            let i = (y.clamp(0, sh - 1) * sw + x.clamp(0, sw - 1)) as usize * channels;
            let a = if channels == 4 {
                f32::from(self.frame[i + 3])
            } else {
                255.0
            };
            [
                f32::from(self.frame[i]),
                f32::from(self.frame[i + 1]),
                f32::from(self.frame[i + 2]),
                a,
            ]
        };
        let (dw, dh) = (size[0].max(1), size[1].max(1));
        let (kx, ky) = (
            self.width as f32 / dw as f32,
            self.height as f32 / dh as f32,
        );
        let mut pixels = Vec::with_capacity(dw * dh);
        for y in 0..dh {
            let sy = (y as f32 + 0.5) * ky - 0.5;
            let (y0, fy) = (sy.floor(), sy - sy.floor());
            for x in 0..dw {
                let sx = (x as f32 + 0.5) * kx - 0.5;
                let (x0, fx) = (sx.floor(), sx - sx.floor());
                let (x0, y0) = (x0 as isize, y0 as isize);
                let (a, b, c, d) = (
                    at(x0, y0),
                    at(x0 + 1, y0),
                    at(x0, y0 + 1),
                    at(x0 + 1, y0 + 1),
                );
                let mix = |k: usize| {
                    let top = a[k] + (b[k] - a[k]) * fx;
                    let bottom = c[k] + (d[k] - c[k]) * fx;
                    (top + (bottom - top) * fy).round().clamp(0.0, 255.0) as u8
                };
                pixels.push(Color32::from_rgba_unmultiplied(
                    mix(0),
                    mix(1),
                    mix(2),
                    mix(3),
                ));
            }
        }
        ColorImage::new([dw, dh], pixels)
    }
}

#[derive(Clone, Default)]
struct Slot(Arc<Mutex<Option<Player>>>);

/// Draws `clip` into `rect` (points, its layout box), `ms` after it started
/// playing, with `radius` corners, at `opacity`, scaled by `scale` about the
/// rect centre. `id` keys the player: a new id is a new
/// `<video>` element, playing from the start.
#[allow(clippy::too_many_arguments)]
pub fn paint_clip(
    painter: &Painter,
    id: Id,
    clip: Clip,
    rect: Rect,
    ms: u64,
    radius: f32,
    opacity: f32,
    scale: f32,
) {
    let ctx: &Context = painter.ctx();
    let ppp = ctx.pixels_per_point();
    let slot = ctx.data_mut(|d| d.get_temp_mut_or_default::<Slot>(id.with(clip)).clone());
    let mut guard = slot.0.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Player::new(clip);
    }
    let Some(player) = guard.as_mut() else {
        return;
    };
    // It stops on its last image, so a clip left open lets the processor
    // sleep.
    let length = player.decoder.loop_duration().max(1);
    let last = length * LOOPS - 1;
    let ms = ms.min(last);
    player.seek(ms);
    let Some(index) = player.index else {
        return;
    };
    let device = snap::device_rect(rect, ppp);
    let size = [
        device.width().max(1.0) as usize,
        device.height().max(1.0) as usize,
    ];
    let stale = player
        .texture
        .as_ref()
        .is_none_or(|(i, s, _)| *i != index || *s != size);
    if stale {
        let image = player.resample(size);
        let handle = match player.texture.take() {
            Some((_, _, mut handle)) => {
                handle.set(image, TextureOptions::LINEAR);
                handle
            }
            None => ctx.load_texture(format!("clip-{id:?}"), image, TextureOptions::LINEAR),
        };
        player.texture = Some((index, size, handle));
    }
    let Some((_, _, handle)) = player.texture.as_ref() else {
        return;
    };
    let snapped = Rect::from_min_size(device.min / ppp, device.size() / ppp);
    let shown = if (scale - 1.0).abs() > 1e-4 {
        Rect::from_center_size(snapped.center(), snapped.size() * scale)
    } else {
        snapped
    };
    let tint = Color32::from_white_alpha((opacity.clamp(0.0, 1.0) * 255.0).round() as u8);
    paint::paint_image(
        painter,
        handle.id(),
        shown,
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        Corners::all(radius * scale),
        tint,
    );
    // The clock moves: the next frame is due.
    if ms < last {
        let wait = player.end.saturating_sub(ms % length);
        ctx.request_repaint_after(std::time::Duration::from_millis(wait.max(1)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::components::onboarding::vp9::DecodeError;

    const TRADE_OFFER_CRCS: [u32; 22] = [
        0x23e7_4901,
        0x00d8_2dc6,
        0xa20b_6b84,
        0x1428_e59f,
        0x4422_b0db,
        0xed04_2cdd,
        0x272e_a2f3,
        0x518b_f7cb,
        0x0cc3_9892,
        0xbdfb_4193,
        0x7304_79e1,
        0x06b8_0a6b,
        0x2025_126a,
        0x2623_b161,
        0x31f3_ecd0,
        0x3409_36be,
        0x90ac_975d,
        0x58fb_5ea1,
        0x6b72_2055,
        0x0220_9697,
        0x21d3_e44a,
        0x387c_3200,
    ];

    const NO_THANKS_CRCS: [u32; 120] = [
        0x1fb3_76ca,
        0x1f63_aad4,
        0x0259_0467,
        0x19fe_1d4d,
        0x78a2_8e00,
        0xe228_9364,
        0xc11a_9e65,
        0x7a5d_d092,
        0x8124_625c,
        0xf4d3_3528,
        0x1744_b528,
        0xfa19_488a,
        0x9065_457f,
        0x4bde_1b53,
        0xfa00_4624,
        0xb523_ec62,
        0x7ee4_74d6,
        0x3211_5f6c,
        0x8d8b_0fdf,
        0x4293_8e9c,
        0xeb02_d1a9,
        0xb9f2_b8ed,
        0x7bff_c59c,
        0x9ca4_60d7,
        0x76a7_2bdc,
        0xf8d3_9a6f,
        0xdcc9_9d13,
        0x287e_4580,
        0x0135_1b40,
        0xc481_69d4,
        0xf193_d1fd,
        0x7efe_40b6,
        0x1b01_55d0,
        0x41c9_61d4,
        0x510e_491d,
        0x13af_d863,
        0xd98b_fcc2,
        0x761f_e183,
        0x1ca0_9212,
        0xe861_171f,
        0x10a5_5211,
        0xd61d_5f23,
        0x1891_986c,
        0xd8c8_c642,
        0x4b07_f80a,
        0xf42a_6e5a,
        0xc26f_7539,
        0x796d_a70d,
        0xff91_5581,
        0xef59_d705,
        0x5cf6_caf2,
        0xa05a_d143,
        0x2055_90e4,
        0xa2a1_b2ba,
        0x6230_689d,
        0x40fd_9d8c,
        0xf9f6_a029,
        0x1624_2593,
        0xa849_8386,
        0x17e6_a406,
        0x44fd_3598,
        0x970d_9c87,
        0xf546_dfc4,
        0xd7eb_77be,
        0x6ffb_ea29,
        0x608e_1cc4,
        0xc35a_a64a,
        0xdbeb_8e98,
        0xd327_ed2d,
        0xc611_609d,
        0x91af_4816,
        0x314e_412c,
        0xe6e0_630a,
        0x3532_ea9a,
        0x3b60_c06d,
        0x7e71_9fbd,
        0x86f2_f495,
        0xbd1a_aab2,
        0xd83b_dbe0,
        0x16bd_df58,
        0xce79_b005,
        0x7a1a_f20b,
        0x0341_0366,
        0x19b0_6cf5,
        0x4aea_5186,
        0x1727_f487,
        0x996b_78fd,
        0xfb37_10fc,
        0xa0fe_5d06,
        0x3a9a_7476,
        0x0fce_305c,
        0x8291_fe96,
        0xdbb9_6ca4,
        0x299f_54a9,
        0x7d6c_5fd6,
        0xe222_e8d3,
        0x662f_7164,
        0x7256_a53f,
        0x88df_1231,
        0x7817_635c,
        0xe863_4121,
        0x00fd_a9fd,
        0x1732_1af7,
        0x99d8_afa9,
        0xaa26_ff72,
        0x48fa_e9cb,
        0x8a7b_d0b6,
        0xd60f_3bf4,
        0x7e51_e5d2,
        0xc9c6_bacc,
        0xb5c2_315f,
        0xf64e_e680,
        0x6854_0c04,
        0xf3ef_e6f8,
        0x663f_5783,
        0x9b09_dc2d,
        0xe087_8b05,
        0xe3fa_3bcc,
        0xc783_558a,
        0xfad8_6bcc,
    ];

    const TRADE_OFFER_COLOURS: [(usize, usize, [f32; 3]); 3] = [
        (20, 20, [98.4, 23.6, 192.0]),
        (60, 180, [182.8, 122.4, 123.3]),
        (40, 100, [51.7, 30.9, 91.0]),
    ];

    const NO_THANKS_COLOURS: [(usize, usize, [f32; 3]); 3] = [
        (160, 140, [207.1, 135.4, 109.6]),
        (0, 300, [86.8, 102.4, 60.1]),
        (220, 160, [127.0, 99.3, 84.3]),
    ];

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    fn wrap_single_frame(w: u16, h: u16, payload: &[u8]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(16 + payload.len());
        buf.extend_from_slice(b"VP9C");
        buf.extend_from_slice(&w.to_le_bytes());
        buf.extend_from_slice(&h.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&100u16.to_le_bytes());
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(payload);
        buf
    }

    #[test]
    fn clip_durations_and_frame_counts() {
        let trade = Vp9Clip::new(Clip::TradeOffer.bytes()).unwrap();
        assert_eq!(trade.dimensions(), (220, 239));
        assert_eq!(trade.frame_count(), 22);
        assert_eq!(trade.loop_duration(), 2200);

        let no = Vp9Clip::new(Clip::NoThanks.bytes()).unwrap();
        assert_eq!(no.dimensions(), (350, 373));
        assert_eq!(no.frame_count(), 120);
        assert_eq!(no.loop_duration(), 5697);
    }

    #[test]
    fn decoded_yuv_matches_ffmpeg_bit_for_bit() {
        for (clip, expected) in [
            (Clip::TradeOffer, &TRADE_OFFER_CRCS[..]),
            (Clip::NoThanks, &NO_THANKS_CRCS[..]),
        ] {
            let mut dec = Vp9Clip::new(clip.bytes()).unwrap();
            let mut yuv = Vec::new();
            for pass in 0..2 {
                for (idx, &want) in expected.iter().enumerate() {
                    dec.read_frame_yuv(&mut yuv).unwrap();
                    let got = crc32(&yuv);
                    assert_eq!(got, want, "{clip:?} loop {pass} frame {idx}");
                }
                dec.reset();
            }
        }
    }

    #[test]
    fn colours_match_the_original_video() {
        // `ffmpeg -i <clip>.webm -frames:v 1 -vf scale=in_color_matrix=bt601:
        // out_range=full:flags=bilinear+accurate_rnd+full_chroma_int+full_chroma_inp
        // -pix_fmt rgb24`, averaged over 40 px squares. Without `accurate_rnd`
        // ffmpeg is about 1.5 levels too dark.
        for (clip, points) in [
            (Clip::TradeOffer, TRADE_OFFER_COLOURS),
            (Clip::NoThanks, NO_THANKS_COLOURS),
        ] {
            let mut dec = Vp9Clip::new(clip.bytes()).unwrap();
            let (w, h) = dec.dimensions();
            let mut rgb = vec![0u8; w * h * 3];
            dec.read_frame_rgb(&mut rgb).unwrap();
            for (x, y, want) in points {
                for (c, want) in want.into_iter().enumerate() {
                    let sum: u32 = (0..1600)
                        .map(|i| u32::from(rgb[((y + i / 40) * w + x + i % 40) * 3 + c]))
                        .sum();
                    let got = sum as f32 / 1600.0;
                    assert!(
                        (got - want).abs() < 0.5,
                        "{clip:?} at {x},{y} channel {c}: {got}, not {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_damaged_frame_keeps_the_last_good_one_until_the_loop() {
        let mut bad = Clip::TradeOffer.bytes().to_vec();
        let mut third = 10;
        for _ in 0..2 {
            let len: [u8; 4] = bad[third + 2..third + 6].try_into().unwrap();
            third += 6 + u32::from_le_bytes(len) as usize;
        }
        // The third frame loses its marker.
        bad[third + 6] = 0;
        let mut player = Player::new(Clip::TradeOffer).unwrap();
        player.decoder = Vp9Clip::new(Box::leak(bad.into_boxed_slice())).unwrap();
        player.seek(500);
        assert_eq!(player.index, Some(1));
        assert_eq!(player.end, 2200, "nothing to draw before the next loop");
        player.seek(2200);
        assert_eq!((player.index, player.end), (Some(0), 100));
    }

    #[test]
    fn player_seeks_loops_and_resamples() {
        let mut player = Player::new(Clip::TradeOffer).unwrap();
        player.seek(0);
        assert_eq!(player.index, Some(0));
        player.seek(2199);
        assert_eq!(player.index, Some(21));
        // Seeking past the loop wraps back to frame 0 cleanly.
        player.seek(2200);
        assert_eq!(player.index, Some(0));
        let img = player.resample([110, 120]);
        assert_eq!(img.size, [110, 120]);
    }

    #[test]
    fn unsupported_features_are_refused() {
        // Take the real first keyframe from trade-offer.vp9.
        let raw = Clip::TradeOffer.bytes();
        let flen = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
        let keyframe = &raw[16..16 + flen];

        let check_unsupported = |mut frame: Vec<u8>, label: &str| {
            let wrapped = wrap_single_frame(220, 239, &frame);
            let mut clip = Vp9Clip::new(&wrapped).unwrap();
            let mut rgb = vec![0u8; 220 * 239 * 3];
            assert_eq!(
                clip.read_frame_rgb(&mut rgb),
                Err(DecodeError::Unsupported),
                "expected Unsupported for {label}"
            );
            frame.clear();
        };

        // Annex B superframe index (1 frame, 1-byte length, matching 0xc0 start/end markers).
        let mut f = keyframe.to_vec();
        f.extend_from_slice(&[0xc0, 0x01, 0xc0]);
        check_unsupported(f, "superframe");

        // Profile 1 (bit 5 of byte 0).
        let mut f = keyframe.to_vec();
        f[0] ^= 0x20;
        check_unsupported(f, "profile != 0");

        // show_existing_frame = 1 (bit 3 of byte 0).
        let mut f = keyframe.to_vec();
        f[0] |= 0x08;
        check_unsupported(f, "show_existing_frame");

        // show_frame = 0 (bit 1 of byte 0).
        let mut f = keyframe.to_vec();
        f[0] &= !0x02;
        check_unsupported(f, "hidden frame");

        // error_resilient_mode = 1 (bit 0 of byte 0).
        let mut f = keyframe.to_vec();
        f[0] |= 0x01;
        check_unsupported(f, "error_resilient_mode");

        // color_space = 2, BT.709 (bits 5 to 7 of byte 4).
        let mut f = keyframe.to_vec();
        f[4] = (f[4] & 0x1f) | 0x40;
        check_unsupported(f, "BT.709");
    }

    #[test]
    fn damaged_and_truncated_inputs_never_panic() {
        for clip in [Clip::TradeOffer, Clip::NoThanks] {
            let raw = clip.bytes();
            let flen = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
            let frame0 = &raw[16..16 + flen];
            let (w, h) = match clip {
                Clip::TradeOffer => (220u16, 239u16),
                Clip::NoThanks => (350u16, 373u16),
            };
            let mut rgb = vec![0u8; usize::from(w) * usize::from(h) * 3];

            // Truncated containers.
            for cut in [0, 3, 9, 10, 15, 16, 20, raw.len() - 1] {
                assert!(Vp9Clip::new(&raw[..cut]).is_err());
            }

            // Truncated first frame payloads.
            for cut in [1, 2, 5, 12, 24, 64, flen / 2, flen - 1] {
                let wrapped = wrap_single_frame(w, h, &frame0[..cut]);
                if let Ok(mut dec) = Vp9Clip::new(&wrapped) {
                    let _ = dec.read_frame_rgb(&mut rgb);
                }
            }

            // Deterministic byte flips across headers and entropy data.
            for pos in (0..frame0.len()).step_by((frame0.len() / 64).max(1)) {
                let mut mutated = frame0.to_vec();
                mutated[pos] ^= 0xa5;
                let wrapped = wrap_single_frame(w, h, &mutated);
                if let Ok(mut dec) = Vp9Clip::new(&wrapped) {
                    let _ = dec.read_frame_rgb(&mut rgb);
                }
            }

            // Mutate an inter frame right after a valid keyframe.
            let p2 = 16 + flen;
            let flen2 =
                u32::from_le_bytes([raw[p2 + 2], raw[p2 + 3], raw[p2 + 4], raw[p2 + 5]]) as usize;
            let mut two = raw[..p2 + 6 + flen2].to_vec();
            two[8..10].copy_from_slice(&2u16.to_le_bytes());
            for pos in (0..flen2).step_by((flen2 / 32).max(1)) {
                let mut mutated = two.clone();
                mutated[p2 + 6 + pos] ^= 0x5a;
                if let Ok(mut dec) = Vp9Clip::new(&mutated) {
                    let _ = dec.read_frame_rgb(&mut rgb);
                    let _ = dec.read_frame_rgb(&mut rgb);
                }
            }
        }
    }

    #[test]
    #[ignore = "run in release with -- --ignored --nocapture to measure per-frame decode speed"]
    fn bench_decode_speed() {
        for clip in [Clip::TradeOffer, Clip::NoThanks] {
            let mut dec = Vp9Clip::new(clip.bytes()).unwrap();
            let (w, h) = dec.dimensions();
            let mut rgb = vec![0u8; w * h * 3];
            let mut total_ns = 0u128;
            let mut max_ns = 0u128;
            let n = dec.frame_count();
            for _ in 0..n {
                let t0 = std::time::Instant::now();
                dec.read_frame_rgb(&mut rgb).unwrap();
                let dt = t0.elapsed().as_nanos();
                total_ns += dt;
                max_ns = max_ns.max(dt);
            }
            let mean_ms = (total_ns as f64) / (n as f64) / 1_000_000.0;
            let max_ms = (max_ns as f64) / 1_000_000.0;
            eprintln!("{clip:?}: {n} frames, mean={mean_ms:.3} ms, max={max_ms:.3} ms");
        }
    }
}
