//! Minimal VP9 (profile 0, 8-bit 4:2:0) decoder for the onboarding clips.
//!
//! Written directly from the VP9 Bitstream & Decoding Process Specification
//! (v0.6) for the exact subset used by the bundled clips:
//! - Profile 0 (8-bit 4:2:0), BT.601 limited range
//! - Single frame per packet (no superframes, no hidden or show_existing frames)
//! - Single tile (`tile_cols_log2 == 0`, `tile_rows_log2 == 0`)
//! - Parallel decoding mode (`frame_parallel_decoding_mode == 1`, context 0)
//! - Single-reference inter prediction (no compound prediction, no scaling)
//! - No segmentation, no lossless mode
//!
//! Any unsupported feature returns `Err(DecodeError::Unsupported)` instead of
//! guessing. Damaged or truncated input returns an error without panicking.

mod decode;
mod loop_filter;
mod predict;
mod tables;
mod txfm;

use tables::{
    DEFAULT_COEF_PROBS, DEFAULT_INTERP_FILTER_PROBS, DEFAULT_INTER_MODE_PROBS,
    DEFAULT_IS_INTER_PROBS, DEFAULT_MV_BITS_PROBS, DEFAULT_MV_CLASS0_BIT_PROBS,
    DEFAULT_MV_CLASS0_FR_PROBS, DEFAULT_MV_CLASS0_HP_PROBS, DEFAULT_MV_CLASS_PROBS,
    DEFAULT_MV_FR_PROBS, DEFAULT_MV_HP_PROBS, DEFAULT_MV_JOINT_PROBS, DEFAULT_MV_SIGN_PROBS,
    DEFAULT_PARTITION_PROBS, DEFAULT_SINGLE_REF_PROBS, DEFAULT_SKIP_PROBS, DEFAULT_TX_PROBS,
    DEFAULT_UV_MODE_PROBS, DEFAULT_Y_MODE_PROBS,
};

/// Maximum dimension accepted to prevent runaway allocation on damaged headers.
const MAX_DIM: usize = 4096;

// Intra prediction modes (spec section 7.4.6).
const DC_PRED: u8 = 0;
const V_PRED: u8 = 1;
const H_PRED: u8 = 2;
const D45_PRED: u8 = 3;
const D135_PRED: u8 = 4;
const D117_PRED: u8 = 5;
const D207_PRED: u8 = 7;
const D63_PRED: u8 = 8;
const TM_PRED: u8 = 9;

// Inter prediction modes (spec section 7.4.16).
const NEARESTMV: u8 = 10;
const NEARMV: u8 = 11;
const ZEROMV: u8 = 12;
const NEWMV: u8 = 13;

// Reference frames.
const INTRA_FRAME: u8 = 0;
const LAST_FRAME: u8 = 1;
const GOLDEN_FRAME: u8 = 2;
const ALTREF_FRAME: u8 = 3;

// Block sizes (spec section 7.4.3).
const BLOCK_4X4: usize = 0;
const BLOCK_4X8: usize = 1;
const BLOCK_8X4: usize = 2;
const BLOCK_8X8: usize = 3;
const BLOCK_8X16: usize = 4;
const BLOCK_16X8: usize = 5;
const BLOCK_16X16: usize = 6;
const BLOCK_16X32: usize = 7;
const BLOCK_32X16: usize = 8;
const BLOCK_32X32: usize = 9;
const BLOCK_64X64: usize = 12;

// Partition types.
const PARTITION_NONE: u8 = 0;
const PARTITION_HORZ: u8 = 1;
const PARTITION_VERT: u8 = 2;
const PARTITION_SPLIT: u8 = 3;

// Transform sizes and modes.
const TX_4X4: usize = 0;
const TX_8X8: usize = 1;
const TX_16X16: usize = 2;
const TX_32X32: usize = 3;
const TX_MODE_SELECT: u8 = 4;

// Transform types.
const DCT_DCT: u8 = 0;
const ADST_DCT: u8 = 1;
const DCT_ADST: u8 = 2;
const ADST_ADST: u8 = 3;

// Interpolation filters.
const EIGHTTAP: u8 = 0;
const EIGHTTAP_SMOOTH: u8 = 1;
const EIGHTTAP_SHARP: u8 = 2;
const BILINEAR: u8 = 3;
const SWITCHABLE: u8 = 4;

const LITERAL_TO_FILTER: [u8; 4] = [EIGHTTAP_SMOOTH, EIGHTTAP, EIGHTTAP_SHARP, BILINEAR];

// Motion vector constants (spec section 3).
const MV_BORDER: i32 = 128;
const INTERP_EXTEND: i32 = 4;
const BORDER_IN_PIXELS: i32 = 160;
const COMPANDED_MVREF_THRESH: i32 = 8;

const MV_JOINT_HNZVZ: u8 = 1;
const MV_JOINT_HZVNZ: u8 = 2;
const MV_JOINT_HNZVNZ: u8 = 3;

// Block geometry lookups indexed by block size `0..13`.
const B_WIDTH_LOG2: [u8; 13] = [0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4];
const B_HEIGHT_LOG2: [u8; 13] = [0, 1, 0, 1, 2, 1, 2, 3, 2, 3, 4, 3, 4];
const NUM_4X4_W: [usize; 13] = [1, 1, 2, 2, 2, 4, 4, 4, 8, 8, 8, 16, 16];
const NUM_4X4_H: [usize; 13] = [1, 2, 1, 2, 4, 2, 4, 8, 4, 8, 16, 8, 16];
const MI_WIDTH_LOG2: [u8; 13] = [0, 0, 0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3];
const NUM_8X8_W: [usize; 13] = [1, 1, 1, 1, 1, 2, 2, 2, 4, 4, 4, 8, 8];
const NUM_8X8_H: [usize; 13] = [1, 1, 1, 1, 2, 1, 2, 4, 2, 4, 8, 4, 8];
const SIZE_GROUP: [usize; 13] = [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3];
const MAX_TXSIZE: [usize; 13] = [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3];

