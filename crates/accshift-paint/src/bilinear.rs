//! A layer scaled as a GPU's bilinear filter does.

/// The two source pixels a pixel reads, and the second one's share of 256.
type Tap = (usize, usize, u16);

/// The compositor's draw of the stage layer: `src` (premultiplied, `sw` by
/// `sh`) scaled by `zoom` into `dst` (`dw` by `dh`). A destination pixel
/// center maps to `(x + 0.5) / zoom` in the layer, sampled bilinearly
/// between texel centers with edges clamped, weights in 1/256 like a GPU's
/// filter. Only the region `[x, y, width, height]` of `dst` is drawn.
pub fn resample(
    src: &[[u8; 4]],
    [sw, sh]: [usize; 2],
    dst: &mut [[u8; 4]],
    [dw, dh]: [usize; 2],
    zoom: f32,
    [x, y, w, h]: [usize; 4],
) {
    debug_assert_eq!(src.len(), sw * sh);
    debug_assert_eq!(dst.len(), dw * dh);
    let taps = |from: usize, n: usize, len: usize| -> Vec<Tap> {
        (from..from + n)
            .map(|i| {
                let s = ((i as f32 + 0.5) / zoom - 0.5).max(0.0);
                let i0 = (s.floor() as usize).min(len - 1);
                let i1 = (i0 + 1).min(len - 1);
                let f = ((s - i0 as f32) * 256.0).round().clamp(0.0, 256.0) as u16;
                (i0, i1, f)
            })
            .collect()
    };
    let mut xs = taps(x, w, sw);
    let ys = taps(y, h, sh);
    let (Some(&(left, ..)), Some(&(_, right, _))) = (xs.first(), xs.last()) else {
        return;
    };
    for (x0, x1, _) in &mut xs {
        *x0 -= left;
        *x1 -= left;
    }
    // Down first, a row at a time: the sum of two pixels weighed in 1/256
    // fits 16 bits, and across it the weights multiply to the same 1/65536.
    let mut mixed = vec![[0u16; 4]; right + 1 - left];
    for (row, &(y0, y1, fy)) in (y..).zip(&ys) {
        let line = |y: usize| src[y * sw + left..=y * sw + right].as_flattened();
        let pairs = line(y0).iter().zip(line(y1));
        for (m, (&a, &b)) in mixed.as_flattened_mut().iter_mut().zip(pairs) {
            *m = u16::from(a) * (256 - fy) + u16::from(b) * fy;
        }
        let out = &mut dst[row * dw + x..row * dw + x + w];
        for (o, &(x0, x1, fx)) in out.iter_mut().zip(&xs) {
            let (a, b) = (mixed[x0], mixed[x1]);
            let (fa, fb) = (u32::from(256 - fx), u32::from(fx));
            *o = std::array::from_fn(|c| {
                ((u32::from(a[c]) * fa + u32::from(b[c]) * fb + 32768) >> 16) as u8
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_color_stays_and_an_edge_blends() {
        let src = [
            [10, 20, 30, 255],
            [10, 20, 30, 255],
            [250, 0, 0, 255],
            [250, 0, 0, 255],
        ];
        let mut dst = [[0u8; 4]; 8];
        resample(&src, [4, 1], &mut dst, [8, 1], 2.0, [0, 0, 8, 1]);
        assert_eq!(dst[0], [10, 20, 30, 255]);
        assert_eq!(dst[7], [250, 0, 0, 255]);
        // Pixel 3 sits at 1.25 in the layer: a quarter of the way to red.
        assert_eq!(dst[3], [70, 15, 23, 255]);
    }

    /// Down then across gives what the four weights at once give.
    #[test]
    fn it_weighs_the_four_pixels_around() {
        let (from, to, zoom) = ([23usize, 17usize], [29usize, 21usize], 1.25f32);
        let shade = |i: usize| [i * 37 % 256, i * 91 % 256, i * 7 % 256, 255].map(|v| v as u8);
        let src: Vec<[u8; 4]> = (0..from[0] * from[1]).map(shade).collect();
        let mut dst = vec![[0u8; 4]; to[0] * to[1]];
        resample(&src, from, &mut dst, to, zoom, [0, 0, to[0], to[1]]);
        let tap = |i: usize, len: usize| {
            let s = ((i as f32 + 0.5) / zoom - 0.5).max(0.0);
            let first = (s as usize).min(len - 1);
            let share = ((s - first as f32) * 256.0).round().min(256.0) as u32;
            (first, (first + 1).min(len - 1), share)
        };
        for (i, got) in dst.iter().enumerate() {
            let (x0, x1, fx) = tap(i % to[0], from[0]);
            let (y0, y1, fy) = tap(i / to[0], from[1]);
            let want: [u8; 4] = std::array::from_fn(|c| {
                let at = |x: usize, y: usize| u32::from(src[y * from[0] + x][c]);
                let sum = at(x0, y0) * (256 - fx) * (256 - fy)
                    + at(x1, y0) * fx * (256 - fy)
                    + at(x0, y1) * (256 - fx) * fy
                    + at(x1, y1) * fx * fy;
                ((sum + 32768) >> 16) as u8
            });
            assert_eq!(*got, want, "pixel {i}");
        }
    }
}
