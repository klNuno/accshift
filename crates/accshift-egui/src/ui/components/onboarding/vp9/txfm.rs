//! Dequantization and 1D/2D inverse transforms (VP9 spec 8.6-8.7).

use super::tables::{AC_QLOOKUP, COS64, DC_QLOOKUP};
use super::*;

impl Vp9Decoder {
    // -----------------------------------------------------------------------
    // Dequantization, 2D inverse transform and reconstruction (sections 8.6-8.7)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub(super) fn reconstruct(
        &mut self,
        hdr: &FrameHeader,
        plane: usize,
        x: usize,
        y: usize,
        tx_sz: usize,
        tx_type: u8,
        eob: usize,
    ) {
        let n = (tx_sz + 2) as u32;
        let size = 1usize << n;
        let is_32 = tx_sz == TX_32X32;
        let (dc_delta, ac_delta) = if plane > 0 {
            (hdr.delta_q_uv_dc, hdr.delta_q_uv_ac)
        } else {
            (hdr.delta_q_y_dc, 0)
        };
        let dc_q = i32::from(DC_QLOOKUP[(hdr.base_q_idx + dc_delta).clamp(0, 255) as usize]);
        let ac_q = i32::from(AC_QLOOKUP[(hdr.base_q_idx + ac_delta).clamp(0, 255) as usize]);
        let shift = (n + 2).min(6);

        // DC-only fast path (exact for 4x4..32x32 DCT_DCT).
        if eob == 1 && tx_type == DCT_DCT {
            let tok0 = self.tokens[0];
            self.tokens[0] = 0;
            let mut d = tok0.wrapping_mul(dc_q);
            if is_32 {
                d /= 2;
            }
            let d = round2_i64(i64::from(d) * 11585, 14);
            let d = round2_i64(i64::from(d) * 11585, 14);
            let dc = round2(d, shift);
            if dc != 0 {
                let (buf, stride) = self.pool[self.curr_slot].plane_mut(plane);
                for r in 0..size {
                    let row = &mut buf[(y + r) * stride + x..(y + r) * stride + x + size];
                    for px in row {
                        *px = clip_u8(i32::from(*px) + dc);
                    }
                }
            }
            return;
        }

        let row_is_adst = tx_type == DCT_ADST || tx_type == ADST_ADST;
        let col_is_adst = tx_type == ADST_DCT || tx_type == ADST_ADST;
        let mut t = [0i32; 32];

        // Dequantize + row transforms while clearing `self.tokens` for the next block.
        for r in 0..size {
            let off = r * size;
            let mut nz = false;
            for (c, slot) in t.iter_mut().enumerate().take(size) {
                let tok = self.tokens[off + c];
                if tok != 0 {
                    self.tokens[off + c] = 0;
                    let q = if r == 0 && c == 0 { dc_q } else { ac_q };
                    let v = tok.wrapping_mul(q);
                    *slot = if is_32 { v / 2 } else { v };
                    nz = true;
                } else {
                    *slot = 0;
                }
            }
            if nz {
                if row_is_adst {
                    iadst_1d(&mut t, n);
                } else {
                    idct_1d(&mut t, n);
                }
                self.dequant[off..off + size].copy_from_slice(&t[..size]);
            } else {
                self.dequant[off..off + size].fill(0);
            }
        }

        // Column transforms + final shift and accumulation onto prediction.
        let (buf, stride) = self.pool[self.curr_slot].plane_mut(plane);
        for c in 0..size {
            for (r, slot) in t.iter_mut().enumerate().take(size) {
                *slot = self.dequant[r * size + c];
            }
            if col_is_adst {
                iadst_1d(&mut t, n);
            } else {
                idct_1d(&mut t, n);
            }
            for (r, &val) in t.iter().enumerate().take(size) {
                let dst = (y + r) * stride + x + c;
                buf[dst] = clip_u8(i32::from(buf[dst]) + round2_i64(i64::from(val), shift));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 1D inverse DCT and ADST (spec section 8.7.1)
// ---------------------------------------------------------------------------

fn cos64(angle: i32) -> i64 {
    let a = (angle & 127) as usize;
    if a <= 32 {
        i64::from(COS64[a])
    } else if a <= 64 {
        -i64::from(COS64[64 - a])
    } else if a <= 96 {
        -i64::from(COS64[a - 64])
    } else {
        i64::from(COS64[128 - a])
    }
}

fn sin64(angle: i32) -> i64 {
    cos64(angle - 32)
}

#[inline]
fn brev(num_bits: u32, x: usize) -> usize {
    x.reverse_bits() >> (usize::BITS - num_bits)
}

fn butterfly(t: &mut [i32], a: usize, b: usize, angle: i32, flip: bool) {
    let ta = i64::from(t[a]);
    let tb = i64::from(t[b]);
    let c = cos64(angle);
    let s = sin64(angle);
    let x = round2_i64(ta * c - tb * s, 14);
    let y = round2_i64(ta * s + tb * c, 14);
    if flip {
        t[a] = y;
        t[b] = x;
    } else {
        t[a] = x;
        t[b] = y;
    }
}

fn hadamard(t: &mut [i32], a: usize, b: usize, flip: bool) {
    let (a, b) = if flip { (b, a) } else { (a, b) };
    let x = t[a];
    let y = t[b];
    t[a] = x.wrapping_add(y);
    t[b] = x.wrapping_sub(y);
}

fn sb(t: &[i32], s: &mut [i64], a: usize, b: usize, angle: i32) {
    let ta = i64::from(t[a]);
    let tb = i64::from(t[b]);
    let c = cos64(angle);
    let sn = sin64(angle);
    // All callers pass flip = 1.
    s[b] = ta * c - tb * sn;
    s[a] = ta * sn + tb * c;
}

fn sh(t: &mut [i32], s: &[i64], a: usize, b: usize) {
    t[a] = round2_i64(s[a] + s[b], 14);
    t[b] = round2_i64(s[a] - s[b], 14);
}

fn idct_1d(t: &mut [i32; 32], n: u32) {
    let len = 1usize << n;
    let mut copy = [0i32; 32];
    copy[..len].copy_from_slice(&t[..len]);
    for i in 0..len {
        t[i] = copy[brev(n, i)];
    }
    idct_rec(t, n);
}

fn idct_rec(t: &mut [i32], n: u32) {
    let n0 = 1usize << n;
    let n1 = 1usize << (n - 1);
    let n2 = 1usize << (n - 2);
    let n3 = if n >= 3 { 1usize << (n - 3) } else { 0 };

    if n == 2 {
        butterfly(t, 0, 1, 16, true);
    } else {
        idct_rec(t, n - 1);
    }
    for i in 0..n2 {
        butterfly(t, n1 + i, n0 - 1 - i, 32 - brev(5, n1 + i) as i32, false);
    }
    if n >= 3 {
        for i in 0..n3 {
            for j in 0..2 {
                hadamard(t, n1 + 4 * i + 2 * j, n1 + 1 + 4 * i + 2 * j, j != 0);
            }
        }
    }
    if n == 5 {
        for i in 0..2 {
            for j in 0..2 {
                butterfly(
                    t,
                    n0 - 2 - n2 * j - 4 * i,
                    n1 + 1 + n2 * j + 4 * i,
                    28 - 16 * i as i32 + 56 * j as i32,
                    true,
                );
            }
        }
        for i in 0..2 {
            for j in 0..4 {
                hadamard(t, n1 + n3 * j + i, n1 + n2 - 5 + n3 * j - i, (j & 1) != 0);
            }
        }
    }
    if n >= 4 {
        let i_max = usize::from(n == 5) + 1;
        for i in 0..i_max {
            for j in 0..2 {
                butterfly(
                    t,
                    n0 - n as usize + 2 - i - n2 * j,
                    n1 + n as usize - 3 + i + n2 * j,
                    24 + 48 * j as i32,
                    true,
                );
            }
        }
        let h_max = (2 * n as usize) - 6;
        for i in 0..h_max {
            for j in 0..2 {
                hadamard(t, n1 + n2 * j + i, n1 + n2 - 1 + n2 * j - i, j != 0);
            }
        }
    }
    if n >= 3 {
        for i in 0..n3 {
            butterfly(t, n0 - n3 - 1 - i, n1 + n3 + i, 16, true);
        }
    }
    for i in 0..n1 {
        hadamard(t, i, n0 - 1 - i, false);
    }
}

fn iadst_1d(t: &mut [i32; 32], n: u32) {
    if n == 2 {
        const SINPI_1_9: i64 = 5283;
        const SINPI_2_9: i64 = 9929;
        const SINPI_3_9: i64 = 13377;
        const SINPI_4_9: i64 = 15212;
        let (t0, t1, t2, t3) = (
            i64::from(t[0]),
            i64::from(t[1]),
            i64::from(t[2]),
            i64::from(t[3]),
        );
        let x0 = SINPI_1_9 * t0 + SINPI_4_9 * t2 + SINPI_2_9 * t3;
        let x1 = SINPI_2_9 * t0 - SINPI_1_9 * t2 - SINPI_4_9 * t3;
        let x2 = SINPI_3_9 * (t0 - t2 + t3);
        let x3 = SINPI_3_9 * t1;
        t[0] = round2_i64(x0 + x3, 14);
        t[1] = round2_i64(x1 + x3, 14);
        t[2] = round2_i64(x2, 14);
        t[3] = round2_i64(x0 + x1 - x3, 14);
        return;
    }

    let n0 = 1usize << n;
    let n1 = 1usize << (n - 1);
    let mut copy = [0i32; 16];
    copy[..n0].copy_from_slice(&t[..n0]);
    for i in 0..n1 {
        t[2 * i] = copy[n0 - 1 - 2 * i];
        t[2 * i + 1] = copy[2 * i];
    }

    let mut s = [0i64; 16];
    if n == 3 {
        for i in 0..4 {
            sb(t, &mut s, 2 * i, 1 + 2 * i, 30 - 8 * i as i32);
        }
        for i in 0..4 {
            sh(t, &s, i, 4 + i);
        }
        for i in 0..2 {
            sb(t, &mut s, 4 + 3 * i, 5 + i, 24 - 16 * i as i32);
        }
        for i in 0..2 {
            sh(t, &s, 4 + i, 6 + i);
        }
        for i in 0..2 {
            hadamard(t, i, 2 + i, false);
        }
        for i in 0..2 {
            butterfly(t, 2 + 4 * i, 3 + 4 * i, 16, true);
        }
        copy[..8].copy_from_slice(&t[..8]);
        for a in 0..2 {
            for b in 0..2 {
                for c in 0..2 {
                    t[4 * a + 2 * b + c] = copy[4 * (c ^ b) + 2 * (b ^ a) + a];
                }
            }
        }
        for i in 0..4 {
            t[1 + 2 * i] = t[1 + 2 * i].wrapping_neg();
        }
    } else {
        for i in 0..8 {
            sb(t, &mut s, 2 * i, 1 + 2 * i, 31 - 4 * i as i32);
        }
        for i in 0..8 {
            sh(t, &s, i, 8 + i);
        }
        for i in 0..4 {
            sb(t, &mut s, 8 + 2 * i, 9 + 2 * i, 28 - 16 * i as i32);
        }
        for i in 0..4 {
            sh(t, &s, 8 + i, 12 + i);
        }
        for i in 0..4 {
            hadamard(t, i, 4 + i, false);
        }
        for i in 0..2 {
            for j in 0..2 {
                sb(
                    t,
                    &mut s,
                    4 + 8 * i + 3 * j,
                    5 + 8 * i + j,
                    24 - 16 * j as i32,
                );
            }
        }
        for i in 0..2 {
            for j in 0..2 {
                sh(t, &s, 4 + 8 * j + i, 6 + 8 * j + i);
            }
        }
        for i in 0..2 {
            for j in 0..2 {
                hadamard(t, 8 * j + i, 2 + 8 * j + i, false);
            }
        }
        for i in 0..2 {
            for j in 0..2 {
                butterfly(
                    t,
                    2 + 4 * j + 8 * i,
                    3 + 4 * j + 8 * i,
                    48 + 64 * (i ^ j) as i32,
                    false,
                );
            }
        }
        copy[..16].copy_from_slice(&t[..16]);
        for a in 0..2 {
            for b in 0..2 {
                for c in 0..2 {
                    for d in 0..2 {
                        t[8 * a + 4 * b + 2 * c + d] =
                            copy[8 * (d ^ c) + 4 * (c ^ b) + 2 * (b ^ a) + a];
                    }
                }
            }
        }
        for i in 0..2 {
            for j in 0..2 {
                t[1 + 12 * j + 2 * i] = t[1 + 12 * j + 2 * i].wrapping_neg();
            }
        }
    }
}