/// Sub-block size for 4:2:0 chroma (`subsampling_x = 1, subsampling_y = 1`).
const UV_BLOCK_SIZE: [usize; 13] = [
    BLOCK_4X4,
    BLOCK_4X4,
    BLOCK_4X4,
    BLOCK_4X4,
    BLOCK_4X8,
    BLOCK_8X4,
    BLOCK_8X8,
    BLOCK_8X16,
    BLOCK_16X8,
    BLOCK_16X16,
    BLOCK_16X32,
    BLOCK_32X16,
    BLOCK_32X32,
];

/// Maps `(partition, bsize)` to `subsize` for square `bsize` (3, 6, 9, 12).
fn subsize_lookup(partition: u8, bsize: usize) -> usize {
    match partition {
        PARTITION_NONE => bsize,
        PARTITION_HORZ => bsize - 1,
        PARTITION_VERT => bsize - 2,
        _ => bsize - 3,
    }
}

/// Transform type per intra/inter mode (spec section 10.2).
const MODE_TO_TXFM: [u8; 14] = [
    DCT_DCT, ADST_DCT, DCT_ADST, DCT_DCT, ADST_ADST, ADST_DCT, DCT_ADST, DCT_ADST, ADST_DCT,
    ADST_ADST, DCT_DCT, DCT_DCT, DCT_DCT, DCT_DCT,
];

const ENERGY_CLASS: [u8; 11] = [0, 1, 2, 3, 3, 4, 4, 5, 5, 5, 5];

/// Extra-bit category `(cat, num_extra, base)` for tokens `0..11`.
const EXTRA_BITS: [(u8, u8, i32); 11] = [
    (0, 0, 0),
    (0, 0, 1),
    (0, 0, 2),
    (0, 0, 3),
    (0, 0, 4),
    (1, 1, 5),
    (2, 2, 7),
    (3, 3, 11),
    (4, 4, 19),
    (5, 5, 35),
    (6, 14, 67),
];

const CAT_PROBS: [&[u8]; 7] = [
    &[],
    &[159],
    &[165, 145],
    &[173, 148, 140],
    &[176, 155, 140, 135],
    &[180, 157, 141, 134, 130],
    &[
        254, 254, 254, 252, 249, 243, 230, 196, 177, 153, 140, 133, 130, 129,
    ],
];

// Coding trees (spec section 9.3.1). Positive = child index, non-positive = -symbol.
const PARTITION_TREE: [i8; 6] = [-0, 2, -1, 4, -2, -3];
const INTRA_MODE_TREE: [i8; 18] = [
    -0, 2, -9, 4, -1, 6, 8, 12, -2, 10, -4, -5, -3, 14, -8, 16, -6, -7,
];
const TX_SIZE_32_TREE: [i8; 6] = [-0, 2, -1, 4, -2, -3];
const TX_SIZE_16_TREE: [i8; 4] = [-0, 2, -1, -2];
const TX_SIZE_8_TREE: [i8; 2] = [-0, -1];
const INTER_MODE_TREE: [i8; 6] = [-2, 2, 0, 4, -1, -3];
const INTERP_FILTER_TREE: [i8; 4] = [-0, 2, -1, -2];
const MV_JOINT_TREE: [i8; 6] = [-0, 2, -1, 4, -2, -3];
const MV_CLASS_TREE: [i8; 20] = [
    -0, 2, -1, 4, 6, 8, -2, -3, 10, 12, -4, -5, -6, 14, 16, 18, -7, -8, -9, -10,
];
const MV_FR_TREE: [i8; 6] = [-0, 2, -1, 4, -2, -3];
const TOKEN_TREE: [i8; 20] = [
    -0, 2, -1, 4, 6, 10, -2, 8, -3, -4, 12, 14, -5, -6, 16, 18, -7, -8, -9, -10,
];

/// Neighbor search offsets for MV prediction (spec section 6.5.1).
const MV_REF_BLOCKS: [[(i8, i8); 8]; 13] = [
    [
        (-1, 0),
        (0, -1),
        (-1, -1),
        (-2, 0),
        (0, -2),
        (-2, -1),
        (-1, -2),
        (-2, -2),
    ],
    [
        (-1, 0),
        (0, -1),
        (-1, -1),
        (-2, 0),
        (0, -2),
        (-2, -1),
        (-1, -2),
        (-2, -2),
    ],
    [
        (-1, 0),
        (0, -1),
        (-1, -1),
        (-2, 0),
        (0, -2),
        (-2, -1),
        (-1, -2),
        (-2, -2),
    ],
    [
        (-1, 0),
        (0, -1),
        (-1, -1),
        (-2, 0),
        (0, -2),
        (-2, -1),
        (-1, -2),
        (-2, -2),
    ],
    [
        (0, -1),
        (-1, 0),
        (1, -1),
        (-1, -1),
        (0, -2),
        (-2, 0),
        (-2, -1),
        (-1, -2),
    ],
    [
        (-1, 0),
        (0, -1),
        (-1, 1),
        (-1, -1),
        (-2, 0),
        (0, -2),
        (-1, -2),
        (-2, -1),
    ],
    [
        (-1, 0),
        (0, -1),
        (-1, 1),
        (1, -1),
        (-1, -1),
        (-3, 0),
        (0, -3),
        (-3, -3),
    ],
    [
        (0, -1),
        (-1, 0),
        (2, -1),
        (-1, -1),
        (-1, 1),
        (0, -3),
        (-3, 0),
        (-3, -3),
    ],
    [
        (-1, 0),
        (0, -1),
        (-1, 2),
        (-1, -1),
        (1, -1),
        (-3, 0),
        (0, -3),
        (-3, -3),
    ],
    [
        (-1, 1),
        (1, -1),
        (-1, 2),
        (2, -1),
        (-1, -1),
        (-3, 0),
        (0, -3),
        (-3, -3),
    ],
    [
        (0, -1),
        (-1, 0),
        (4, -1),
        (-1, 2),
        (-1, -1),
        (0, -3),
        (-3, 0),
        (2, -1),
    ],
    [
        (-1, 0),
        (0, -1),
        (-1, 4),
        (2, -1),
        (-1, -1),
        (-3, 0),
        (0, -3),
        (-1, 2),
    ],
    [
        (-1, 3),
        (3, -1),
        (-1, 4),
        (4, -1),
        (-1, -1),
        (-1, 0),
        (0, -1),
        (-1, 6),
    ],
];

