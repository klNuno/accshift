//! Deblocking loop filter (VP9 spec 8.8).

use super::*;

impl Vp9Decoder {
    // -----------------------------------------------------------------------
    // Loop filter (spec section 8.8)
    // -----------------------------------------------------------------------

    pub(super) fn loop_filter(&mut self, hdr: &FrameHeader) {
        let mut lvl_lookup = [[hdr.lf_level; 2]; 4];
        if hdr.lf_delta_enabled {
            let n_shift = i32::from(hdr.lf_level >> 5);
            let base = i32::from(hdr.lf_level);
            lvl_lookup[0][0] =
                (base + (i32::from(self.lf_ref_deltas[0]) << n_shift)).clamp(0, 63) as u8;
            for (r, row) in lvl_lookup.iter_mut().enumerate().skip(1) {
                for (m, cell) in row.iter_mut().enumerate() {
                    let v = base
                        + (i32::from(self.lf_ref_deltas[r]) << n_shift)
                        + (i32::from(self.lf_mode_deltas[m]) << n_shift);
                    *cell = v.clamp(0, 63) as u8;
                }
            }
        }

        let sharp = hdr.lf_sharpness;
        let sharp_shift = if sharp > 4 {
            2
        } else if sharp > 0 {
            1
        } else {
            0
        };

        let mut sb_row = 0;
        while sb_row < self.mi_rows {
            let mut sb_col = 0;
            while sb_col < self.mi_cols {
                for plane in 0..3usize {
                    let sub_x = usize::from(plane > 0);
                    let sub_y = sub_x;
                    for pass in 0..2usize {
                        self.loop_filter_sb(
                            &lvl_lookup,
                            sharp,
                            sharp_shift,
                            plane,
                            pass,
                            sb_row,
                            sb_col,
                            sub_x,
                            sub_y,
                        );
                    }
                }
                sb_col += 8;
            }
            sb_row += 8;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn loop_filter_sb(
        &mut self,
        lvl_lookup: &[[u8; 2]; 4],
        sharp: u8,
        sharp_shift: u8,
        plane: usize,
        pass: usize,
        row: usize,
        col: usize,
        sub_x: usize,
        sub_y: usize,
    ) {
        let (dx, dy, sub, sub_other, edge_len) = if pass == 0 {
            (1isize, 0isize, sub_x, sub_y, 64usize >> sub_y)
        } else {
            (0isize, 1isize, sub_y, sub_x, 64usize >> sub_x)
        };
        let (buf, stride) = self.pool[self.curr_slot].plane_mut(plane);
        let step_px = dy * (stride as isize) + dx;
        let along_step = if pass == 0 { stride as isize } else { 1isize };
        let seg_px = 8usize >> sub_other;
        let max_x_px = self.mi_cols * 8;
        let max_y_px = self.mi_rows * 8;

        for edge in 0..(16usize >> sub) {
            let edge_coord = if pass == 0 {
                col * 8 + edge * (4 << sub_x)
            } else {
                row * 8 + edge * (4 << sub_y)
            };
            if edge_coord == 0
                || (pass == 0 && edge_coord >= max_x_px)
                || (pass == 1 && edge_coord >= max_y_px)
            {
                continue;
            }
            let is_32_edge = (edge & 7) == 0;

            let mut i0 = 0usize;
            while i0 < edge_len {
                let (x, y) = if pass == 0 {
                    (edge_coord, row * 8 + (i0 << sub_y))
                } else {
                    (col * 8 + (i0 << sub_x), edge_coord)
                };
                if x >= max_x_px || y >= max_y_px {
                    break;
                }

                let loop_col = ((x >> 3) >> sub_x) << sub_x;
                let loop_row = ((y >> 3) >> sub_y) << sub_y;
                let m = self.mi[loop_row * self.mi_stride + loop_col];
                let mi_size = usize::from(m.mi_size);
                let tx_size = usize::from(m.tx_size);
                let tx_sz = if plane > 0 {
                    if mi_size < BLOCK_8X8 {
                        TX_4X4
                    } else {
                        tx_size.min(MAX_TXSIZE[UV_BLOCK_SIZE[mi_size]])
                    }
                } else {
                    tx_size
                };

                let sb_size = if sub == 0 {
                    mi_size
                } else {
                    mi_size.max(BLOCK_16X16)
                };
                let is_block_edge = if pass == 0 {
                    (x & ((8 * NUM_8X8_W[sb_size]) - 1)) == 0
                } else {
                    (y & ((8 * NUM_8X8_H[sb_size]) - 1)) == 0
                };
                let is_tx_edge = if pass == 1
                    && sub_x == 1
                    && (self.mi_cols & 1) != 0
                    && (edge & 1) != 0
                    && (x + 8) >= max_x_px
                {
                    false
                } else {
                    (edge & ((1 << tx_sz) - 1)) == 0
                };
                let is_intra = m.ref_frame == INTRA_FRAME;
                if is_block_edge || (is_tx_edge && (is_intra || !m.skip)) {
                    let mode_type = usize::from(
                        m.y_mode == NEARESTMV || m.y_mode == NEARMV || m.y_mode == NEWMV,
                    );
                    let lvl = lvl_lookup[usize::from(m.ref_frame)][mode_type];
                    if lvl != 0 {
                        let base_size = if tx_sz == TX_4X4 && is_32_edge {
                            TX_8X8
                        } else {
                            tx_sz.min(TX_16X16)
                        };
                        let filter_size = if (pass == 0
                            && sub_x == 1
                            && base_size == TX_16X16
                            && (x >> 3) == self.mi_cols - 1)
                            || (pass == 1
                                && sub_y == 1
                                && base_size == TX_16X16
                                && (y >> 3) == self.mi_rows - 1)
                        {
                            TX_8X8
                        } else {
                            base_size
                        };

                        let limit = if sharp > 0 {
                            (lvl >> sharp_shift).clamp(1, 9 - sharp)
                        } else {
                            (lvl >> sharp_shift).max(1)
                        };
                        let blimit = 2 * i32::from(lvl + 2) + i32::from(limit);
                        let thresh = i32::from(lvl >> 4);

                        let px = x >> sub_x;
                        let py = y >> sub_y;
                        let mut center = (py * stride + px) as isize;
                        let rem = if pass == 0 {
                            (max_y_px - y) >> sub_y
                        } else {
                            (max_x_px - x) >> sub_x
                        };
                        let count = seg_px.min(rem);
                        for _ in 0..count {
                            filter_sample(
                                buf,
                                center,
                                step_px,
                                i32::from(limit),
                                blimit,
                                thresh,
                                filter_size,
                            );
                            center += along_step;
                        }
                    }
                }
                i0 += seg_px;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Loop filter sample kernels (spec section 8.8.5)
// ---------------------------------------------------------------------------

fn filter_sample(
    buf: &mut [u8],
    center: isize,
    step: isize,
    limit: i32,
    blimit: i32,
    thresh: i32,
    filter_size: usize,
) {
    let at = |buf: &[u8], k: isize| i32::from(buf[(center + k * step) as usize]);
    let q0 = at(buf, 0);
    let q1 = at(buf, 1);
    let q2 = at(buf, 2);
    let q3 = at(buf, 3);
    let p0 = at(buf, -1);
    let p1 = at(buf, -2);
    let p2 = at(buf, -3);
    let p3 = at(buf, -4);

    if (p3 - p2).abs() > limit
        || (p2 - p1).abs() > limit
        || (p1 - p0).abs() > limit
        || (q1 - q0).abs() > limit
        || (q2 - q1).abs() > limit
        || (q3 - q2).abs() > limit
        || (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 > blimit
    {
        return;
    }

    let flat = filter_size >= TX_8X8
        && (p1 - p0).abs() <= 1
        && (q1 - q0).abs() <= 1
        && (p2 - p0).abs() <= 1
        && (q2 - q0).abs() <= 1
        && (p3 - p0).abs() <= 1
        && (q3 - q0).abs() <= 1;

    if !flat {
        // Narrow filter (spec section 8.8.5.2).
        let hev = (p1 - p0).abs() > thresh || (q1 - q0).abs() > thresh;
        let ps1 = p1 - 128;
        let ps0 = p0 - 128;
        let qs0 = q0 - 128;
        let qs1 = q1 - 128;
        let mut f = if hev { (ps1 - qs1).clamp(-128, 127) } else { 0 };
        f = (f + 3 * (qs0 - ps0)).clamp(-128, 127);
        let f1 = (f + 4).clamp(-128, 127) >> 3;
        let f2 = (f + 3).clamp(-128, 127) >> 3;
        buf[center as usize] = ((qs0 - f1).clamp(-128, 127) + 128) as u8;
        buf[(center - step) as usize] = ((ps0 + f2).clamp(-128, 127) + 128) as u8;
        if !hev {
            let f3 = round2(f1, 1);
            buf[(center + step) as usize] = ((qs1 - f3).clamp(-128, 127) + 128) as u8;
            buf[(center - 2 * step) as usize] = ((ps1 + f3).clamp(-128, 127) + 128) as u8;
        }
        return;
    }

    let p4 = if filter_size >= TX_16X16 {
        at(buf, -5)
    } else {
        0
    };
    let p5 = if filter_size >= TX_16X16 {
        at(buf, -6)
    } else {
        0
    };
    let p6 = if filter_size >= TX_16X16 {
        at(buf, -7)
    } else {
        0
    };
    let p7 = if filter_size >= TX_16X16 {
        at(buf, -8)
    } else {
        0
    };
    let q4 = if filter_size >= TX_16X16 {
        at(buf, 4)
    } else {
        0
    };
    let q5 = if filter_size >= TX_16X16 {
        at(buf, 5)
    } else {
        0
    };
    let q6 = if filter_size >= TX_16X16 {
        at(buf, 6)
    } else {
        0
    };
    let q7 = if filter_size >= TX_16X16 {
        at(buf, 7)
    } else {
        0
    };

    let flat2 = filter_size >= TX_16X16
        && (p7 - p0).abs() <= 1
        && (q7 - q0).abs() <= 1
        && (p6 - p0).abs() <= 1
        && (q6 - q0).abs() <= 1
        && (p5 - p0).abs() <= 1
        && (q5 - q0).abs() <= 1
        && (p4 - p0).abs() <= 1
        && (q4 - q0).abs() <= 1;

    // Wide filter (spec section 8.8.5.3): log2_size = 3 (n = 3) or 4 (n = 7).
    let (log2_size, n, samples) = if flat2 {
        (
            4u32,
            7isize,
            [
                p7, p6, p5, p4, p3, p2, p1, p0, q0, q1, q2, q3, q4, q5, q6, q7,
            ],
        )
    } else {
        (
            3u32,
            3isize,
            [p3, p2, p1, p0, q0, q1, q2, q3, 0, 0, 0, 0, 0, 0, 0, 0],
        )
    };
    let len = (2 * n) as usize;
    let hi = (len + 1) as isize;
    let mut out = [0u8; 14];
    for (idx, dst) in out.iter_mut().enumerate().take(len) {
        let i = idx as isize + 1;
        let mut t = samples[i as usize];
        for j in -n..=n {
            let p = (i + j).clamp(0, hi) as usize;
            t += samples[p];
        }
        *dst = round2(t, log2_size) as u8;
    }
    for (idx, &val) in out.iter().enumerate().take(len) {
        let off = idx as isize - n;
        buf[(center + off * step) as usize] = val;
    }
}
