//! Tile, partition, mode, motion vector and token decoding (VP9 spec 6.4-6.5).

use super::tables::{
    KF_PARTITION_PROBS, KF_UV_MODE_PROBS, KF_Y_MODE_PROBS, PARETO, SCAN_16, SCAN_32, SCAN_4, SCAN_8,
};
use super::*;

impl Vp9Decoder {
    // -----------------------------------------------------------------------
    // Tile, partition, block and mode decoding (spec sections 6.4 and 6.5)
    // -----------------------------------------------------------------------

    pub(super) fn decode_tile(
        &mut self,
        hdr: &FrameHeader,
        bd: &mut BoolDecoder<'_>,
    ) -> Result<(), DecodeError> {
        self.above_part.fill(0);
        for plane in &mut self.above_nz {
            plane.fill(0);
        }
        let mut r = 0;
        while r < self.mi_rows {
            self.left_part = [0; 8];
            self.left_nz = [[0; 16]; 3];
            let mut c = 0;
            while c < self.mi_cols {
                self.decode_partition(hdr, bd, r, c, BLOCK_64X64)?;
                c += 8;
            }
            r += 8;
        }
        Ok(())
    }

    fn decode_partition(
        &mut self,
        hdr: &FrameHeader,
        bd: &mut BoolDecoder<'_>,
        r: usize,
        c: usize,
        bsize: usize,
    ) -> Result<(), DecodeError> {
        if r >= self.mi_rows || c >= self.mi_cols {
            return Ok(());
        }
        let num8x8 = NUM_8X8_W[bsize];
        let half = num8x8 >> 1;
        let has_rows = r + half < self.mi_rows;
        let has_cols = c + half < self.mi_cols;

        let bsl = usize::from(MI_WIDTH_LOG2[bsize]);
        let boffset = 3 - bsl;
        let mut above = 0u8;
        let mut left = 0u8;
        for i in 0..num8x8 {
            above |= self.above_part[c + i];
            left |= self.left_part[(r + i) & 7];
        }
        let above_bit = usize::from((above & (1 << boffset)) != 0);
        let left_bit = usize::from((left & (1 << boffset)) != 0);
        let ctx = bsl * 4 + left_bit * 2 + above_bit;
        let probs = if hdr.frame_is_intra {
            &KF_PARTITION_PROBS[ctx]
        } else {
            &self.probs.partition[ctx]
        };

        let partition = if has_rows && has_cols {
            bd.read_tree(&PARTITION_TREE, probs)
        } else if has_cols {
            if bd.read_bool(probs[1]) != 0 {
                PARTITION_SPLIT
            } else {
                PARTITION_HORZ
            }
        } else if has_rows {
            if bd.read_bool(probs[2]) != 0 {
                PARTITION_SPLIT
            } else {
                PARTITION_VERT
            }
        } else {
            PARTITION_SPLIT
        };

        let subsize = subsize_lookup(partition, bsize);
        if subsize < BLOCK_8X8 || partition == PARTITION_NONE {
            self.decode_block(hdr, bd, r, c, subsize)?;
        } else if partition == PARTITION_HORZ {
            self.decode_block(hdr, bd, r, c, subsize)?;
            if has_rows {
                self.decode_block(hdr, bd, r + half, c, subsize)?;
            }
        } else if partition == PARTITION_VERT {
            self.decode_block(hdr, bd, r, c, subsize)?;
            if has_cols {
                self.decode_block(hdr, bd, r, c + half, subsize)?;
            }
        } else {
            self.decode_partition(hdr, bd, r, c, subsize)?;
            self.decode_partition(hdr, bd, r, c + half, subsize)?;
            self.decode_partition(hdr, bd, r + half, c, subsize)?;
            self.decode_partition(hdr, bd, r + half, c + half, subsize)?;
        }

        if bsize == BLOCK_8X8 || partition != PARTITION_SPLIT {
            let a_val = 15u8 >> B_WIDTH_LOG2[subsize];
            let l_val = 15u8 >> B_HEIGHT_LOG2[subsize];
            for i in 0..num8x8 {
                self.above_part[c + i] = a_val;
                self.left_part[(r + i) & 7] = l_val;
            }
        }
        Ok(())
    }