const MODE_2_COUNTER: [u8; 14] = [9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 0, 0, 3, 1];
const COUNTER_TO_CONTEXT: [u8; 19] = [2, 3, 4, 1, 3, 0, 0, 0, 0, 5, 5, 0, 5, 0, 0, 0, 0, 0, 6];
const IDX_N_COL_TO_SUBBLOCK: [[usize; 2]; 4] = [[1, 2], [1, 3], [3, 2], [3, 3]];

/// Error returned when decoding a packed VP9 clip or frame fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Container,
    Unsupported,
    Truncated,
    Corrupt,
}

// ---------------------------------------------------------------------------
// Bitstream readers (spec sections 9.1 and 9.2)
// ---------------------------------------------------------------------------

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bits(&mut self, n: u32) -> Result<u32, DecodeError> {
        let end = self
            .bit_pos
            .checked_add(n as usize)
            .ok_or(DecodeError::Truncated)?;
        if end > self.data.len() * 8 {
            return Err(DecodeError::Truncated);
        }
        let mut val = 0u32;
        for _ in 0..n {
            let byte = self.data[self.bit_pos >> 3];
            let shift = 7 - (self.bit_pos & 7);
            val = (val << 1) | u32::from((byte >> shift) & 1);
            self.bit_pos += 1;
        }
        Ok(val)
    }

    fn read_bit(&mut self) -> Result<bool, DecodeError> {
        Ok(self.read_bits(1)? != 0)
    }

    fn read_signed(&mut self, n: u32) -> Result<i32, DecodeError> {
        let mag = self.read_bits(n)? as i32;
        Ok(if self.read_bit()? { -mag } else { mag })
    }

    fn align_byte_pos(&self) -> usize {
        (self.bit_pos + 7) >> 3
    }
}

struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    value: u32,
    range: u32,
    bit_buf: u32,
    bit_cnt: u32,
    overread_bits: u32,
}

impl<'a> BoolDecoder<'a> {
    fn new(data: &'a [u8]) -> Result<Self, DecodeError> {
        if data.is_empty() {
            return Err(DecodeError::Truncated);
        }
        let mut bd = Self {
            data,
            pos: 1,
            value: u32::from(data[0]),
            range: 255,
            bit_buf: 0,
            bit_cnt: 0,
            overread_bits: 0,
        };
        if bd.read_bool(128) != 0 {
            return Err(DecodeError::Corrupt);
        }
        Ok(bd)
    }

    #[inline]
    fn read_bool(&mut self, prob: u8) -> u8 {
        let split = 1 + (((self.range - 1) * u32::from(prob)) >> 8);
        let bit = if self.value >= split {
            self.value -= split;
            self.range -= split;
            1
        } else {
            self.range = split;
            0
        };
        if self.range < 128 {
            let shift = (self.range as u8).leading_zeros();
            self.range <<= shift;
            if self.bit_cnt < shift {
                while self.bit_cnt <= 24 && self.pos < self.data.len() {
                    self.bit_buf = (self.bit_buf << 8) | u32::from(self.data[self.pos]);
                    self.pos += 1;
                    self.bit_cnt += 8;
                }
                if self.bit_cnt < shift {
                    let missing = shift - self.bit_cnt;
                    self.overread_bits = self.overread_bits.saturating_add(missing);
                    self.bit_buf <<= missing;
                    self.bit_cnt = shift;
                }
            }
            self.bit_cnt -= shift;
            let bits = (self.bit_buf >> self.bit_cnt) & ((1u32 << shift) - 1);
            self.value = (self.value << shift) | bits;
        }
        bit
    }

