//! Intra and single-reference inter prediction (VP9 spec 8.5).

use super::tables::SUBPEL_FILTERS;
use super::*;

impl Vp9Decoder {
    // -----------------------------------------------------------------------
    // Intra prediction (spec section 8.5.1)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub(super) fn predict_intra(
        &mut self,
        plane: usize,
        x: usize,
        y: usize,
        have_left: bool,
        have_above: bool,
        not_on_right: bool,
        tx_sz: usize,
        mode: u8,
    ) {
        let log2_size = tx_sz + 2;
        let size = 1usize << log2_size;
        let sub = usize::from(plane > 0);
        let max_x = ((self.mi_cols * 8) >> sub) - 1;
        let max_y = ((self.mi_rows * 8) >> sub) - 1;

        let (buf, stride) = self.pool[self.curr_slot].plane_mut(plane);

        let mut above = [0i32; 64];
        let mut left = [0i32; 32];
        if have_above {
            let row = (y - 1) * stride;
            for (i, slot) in above.iter_mut().take(size).enumerate() {
                *slot = i32::from(buf[row + (x + i).min(max_x)]);
            }
            if not_on_right && tx_sz == TX_4X4 {
                for (i, slot) in above[size..size * 2].iter_mut().enumerate() {
                    *slot = i32::from(buf[row + (x + size + i).min(max_x)]);
                }
            } else {
                let last = above[size - 1];
                above[size..size * 2].fill(last);
            }
        } else {
            above[..size * 2].fill(127);
        }

        let top_left = if have_above && have_left {
            i32::from(buf[(y - 1) * stride + (x - 1).min(max_x)])
        } else if have_above {
            129
        } else {
            127
        };

        if have_left {
            for (i, slot) in left.iter_mut().take(size).enumerate() {
                *slot = i32::from(buf[(y + i).min(max_y) * stride + (x - 1)]);
            }
        } else {
            left[..size].fill(129);
        }

        let mut pred = [[0u8; 32]; 32];
        match mode {
            V_PRED => {
                for row in pred.iter_mut().take(size) {
                    for (dst, &src) in row.iter_mut().zip(above.iter()).take(size) {
                        *dst = src as u8;
                    }
                }
            }
            H_PRED => {
                for (row, &src) in pred.iter_mut().zip(left.iter()).take(size) {
                    row[..size].fill(src as u8);
                }
            }
            DC_PRED => {
                let val = if have_left && have_above {
                    let sum: i32 =
                        left[..size].iter().sum::<i32>() + above[..size].iter().sum::<i32>();
                    ((sum + size as i32) >> (log2_size + 1)) as u8
                } else if have_left {
                    let sum: i32 = left[..size].iter().sum();
                    ((sum + (1 << (log2_size - 1))) >> log2_size) as u8
                } else if have_above {
                    let sum: i32 = above[..size].iter().sum();
                    ((sum + (1 << (log2_size - 1))) >> log2_size) as u8
                } else {
                    128
                };
                for row in pred.iter_mut().take(size) {
                    row[..size].fill(val);
                }
            }
            TM_PRED => {
                for (row, &l) in pred.iter_mut().zip(left.iter()).take(size) {
                    for (dst, &a) in row.iter_mut().zip(above.iter()).take(size) {
                        *dst = clip_u8(a + l - top_left);
                    }
                }
            }
            D45_PRED => {
                for (i, row) in pred.iter_mut().enumerate().take(size) {
                    for (j, dst) in row.iter_mut().enumerate().take(size) {
                        let k = i + j;
                        *dst = if k + 2 < size * 2 {
                            round2(above[k] + 2 * above[k + 1] + above[k + 2], 2) as u8
                        } else {
                            above[size * 2 - 1] as u8
                        };
                    }
                }
            }
            D63_PRED => {
                for (i, row) in pred.iter_mut().enumerate().take(size) {
                    let h = i >> 1;
                    for (j, dst) in row.iter_mut().enumerate().take(size) {
                        let k = h + j;
                        *dst = if (i & 1) != 0 {
                            round2(above[k] + 2 * above[k + 1] + above[k + 2], 2) as u8
                        } else {
                            round2(above[k] + above[k + 1], 1) as u8
                        };
                    }
                }
            }
            D207_PRED => {
                pred[size - 1][..size].fill(left[size - 1] as u8);
                for i in 0..size - 1 {
                    pred[i][0] = round2(left[i] + left[i + 1], 1) as u8;
                }
                for i in 0..size - 2 {
                    pred[i][1] = round2(left[i] + 2 * left[i + 1] + left[i + 2], 2) as u8;
                }
                pred[size - 2][1] = round2(left[size - 2] + 3 * left[size - 1], 2) as u8;
                for i in (0..size - 1).rev() {
                    for j in 2..size {
                        pred[i][j] = pred[i + 1][j - 2];
                    }
                }
            }
            D117_PRED => {
                pred[0][0] = round2(top_left + above[0], 1) as u8;
                for j in 1..size {
                    pred[0][j] = round2(above[j - 1] + above[j], 1) as u8;
                }
                pred[1][0] = round2(left[0] + 2 * top_left + above[0], 2) as u8;
                pred[1][1] = round2(top_left + 2 * above[0] + above[1], 2) as u8;
                for j in 2..size {
                    pred[1][j] = round2(above[j - 2] + 2 * above[j - 1] + above[j], 2) as u8;
                }
                pred[2][0] = round2(top_left + 2 * left[0] + left[1], 2) as u8;
                for i in 3..size {
                    pred[i][0] = round2(left[i - 3] + 2 * left[i - 2] + left[i - 1], 2) as u8;
                }
                for i in 2..size {
                    for j in 1..size {
                        pred[i][j] = pred[i - 2][j - 1];
                    }
                }
            }
            D135_PRED => {
                pred[0][0] = round2(left[0] + 2 * top_left + above[0], 2) as u8;
                pred[0][1] = round2(top_left + 2 * above[0] + above[1], 2) as u8;
                for j in 2..size {
                    pred[0][j] = round2(above[j - 2] + 2 * above[j - 1] + above[j], 2) as u8;
                }
                pred[1][0] = round2(top_left + 2 * left[0] + left[1], 2) as u8;
                for i in 2..size {
                    pred[i][0] = round2(left[i - 2] + 2 * left[i - 1] + left[i], 2) as u8;
                }
                for i in 1..size {
                    for j in 1..size {
                        pred[i][j] = pred[i - 1][j - 1];
                    }
                }
            }
            // D153_PRED
            _ => {
                pred[0][0] = round2(left[0] + top_left, 1) as u8;
                for i in 1..size {
                    pred[i][0] = round2(left[i - 1] + left[i], 1) as u8;
                }
                pred[0][1] = round2(left[0] + 2 * top_left + above[0], 2) as u8;
                pred[1][1] = round2(top_left + 2 * left[0] + left[1], 2) as u8;
                for i in 2..size {
                    pred[i][1] = round2(left[i - 2] + 2 * left[i - 1] + left[i], 2) as u8;
                }
                pred[0][2] = round2(top_left + 2 * above[0] + above[1], 2) as u8;
                for j in 3..size {
                    pred[0][j] = round2(above[j - 3] + 2 * above[j - 2] + above[j - 1], 2) as u8;
                }
                for i in 1..size {
                    for j in 2..size {
                        pred[i][j] = pred[i - 1][j - 2];
                    }
                }
            }
        }

        for (i, row) in pred.iter().enumerate().take(size) {
            let dst = (y + i) * stride + x;
            buf[dst..dst + size].copy_from_slice(&row[..size]);
        }
    }

    // -----------------------------------------------------------------------
    // Inter prediction (spec section 8.5.2, same-size single reference)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub(super) fn predict_inter(
        &mut self,
        plane: usize,
        ref_slot: usize,
        interp_filter: u8,
        mi_row: usize,
        mi_col: usize,
        mi_size: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        block_idx: usize,
        block_mvs: &[[i32; 2]; 4],
    ) {
        let sub = usize::from(plane > 0);
        // 8.5.2.1 Motion vector selection (4:2:0).
        let mv = if plane == 0 || mi_size >= BLOCK_8X8 {
            block_mvs[block_idx]
        } else {
            [
                round_mv_comp_q4(
                    block_mvs[0][0] + block_mvs[1][0] + block_mvs[2][0] + block_mvs[3][0],
                ),
                round_mv_comp_q4(
                    block_mvs[0][1] + block_mvs[1][1] + block_mvs[2][1] + block_mvs[3][1],
                ),
            ]
        };

        // 8.5.2.2 Motion vector clamping.
        let bw = NUM_8X8_W[mi_size] as i32;
        let bh = NUM_8X8_H[mi_size] as i32;
        let mb_top = -((mi_row as i32 * 8) * 16) >> sub;
        let mb_bot = (((self.mi_rows as i32 - bh - mi_row as i32) * 8) * 16) >> sub;
        let mb_left = -((mi_col as i32 * 8) * 16) >> sub;
        let mb_right = (((self.mi_cols as i32 - bw - mi_col as i32) * 8) * 16) >> sub;
        let spel_left = (INTERP_EXTEND + ((bw * 8) >> sub)) << 4;
        let spel_right = spel_left - 16;
        let spel_top = (INTERP_EXTEND + ((bh * 8) >> sub)) << 4;
        let spel_bot = spel_top - 16;

        let clamped_y = ((2 * mv[0]) >> sub).clamp(mb_top - spel_top, mb_bot + spel_bot);
        let clamped_x = ((2 * mv[1]) >> sub).clamp(mb_left - spel_left, mb_right + spel_right);

        // 8.5.2.3 Same-size scaling: step = 16, start = (pos << 4) + clamped.
        let start_x = ((x as i32) << 4) + clamped_x;
        let start_y = ((y as i32) << 4) + clamped_y;
        let frac_x = (start_x & 15) as usize;
        let frac_y = (start_y & 15) as usize;
        let base_x = start_x >> 4;
        let base_y = start_y >> 4;

        let last_x = (((self.width + sub) >> sub) - 1) as i32;
        let last_y = (((self.height + sub) >> sub) - 1) as i32;

        // Split pool borrow: curr_slot != ref_slot is guaranteed by slot selection.
        let (ref_buf, dst_buf) = if ref_slot < self.curr_slot {
            let (lo, hi) = self.pool.split_at_mut(self.curr_slot);
            (&lo[ref_slot], &mut hi[0])
        } else {
            let (lo, hi) = self.pool.split_at_mut(ref_slot);
            (&hi[0], &mut lo[self.curr_slot])
        };
        let (src, src_stride) = ref_buf.plane(plane);
        let (dst, dst_stride) = dst_buf.plane_mut(plane);
        let filt_idx = usize::from(interp_filter);

        if frac_x == 0 && frac_y == 0 {
            for r in 0..h {
                let sy = (base_y + r as i32).clamp(0, last_y) as usize * src_stride;
                let dy = (y + r) * dst_stride + x;
                if base_x >= 0 && base_x + w as i32 <= last_x + 1 {
                    let sx = sy + base_x as usize;
                    dst[dy..dy + w].copy_from_slice(&src[sx..sx + w]);
                } else {
                    for c in 0..w {
                        let sx = (base_x + c as i32).clamp(0, last_x) as usize;
                        dst[dy + c] = src[sy + sx];
                    }
                }
            }
            return;
        }

        let inter_h = if frac_y != 0 { h + 7 } else { h };
        let y_off = if frac_y != 0 { -3i32 } else { 0i32 };

        if frac_x == 0 {
            // Vertical-only 8-tap filter directly from reference.
            let fy = &SUBPEL_FILTERS[filt_idx][frac_y - 1];
            let x_inside = base_x >= 0 && base_x + (w as i32) <= last_x + 1;
            let y_inside = base_y >= 3 && base_y + (h as i32) + 4 <= last_y + 1;
            let (f0, f1, f2, f3, f4, f5, f6, f7) = (
                i32::from(fy[0]),
                i32::from(fy[1]),
                i32::from(fy[2]),
                i32::from(fy[3]),
                i32::from(fy[4]),
                i32::from(fy[5]),
                i32::from(fy[6]),
                i32::from(fy[7]),
            );
            if x_inside && y_inside {
                let bx = base_x as usize;
                let by = (base_y - 3) as usize;
                for r in 0..h {
                    let s0 = &src[(by + r) * src_stride + bx..][..w];
                    let s1 = &src[(by + r + 1) * src_stride + bx..][..w];
                    let s2 = &src[(by + r + 2) * src_stride + bx..][..w];
                    let s3 = &src[(by + r + 3) * src_stride + bx..][..w];
                    let s4 = &src[(by + r + 4) * src_stride + bx..][..w];
                    let s5 = &src[(by + r + 5) * src_stride + bx..][..w];
                    let s6 = &src[(by + r + 6) * src_stride + bx..][..w];
                    let s7 = &src[(by + r + 7) * src_stride + bx..][..w];
                    let out = &mut dst[(y + r) * dst_stride + x..][..w];
                    for c in 0..w {
                        let s = f0 * i32::from(s0[c])
                            + f1 * i32::from(s1[c])
                            + f2 * i32::from(s2[c])
                            + f3 * i32::from(s3[c])
                            + f4 * i32::from(s4[c])
                            + f5 * i32::from(s5[c])
                            + f6 * i32::from(s6[c])
                            + f7 * i32::from(s7[c]);
                        out[c] = clip_u8(round2(s, 7));
                    }
                }
            } else {
                for r in 0..h {
                    let dy = (y + r) * dst_stride + x;
                    let mut rows = [0usize; 8];
                    for (t, slot) in rows.iter_mut().enumerate() {
                        *slot = (base_y + r as i32 + t as i32 - 3).clamp(0, last_y) as usize
                            * src_stride;
                    }
                    for c in 0..w {
                        let sx = (base_x + c as i32).clamp(0, last_x) as usize;
                        let s = f0 * i32::from(src[rows[0] + sx])
                            + f1 * i32::from(src[rows[1] + sx])
                            + f2 * i32::from(src[rows[2] + sx])
                            + f3 * i32::from(src[rows[3] + sx])
                            + f4 * i32::from(src[rows[4] + sx])
                            + f5 * i32::from(src[rows[5] + sx])
                            + f6 * i32::from(src[rows[6] + sx])
                            + f7 * i32::from(src[rows[7] + sx]);
                        dst[dy + c] = clip_u8(round2(s, 7));
                    }
                }
            }
            return;
        }

        // Horizontal 8-tap filter into `inter_tmp` (or directly into `dst` if `frac_y == 0`).
        let fx = &SUBPEL_FILTERS[filt_idx][frac_x - 1];
        let (h0, h1, h2, h3, h4, h5, h6, h7) = (
            i32::from(fx[0]),
            i32::from(fx[1]),
            i32::from(fx[2]),
            i32::from(fx[3]),
            i32::from(fx[4]),
            i32::from(fx[5]),
            i32::from(fx[6]),
            i32::from(fx[7]),
        );
        let x_inside = base_x >= 3 && base_x + (w as i32) + 4 <= last_x + 1;
        for r in 0..inter_h {
            let sy = (base_y + r as i32 + y_off).clamp(0, last_y) as usize * src_stride;
            let out_row: &mut [u8] = if frac_y == 0 {
                let dy = (y + r) * dst_stride + x;
                &mut dst[dy..dy + w]
            } else {
                let off = r * w;
                &mut self.inter_tmp[off..off + w]
            };
            if x_inside {
                let bx = (base_x - 3) as usize;
                let srow = &src[sy + bx..sy + bx + w + 7];
                for (c, out) in out_row.iter_mut().enumerate() {
                    let s = h0 * i32::from(srow[c])
                        + h1 * i32::from(srow[c + 1])
                        + h2 * i32::from(srow[c + 2])
                        + h3 * i32::from(srow[c + 3])
                        + h4 * i32::from(srow[c + 4])
                        + h5 * i32::from(srow[c + 5])
                        + h6 * i32::from(srow[c + 6])
                        + h7 * i32::from(srow[c + 7]);
                    *out = clip_u8(round2(s, 7));
                }
            } else {
                for (c, out) in out_row.iter_mut().enumerate() {
                    let mut s = 0i32;
                    for (t, &tap) in fx.iter().enumerate() {
                        let sx = (base_x + c as i32 + t as i32 - 3).clamp(0, last_x) as usize;
                        s += i32::from(tap) * i32::from(src[sy + sx]);
                    }
                    *out = clip_u8(round2(s, 7));
                }
            }
        }

        if frac_y != 0 {
            let fy = &SUBPEL_FILTERS[filt_idx][frac_y - 1];
            let (f0, f1, f2, f3, f4, f5, f6, f7) = (
                i32::from(fy[0]),
                i32::from(fy[1]),
                i32::from(fy[2]),
                i32::from(fy[3]),
                i32::from(fy[4]),
                i32::from(fy[5]),
                i32::from(fy[6]),
                i32::from(fy[7]),
            );
            for r in 0..h {
                let s0 = &self.inter_tmp[r * w..][..w];
                let s1 = &self.inter_tmp[(r + 1) * w..][..w];
                let s2 = &self.inter_tmp[(r + 2) * w..][..w];
                let s3 = &self.inter_tmp[(r + 3) * w..][..w];
                let s4 = &self.inter_tmp[(r + 4) * w..][..w];
                let s5 = &self.inter_tmp[(r + 5) * w..][..w];
                let s6 = &self.inter_tmp[(r + 6) * w..][..w];
                let s7 = &self.inter_tmp[(r + 7) * w..][..w];
                let out = &mut dst[(y + r) * dst_stride + x..][..w];
                for c in 0..w {
                    let s = f0 * i32::from(s0[c])
                        + f1 * i32::from(s1[c])
                        + f2 * i32::from(s2[c])
                        + f3 * i32::from(s3[c])
                        + f4 * i32::from(s4[c])
                        + f5 * i32::from(s5[c])
                        + f6 * i32::from(s6[c])
                        + f7 * i32::from(s7[c]);
                    out[c] = clip_u8(round2(s, 7));
                }
            }
        }
    }
}