    fn read_tx_size(
        &self,
        hdr: &FrameHeader,
        bd: &mut BoolDecoder<'_>,
        r: usize,
        c: usize,
        mi_size: usize,
        allow_select: bool,
    ) -> usize {
        let max_tx = MAX_TXSIZE[mi_size];
        if allow_select && hdr.tx_mode == TX_MODE_SELECT && mi_size >= BLOCK_8X8 {
            let avail_u = r > 0;
            let avail_l = c > 0;
            let mut above = max_tx;
            let mut left = max_tx;
            if avail_u {
                let m = self.mi[(r - 1) * self.mi_stride + c];
                if !m.skip {
                    above = usize::from(m.tx_size);
                }
            }
            if avail_l {
                let m = self.mi[r * self.mi_stride + (c - 1)];
                if !m.skip {
                    left = usize::from(m.tx_size);
                }
            }
            if !avail_l {
                left = above;
            }
            if !avail_u {
                above = left;
            }
            let ctx = usize::from((above + left) > max_tx);
            let probs = &self.probs.tx[max_tx - 1][ctx];
            let tree: &[i8] = match max_tx {
                TX_32X32 => &TX_SIZE_32_TREE,
                TX_16X16 => &TX_SIZE_16_TREE,
                _ => &TX_SIZE_8_TREE,
            };
            usize::from(bd.read_tree(tree, probs))
        } else {
            max_tx.min(usize::from(hdr.tx_mode))
        }
    }