    fn read_lit(&mut self, n: u32) -> u32 {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | u32::from(self.read_bool(128));
        }
        v
    }

    fn read_tree(&mut self, tree: &[i8], probs: &[u8]) -> u8 {
        let mut node = 0isize;
        loop {
            let bit = usize::from(self.read_bool(probs[(node >> 1) as usize]));
            node = isize::from(tree[node as usize + bit]);
            if node <= 0 {
                return (-node) as u8;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Arithmetic helpers (spec section 4.7)
// ---------------------------------------------------------------------------

#[inline(always)]
fn round2(x: i32, n: u32) -> i32 {
    (x + (1 << (n - 1))) >> n
}

#[inline(always)]
fn round2_i64(x: i64, n: u32) -> i32 {
    ((x + (1i64 << (n - 1))) >> n) as i32
}

#[inline(always)]
fn clip_u8(x: i32) -> u8 {
    x.clamp(0, 255) as u8
}

#[inline(always)]
fn round_mv_comp_q4(v: i32) -> i32 {
    if v < 0 {
        (v - 2) / 4
    } else {
        (v + 2) / 4
    }
}

fn inv_map_prob(v: u32) -> i32 {
    if v < 20 {
        (7 + 13 * v) as i32
    } else if v >= 254 {
        253
    } else {
        let k = v - 20;
        (k + 1 + (k + 6) / 12) as i32
    }
}

fn inv_recenter_nonneg(v: i32, m: i32) -> i32 {
    if v > 2 * m {
        v
    } else if (v & 1) != 0 {
        m - ((v + 1) >> 1)
    } else {
        m + (v >> 1)
    }
}

fn decode_term_subexp(bd: &mut BoolDecoder<'_>) -> u32 {
    if bd.read_bool(128) == 0 {
        return bd.read_lit(4);
    }
    if bd.read_bool(128) == 0 {
        return bd.read_lit(4) + 16;
    }
    if bd.read_bool(128) == 0 {
        return bd.read_lit(5) + 32;
    }
    let v = bd.read_lit(7);
    if v < 65 {
        v + 64
    } else {
        (v << 1) - 1 + u32::from(bd.read_bool(128))
    }
}

fn diff_update_prob(bd: &mut BoolDecoder<'_>, prob: u8) -> u8 {
    if bd.read_bool(252) == 0 {
        return prob;
    }
    let delta = decode_term_subexp(bd);
    let v = inv_map_prob(delta);
    let m = i32::from(prob) - 1;
    let out = if (m << 1) <= 255 {
        1 + inv_recenter_nonneg(v, m)
    } else {
        255 - inv_recenter_nonneg(v, 254 - m)
    };
    out.clamp(1, 255) as u8
}

fn update_mv_prob(bd: &mut BoolDecoder<'_>, prob: u8) -> u8 {
    if bd.read_bool(252) == 0 {
        return prob;
    }
    ((bd.read_lit(7) << 1) | 1) as u8
}

// ---------------------------------------------------------------------------
// Frame probability context and frame buffers
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Probs {
    tx: [[[u8; 3]; 2]; 3],
    coef: [u8; 1728],
    skip: [u8; 3],
    inter_mode: [[u8; 3]; 7],
    interp_filter: [[u8; 2]; 4],
    is_inter: [u8; 4],
    single_ref: [[u8; 2]; 5],
    y_mode: [[u8; 9]; 4],
    partition: [[u8; 3]; 16],
    mv_joint: [u8; 3],
    mv_sign: [u8; 2],
    mv_class: [[u8; 10]; 2],
    mv_class0_bit: [u8; 2],
    mv_bits: [[u8; 10]; 2],
    mv_class0_fr: [[[u8; 3]; 2]; 2],
    mv_fr: [[u8; 3]; 2],
    mv_class0_hp: [u8; 2],
    mv_hp: [u8; 2],
}

impl Probs {
    fn reset(&mut self) {
        self.tx = DEFAULT_TX_PROBS;
        self.coef = DEFAULT_COEF_PROBS;
        self.skip = DEFAULT_SKIP_PROBS;
        self.inter_mode = DEFAULT_INTER_MODE_PROBS;
        self.interp_filter = DEFAULT_INTERP_FILTER_PROBS;
        self.is_inter = DEFAULT_IS_INTER_PROBS;
        self.single_ref = DEFAULT_SINGLE_REF_PROBS;
        self.y_mode = DEFAULT_Y_MODE_PROBS;
        self.partition = DEFAULT_PARTITION_PROBS;
        self.mv_joint = DEFAULT_MV_JOINT_PROBS;
        self.mv_sign = DEFAULT_MV_SIGN_PROBS;
        self.mv_class = DEFAULT_MV_CLASS_PROBS;
        self.mv_class0_bit = DEFAULT_MV_CLASS0_BIT_PROBS;
        self.mv_bits = DEFAULT_MV_BITS_PROBS;
        self.mv_class0_fr = DEFAULT_MV_CLASS0_FR_PROBS;
        self.mv_fr = DEFAULT_MV_FR_PROBS;
        self.mv_class0_hp = DEFAULT_MV_CLASS0_HP_PROBS;
        self.mv_hp = DEFAULT_MV_HP_PROBS;
    }

    fn default_new() -> Self {
        Self {
            tx: DEFAULT_TX_PROBS,
            coef: DEFAULT_COEF_PROBS,
            skip: DEFAULT_SKIP_PROBS,
            inter_mode: DEFAULT_INTER_MODE_PROBS,
            interp_filter: DEFAULT_INTERP_FILTER_PROBS,
            is_inter: DEFAULT_IS_INTER_PROBS,
            single_ref: DEFAULT_SINGLE_REF_PROBS,
            y_mode: DEFAULT_Y_MODE_PROBS,
            partition: DEFAULT_PARTITION_PROBS,
            mv_joint: DEFAULT_MV_JOINT_PROBS,
            mv_sign: DEFAULT_MV_SIGN_PROBS,
            mv_class: DEFAULT_MV_CLASS_PROBS,
            mv_class0_bit: DEFAULT_MV_CLASS0_BIT_PROBS,
            mv_bits: DEFAULT_MV_BITS_PROBS,
            mv_class0_fr: DEFAULT_MV_CLASS0_FR_PROBS,
            mv_fr: DEFAULT_MV_FR_PROBS,
            mv_class0_hp: DEFAULT_MV_CLASS0_HP_PROBS,
            mv_hp: DEFAULT_MV_HP_PROBS,
        }
    }
}

/// Padded YUV420 frame buffer (superblock-aligned strides so block operations
/// never cross buffer boundaries on odd frame dimensions).
#[derive(Clone, Default)]
struct YuvPlaneBuf {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    stride_y: usize,
    stride_uv: usize,
}

impl YuvPlaneBuf {
    fn resize_for(&mut self, sb_cols: usize, sb_rows: usize) {
        self.stride_y = sb_cols * 64;
        self.stride_uv = sb_cols * 32;
        self.y.resize(self.stride_y * sb_rows * 64, 0);
        let uv_len = self.stride_uv * sb_rows * 32;
        self.u.resize(uv_len, 0);
        self.v.resize(uv_len, 0);
    }

    fn plane(&self, p: usize) -> (&[u8], usize) {
        match p {
            0 => (&self.y, self.stride_y),
            1 => (&self.u, self.stride_uv),
            _ => (&self.v, self.stride_uv),
        }
    }

    fn plane_mut(&mut self, p: usize) -> (&mut [u8], usize) {
        match p {
            0 => (&mut self.y, self.stride_y),
            1 => (&mut self.u, self.stride_uv),
            _ => (&mut self.v, self.stride_uv),
        }
    }
}

/// Per-8x8-block (MI) metadata kept for neighbor contexts, MV prediction and
/// loop filtering.
#[derive(Clone, Copy, Default)]
struct MiInfo {
    skip: bool,
    tx_size: u8,
    mi_size: u8,
    y_mode: u8,
    ref_frame: u8,
    interp_filter: u8,
    mv: [i16; 2],
    sub_mvs: [[i16; 2]; 4],
    sub_modes: [u8; 4],
}

/// Decoded frame headers shared across tile decoding and loop filtering.
struct FrameHeader {
    frame_is_intra: bool,
    refresh_frame_flags: u8,
    ref_frame_idx: [u8; 3],
    allow_high_precision_mv: bool,
    interp_filter: u8,
    lf_level: u8,
    lf_sharpness: u8,
    lf_delta_enabled: bool,
    base_q_idx: i32,
    delta_q_y_dc: i32,
    delta_q_uv_dc: i32,
    delta_q_uv_ac: i32,
    tx_mode: u8,
}

// ---------------------------------------------------------------------------
// Core VP9 decoder state
// ---------------------------------------------------------------------------

struct Vp9Decoder {
    width: usize,
    height: usize,
    mi_cols: usize,
    mi_rows: usize,
    sb_cols: usize,
    mi_stride: usize,
    has_prev: bool,

    /// 9-slot frame pool: up to 8 slots held by `ref_slots`, plus 1 free slot
    /// for the frame currently being decoded (zero copies on refresh).
    pool: Vec<YuvPlaneBuf>,
    ref_slots: [usize; 8],
    curr_slot: usize,

    probs: Probs,
    lf_ref_deltas: [i8; 4],
    lf_mode_deltas: [i8; 2],

    mi: Vec<MiInfo>,
    prev_mv: Vec<[i16; 2]>,
    prev_ref: Vec<u8>,

    above_part: Vec<u8>,
    left_part: [u8; 8],
    above_nz: [Vec<u8>; 3],
    left_nz: [[u8; 16]; 3],

    // Scratch buffers reused across blocks to avoid per-block heap allocation.
    tokens: [i32; 1024],
    token_cache: [u8; 1024],
    dequant: [i32; 1024],
    inter_tmp: [u8; 64 * 72],
}

impl Vp9Decoder {
    fn new(width: usize, height: usize) -> Result<Self, DecodeError> {
        if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
            return Err(DecodeError::Container);
        }
        let mi_cols = (width + 7) >> 3;
        let mi_rows = (height + 7) >> 3;
        let sb_cols = (mi_cols + 7) >> 3;
        let sb_rows = (mi_rows + 7) >> 3;
        let mi_stride = sb_cols * 8;
        let mi_len = mi_stride * sb_rows * 8;

        let nz_cols = sb_cols * 16;
        Ok(Self {
            width,
            height,
            mi_cols,
            mi_rows,
            sb_cols,
            mi_stride,
            has_prev: false,
            // Each buffer is allocated when a frame is first decoded into it.
            pool: vec![YuvPlaneBuf::default(); 9],
            ref_slots: [0; 8],
            curr_slot: 0,
            probs: Probs::default_new(),
            lf_ref_deltas: [1, 0, -1, -1],
            lf_mode_deltas: [0, 0],
            mi: vec![MiInfo::default(); mi_len],
            prev_mv: vec![[0; 2]; mi_len],
            prev_ref: vec![INTRA_FRAME; mi_len],
            above_part: vec![0; mi_stride],
            left_part: [0; 8],
            above_nz: [vec![0; nz_cols], vec![0; nz_cols], vec![0; nz_cols]],
            left_nz: [[0; 16]; 3],
            tokens: [0; 1024],
            token_cache: [0; 1024],
            dequant: [0; 1024],
            inter_tmp: [0; 64 * 72],
        })
    }

    fn reset(&mut self) {
        self.has_prev = false;
        self.ref_slots = [0; 8];
        self.curr_slot = 0;
        self.probs.reset();
        self.lf_ref_deltas = [1, 0, -1, -1];
        self.lf_mode_deltas = [0, 0];
        self.tokens.fill(0);
    }

    fn current_frame(&self) -> &YuvPlaneBuf {
        &self.pool[self.curr_slot]
    }

    fn decode_frame(&mut self, data: &[u8]) -> Result<(), DecodeError> {
        if data.is_empty() {
            return Err(DecodeError::Truncated);
        }
        // Reject Annex B superframes explicitly (matching start/end marker with top 3 bits 0b110).
        let marker = data[data.len() - 1];
        if (marker & 0xe0) == 0xc0 {
            let bytes_per_len = usize::from((marker >> 3) & 3) + 1;
            let count = usize::from(marker & 7) + 1;
            let index_sz = 2 + count * bytes_per_len;
            if data.len() >= index_sz && data[data.len() - index_sz] == marker {
                return Err(DecodeError::Unsupported);
            }
        }

        let (hdr, tile_data) = self.parse_headers(data)?;
        if !hdr.frame_is_intra && !self.has_prev {
            return Err(DecodeError::Corrupt);
        }

        // Pick a pool slot not currently pinned as a reference frame.
        let mut used = [false; 9];
        if self.has_prev {
            for &s in &self.ref_slots {
                used[s] = true;
            }
        }
        self.curr_slot = used.iter().position(|&u| !u).unwrap_or(0);
        let sb_rows = self.mi_rows.div_ceil(8);
        self.pool[self.curr_slot].resize_for(self.sb_cols, sb_rows);

        let mut bd = BoolDecoder::new(tile_data)?;
        self.decode_tile(&hdr, &mut bd)?;
        if bd.overread_bits > 8 {
            return Err(DecodeError::Truncated);
        }

        if hdr.lf_level > 0 {
            self.loop_filter(&hdr);
        }

        // Reference frame update (spec section 8.10).
        for i in 0..8 {
            if ((hdr.refresh_frame_flags >> i) & 1) != 0 {
                self.ref_slots[i] = self.curr_slot;
            }
        }
        for r in 0..self.mi_rows {
            let row_off = r * self.mi_stride;
            for c in 0..self.mi_cols {
                let idx = row_off + c;
                self.prev_ref[idx] = self.mi[idx].ref_frame;
                self.prev_mv[idx] = self.mi[idx].mv;
            }
        }
        self.has_prev = true;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Uncompressed and compressed headers (spec sections 6.2 and 6.3)
    // -----------------------------------------------------------------------

    #[inline(never)]
    fn parse_headers<'a>(
        &mut self,
        data: &'a [u8],
    ) -> Result<(FrameHeader, &'a [u8]), DecodeError> {
        let mut br = BitReader::new(data);
        if br.read_bits(2)? != 2 {
            return Err(DecodeError::Corrupt);
        }
        let profile = br.read_bits(1)? | (br.read_bits(1)? << 1);
        if profile != 0 {
            return Err(DecodeError::Unsupported);
        }
        if br.read_bit()? {
            // show_existing_frame
            return Err(DecodeError::Unsupported);
        }
        let frame_type = br.read_bits(1)?;
        let show_frame = br.read_bit()?;
        let error_resilient = br.read_bit()?;
        if !show_frame || error_resilient {
            return Err(DecodeError::Unsupported);
        }

        let frame_is_intra = frame_type == 0;
        let refresh_frame_flags;
        let mut ref_frame_idx = [0u8; 3];
        let mut allow_high_precision_mv = false;
        let mut interp_filter = EIGHTTAP;

        if frame_is_intra {
            if br.read_bits(24)? != 0x49_83_42 {
                return Err(DecodeError::Corrupt);
            }
            let color_space = br.read_bits(3)?;
            if color_space > 1 {
                // Neither unknown (the clips) nor BT.601, the matrix of `write_rgb`.
                return Err(DecodeError::Unsupported);
            }
            let color_range = br.read_bit()?;
            if color_range {
                // Full range is unsupported (clips are BT.601 limited range).
                return Err(DecodeError::Unsupported);
            }
            let w = br.read_bits(16)? as usize + 1;
            let h = br.read_bits(16)? as usize + 1;
            if w != self.width || h != self.height {
                return Err(DecodeError::Unsupported);
            }
            if br.read_bit()? {
                // render_and_frame_size_different
                return Err(DecodeError::Unsupported);
            }
            refresh_frame_flags = 0xff;
        } else {
            // show_frame == 1 implies intra_only == 0.
            let reset_ctx = br.read_bits(2)?;
            if reset_ctx != 0 {
                return Err(DecodeError::Unsupported);
            }
            refresh_frame_flags = br.read_bits(8)? as u8;
            for idx in &mut ref_frame_idx {
                *idx = br.read_bits(3)? as u8;
                let sign_bias = br.read_bit()?;
                if sign_bias {
                    // Non-zero sign bias enables compound reference mode.
                    return Err(DecodeError::Unsupported);
                }
            }
            let mut found_ref = false;
            for _ in 0..3 {
                if br.read_bit()? {
                    found_ref = true;
                    break;
                }
            }
            if !found_ref {
                let w = br.read_bits(16)? as usize + 1;
                let h = br.read_bits(16)? as usize + 1;
                if w != self.width || h != self.height {
                    return Err(DecodeError::Unsupported);
                }
            }
            if br.read_bit()? {
                // render_and_frame_size_different
                return Err(DecodeError::Unsupported);
            }
            allow_high_precision_mv = br.read_bit()?;
            interp_filter = if br.read_bit()? {
                SWITCHABLE
            } else {
                LITERAL_TO_FILTER[br.read_bits(2)? as usize]
            };
        }

        let refresh_frame_context = br.read_bit()?;
        let parallel_mode = br.read_bit()?;
        let frame_ctx_idx = br.read_bits(2)?;
        if !refresh_frame_context || !parallel_mode || frame_ctx_idx != 0 {
            return Err(DecodeError::Unsupported);
        }

        if frame_is_intra {
            // setup_past_independence()
            self.probs.reset();
            self.lf_ref_deltas = [1, 0, -1, -1];
            self.lf_mode_deltas = [0, 0];
        }

        // Loop filter parameters (spec section 6.2.8).
        let lf_level = br.read_bits(6)? as u8;
        let lf_sharpness = br.read_bits(3)? as u8;
        let lf_delta_enabled = br.read_bit()?;
        if lf_delta_enabled && br.read_bit()? {
            for d in &mut self.lf_ref_deltas {
                if br.read_bit()? {
                    *d = br.read_signed(6)? as i8;
                }
            }
            for d in &mut self.lf_mode_deltas {
                if br.read_bit()? {
                    *d = br.read_signed(6)? as i8;
                }
            }
        }

        // Quantization parameters (spec section 6.2.9).
        let base_q_idx = br.read_bits(8)? as i32;
        let delta_q_y_dc = if br.read_bit()? {
            br.read_signed(4)?
        } else {
            0
        };
        let delta_q_uv_dc = if br.read_bit()? {
            br.read_signed(4)?
        } else {
            0
        };
        let delta_q_uv_ac = if br.read_bit()? {
            br.read_signed(4)?
        } else {
            0
        };
        if base_q_idx == 0 && delta_q_y_dc == 0 && delta_q_uv_dc == 0 && delta_q_uv_ac == 0 {
            // Lossless (WHT) mode is unused and unsupported.
            return Err(DecodeError::Unsupported);
        }

        // Segmentation (spec section 6.2.11).
        if br.read_bit()? {
            return Err(DecodeError::Unsupported);
        }

        // Tile info (spec section 6.2.13): require 1x1 single tile.
        let mut min_log2_cols = 0u32;
        while (64usize << min_log2_cols) < self.sb_cols {
            min_log2_cols += 1;
        }
        let mut max_log2_cols = 0u32;
        while (self.sb_cols >> (max_log2_cols + 1)) >= 4 {
            max_log2_cols += 1;
        }
        let mut tile_cols_log2 = min_log2_cols;
        while tile_cols_log2 < max_log2_cols && br.read_bit()? {
            tile_cols_log2 += 1;
        }
        let mut tile_rows_log2 = br.read_bits(1)?;
        if tile_rows_log2 != 0 {
            tile_rows_log2 += br.read_bits(1)?;
        }
        if tile_cols_log2 != 0 || tile_rows_log2 != 0 {
            return Err(DecodeError::Unsupported);
        }

        let header_size = br.read_bits(16)? as usize;
        if header_size == 0 {
            return Err(DecodeError::Corrupt);
        }
        let ch_start = br.align_byte_pos();
        let ch_end = ch_start
            .checked_add(header_size)
            .ok_or(DecodeError::Truncated)?;
        if ch_end >= data.len() {
            return Err(DecodeError::Truncated);
        }

        // Compressed header (spec section 6.3).
        let mut bd = BoolDecoder::new(&data[ch_start..ch_end])?;
        let mut tx_mode = bd.read_lit(2) as u8;
        if tx_mode == 3 {
            tx_mode += bd.read_lit(1) as u8;
        }
        if tx_mode == TX_MODE_SELECT {
            for (i, cnt) in [1usize, 2, 3].into_iter().enumerate() {
                for row in &mut self.probs.tx[i] {
                    for p in row.iter_mut().take(cnt) {
                        *p = diff_update_prob(&mut bd, *p);
                    }
                }
            }
        }

        let max_tx = usize::from(tx_mode).min(TX_32X32);
        for tx_sz in 0..=max_tx {
            if bd.read_lit(1) != 0 {
                for plane in 0..2 {
                    for is_inter in 0..2 {
                        for band in 0..6 {
                            let max_ctx = if band == 0 { 3 } else { 6 };
                            for ctx in 0..max_ctx {
                                let base = (((tx_sz * 2 + plane) * 2 + is_inter) * 6 + band) * 18
                                    + ctx * 3;
                                for p in &mut self.probs.coef[base..base + 3] {
                                    *p = diff_update_prob(&mut bd, *p);
                                }
                            }
                        }
                    }
                }
            }
        }

        for p in &mut self.probs.skip {
            *p = diff_update_prob(&mut bd, *p);
        }

        if !frame_is_intra {
            for row in &mut self.probs.inter_mode {
                for p in row {
                    *p = diff_update_prob(&mut bd, *p);
                }
            }
            if interp_filter == SWITCHABLE {
                for row in &mut self.probs.interp_filter {
                    for p in row {
                        *p = diff_update_prob(&mut bd, *p);
                    }
                }
            }
            for p in &mut self.probs.is_inter {
                *p = diff_update_prob(&mut bd, *p);
            }
            // All ref_frame_sign_bias are 0, so reference_mode is always SINGLE_REFERENCE.
            for row in &mut self.probs.single_ref {
                for p in row {
                    *p = diff_update_prob(&mut bd, *p);
                }
            }
            for row in &mut self.probs.y_mode {
                for p in row {
                    *p = diff_update_prob(&mut bd, *p);
                }
            }
            for row in &mut self.probs.partition {
                for p in row {
                    *p = diff_update_prob(&mut bd, *p);
                }
            }
            for p in &mut self.probs.mv_joint {
                *p = update_mv_prob(&mut bd, *p);
            }
            for comp in 0..2 {
                self.probs.mv_sign[comp] = update_mv_prob(&mut bd, self.probs.mv_sign[comp]);
                for p in &mut self.probs.mv_class[comp] {
                    *p = update_mv_prob(&mut bd, *p);
                }
                self.probs.mv_class0_bit[comp] =
                    update_mv_prob(&mut bd, self.probs.mv_class0_bit[comp]);
                for p in &mut self.probs.mv_bits[comp] {
                    *p = update_mv_prob(&mut bd, *p);
                }
            }
            for comp in 0..2 {
                for row in &mut self.probs.mv_class0_fr[comp] {
                    for p in row {
                        *p = update_mv_prob(&mut bd, *p);
                    }
                }
                for p in &mut self.probs.mv_fr[comp] {
                    *p = update_mv_prob(&mut bd, *p);
                }
            }
            if allow_high_precision_mv {
                for comp in 0..2 {
                    self.probs.mv_class0_hp[comp] =
                        update_mv_prob(&mut bd, self.probs.mv_class0_hp[comp]);
                    self.probs.mv_hp[comp] = update_mv_prob(&mut bd, self.probs.mv_hp[comp]);
                }
            }
        }
        if bd.overread_bits > 8 {
            return Err(DecodeError::Truncated);
        }

        let hdr = FrameHeader {
            frame_is_intra,
            refresh_frame_flags,
            ref_frame_idx,
            allow_high_precision_mv,
            interp_filter,
            lf_level,
            lf_sharpness,
            lf_delta_enabled,
            base_q_idx,
            delta_q_y_dc,
            delta_q_uv_dc,
            delta_q_uv_ac,
            tx_mode,
        };
        Ok((hdr, &data[ch_end..]))
    }
}

// ---------------------------------------------------------------------------
// Packed VP9C clip reader and BT.601 limited-range YUV420 -> RGB24 output
// ---------------------------------------------------------------------------

/// Streaming player for a `VP9C` packed clip produced by
/// `scripts/pack-onboarding-clips.py`.
pub(super) struct Vp9Clip<'a> {
    data: &'a [u8],
    width: usize,
    height: usize,
    frame_count: usize,
    loop_duration: u64,
    next_index: usize,
    offset: usize,
    decoder: Vp9Decoder,
}

impl<'a> Vp9Clip<'a> {
    pub(super) fn new(data: &'a [u8]) -> Result<Self, DecodeError> {
        if data.len() < 10 || &data[0..4] != b"VP9C" {
            return Err(DecodeError::Container);
        }
        let width = usize::from(u16::from_le_bytes([data[4], data[5]]));
        let height = usize::from(u16::from_le_bytes([data[6], data[7]]));
        let frame_count = usize::from(u16::from_le_bytes([data[8], data[9]]));
        if frame_count == 0 {
            return Err(DecodeError::Container);
        }
        // Validate every frame header up front and compute the exact loop length.
        let mut pos = 10usize;
        let mut total_ms = 0u64;
        for _ in 0..frame_count {
            if pos + 6 > data.len() {
                return Err(DecodeError::Truncated);
            }
            let dur = u16::from_le_bytes([data[pos], data[pos + 1]]);
            let flen =
                u32::from_le_bytes([data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]])
                    as usize;
            pos += 6;
            if dur == 0 || flen == 0 {
                return Err(DecodeError::Container);
            }
            pos = pos.checked_add(flen).ok_or(DecodeError::Truncated)?;
            if pos > data.len() {
                return Err(DecodeError::Truncated);
            }
            total_ms += u64::from(dur);
        }
        if pos != data.len() {
            return Err(DecodeError::Container);
        }

        let decoder = Vp9Decoder::new(width, height)?;
        Ok(Self {
            data,
            width,
            height,
            frame_count,
            loop_duration: total_ms,
            next_index: 0,
            offset: 10,
            decoder,
        })
    }

    pub(super) fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub(super) fn loop_duration(&self) -> u64 {
        self.loop_duration
    }

    #[cfg(test)]
    pub(super) fn frame_count(&self) -> usize {
        self.frame_count
    }

    pub(super) fn at_end(&self) -> bool {
        self.next_index >= self.frame_count
    }

    pub(super) fn reset(&mut self) {
        self.next_index = 0;
        self.offset = 10;
        self.decoder.reset();
    }

    /// Decodes the next frame into `rgb` (`width * height * 3` bytes, RGB24)
    /// and returns its display duration in milliseconds.
    pub(super) fn read_frame_rgb(&mut self, rgb: &mut [u8]) -> Result<u32, DecodeError> {
        let dur = self.decode_next_internal()?;
        self.write_rgb(rgb)?;
        Ok(dur)
    }

    /// Decodes the next frame and appends tight Y, U, V planes into `out`.
    #[cfg(test)]
    pub(super) fn read_frame_yuv(&mut self, out: &mut Vec<u8>) -> Result<u32, DecodeError> {
        let dur = self.decode_next_internal()?;
        let f = self.decoder.current_frame();
        let cw = self.width.div_ceil(2);
        let ch = self.height.div_ceil(2);
        out.clear();
        out.reserve(self.width * self.height + 2 * cw * ch);
        for y in 0..self.height {
            let off = y * f.stride_y;
            out.extend_from_slice(&f.y[off..off + self.width]);
        }
        for y in 0..ch {
            let off = y * f.stride_uv;
            out.extend_from_slice(&f.u[off..off + cw]);
        }
        for y in 0..ch {
            let off = y * f.stride_uv;
            out.extend_from_slice(&f.v[off..off + cw]);
        }
        Ok(dur)
    }

    fn decode_next_internal(&mut self) -> Result<u32, DecodeError> {
        if self.next_index >= self.frame_count {
            return Err(DecodeError::Truncated);
        }
        let pos = self.offset;
        let dur = u16::from_le_bytes([self.data[pos], self.data[pos + 1]]);
        let flen = u32::from_le_bytes([
            self.data[pos + 2],
            self.data[pos + 3],
            self.data[pos + 4],
            self.data[pos + 5],
        ]) as usize;
        let payload = &self.data[pos + 6..pos + 6 + flen];
        self.decoder.decode_frame(payload)?;
        self.offset = pos + 6 + flen;
        self.next_index += 1;
        Ok(u32::from(dur))
    }

    /// BT.601 limited-range YUV420 to RGB24 with 3/4 + 1/4 bilinear chroma
    /// upsampling, matching WebP's fancy upsampling.
    fn write_rgb(&self, rgb: &mut [u8]) -> Result<(), DecodeError> {
        let needed = self.width * self.height * 3;
        if rgb.len() < needed {
            return Err(DecodeError::Container);
        }
        let f = self.decoder.current_frame();
        let w = self.width;
        let cw = w.div_ceil(2);
        let ch = self.height.div_ceil(2);

        for y in 0..self.height {
            let cy = y >> 1;
            let cy2 = if (y & 1) == 0 {
                cy.saturating_sub(1)
            } else {
                (cy + 1).min(ch - 1)
            };
            let y_s = &f.y[y * f.stride_y..][..w];
            let u0 = &f.u[cy * f.stride_uv..][..cw];
            let u1 = &f.u[cy2 * f.stride_uv..][..cw];
            let v0 = &f.v[cy * f.stride_uv..][..cw];
            let v1 = &f.v[cy2 * f.stride_uv..][..cw];
            let out = &mut rgb[y * w * 3..][..w * 3];

            for (x, &yv) in y_s.iter().enumerate() {
                let cx = x >> 1;
                let cx2 = if (x & 1) == 0 {
                    cx.saturating_sub(1)
                } else {
                    (cx + 1).min(cw - 1)
                };
                let u = (9 * i32::from(u0[cx])
                    + 3 * i32::from(u0[cx2])
                    + 3 * i32::from(u1[cx])
                    + i32::from(u1[cx2])
                    + 8)
                    >> 4;
                let v = (9 * i32::from(v0[cx])
                    + 3 * i32::from(v0[cx2])
                    + 3 * i32::from(v1[cx])
                    + i32::from(v1[cx2])
                    + 8)
                    >> 4;

                let c = i32::from(yv) - 16;
                let d = u - 128;
                let e = v - 128;
                let c298 = 298 * c + 128;
                let off = x * 3;
                out[off] = clip_u8((c298 + 409 * e) >> 8);
                out[off + 1] = clip_u8((c298 - 100 * d - 208 * e) >> 8);
                out[off + 2] = clip_u8((c298 + 516 * d) >> 8);
            }
        }
        Ok(())
    }
}