    fn decode_block(
        &mut self,
        hdr: &FrameHeader,
        bd: &mut BoolDecoder<'_>,
        r: usize,
        c: usize,
        mi_size: usize,
    ) -> Result<(), DecodeError> {
        let avail_u = r > 0;
        let avail_l = c > 0;
        let skip_ctx = usize::from(avail_u && self.mi[(r - 1) * self.mi_stride + c].skip)
            + usize::from(avail_l && self.mi[r * self.mi_stride + (c - 1)].skip);
        let mut skip = bd.read_bool(self.probs.skip[skip_ctx]) != 0;

        let is_inter;
        let tx_size;
        let y_mode;
        let uv_mode;
        let mut sub_modes = [DC_PRED; 4];
        let mut ref_frame = INTRA_FRAME;
        let mut interp_filter = EIGHTTAP;
        let mut block_mvs = [[0i32; 2]; 4];

        if hdr.frame_is_intra {
            is_inter = false;
            tx_size = self.read_tx_size(hdr, bd, r, c, mi_size, true);
            if mi_size >= BLOCK_8X8 {
                let above_m = if avail_u {
                    usize::from(self.mi[(r - 1) * self.mi_stride + c].sub_modes[2])
                } else {
                    usize::from(DC_PRED)
                };
                let left_m = if avail_l {
                    usize::from(self.mi[r * self.mi_stride + (c - 1)].sub_modes[1])
                } else {
                    usize::from(DC_PRED)
                };
                let off = (above_m * 10 + left_m) * 9;
                y_mode = bd.read_tree(&INTRA_MODE_TREE, &KF_Y_MODE_PROBS[off..off + 9]);
                sub_modes = [y_mode; 4];
            } else {
                let nw = NUM_4X4_W[mi_size];
                let nh = NUM_4X4_H[mi_size];
                let mut last_mode = DC_PRED;
                let mut idy = 0;
                while idy < 2 {
                    let mut idx = 0;
                    while idx < 2 {
                        let above_m = if idy > 0 {
                            usize::from(sub_modes[idx])
                        } else if avail_u {
                            usize::from(self.mi[(r - 1) * self.mi_stride + c].sub_modes[2 + idx])
                        } else {
                            usize::from(DC_PRED)
                        };
                        let left_m = if idx > 0 {
                            usize::from(sub_modes[idy * 2])
                        } else if avail_l {
                            usize::from(
                                self.mi[r * self.mi_stride + (c - 1)].sub_modes[1 + idy * 2],
                            )
                        } else {
                            usize::from(DC_PRED)
                        };
                        let off = (above_m * 10 + left_m) * 9;
                        last_mode = bd.read_tree(&INTRA_MODE_TREE, &KF_Y_MODE_PROBS[off..off + 9]);
                        for y2 in 0..nh {
                            for x2 in 0..nw {
                                sub_modes[(idy + y2) * 2 + idx + x2] = last_mode;
                            }
                        }
                        idx += nw;
                    }
                    idy += nh;
                }
                y_mode = last_mode;
            }
            uv_mode = bd.read_tree(&INTRA_MODE_TREE, &KF_UV_MODE_PROBS[usize::from(y_mode)]);
        } else {
            let above_ref = if avail_u {
                self.mi[(r - 1) * self.mi_stride + c].ref_frame
            } else {
                INTRA_FRAME
            };
            let left_ref = if avail_l {
                self.mi[r * self.mi_stride + (c - 1)].ref_frame
            } else {
                INTRA_FRAME
            };
            let above_intra = above_ref == INTRA_FRAME;
            let left_intra = left_ref == INTRA_FRAME;

            let is_inter_ctx = if avail_u && avail_l {
                if left_intra && above_intra {
                    3
                } else {
                    usize::from(left_intra || above_intra)
                }
            } else if avail_u || avail_l {
                2 * usize::from(if avail_u { above_intra } else { left_intra })
            } else {
                0
            };
            is_inter = bd.read_bool(self.probs.is_inter[is_inter_ctx]) != 0;
            tx_size = self.read_tx_size(hdr, bd, r, c, mi_size, !skip || !is_inter);

            if !is_inter {
                if mi_size >= BLOCK_8X8 {
                    y_mode =
                        bd.read_tree(&INTRA_MODE_TREE, &self.probs.y_mode[SIZE_GROUP[mi_size]]);
                    sub_modes = [y_mode; 4];
                } else {
                    let nw = NUM_4X4_W[mi_size];
                    let nh = NUM_4X4_H[mi_size];
                    let mut last_mode = DC_PRED;
                    let mut idy = 0;
                    while idy < 2 {
                        let mut idx = 0;
                        while idx < 2 {
                            last_mode = bd.read_tree(&INTRA_MODE_TREE, &self.probs.y_mode[0]);
                            for y2 in 0..nh {
                                for x2 in 0..nw {
                                    sub_modes[(idy + y2) * 2 + idx + x2] = last_mode;
                                }
                            }
                            idx += nw;
                        }
                        idy += nh;
                    }
                    y_mode = last_mode;
                }
                uv_mode = bd.read_tree(
                    &INTRA_MODE_TREE,
                    &DEFAULT_UV_MODE_PROBS[usize::from(y_mode)],
                );
            } else {
                // Single-reference mode (spec section 9.3.2).
                let p1_ctx = single_ref_p1_ctx(avail_u, avail_l, above_ref, left_ref);
                if bd.read_bool(self.probs.single_ref[p1_ctx][0]) != 0 {
                    let p2_ctx = single_ref_p2_ctx(avail_u, avail_l, above_ref, left_ref);
                    ref_frame = if bd.read_bool(self.probs.single_ref[p2_ctx][1]) != 0 {
                        ALTREF_FRAME
                    } else {
                        GOLDEN_FRAME
                    };
                } else {
                    ref_frame = LAST_FRAME;
                }

                let (mut ref_list, mode_ctx) = self.find_mv_refs(r, c, mi_size, ref_frame, -1);
                let (mut nearest, mut near, best) =
                    self.find_best_ref_mvs(hdr, r, c, mi_size, &mut ref_list);

                let mut mode = ZEROMV;
                if mi_size >= BLOCK_8X8 {
                    mode = NEARESTMV
                        + bd.read_tree(&INTER_MODE_TREE, &self.probs.inter_mode[mode_ctx]);
                }

                interp_filter = if hdr.interp_filter == SWITCHABLE {
                    let left_if = if avail_l && left_ref > INTRA_FRAME {
                        self.mi[r * self.mi_stride + (c - 1)].interp_filter
                    } else {
                        3
                    };
                    let above_if = if avail_u && above_ref > INTRA_FRAME {
                        self.mi[(r - 1) * self.mi_stride + c].interp_filter
                    } else {
                        3
                    };
                    let ctx = if left_if == above_if {
                        usize::from(left_if)
                    } else if left_if == 3 {
                        usize::from(above_if)
                    } else if above_if == 3 {
                        usize::from(left_if)
                    } else {
                        3
                    };
                    bd.read_tree(&INTERP_FILTER_TREE, &self.probs.interp_filter[ctx])
                } else {
                    hdr.interp_filter
                };

                if mi_size < BLOCK_8X8 {
                    let nw = NUM_4X4_W[mi_size];
                    let nh = NUM_4X4_H[mi_size];
                    let mut idy = 0;
                    while idy < 2 {
                        let mut idx = 0;
                        while idx < 2 {
                            mode = NEARESTMV
                                + bd.read_tree(&INTER_MODE_TREE, &self.probs.inter_mode[mode_ctx]);
                            if mode == NEARESTMV || mode == NEARMV {
                                let (sn, snear) = self.append_sub8x8_mvs(
                                    r,
                                    c,
                                    mi_size,
                                    ref_frame,
                                    idy * 2 + idx,
                                    &block_mvs,
                                );
                                nearest = sn;
                                near = snear;
                            }
                            let mv = self.assign_mv(hdr, bd, mode, nearest, near, best);
                            for y2 in 0..nh {
                                for x2 in 0..nw {
                                    block_mvs[(idy + y2) * 2 + idx + x2] = mv;
                                }
                            }
                            idx += nw;
                        }
                        idy += nh;
                    }
                } else {
                    let mv = self.assign_mv(hdr, bd, mode, nearest, near, best);
                    block_mvs = [mv; 4];
                }
                y_mode = mode;
                uv_mode = DC_PRED;
            }
        }

        // Prediction, token decoding, and reconstruction (spec section 6.4.21).
        let bsize = mi_size.max(BLOCK_8X8);
        let mut eob_total = 0u32;

        for plane in 0..3usize {
            let sub = usize::from(plane > 0);
            let tx_sz = if plane > 0 {
                if mi_size < BLOCK_8X8 {
                    TX_4X4
                } else {
                    tx_size.min(MAX_TXSIZE[UV_BLOCK_SIZE[mi_size]])
                }
            } else {
                tx_size
            };
            let step = 1usize << tx_sz;
            let plane_sz = if plane > 0 {
                UV_BLOCK_SIZE[bsize]
            } else {
                bsize
            };
            let n4w = NUM_4X4_W[plane_sz];
            let n4h = NUM_4X4_H[plane_sz];
            let base_x = (c * 8) >> sub;
            let base_y = (r * 8) >> sub;

            if is_inter {
                let ref_slot = self.ref_slots
                    [usize::from(hdr.ref_frame_idx[usize::from(ref_frame - LAST_FRAME)])];
                if mi_size < BLOCK_8X8 {
                    for y in 0..n4h {
                        for x in 0..n4w {
                            self.predict_inter(
                                plane,
                                ref_slot,
                                interp_filter,
                                r,
                                c,
                                mi_size,
                                base_x + 4 * x,
                                base_y + 4 * y,
                                4,
                                4,
                                y * n4w + x,
                                &block_mvs,
                            );
                        }
                    }
                } else {
                    self.predict_inter(
                        plane,
                        ref_slot,
                        interp_filter,
                        r,
                        c,
                        mi_size,
                        base_x,
                        base_y,
                        n4w * 4,
                        n4h * 4,
                        0,
                        &block_mvs,
                    );
                }
            }

            let max_x = (self.mi_cols * 8) >> sub;
            let max_y = (self.mi_rows * 8) >> sub;
            let mut block_idx = 0usize;
            let mut y = 0;
            while y < n4h {
                let mut x = 0;
                while x < n4w {
                    let start_x = base_x + 4 * x;
                    let start_y = base_y + 4 * y;
                    let mut nonzero = 0u8;
                    if start_x < max_x && start_y < max_y {
                        if !is_inter {
                            let mode = if plane > 0 {
                                uv_mode
                            } else if mi_size >= BLOCK_8X8 {
                                y_mode
                            } else {
                                sub_modes[block_idx]
                            };
                            self.predict_intra(
                                plane,
                                start_x,
                                start_y,
                                avail_l || x > 0,
                                avail_u || y > 0,
                                x + step < n4w,
                                tx_sz,
                                mode,
                            );
                        }
                        if !skip {
                            let tx_type = if plane > 0 || tx_sz == TX_32X32 {
                                DCT_DCT
                            } else if tx_sz == TX_4X4 {
                                if is_inter {
                                    DCT_DCT
                                } else {
                                    let m = if mi_size < BLOCK_8X8 {
                                        sub_modes[block_idx]
                                    } else {
                                        y_mode
                                    };
                                    MODE_TO_TXFM[usize::from(m)]
                                }
                            } else {
                                MODE_TO_TXFM[usize::from(y_mode)]
                            };
                            let eob = self.decode_tokens(
                                bd, plane, start_x, start_y, tx_sz, tx_type, is_inter,
                            );
                            if eob > 0 {
                                nonzero = 1;
                                eob_total += 1;
                                self.reconstruct(hdr, plane, start_x, start_y, tx_sz, tx_type);
                            }
                        }
                    }
                    let mask = (16 >> sub) - 1;
                    for i in 0..step {
                        self.above_nz[plane][(start_x >> 2) + i] = nonzero;
                        self.left_nz[plane][((start_y >> 2) + i) & mask] = nonzero;
                    }
                    block_idx += 1;
                    x += step;
                }
                y += step;
            }
        }

        if is_inter && mi_size >= BLOCK_8X8 && eob_total == 0 {
            skip = true;
        }

        let info = MiInfo {
            skip,
            tx_size: tx_size as u8,
            mi_size: mi_size as u8,
            y_mode,
            ref_frame,
            interp_filter,
            mv: [block_mvs[3][0] as i16, block_mvs[3][1] as i16],
            sub_mvs: [
                [block_mvs[0][0] as i16, block_mvs[0][1] as i16],
                [block_mvs[1][0] as i16, block_mvs[1][1] as i16],
                [block_mvs[2][0] as i16, block_mvs[2][1] as i16],
                [block_mvs[3][0] as i16, block_mvs[3][1] as i16],
            ],
            sub_modes,
        };
        let bh = NUM_8X8_H[mi_size];
        let bw = NUM_8X8_W[mi_size];
        for dy in 0..bh {
            let row_off = (r + dy) * self.mi_stride + c;
            for dx in 0..bw {
                self.mi[row_off + dx] = info;
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Motion vector prediction and decoding (spec sections 6.4.18-20 and 6.5)
    // -----------------------------------------------------------------------

    fn clamp_mv_row(&self, r: usize, mi_size: usize, mvec: i32, border: i32) -> i32 {
        let bh = NUM_8X8_H[mi_size] as i32;
        let top = -((r as i32 * 8) * 8);
        let bottom = ((self.mi_rows as i32 - bh - r as i32) * 8) * 8;
        mvec.clamp(top - border, bottom + border)
    }

    fn clamp_mv_col(&self, c: usize, mi_size: usize, mvec: i32, border: i32) -> i32 {
        let bw = NUM_8X8_W[mi_size] as i32;
        let left = -((c as i32 * 8) * 8);
        let right = ((self.mi_cols as i32 - bw - c as i32) * 8) * 8;
        mvec.clamp(left - border, right + border)
    }

    fn is_inside(&self, r: i32, c: i32) -> bool {
        r >= 0 && (r as usize) < self.mi_rows && c >= 0 && (c as usize) < self.mi_cols
    }

    fn find_mv_refs(
        &self,
        mi_row: usize,
        mi_col: usize,
        mi_size: usize,
        ref_frame: u8,
        block: i32,
    ) -> ([[i32; 2]; 2], usize) {
        let mut ref_list = [[0i32; 2]; 2];
        let mut count = 0usize;
        let mut diff_found = false;
        let mut ctx_counter = 0usize;
        let search = &MV_REF_BLOCKS[mi_size];

        let mut add_mv = |mv: [i32; 2]| {
            if count < 2 && (count == 0 || mv != ref_list[0]) {
                ref_list[count] = mv;
                count += 1;
            }
        };

        for &(dr, dc) in &search[0..2] {
            let cr = mi_row as i32 + i32::from(dr);
            let cc = mi_col as i32 + i32::from(dc);
            if self.is_inside(cr, cc) {
                diff_found = true;
                let m = &self.mi[cr as usize * self.mi_stride + cc as usize];
                ctx_counter += usize::from(MODE_2_COUNTER[usize::from(m.y_mode)]);
                if m.ref_frame == ref_frame {
                    let sub_idx = if block >= 0 {
                        IDX_N_COL_TO_SUBBLOCK[block as usize][usize::from(dc == 0)]
                    } else {
                        3
                    };
                    let mv = m.sub_mvs[sub_idx];
                    add_mv([i32::from(mv[0]), i32::from(mv[1])]);
                }
            }
        }

        for &(dr, dc) in &search[2..8] {
            let cr = mi_row as i32 + i32::from(dr);
            let cc = mi_col as i32 + i32::from(dc);
            if self.is_inside(cr, cc) {
                diff_found = true;
                let m = &self.mi[cr as usize * self.mi_stride + cc as usize];
                if m.ref_frame == ref_frame {
                    add_mv([i32::from(m.mv[0]), i32::from(m.mv[1])]);
                }
            }
        }

        if self.has_prev {
            let idx = mi_row * self.mi_stride + mi_col;
            if self.prev_ref[idx] == ref_frame {
                let mv = self.prev_mv[idx];
                add_mv([i32::from(mv[0]), i32::from(mv[1])]);
            }
        }

        if diff_found {
            for &(dr, dc) in search {
                let cr = mi_row as i32 + i32::from(dr);
                let cc = mi_col as i32 + i32::from(dc);
                if self.is_inside(cr, cc) {
                    let m = &self.mi[cr as usize * self.mi_stride + cc as usize];
                    if m.ref_frame > INTRA_FRAME && m.ref_frame != ref_frame {
                        // All sign biases are 0, so scale_mv is identity.
                        add_mv([i32::from(m.mv[0]), i32::from(m.mv[1])]);
                    }
                }
            }
        }

        if self.has_prev {
            let idx = mi_row * self.mi_stride + mi_col;
            let pr = self.prev_ref[idx];
            if pr > INTRA_FRAME && pr != ref_frame {
                let mv = self.prev_mv[idx];
                add_mv([i32::from(mv[0]), i32::from(mv[1])]);
            }
        }

        for mv in &mut ref_list {
            mv[0] = self.clamp_mv_row(mi_row, mi_size, mv[0], MV_BORDER);
            mv[1] = self.clamp_mv_col(mi_col, mi_size, mv[1], MV_BORDER);
        }
        (ref_list, usize::from(COUNTER_TO_CONTEXT[ctx_counter]))
    }

    fn find_best_ref_mvs(
        &self,
        hdr: &FrameHeader,
        mi_row: usize,
        mi_col: usize,
        mi_size: usize,
        ref_list: &mut [[i32; 2]; 2],
    ) -> ([i32; 2], [i32; 2], [i32; 2]) {
        let border = (BORDER_IN_PIXELS - INTERP_EXTEND) << 3;
        for mv in ref_list.iter_mut() {
            let mut dr = mv[0];
            let mut dc = mv[1];
            if !hdr.allow_high_precision_mv || !use_mv_hp(*mv) {
                if (dr & 1) != 0 {
                    dr += if dr > 0 { -1 } else { 1 };
                }
                if (dc & 1) != 0 {
                    dc += if dc > 0 { -1 } else { 1 };
                }
            }
            mv[0] = self.clamp_mv_row(mi_row, mi_size, dr, border);
            mv[1] = self.clamp_mv_col(mi_col, mi_size, dc, border);
        }
        (ref_list[0], ref_list[1], ref_list[0])
    }

    fn append_sub8x8_mvs(
        &self,
        mi_row: usize,
        mi_col: usize,
        mi_size: usize,
        ref_frame: u8,
        block: usize,
        block_mvs: &[[i32; 2]; 4],
    ) -> ([i32; 2], [i32; 2]) {
        let (ref_list, _) = self.find_mv_refs(mi_row, mi_col, mi_size, ref_frame, block as i32);
        let mut out = [[0i32; 2]; 2];
        let mut dst;
        if block == 0 {
            out = ref_list;
            dst = 2;
        } else if block <= 2 {
            out[0] = block_mvs[0];
            dst = 1;
        } else {
            out[0] = block_mvs[2];
            dst = 1;
            for idx in (0..=1).rev() {
                if dst < 2 && block_mvs[idx] != out[0] {
                    out[dst] = block_mvs[idx];
                    dst += 1;
                }
            }
        }
        for mv in ref_list {
            if dst < 2 && mv != out[0] {
                out[dst] = mv;
                dst += 1;
            }
        }
        (out[0], out[1])
    }

    fn assign_mv(
        &self,
        hdr: &FrameHeader,
        bd: &mut BoolDecoder<'_>,
        mode: u8,
        nearest: [i32; 2],
        near: [i32; 2],
        best: [i32; 2],
    ) -> [i32; 2] {
        match mode {
            NEWMV => {
                let use_hp = hdr.allow_high_precision_mv && use_mv_hp(best);
                let joint = bd.read_tree(&MV_JOINT_TREE, &self.probs.mv_joint);
                let mut diff = [0i32; 2];
                if joint == MV_JOINT_HZVNZ || joint == MV_JOINT_HNZVNZ {
                    diff[0] = self.read_mv_component(bd, 0, use_hp);
                }
                if joint == MV_JOINT_HNZVZ || joint == MV_JOINT_HNZVNZ {
                    diff[1] = self.read_mv_component(bd, 1, use_hp);
                }
                [best[0].wrapping_add(diff[0]), best[1].wrapping_add(diff[1])]
            }
            NEARESTMV => nearest,
            NEARMV => near,
            _ => [0, 0],
        }
    }

    fn read_mv_component(&self, bd: &mut BoolDecoder<'_>, comp: usize, use_hp: bool) -> i32 {
        let sign = bd.read_bool(self.probs.mv_sign[comp]);
        let class = usize::from(bd.read_tree(&MV_CLASS_TREE, &self.probs.mv_class[comp]));
        let mag = if class == 0 {
            let c0_bit = usize::from(bd.read_bool(self.probs.mv_class0_bit[comp]));
            let fr = i32::from(bd.read_tree(&MV_FR_TREE, &self.probs.mv_class0_fr[comp][c0_bit]));
            let hp = if use_hp {
                i32::from(bd.read_bool(self.probs.mv_class0_hp[comp]))
            } else {
                1
            };
            (((c0_bit as i32) << 3) | (fr << 1) | hp) + 1
        } else {
            let mut d = 0i32;
            for i in 0..class {
                d |= i32::from(bd.read_bool(self.probs.mv_bits[comp][i])) << i;
            }
            let base = 2i32 << (class + 2);
            let fr = i32::from(bd.read_tree(&MV_FR_TREE, &self.probs.mv_fr[comp]));
            let hp = if use_hp {
                i32::from(bd.read_bool(self.probs.mv_hp[comp]))
            } else {
                1
            };
            base + ((d << 3) | (fr << 1) | hp) + 1
        };
        if sign != 0 {
            -mag
        } else {
            mag
        }
    }

    // -----------------------------------------------------------------------
    // Token decoding (spec sections 6.4.24-26 and 9.3.2)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn decode_tokens(
        &mut self,
        bd: &mut BoolDecoder<'_>,
        plane: usize,
        start_x: usize,
        start_y: usize,
        tx_sz: usize,
        tx_type: u8,
        is_inter: bool,
    ) -> usize {
        let seg_eob = 16usize << (tx_sz << 1);
        let n = 4usize << tx_sz;
        let sub = usize::from(plane > 0);
        let max_x = (2 * self.mi_cols) >> sub;
        let max_y = (2 * self.mi_rows) >> sub;
        let x4 = start_x >> 2;
        let y4 = start_y >> 2;
        let mask = (16 >> sub) - 1;
        let num_pts = 1usize << tx_sz;

        let mut above = 0u8;
        let mut left = 0u8;
        for i in 0..num_pts {
            if x4 + i < max_x {
                above |= self.above_nz[plane][x4 + i];
            }
            if y4 + i < max_y {
                left |= self.left_nz[plane][(y4 + i) & mask];
            }
        }
        let dc_ctx = usize::from(above + left);

        let scan_kind = match tx_type {
            ADST_DCT => 1,
            DCT_ADST => 2,
            _ => 0,
        };
        let coef_base = ((tx_sz * 2 + sub) * 2 + usize::from(is_inter)) * 6 * 18;
        let mut check_eob = true;
        let mut c = 0usize;

        while c < seg_eob {
            let pos = match tx_sz {
                TX_4X4 => usize::from(SCAN_4[scan_kind][c]),
                TX_8X8 => usize::from(SCAN_8[scan_kind][c]),
                TX_16X16 => usize::from(SCAN_16[scan_kind][c]),
                _ => usize::from(SCAN_32[c]),
            };
            let band = coef_band(tx_sz, c);
            let ctx = if c == 0 {
                dc_ctx
            } else {
                let row = pos / n;
                let col = pos % n;
                let (nb0, nb1) = if row > 0 && col > 0 {
                    let a = (row - 1) * n + col;
                    let a2 = row * n + col - 1;
                    if tx_type == DCT_ADST {
                        (a, a)
                    } else if tx_type == ADST_DCT {
                        (a2, a2)
                    } else {
                        (a, a2)
                    }
                } else if row > 0 {
                    let a = (row - 1) * n + col;
                    (a, a)
                } else {
                    let a2 = row * n + col - 1;
                    (a2, a2)
                };
                usize::from(1 + self.token_cache[nb0] + self.token_cache[nb1]) >> 1
            };

            let p_off = coef_base + band * 18 + ctx * 3;
            let p0 = self.probs.coef[p_off];
            if check_eob && bd.read_bool(p0) == 0 {
                break;
            }
            let p1 = self.probs.coef[p_off + 1];
            let p2 = self.probs.coef[p_off + 2];

            // Decode token tree with Pareto probabilities for nodes >= 2.
            let mut node = 0isize;
            let token = loop {
                let idx = (node >> 1) as usize;
                let prob = match idx {
                    0 => p1,
                    1 => p2,
                    _ => pareto(idx - 2, p2),
                };
                let bit = usize::from(bd.read_bool(prob));
                node = isize::from(TOKEN_TREE[node as usize + bit]);
                if node <= 0 {
                    break (-node) as usize;
                }
            };

            self.token_cache[pos] = ENERGY_CLASS[token];
            if token == 0 {
                self.tokens[pos] = 0;
                check_eob = false;
            } else {
                let (cat, num_extra, mut coef) = EXTRA_BITS[token];
                let probs = CAT_PROBS[usize::from(cat)];
                for (e, &p) in probs.iter().enumerate().take(usize::from(num_extra)) {
                    let bit = i32::from(bd.read_bool(p));
                    coef += bit << (usize::from(num_extra) - 1 - e);
                }
                let sign = bd.read_bool(128);
                self.tokens[pos] = if sign != 0 { -coef } else { coef };
                check_eob = true;
            }
            c += 1;
        }

        if c > 0 {
            for i in c..seg_eob {
                let pos = match tx_sz {
                    TX_4X4 => usize::from(SCAN_4[scan_kind][i]),
                    TX_8X8 => usize::from(SCAN_8[scan_kind][i]),
                    TX_16X16 => usize::from(SCAN_16[scan_kind][i]),
                    _ => usize::from(SCAN_32[i]),
                };
                self.tokens[pos] = 0;
            }
        }
        c
    }
}

// ---------------------------------------------------------------------------
// Reference probability context helpers (spec section 9.3.2, single-ref only)
// ---------------------------------------------------------------------------

fn single_ref_p1_ctx(avail_u: bool, avail_l: bool, above_ref: u8, left_ref: u8) -> usize {
    let ai = above_ref == INTRA_FRAME;
    let li = left_ref == INTRA_FRAME;
    if avail_u && avail_l {
        if ai && li {
            2
        } else if li {
            4 * usize::from(above_ref == LAST_FRAME)
        } else if ai {
            4 * usize::from(left_ref == LAST_FRAME)
        } else {
            2 * usize::from(above_ref == LAST_FRAME) + 2 * usize::from(left_ref == LAST_FRAME)
        }
    } else if avail_u {
        if ai {
            2
        } else {
            4 * usize::from(above_ref == LAST_FRAME)
        }
    } else if avail_l {
        if li {
            2
        } else {
            4 * usize::from(left_ref == LAST_FRAME)
        }
    } else {
        2
    }
}

fn single_ref_p2_ctx(avail_u: bool, avail_l: bool, above_ref: u8, left_ref: u8) -> usize {
    let ai = above_ref == INTRA_FRAME;
    let li = left_ref == INTRA_FRAME;
    if avail_u && avail_l {
        if ai && li {
            2
        } else if li {
            if above_ref == LAST_FRAME {
                3
            } else {
                4 * usize::from(above_ref == GOLDEN_FRAME)
            }
        } else if ai {
            if left_ref == LAST_FRAME {
                3
            } else {
                4 * usize::from(left_ref == GOLDEN_FRAME)
            }
        } else if above_ref == LAST_FRAME && left_ref == LAST_FRAME {
            3
        } else if above_ref == LAST_FRAME {
            4 * usize::from(left_ref == GOLDEN_FRAME)
        } else if left_ref == LAST_FRAME {
            4 * usize::from(above_ref == GOLDEN_FRAME)
        } else {
            2 * usize::from(above_ref == GOLDEN_FRAME) + 2 * usize::from(left_ref == GOLDEN_FRAME)
        }
    } else if avail_u {
        if ai || above_ref == LAST_FRAME {
            2
        } else {
            4 * usize::from(above_ref == GOLDEN_FRAME)
        }
    } else if avail_l {
        if li || left_ref == LAST_FRAME {
            2
        } else {
            4 * usize::from(left_ref == GOLDEN_FRAME)
        }
    } else {
        2
    }
}

fn use_mv_hp(mv: [i32; 2]) -> bool {
    (mv[0].abs() >> 3) < COMPANDED_MVREF_THRESH && (mv[1].abs() >> 3) < COMPANDED_MVREF_THRESH
}

fn coef_band(tx_sz: usize, c: usize) -> usize {
    if tx_sz == TX_4X4 {
        const BAND_4X4: [u8; 16] = [0, 1, 1, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 5, 5, 5];
        usize::from(BAND_4X4[c])
    } else if c == 0 {
        0
    } else if c <= 2 {
        1
    } else if c <= 5 {
        2
    } else if c <= 9 {
        3
    } else if c <= 20 {
        4
    } else {
        5
    }
}

fn pareto(idx: usize, prob: u8) -> u8 {
    let x = usize::from(prob.saturating_sub(1)) >> 1;
    if (prob & 1) != 0 {
        PARETO[x][idx]
    } else {
        ((u16::from(PARETO[x][idx]) + u16::from(PARETO[x + 1][idx])) >> 1) as u8
    }
}
