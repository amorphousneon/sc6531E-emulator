//! Spreadtrum picture block (`0x2020_0000` JPEG/colour-converter, `0x2021_0000` decoder).
//!
//! Pure-Rust model of the SC6531E/SC6531BA picture pipeline matching
//! `/mnt/hdd/nokia105-emu/jpeg_hw.py`:
//! - Hardware-table Huffman decoding (`SYMBOLS`, `DC_LENGTHS`/`AC_LENGTHS`,
//!   `DC_CODES`/`AC_CODES`) over raw entropy-coded bitstreams fed via `START`
//!   (`0x2021_0400`) from `SCAN` / `SCAN2` (`0x2020_0050` / `0x2020_0054`).
//! - Bit-reversed quantization tables (`QTAB` `0x2020_0300`), separable 8×8
//!   IDCT, all Spreadtrum MCU sampling modes (`0..=6`), `SCALE` downscale
//!   shifts, byte-stuffing (`FF 00`), restart markers (`RST0..RST7`), and
//!   ping-pong `OUT_Y`/`OUT_C` & `OUT_Y2`/`OUT_C2` band output.
//! - Colour-space converter (`CONVERT` `0x2020_0130`): `YCbCr 4:2:2`,
//!   `YCbCr 4:2:0` (2- and 3-plane), `Y`, `RGB32`, and `RGB565` inputs converted
//!   to `YCbCr 4:2:2`, `YCbCr 4:2:0`, `RGB565`, or `RGB32` with optional crop,
//!   bilinear resize, and slice accumulation.
//! - When no bitstream/tables have been programmed (status-only unit tests),
//!   falls back cleanly to immediate `PROGRESS`/`INT_BAND`/`INT_CONVERTED`
//!   status progression.

use std::collections::HashMap;

/// Base of the converter register file (`CTRL`, tables, converter, symbols).
pub const BASE: u32 = 0x2020_0000;
/// Span of both register files: `0x2020_0000..=0x2021_FFFF`.
pub const SPAN: u32 = 0x0002_0000;

// Converter-side registers (offsets from `BASE`).
pub const CTRL: u32 = 0x0000_0000;
pub const OUT_FMT: u32 = 0x0000_0008;
pub const SIZE: u32 = 0x0000_000C;
pub const OUT_SIZE: u32 = 0x0000_0010;
pub const INT_STS: u32 = 0x0000_0020;
pub const INT_EN: u32 = 0x0000_0024;
pub const INT_CLR: u32 = 0x0000_0028;
pub const OUT_Y: u32 = 0x0000_0040;
pub const OUT_C: u32 = 0x0000_0044;
pub const OUT_Y2: u32 = 0x0000_0048;
pub const OUT_C2: u32 = 0x0000_004C;
pub const SCAN: u32 = 0x0000_0050;
pub const SCAN2: u32 = 0x0000_0054;
pub const ORDER: u32 = 0x0000_0064;
pub const BUSY: u32 = 0x0000_0068;
pub const CONVERT: u32 = 0x0000_0130;
pub const SRC_XY: u32 = 0x0000_0134;
pub const SRC_SIZE: u32 = 0x0000_0138;
pub const LINES: u32 = 0x0000_013C;
/// Quantization tables (32 words × 2 `u16` per table, stride `0x80`).
pub const QTAB: u32 = 0x0000_0300;
/// Huffman symbol table RAM (`0x2020_2000`, 162 words written by the driver).
pub const SYMBOLS: u32 = 0x0000_2000;

// Decoder-side registers (offsets from `BASE`; block base `0x2021_0000`).
pub const MODE: u32 = 0x0001_0000;
pub const MODE_ENCODE: u32 = 1 << 12;
pub const GRID: u32 = 0x0001_0004;
pub const START: u32 = 0x0001_0400;
pub const STREAM_WORDS: u32 = 0x0001_0404;
pub const STREAM_SKIP: u32 = 0x0001_0408;
pub const STREAM_STATE: u32 = 0x0001_0418;
pub const DECODE: u32 = 0x0001_0800;
pub const PREDICTORS: [u32; 3] = [0x0001_0870, 0x0001_0874, 0x0001_0878];
pub const MCU_COUNT: u32 = 0x0001_087C;
pub const RESTART: u32 = 0x0001_0880;
pub const NO_RESTART: u32 = 0x3_FFFF;
pub const DC_LENGTHS: u32 = 0x0001_0884;
pub const AC_LENGTHS: u32 = 0x0001_0888;
pub const DC_CODES: [u32; 2] = [0x0001_088C, 0x0001_08CC];
pub const AC_CODES: [u32; 2] = [0x0001_090C, 0x0001_094C];
pub const SCALE: u32 = 0x0001_1800;
pub const PROGRESS: u32 = 0x0001_1808;
pub const BAND_MCUS: u32 = 0x0001_180C;
pub const BAND_SEL: u32 = 0x0001_1810;
pub const BAND_START: u32 = 0x0001_1818;

// CTRL bits.
pub const CTRL_CONVERT: u32 = 1 << 1;
pub const CTRL_DONE: u32 = 1 << 7;

// INT_STS bits (IRQ line 38).
pub const INT_CONVERTED: u32 = 1 << 4;
pub const INT_STREAM_USED: u32 = 1 << 7;
pub const INT_BAND: u32 = 1 << 9;
pub const INT_STREAM_BAD: u32 = 1 << 13;
/// Picture-block interrupt line on SC6531E/BA (`INTC1` bit 6 = IRQ 38).
pub const PICTURE_IRQ_LINE: u32 = 38;
pub const PICTURE_INTC1_BIT: u32 = PICTURE_IRQ_LINE - 32;

// DECODE / STREAM / BAND bits.
pub const DECODE_BAD: u32 = 1 << 30;
pub const STREAM_READY: u32 = 1 << 31;
pub const STREAM_WAITING: u32 = 8;
pub const SEL_DONE: u32 = 1 << 2;

// CONVERT bits.
pub const CONVERT_START: u32 = 1 << 0;
pub const CONVERT_SLICES: u32 = 1 << 2;
pub const CONVERT_CUT: u32 = 1 << 3;

// Reset bits written to AHB syscon `0x2050_1040`.
pub const RESET_CONVERTER: u32 = 3 << 1;
pub const RESET_DECODER: u32 = 1 << 3;

const GRAY_KIND: u32 = 4;

/// Zigzag index → natural (row-major 8×8) index.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Sampling kind → `(h_blocks, v_blocks)` of luma per MCU.
fn sampling_hv(kind: u32) -> Option<(usize, usize)> {
    match kind {
        0 => Some((2, 2)), // 4:2:0
        1 => Some((4, 1)),
        2 => Some((1, 1)), // 4:4:4
        3 => Some((2, 1)), // 4:2:2
        4 => Some((1, 1)), // grayscale
        5 => Some((1, 2)),
        6 => Some((1, 4)),
        _ => None,
    }
}

#[inline]
const fn bitrev6(i: usize) -> usize {
    ((i & 1) << 5)
        | ((i & 2) << 3)
        | ((i & 4) << 1)
        | ((i & 8) >> 1)
        | ((i & 16) >> 3)
        | ((i & 32) >> 5)
}

#[inline]
fn clamp_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

/// One Huffman code-length bucket from the Spreadtrum hardware registers.
#[derive(Clone, Copy, Debug)]
struct CodeRange {
    length: u8,
    first: u32,
    count: u32,
    place: usize,
}

#[derive(Clone, Debug)]
struct HuffTable {
    symbols: Vec<u8>,
    ranges: Vec<CodeRange>,
}

impl HuffTable {
    fn from_regs(regs: &HashMap<u32, u32>, is_dc: bool, chroma: usize) -> Result<Self, &'static str> {
        let sym_shift = if is_dc { 16 } else { 0 } + 8 * chroma;
        let mut symbols = Vec::with_capacity(162);
        for i in 0..162u32 {
            let w = regs.get(&(SYMBOLS + 4 * i)).copied().unwrap_or(0);
            symbols.push(((w >> sym_shift) & 0xFF) as u8);
        }
        let valid_reg = if is_dc { DC_LENGTHS } else { AC_LENGTHS };
        let valid_shift = if chroma == 0 { 16 } else { 0 };
        let valid = (regs.get(&valid_reg).copied().unwrap_or(0) >> valid_shift) & 0xFFFF;
        let code_base = if is_dc { DC_CODES[chroma] } else { AC_CODES[chroma] };

        let mut ranges = Vec::with_capacity(16);
        let mut first = 0u32;
        for len in 1..=16u32 {
            let w = regs.get(&(code_base + 4 * (len - 1))).copied().unwrap_or(0);
            let last_code = if is_dc { w & 0xFFFF } else { (w >> 8) & 0xFFFF };
            if (valid >> (16 - len)) & 1 != 0 {
                let max_code = (1u32 << len) - 1;
                if first > last_code || last_code >= max_code {
                    return Err("invalid Huffman code range");
                }
                let count = last_code - first + 1;
                let place = if is_dc {
                    dc_place(len)
                } else {
                    (w & 0xFF) as usize
                };
                if place + count as usize > symbols.len() {
                    return Err("Huffman symbols out of bounds");
                }
                ranges.push(CodeRange {
                    length: len as u8,
                    first,
                    count,
                    place,
                });
                first = last_code + 1;
            }
            first <<= 1;
        }
        Ok(Self { symbols, ranges })
    }

    /// Decode the next symbol starting at `bit_pos` inside `bits`.
    /// Returns `Ok((new_bit_pos, symbol))`, or `Err(need_data)`.
    fn decode(&self, bits: &BitStream, bit_pos: usize, max_sym: u8) -> Result<(usize, u8), bool> {
        let mut code = 0u32;
        let mut cur_len = 0u8;
        let avail = bits.len_bits().saturating_sub(bit_pos);
        for range in &self.ranges {
            let len = range.length;
            if len as usize > avail {
                // Only return NeedData if stream is open-ended; if we can still
                // rule out invalid prefixes against padded 1s, check below.
                if bits.open_end {
                    return Err(true);
                }
            }
            while cur_len < len {
                let b = if bit_pos + (cur_len as usize) < bits.len_bits() {
                    bits.get_bit(bit_pos + (cur_len as usize)) as u32
                } else {
                    1
                };
                code = (code << 1) | b;
                cur_len += 1;
            }
            if code >= range.first && code - range.first < range.count {
                let sym = self.symbols[range.place + (code - range.first) as usize];
                if sym > max_sym {
                    return Err(false);
                }
                let extra = (sym & 0x0F) as usize;
                let end_pos = bit_pos + (len as usize) + extra;
                if end_pos > bits.len_bits() {
                    return Err(bits.open_end);
                }
                return Ok((bit_pos + (len as usize), sym));
            }
        }
        if avail < 16 && bits.open_end {
            Err(true)
        } else {
            Err(false)
        }
    }
}

#[inline]
fn dc_place(length: u32) -> usize {
    (1..length).map(|n| (1usize << n).min(12)).sum()
}

/// Bit view over an unstuffed entropy segment.
#[derive(Clone, Debug)]
struct BitStream {
    bytes: Vec<u8>,
    open_end: bool,
}

impl BitStream {
    #[inline]
    fn len_bits(&self) -> usize {
        self.bytes.len() * 8
    }

    #[inline]
    fn get_bit(&self, pos: usize) -> u8 {
        (self.bytes[pos >> 3] >> (7 - (pos & 7))) & 1
    }

    fn read_bits(&self, pos: usize, count: usize) -> u32 {
        let mut v = 0u32;
        for i in 0..count {
            v = (v << 1) | (self.get_bit(pos + i) as u32);
        }
        v
    }

    fn rest_all_ones(&self, pos: usize) -> bool {
        let rem = self.len_bits().saturating_sub(pos);
        if rem >= 8 {
            return false;
        }
        for i in 0..rem {
            if self.get_bit(pos + i) == 0 {
                return false;
            }
        }
        true
    }
}

/// Split raw entropy bytes on `0xFF+ <marker>` (handling `0xFF 0x00` stuffing
/// and `RST0..=RST7`). Returns `(parts, starts, ended)`.
fn split_entropy_parts(raw: &[u8], allow_restart: bool) -> (Vec<Vec<u8>>, Vec<usize>, bool) {
    let mut parts = Vec::new();
    let mut starts = vec![0usize];
    let mut ended = false;
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < raw.len() {
        if raw[i] == 0xFF {
            let mut j = i + 1;
            while j < raw.len() && raw[j] == 0xFF {
                j += 1;
            }
            if j >= raw.len() {
                break; // trailing 0xFF may be split across buffers
            }
            let m = raw[j];
            if m == 0x00 {
                i = j + 1;
                continue;
            }
            if (0xD0..=0xD7).contains(&m) {
                if allow_restart {
                    parts.push(unstuff_ff00(&raw[seg_start..i]));
                    seg_start = j + 1;
                    starts.push(seg_start);
                } else {
                    // Ignore unexpected RST markers when RESTART is disabled rather
                    // than splitting the stream and stalling decode.
                    i = j + 1;
                    continue;
                }
                i = seg_start;
                continue;
            }
            // Non-RST marker ends the entropy segment.
            parts.push(unstuff_ff00(&raw[seg_start..i]));
            seg_start = j + 1;
            starts.push(seg_start);
            ended = true;
            break;
        }
        i += 1;
    }
    if !ended {
        let mut tail_end = raw.len();
        while tail_end > seg_start && raw[tail_end - 1] == 0xFF {
            tail_end -= 1;
        }
        parts.push(unstuff_ff00(&raw[seg_start..tail_end]));
    }
    (parts, starts, ended)
}

fn unstuff_ff00(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        let b = src[i];
        out.push(b);
        if b == 0xFF && i + 1 < src.len() && src[i + 1] == 0x00 {
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

/// Decoded MCU block coefficients (in natural 8×8 order, already dequantized).
#[derive(Clone, Debug)]
struct DecodedStream {
    dc: Vec<HuffTable>,
    ac: Vec<HuffTable>,
    qtabs: [[i32; 64]; 2],
    /// Component index (0=Y, 1=Cb, 2=Cr) for each 8×8 block in an MCU.
    components: Vec<usize>,
    predictors: [i32; 3],
    restart: u32,
    raw: Vec<u8>,
    parts: Vec<Vec<u8>>,
    starts: Vec<usize>,
    ended: bool,
    part: usize,
    at: usize,
    since: u32,
    restarted: bool,
    /// Decoded spatial 8×8 pixel blocks per MCU (`[u8; 64]` per block).
    mcus: Vec<Vec<[u8; 64]>>,
}

impl DecodedStream {
    fn feed(&mut self, data: &[u8]) {
        self.raw.extend_from_slice(data);
        let (parts, starts, ended) = split_entropy_parts(&self.raw, self.restart != 0);
        self.parts = parts;
        self.starts = starts;
        self.ended = ended;
    }

    fn place(&self) -> (usize, usize) {
        let (byte, bit) = (self.at / 8, self.at % 8);
        let start = self.starts.get(self.part).copied().unwrap_or(0);
        let mut place = start + byte;
        let mut unstuffed = 0usize;
        let mut i = start;
        while i < self.raw.len() && unstuffed < byte {
            if self.raw[i] == 0xFF && i + 1 < self.raw.len() && self.raw[i + 1] == 0x00 {
                place += 1;
                i += 2;
            } else {
                i += 1;
            }
            unstuffed += 1;
        }
        (place, bit)
    }

    fn decode_mcu(&mut self) -> Result<(), bool> {
        let mut part = self.part;
        let mut at = self.at;
        let mut since = self.since;
        let mut predictors = self.predictors;

        if part >= self.parts.len() {
            return Err(false);
        }
        let open_end_initial = part + 1 == self.parts.len() && !self.ended;
        let initial_bits = BitStream {
            bytes: self.parts[part].clone(),
            open_end: open_end_initial,
        };
        let filled = initial_bits.rest_all_ones(at);
        let do_restart = self.restart != 0
            && filled
            && part + 1 < self.parts.len()
            && (since == self.restart || !self.restarted);
        if do_restart {
            part += 1;
            at = 0;
            since = 0;
            predictors = [0; 3];
        } else if self.restart != 0 && since == self.restart {
            return Err(filled && open_end_initial);
        }
        if part >= self.parts.len() {
            return Err(false);
        }
        let open_end = part + 1 == self.parts.len() && !self.ended;
        let bits = BitStream {
            bytes: std::mem::take(&mut self.parts[part]),
            open_end,
        };

        let result = (|| -> Result<Vec<[u8; 64]>, bool> {
            let mut blocks = Vec::with_capacity(self.components.len());
            for &comp in &self.components {
                let chroma = usize::from(comp > 0);
                let mut coeff = [0i32; 64];

                // DC coefficient.
                let (next_at, size) = self.dc[chroma].decode(&bits, at, 11)?;
                at = next_at;
                let size_n = size as usize;
                if size_n > 0 {
                    let v = bits.read_bits(at, size_n) as i32;
                    at += size_n;
                    let diff = if v >= (1 << (size_n - 1)) {
                        v
                    } else {
                        v - ((1 << size_n) - 1)
                    };
                    predictors[comp] = predictors[comp].wrapping_add(diff);
                }
                coeff[0] = predictors[comp].wrapping_mul(self.qtabs[chroma][0]);

                // AC coefficients.
                let mut k = 1usize;
                while k < 64 {
                    let (next_at, val) = self.ac[chroma].decode(&bits, at, 255)?;
                    at = next_at;
                    if val == 0 {
                        break; // EOB
                    }
                    let run = (val >> 4) as usize;
                    let ac_size = (val & 0x0F) as usize;
                    k += run;
                    if k >= 64 {
                        return Err(false);
                    }
                    if ac_size > 0 {
                        let v = bits.read_bits(at, ac_size) as i32;
                        at += ac_size;
                        let amp = if v >= (1 << (ac_size - 1)) {
                            v
                        } else {
                            v - ((1 << ac_size) - 1)
                        };
                        let nat = ZIGZAG[k];
                        coeff[nat] = amp.wrapping_mul(self.qtabs[chroma][nat]);
                    }
                    k += 1;
                }
                blocks.push(idct_8x8(&coeff));
            }
            Ok(blocks)
        })();

        self.parts[part] = bits.bytes;
        let blocks = result?;
        self.part = part;
        self.at = at;
        self.since = since + 1;
        self.restarted = self.restarted || do_restart;
        self.predictors = predictors;
        self.mcus.push(blocks);
        Ok(())
    }
}

/// Precomputed IDCT cosine basis table: `cos((2x+1)*u*pi/16) * c(u) * 0.5`.
fn idct_8x8(coeff: &[i32; 64]) -> [u8; 64] {
    // 1D IDCT coefficients computed in f32 (exact IEEE formula).
    const INV_SQRT2: f32 = std::f32::consts::FRAC_1_SQRT_2;
    const COS_TABLE: [[f32; 8]; 8] = [
        [
            0.35355338, 0.49039263, 0.46193975, 0.4157348, 0.35355338, 0.27778512, 0.19134172,
            0.09754516,
        ],
        [
            0.35355338, 0.4157348, 0.19134172, -0.09754516, -0.35355338, -0.49039263, -0.46193975,
            -0.27778512,
        ],
        [
            0.35355338, 0.27778512, -0.19134172, -0.49039263, -0.35355338, 0.09754516, 0.46193975,
            0.4157348,
        ],
        [
            0.35355338, 0.09754516, -0.46193975, -0.27778512, 0.35355338, 0.4157348, -0.19134172,
            -0.49039263,
        ],
        [
            0.35355338, -0.09754516, -0.46193975, 0.27778512, 0.35355338, -0.4157348, -0.19134172,
            0.49039263,
        ],
        [
            0.35355338, -0.27778512, -0.19134172, 0.49039263, -0.35355338, -0.09754516, 0.46193975,
            -0.4157348,
        ],
        [
            0.35355338, -0.4157348, 0.19134172, 0.09754516, -0.35355338, 0.49039263, -0.46193975,
            0.27778512,
        ],
        [
            0.35355338, -0.49039263, 0.46193975, -0.4157348, 0.35355338, -0.27778512, 0.19134172,
            -0.09754516,
        ],
    ];
    let _ = INV_SQRT2;

    let mut tmp = [0.0f32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f32;
            let row = COS_TABLE[x];
            for u in 0..8 {
                sum += coeff[y * 8 + u] as f32 * row[u];
            }
            tmp[y * 8 + x] = sum;
        }
    }
    let mut out = [0u8; 64];
    for x in 0..8 {
        for y in 0..8 {
            let mut sum = 0.0f32;
            let row = COS_TABLE[y];
            for v in 0..8 {
                sum += tmp[v * 8 + x] * row[v];
            }
            out[y * 8 + x] = clamp_u8(sum + 128.0);
        }
    }
    out
}

/// Box-average resize for a single-channel image (`w×h` → `nw×nh`).
fn box_resize(src: &[u8], w: usize, h: usize, nw: usize, nh: usize) -> Vec<u8> {
    if w == nw && h == nh {
        return src.to_vec();
    }
    if nw == 0 || nh == 0 || w == 0 || h == 0 {
        return Vec::new();
    }
    let mut out = vec![0u8; nw * nh];
    for ny in 0..nh {
        let y0 = ny * h / nh;
        let y1 = (((ny + 1) * h).div_ceil(nh)).min(h).max(y0 + 1);
        for nx in 0..nw {
            let x0 = nx * w / nw;
            let x1 = (((nx + 1) * w).div_ceil(nw)).min(w).max(x0 + 1);
            let mut sum = 0u32;
            let mut cnt = 0u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    sum += src[y * w + x] as u32;
                    cnt += 1;
                }
            }
            out[ny * nw + nx] = (sum / cnt.max(1)) as u8;
        }
    }
    out
}

/// Simple RGB888 image buffer used by the converter.
#[derive(Clone, Debug)]
struct RgbImage {
    w: usize,
    h: usize,
    data: Vec<u8>, // w * h * 3 (R, G, B)
}

impl RgbImage {
    fn crop(&self, x: usize, y: usize, w: usize, h: usize) -> Self {
        let mut data = vec![0u8; w * h * 3];
        for row in 0..h {
            let sy = y + row;
            if sy >= self.h {
                break;
            }
            for col in 0..w {
                let sx = x + col;
                if sx >= self.w {
                    break;
                }
                let si = (sy * self.w + sx) * 3;
                let di = (row * w + col) * 3;
                data[di..di + 3].copy_from_slice(&self.data[si..si + 3]);
            }
        }
        Self { w, h, data }
    }

    fn resize_bilinear(&self, nw: usize, nh: usize, crop: Option<(f32, f32, f32, f32)>) -> Self {
        if nw == 0 || nh == 0 || self.w == 0 || self.h == 0 {
            return Self {
                w: nw,
                h: nh,
                data: vec![0u8; nw * nh * 3],
            };
        }
        let (x0, y0, x1, y1) = crop.unwrap_or((0.0, 0.0, self.w as f32, self.h as f32));
        if crop.is_none() && nw == self.w && nh == self.h {
            return self.clone();
        }
        let sx_step = (x1 - x0) / nw as f32;
        let sy_step = (y1 - y0) / nh as f32;
        let mut data = vec![0u8; nw * nh * 3];
        for ny in 0..nh {
            let sy = (y0 + (ny as f32 + 0.5) * sy_step - 0.5).clamp(0.0, (self.h - 1) as f32);
            let iy0 = sy.floor() as usize;
            let iy1 = (iy0 + 1).min(self.h - 1);
            let fy = sy - iy0 as f32;
            for nx in 0..nw {
                let sx = (x0 + (nx as f32 + 0.5) * sx_step - 0.5).clamp(0.0, (self.w - 1) as f32);
                let ix0 = sx.floor() as usize;
                let ix1 = (ix0 + 1).min(self.w - 1);
                let fx = sx - ix0 as f32;
                let p00 = (iy0 * self.w + ix0) * 3;
                let p10 = (iy0 * self.w + ix1) * 3;
                let p01 = (iy1 * self.w + ix0) * 3;
                let p11 = (iy1 * self.w + ix1) * 3;
                let di = (ny * nw + nx) * 3;
                for c in 0..3 {
                    let top =
                        self.data[p00 + c] as f32 * (1.0 - fx) + self.data[p10 + c] as f32 * fx;
                    let bot =
                        self.data[p01 + c] as f32 * (1.0 - fx) + self.data[p11 + c] as f32 * fx;
                    data[di + c] = clamp_u8(top * (1.0 - fy) + bot * fy);
                }
            }
        }
        Self { w: nw, h: nh, data }
    }
}

#[inline]
fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> (u8, u8, u8) {
    let yf = y as f32;
    let cbf = cb as f32 - 128.0;
    let crf = cr as f32 - 128.0;
    (
        clamp_u8(yf + 1.402 * crf),
        clamp_u8(yf - 0.344136 * cbf - 0.714136 * crf),
        clamp_u8(yf + 1.772 * cbf),
    )
}

#[inline]
fn rgb_to_ycbcr(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let (rf, gf, bf) = (r as f32, g as f32, b as f32);
    let y = 0.299 * rf + 0.587 * gf + 0.114 * bf;
    let cb = 128.0 - 0.168736 * rf - 0.331264 * gf + 0.5 * bf;
    let cr = 128.0 + 0.5 * rf - 0.418688 * gf - 0.081312 * bf;
    (clamp_u8(y), clamp_u8(cb), clamp_u8(cr))
}

#[inline]
fn sample_bilinear(src: &[u8], w: usize, h: usize, nw: usize, nh: usize) -> Vec<u8> {
    if w == nw && h == nh {
        return src.to_vec();
    }
    if w == 0 || h == 0 || nw == 0 || nh == 0 {
        return vec![0u8; nw * nh];
    }
    let mut out = vec![0u8; nw * nh];
    for ny in 0..nh {
        let sy = ((ny as f32 + 0.5) * h as f32 / nh as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let fy = sy - y0 as f32;
        for nx in 0..nw {
            let sx = ((nx as f32 + 0.5) * w as f32 / nw as f32 - 0.5).clamp(0.0, (w - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let fx = sx - x0 as f32;
            let top = src[y0 * w + x0] as f32 * (1.0 - fx) + src[y0 * w + x1] as f32 * fx;
            let bot = src[y1 * w + x0] as f32 * (1.0 - fx) + src[y1 * w + x1] as f32 * fx;
            out[ny * nw + nx] = clamp_u8(top * (1.0 - fy) + bot * fy);
        }
    }
    out
}

/// Guest memory accessor for [`Picture::write32_with_mem`].
pub trait PictureMem {
    fn read_bytes(&mut self, addr: u32, len: usize) -> Vec<u8>;
    fn write_bytes(&mut self, addr: u32, data: &[u8]);
}

struct NoMem;
impl PictureMem for NoMem {
    fn read_bytes(&mut self, _addr: u32, _len: usize) -> Vec<u8> {
        Vec::new()
    }
    fn write_bytes(&mut self, _addr: u32, _data: &[u8]) {}
}

/// Maximum pixel count allowed for decoded/converter images (4 Mi pixels) to
/// prevent guest-driven OOM allocations.
pub const MAX_PICTURE_PIXELS: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Picture {
    /// Sparse register file, keyed by offset from `BASE` (0..SPAN).
    regs: HashMap<u32, u32>,
    int_raw: u32,
    int_en: u32,
    /// Lines written by the converter since reset (read back in `LINES[27:16]`).
    lines: u32,
    /// Accumulated RGB image for slice-mode conversion.
    slice_src: Option<RgbImage>,
    /// Bitstream chunks fed before `self.stream` is initialized.
    fed: Vec<Vec<u8>>,
    /// Bits to skip once `self.stream` is initialized.
    skipped: usize,
    /// Last fed input buffer metadata: `(is_second, addr, byte_offset_in_stream)`.
    buffer: (bool, u32, usize),
    stream: Option<DecodedStream>,
    asked_more: bool,
    bad: bool,
    /// MCUs the firmware has authorized via `DECODE` (`MCU_COUNT`).
    allowed: u32,
    /// MCUs written out so far (drives `PROGRESS` and `SEL_DONE`).
    mcus_done: u32,
    /// MCU rows currently rendered in `planes`.
    rendered_rows: usize,
    /// MCU rows already emitted to `OUT_Y/OUT_C` ping-pong buffers.
    emitted_rows: usize,
    /// `(Y_plane, interleaved_CbCr_plane)` rendered from `stream`.
    planes: Option<(Vec<u8>, Vec<u8>)>,
    /// Free output buffer pair mask (`1` = `OUT_Y/C`, `2` = `OUT_Y2/C2`).
    free: u32,
    /// Last buffer pair written (`1` or `2`).
    last_pair: u32,
    /// Set once a real bitstream is fed via `START` (false keeps status-only fallback).
    real_mode: bool,
    /// Total real JPEG decodes completed (diagnostic counter).
    pub decode_count: u64,
    /// Total real colour conversions completed (diagnostic counter).
    pub convert_count: u64,
}

impl Default for Picture {
    fn default() -> Self {
        Self::new()
    }
}

impl Picture {
    pub fn new() -> Self {
        Self {
            regs: HashMap::new(),
            int_raw: 0,
            int_en: 0,
            lines: 0,
            slice_src: None,
            fed: Vec::new(),
            skipped: 0,
            buffer: (false, 0, 0),
            stream: None,
            asked_more: false,
            bad: false,
            allowed: 0,
            mcus_done: 0,
            rendered_rows: 0,
            emitted_rows: 0,
            planes: None,
            free: 0,
            last_pair: 0,
            real_mode: false,
            decode_count: 0,
            convert_count: 0,
        }
    }

    #[inline]
    fn reg(&self, off: u32) -> u32 {
        self.regs.get(&off).copied().unwrap_or(0)
    }

    #[inline]
    fn pair(&self, off: u32) -> (usize, usize) {
        let v = self.reg(off);
        ((v & 0xFFF) as usize, ((v >> 16) & 0xFFF) as usize)
    }

    /// `GRID` layout: columns in bits 0..10, MCU rows in bits 12..22, sampling in bits 24..27.
    #[inline]
    fn grid(&self) -> (u32, u32, u32) {
        let v = self.reg(GRID);
        (v & 0x3FF, (v >> 12) & 0x3FF, (v >> 24) & 7)
    }

    #[inline]
    fn shift(&self) -> usize {
        ((self.reg(SCALE) >> 12) & 3) as usize
    }

    #[inline]
    fn chroma_height(&self, kind: u32) -> usize {
        let v = sampling_hv(kind).map(|(_, v)| v).unwrap_or(1);
        let h = (8 * v) >> self.shift();
        if v == 1 { h } else { h / 2 }
    }

    fn quant_table(&self, table: u32) -> [i32; 64] {
        let mut entries = [0i32; 64];
        for w in 0..32u32 {
            let word = self.reg(QTAB + 0x80 * table + 4 * w);
            entries[(w * 2) as usize] = (word & 0xFFFF) as i32;
            entries[(w * 2 + 1) as usize] = (word >> 16) as i32;
        }
        let mut q = [0i32; 64];
        for k in 0..64 {
            q[k] = entries[bitrev6(k)];
        }
        q
    }

    /// The picture is done once every MCU of `GRID` has been decoded.
    #[inline]
    fn done(&self) -> bool {
        let (cols, rows, _) = self.grid();
        0 < cols * rows && cols * rows <= self.mcus_done
    }

    /// `PROGRESS` layout: `(MCU row << 16) | MCU column`.
    fn progress(&self) -> u32 {
        let (cols, _, _) = self.grid();
        let cols = cols.max(1);
        let row = self.mcus_done / cols;
        let col = self.mcus_done % cols;
        (row << 16) | col
    }

    #[inline]
    pub const fn irq_asserted(&self) -> bool {
        (self.int_raw & self.int_en) != 0
    }

    /// AHB syscon `0x2050_1040` reset bits; returns `true` if IRQ state changed.
    pub fn reset(&mut self, bits: u32) -> bool {
        let (raw, en) = (self.int_raw, self.int_en);
        if bits & RESET_CONVERTER != 0 {
            self.reset_converter();
            self.regs.remove(&CONVERT);
            self.regs.remove(&LINES);
            self.int_raw &= !INT_CONVERTED;
        }
        if bits & RESET_DECODER != 0 {
            self.clear_decoder();
            self.int_raw &= !(INT_STREAM_USED | INT_BAND | INT_STREAM_BAD);
        }
        self.irq_asserted() != ((raw & en) != 0)
    }

    fn reset_converter(&mut self) {
        self.lines = 0;
        self.slice_src = None;
    }

    fn clear_decoder(&mut self) {
        self.fed.clear();
        self.skipped = 0;
        self.buffer = (false, 0, 0);
        self.stream = None;
        self.asked_more = false;
        self.bad = false;
        self.allowed = 0;
        self.mcus_done = 0;
        self.rendered_rows = 0;
        self.emitted_rows = 0;
        self.planes = None;
        self.free = 0;
        self.last_pair = 0;
        self.real_mode = false;
        self.regs.insert(PROGRESS, 0);
        self.regs.remove(&BAND_START);
        self.regs.remove(&DECODE);
        self.regs.remove(&BAND_SEL);
        self.regs.remove(&STREAM_WORDS);
        self.regs.remove(&STREAM_SKIP);
        for &off in &PREDICTORS {
            self.regs.remove(&off);
        }
    }

    fn stream_position(&self) -> (u32, u32) {
        let Some(stream) = &self.stream else {
            return (0, STREAM_READY | STREAM_WAITING);
        };
        if !self.done() {
            return (0, STREAM_READY | STREAM_WAITING);
        }
        let (second, _addr, start) = self.buffer;
        let (place, bit) = stream.place();
        let size = stream.raw.len().saturating_sub(start);
        let mut words = 0usize;
        let mut count = 0usize;
        while count <= 8 || (count <= 4 * (STREAM_WAITING as usize + 2) && 4 * words < size) {
            words += 1;
            let end = (start + 4 * words).min(stream.raw.len());
            if place >= end {
                count = 0;
                if 4 * words >= size {
                    break;
                }
                continue;
            }
            let slice = &stream.raw[place..end];
            let stuffed = slice.windows(2).filter(|w| *w == [0xFF, 0x00]).count();
            count = slice.len().saturating_sub(stuffed);
            if 4 * words >= size {
                break;
            }
        }
        let count_m1 = count.saturating_sub(1);
        let (waiting, odd) = (count_m1 / 4, count_m1 % 4);
        let state = STREAM_READY
            | ((24 + bit as u32) << 12)
            | ((odd as u32) << 8)
            | ((u32::from(second)) << 4)
            | (waiting.saturating_sub(2) as u32);
        (words as u32, state)
    }

    pub fn read32(&self, addr: u32) -> u32 {
        let off = addr.wrapping_sub(BASE) & (SPAN - 1);
        let reg = self.reg(off);
        match off {
            CTRL => reg | CTRL_DONE,
            INT_STS => self.int_raw,
            INT_EN => self.int_en,
            BUSY => 0,
            LINES => (reg & !(0xFFF << 16)) | (self.lines << 16),
            STREAM_WORDS => {
                if self.real_mode {
                    self.stream_position().0
                } else {
                    reg
                }
            }
            STREAM_STATE => self.stream_position().1,
            DECODE => {
                if self.bad {
                    reg | DECODE_BAD
                } else {
                    reg & !DECODE_BAD
                }
            }
            PROGRESS => self.progress(),
            BAND_SEL => {
                let done = if self.done() { SEL_DONE } else { 0 };
                (reg & !SEL_DONE) | done
            }
            _ => reg,
        }
    }

    /// Status-only register write (used by callers without guest RAM access).
    pub fn write32(&mut self, addr: u32, val: u32) {
        self.write32_with_mem(addr, val, &mut NoMem);
    }

    /// Full hardware register write with guest memory read/write access.
    pub fn write32_with_mem(&mut self, addr: u32, val: u32, mem: &mut dyn PictureMem) {
        let off = addr.wrapping_sub(BASE) & (SPAN - 1);
        match off {
            INT_EN => {
                self.int_en = val;
            }
            INT_CLR => {
                self.int_raw &= !val;
                self.regs.insert(INT_CLR, 0);
                return;
            }
            STREAM_WORDS => {
                self.regs.insert(off, val);
                if val >> 31 != 0 {
                    self.clear_decoder();
                    self.int_raw &= !(INT_STREAM_USED | INT_BAND | INT_STREAM_BAD);
                }
                return;
            }
            STREAM_SKIP => {
                self.regs.insert(off, val);
                if val & 1 != 0 {
                    let skip = (val >> 24) as usize;
                    if let Some(s) = &mut self.stream {
                        s.at += skip;
                    } else {
                        self.skipped += skip;
                    }
                }
                return;
            }
            START => {
                self.regs.insert(off, val);
                let word_count = (val & 0xF_FFFF) as usize;
                let mut fed_any = false;
                for (bit, scan_off) in [(31u32, SCAN), (30u32, SCAN2)] {
                    if (val >> bit) & 1 != 0 {
                        let buf_addr = self.reg(scan_off);
                        let before: usize = self.fed.iter().map(Vec::len).sum::<usize>()
                            + self.stream.as_ref().map_or(0, |s| s.raw.len());
                        self.buffer = (bit == 30, buf_addr, before);
                        let bytes = if word_count == 0 {
                            Vec::new()
                        } else {
                            mem.read_bytes(buf_addr, word_count.saturating_mul(4))
                        };
                        self.fed.push(bytes);
                        self.asked_more = false;
                        self.real_mode = true;
                        fed_any = true;
                    }
                }
                if fed_any {
                    self.run_decoder(mem);
                }
                return;
            }
            DECODE => {
                self.regs.insert(off, val);
                if val & 1 != 0 && self.real_mode {
                    self.allowed = self.allowed.saturating_add(self.reg(MCU_COUNT) & 0xF_FFFF);
                    self.run_decoder(mem);
                }
                return;
            }
            BAND_SEL => {
                self.regs.insert(off, val);
                self.free = val & 3;
                if self.real_mode {
                    self.run_decoder(mem);
                }
                return;
            }
            BAND_START => {
                self.regs.insert(off, val);
                if val & 1 != 0 {
                    if self.real_mode {
                        self.run_decoder(mem);
                    } else {
                        self.run_band_status_only();
                    }
                }
                return;
            }
            CONVERT => {
                self.regs.insert(off, val & !CONVERT_START);
                if val & CONVERT_START != 0 && self.reg(CTRL) & CTRL_CONVERT != 0 {
                    self.run_convert(val, mem);
                }
                return;
            }
            _ => {}
        }
        self.regs.insert(off, val);
    }

    fn run_decoder(&mut self, mem: &mut dyn PictureMem) {
        while self.allowed > 0
            && self.free != 0
            && !self.bad
            && (self.reg(BAND_START) & 1) != 0
            && !self.done()
        {
            if (self.reg(MODE) & MODE_ENCODE) != 0 {
                self.allowed = 0;
                return;
            }
            match self.decode_one_band(mem) {
                Ok(true) => {}
                Ok(false) => return,
                Err(_msg) => {
                    self.bad = true;
                    self.int_raw |= INT_STREAM_BAD;
                    return;
                }
            }
        }
    }

    fn decode_one_band(&mut self, mem: &mut dyn PictureMem) -> Result<bool, &'static str> {
        let (cols, rows, kind) = self.grid();
        let total = cols * rows;
        if total == 0 {
            return Ok(false);
        }
        let (hb, vb) = sampling_hv(kind).ok_or("unsupported sampling kind")?;
        let asked = self.reg(BAND_MCUS) & 0xFFFF;
        let mut count = if asked >= cols {
            asked / cols * cols
        } else {
            asked
        };
        count = count.min(total - self.mcus_done);
        if count == 0 || count > self.allowed {
            return Ok(false);
        }

        let wanted = (self.mcus_done + count) as usize;
        if !self.decode_mcus_up_to(wanted, cols as usize, rows as usize, kind, hb, vb)? {
            return Ok(false);
        }

        let shift = self.shift();
        let out_w = (cols as usize * 8 * hb) >> shift;
        let expected_w = (self.reg(SIZE) & 0xFFF) as usize;
        let expected_h = ((self.reg(SIZE) >> 16) & 0xFFF) as usize;
        let max_pad = (8 * hb).saturating_sub(1);
        let width_ok = expected_w == 0
            || out_w == expected_w
            || (expected_w < out_w && out_w - expected_w <= max_pad);
        if out_w == 0 || !width_ok {
            return Err("GRID width mismatch with SIZE");
        }
        let next_done = self.mcus_done + count;
        let complete_rows = (next_done / cols) as usize;
        if complete_rows > self.rendered_rows {
            self.render_planes(cols as usize, kind, hb, vb)?;
        }

        let first_row = self.emitted_rows;
        let last_row = complete_rows;
        if last_row > first_row {
            let pair = if (self.free & 1) != 0 && !((self.free & 2) != 0 && self.last_pair == 1) {
                1
            } else {
                2
            };
            let (y_reg, c_reg) = if pair == 1 {
                (OUT_Y, OUT_C)
            } else {
                (OUT_Y2, OUT_C2)
            };
            let band_h = (8 * vb) >> shift;
            let chroma_h = self.chroma_height(kind);
            let chroma_row_bytes = out_w.div_ceil(2) * 2 * chroma_h;
            if let Some((y_plane, c_plane)) = &self.planes {
                let y_limit = if expected_h != 0 {
                    expected_h.saturating_mul(out_w).min(y_plane.len())
                } else {
                    y_plane.len()
                };
                let y_start = first_row * band_h * out_w;
                let y_end = (last_row * band_h * out_w).min(y_limit);
                if y_start < y_end {
                    mem.write_bytes(self.reg(y_reg), &y_plane[y_start..y_end]);
                }
                if !c_plane.is_empty() {
                    let c_start = first_row * chroma_row_bytes;
                    let c_end = (last_row * chroma_row_bytes).min(c_plane.len());
                    if c_start < c_end {
                        mem.write_bytes(self.reg(c_reg), &c_plane[c_start..c_end]);
                    }
                }
            }
            self.emitted_rows = last_row;
            self.free &= !pair;
            self.last_pair = pair;
            self.int_raw |= INT_BAND;
        }
        self.mcus_done = next_done;
        self.allowed -= count;
        self.regs.insert(PROGRESS, self.progress());
        Ok(true)
    }

    fn decode_mcus_up_to(
        &mut self,
        wanted: usize,
        cols: usize,
        rows: usize,
        kind: u32,
        hb: usize,
        vb: usize,
    ) -> Result<bool, &'static str> {
        if self.stream.is_none() {
            let has_chroma = kind != GRAY_KIND;
            let chroma_cnt = if has_chroma { 2 } else { 1 };
            let mut dc = Vec::with_capacity(chroma_cnt);
            let mut ac = Vec::with_capacity(chroma_cnt);
            for c in 0..chroma_cnt {
                dc.push(HuffTable::from_regs(&self.regs, true, c)?);
                ac.push(HuffTable::from_regs(&self.regs, false, c)?);
            }
            let qtabs = [self.quant_table(0), self.quant_table(1)];
            let mut components = vec![0usize; hb * vb];
            if has_chroma {
                components.push(1);
                components.push(2);
            }
            let restart_raw = self.reg(RESTART);
            let restart = if restart_raw == NO_RESTART {
                0
            } else {
                restart_raw
            };
            let mut predictors = [0i32; 3];
            for (i, &off) in PREDICTORS.iter().enumerate() {
                let v = (self.reg(off) & 0xFFFF) as i32;
                predictors[i] = (v ^ 0x8000) - 0x8000;
            }
            self.stream = Some(DecodedStream {
                dc,
                ac,
                qtabs,
                components,
                predictors,
                restart,
                raw: Vec::new(),
                parts: Vec::new(),
                starts: vec![0],
                ended: false,
                part: 0,
                at: self.skipped,
                since: 0,
                restarted: false,
                mcus: Vec::new(),
            });
            self.skipped = 0;
        }
        let stream = self.stream.as_mut().expect("stream initialized");
        if !self.fed.is_empty() {
            let mut chunk = Vec::new();
            for part in self.fed.drain(..) {
                chunk.extend_from_slice(&part);
            }
            stream.feed(&chunk);
        }
        let target_total = cols * rows;
        while stream.mcus.len() < target_total {
            match stream.decode_mcu() {
                Ok(()) => {}
                Err(true) => {
                    if stream.mcus.len() < wanted {
                        if !self.asked_more {
                            self.asked_more = true;
                            self.int_raw |= INT_STREAM_USED;
                        }
                        return Ok(false);
                    }
                    break;
                }
                Err(false) => {
                    if stream.mcus.len() < wanted {
                        return Err("corrupt JPEG bitstream");
                    }
                    break;
                }
            }
        }
        for (i, &off) in PREDICTORS.iter().enumerate() {
            self.regs.insert(off, (stream.predictors[i] as u32) & 0xFFFF);
        }
        Ok(true)
    }

    fn render_planes(
        &mut self,
        cols: usize,
        kind: u32,
        hb: usize,
        vb: usize,
    ) -> Result<(), &'static str> {
        let Some(stream) = &self.stream else {
            return Ok(());
        };
        let rows = stream.mcus.len() / cols;
        if rows == 0 {
            return Ok(());
        }
        let full_w = cols.checked_mul(hb).and_then(|v| v.checked_mul(8)).ok_or("plane overflow")?;
        let full_h = rows.checked_mul(vb).and_then(|v| v.checked_mul(8)).ok_or("plane overflow")?;
        let y_pixels = full_w.checked_mul(full_h).ok_or("plane overflow")?;
        if y_pixels > MAX_PICTURE_PIXELS {
            return Err("decoded image exceeds pixel cap");
        }
        self.rendered_rows = rows;
        let has_chroma = kind != GRAY_KIND;

        let mut y_full = vec![0u8; y_pixels];
        let mut cb_full = if has_chroma {
            vec![128u8; cols * rows * 64]
        } else {
            Vec::new()
        };
        let mut cr_full = if has_chroma {
            vec![128u8; cols * rows * 64]
        } else {
            Vec::new()
        };

        for mcu_row in 0..rows {
            for mcu_col in 0..cols {
                let blocks = &stream.mcus[mcu_row * cols + mcu_col];
                for bv in 0..vb {
                    for bh in 0..hb {
                        let blk = &blocks[bv * hb + bh];
                        let base_y = (mcu_row * vb + bv) * 8;
                        let base_x = (mcu_col * hb + bh) * 8;
                        for py in 0..8 {
                            let dst = (base_y + py) * full_w + base_x;
                            y_full[dst..dst + 8].copy_from_slice(&blk[py * 8..py * 8 + 8]);
                        }
                    }
                }
                if has_chroma {
                    let cb_blk = &blocks[hb * vb];
                    let cr_blk = &blocks[hb * vb + 1];
                    let cw = cols * 8;
                    let base_y = mcu_row * 8;
                    let base_x = mcu_col * 8;
                    for py in 0..8 {
                        let dst = (base_y + py) * cw + base_x;
                        cb_full[dst..dst + 8].copy_from_slice(&cb_blk[py * 8..py * 8 + 8]);
                        cr_full[dst..dst + 8].copy_from_slice(&cr_blk[py * 8..py * 8 + 8]);
                    }
                }
            }
        }

        let shift = self.shift();
        let out_w = full_w >> shift;
        let out_h = full_h >> shift;
        let y_out = box_resize(&y_full, full_w, full_h, out_w, out_h);

        let c_out = if has_chroma {
            let cw = cols * 8;
            let ch = rows * 8;
            let target_cw = out_w.div_ceil(2);
            let target_ch = rows * self.chroma_height(kind);
            let cb_r = box_resize(&cb_full, cw, ch, target_cw, target_ch);
            let cr_r = box_resize(&cr_full, cw, ch, target_cw, target_ch);
            let mut interleaved = Vec::with_capacity(target_cw * target_ch * 2);
            for (&cb, &cr) in cb_r.iter().zip(cr_r.iter()) {
                interleaved.push(cb);
                interleaved.push(cr);
            }
            interleaved
        } else {
            Vec::new()
        };

        self.planes = Some((y_out, c_out));
        self.decode_count += 1;
        Ok(())
    }

    /// Fallback for status-only unit tests (no bitstream programmed via `START`).
    fn run_band_status_only(&mut self) {
        let (cols, rows, _) = self.grid();
        let total = cols * rows;
        if cols == 0 || total == 0 || self.mcus_done >= total {
            return;
        }
        let asked = self.reg(BAND_MCUS) & 0xFFFF;
        let mut count = if asked >= cols {
            asked / cols * cols
        } else {
            asked
        };
        count = count.min(total - self.mcus_done);
        if count == 0 {
            return;
        }
        self.mcus_done += count;
        self.int_raw |= INT_BAND;
    }

    fn run_convert(&mut self, cmd: u32, mem: &mut dyn PictureMem) {
        let (width, height) = self.pair(SIZE);
        let (out_w, out_h) = self.pair(OUT_SIZE);
        let (mut x, mut y) = self.pair(SRC_XY);
        let (mut w, mut h) = self.pair(SRC_SIZE);
        if (cmd & CONVERT_CUT) == 0 {
            x = 0;
            y = 0;
            w = width;
            h = height;
        }
        let is_slices = (cmd & CONVERT_SLICES) != 0;
        let lines = if is_slices {
            (self.reg(LINES) & 0xFFF) as usize
        } else {
            h
        };

        // Status-only fallback when no input plane address or source size is configured.
        let out_y_addr = self.reg(OUT_Y);
        let scan_addr = self.reg(SCAN);
        if width == 0 || height == 0 || w == 0 || h == 0 || lines == 0 || out_w == 0 || out_h == 0 || out_y_addr == 0 || scan_addr == 0 {
            let first = if is_slices {
                self.lines + (self.reg(LINES) & 0xFFF)
            } else {
                out_h as u32
            };
            self.lines = first;
            self.int_raw |= INT_CONVERTED;
            return;
        }

        let fmt_reg = self.reg(OUT_FMT);
        let given = (fmt_reg >> 4) & 7;
        let wanted = fmt_reg & 3;
        let read_h = y + lines;
        let src_img = self.read_converter_input(given, width, read_h, mem);
        let Some(src_img) = src_img else {
            self.int_raw |= INT_CONVERTED;
            return;
        };
        let cropped = src_img.crop(x, y, w, lines);

        let (first, out_img) = if is_slices {
            let whole = if let Some(prev) = self.slice_src.take() {
                if prev.w == cropped.w {
                    let mut data = prev.data;
                    data.extend_from_slice(&cropped.data);
                    RgbImage {
                        w: cropped.w,
                        h: prev.h + cropped.h,
                        data,
                    }
                } else {
                    self.lines = 0;
                    cropped
                }
            } else {
                cropped
            };
            let have = whole.h;
            let first = self.lines as usize;
            let unit = if wanted == 1 { 2usize } else { 1usize };
            let step = h as f32 / out_h as f32;
            let mut produced = None;
            let c1 = ((have as f32 - step.max(1.0)) / step + 0.5) as isize;
            let c2 = (have as f32 / step) as isize;
            for cand in [c1, c2] {
                let last = if have >= h {
                    out_h
                } else {
                    (cand.max(0) as usize).min(out_h) / unit * unit
                };
                if last > first {
                    let y0 = first as f32 * step;
                    let y1 = (last as f32 * step).min(have as f32);
                    produced = Some(whole.resize_bilinear(
                        out_w,
                        last - first,
                        Some((0.0, y0, whole.w as f32, y1)),
                    ));
                    break;
                }
            }
            self.slice_src = Some(whole);
            (first, produced)
        } else {
            let resized = cropped.resize_bilinear(out_w, out_h, None);
            (0usize, Some(resized))
        };

        let mut added_h = 0usize;
        if let Some(img) = out_img {
            added_h = img.h;
            self.write_converter_output(wanted, &img, mem);
        }
        self.lines = (first + added_h) as u32;
        self.convert_count += 1;
        self.int_raw |= INT_CONVERTED;
    }

    fn read_converter_input(
        &self,
        given: u32,
        w: usize,
        h: usize,
        mem: &mut dyn PictureMem,
    ) -> Option<RgbImage> {
        let pixels = w.checked_mul(h)?;
        if pixels == 0 || pixels > MAX_PICTURE_PIXELS {
            return None;
        }
        match given {
            // YCbCr 4:2:2 (0) / YCbCr 4:2:0 (1) / Y only (2) / Y,Cb,Cr 4:2:0 (3)
            0 | 1 | 2 | 3 => {
                let y_plane = mem.read_bytes(self.reg(OUT_Y), w * h);
                if y_plane.len() < w * h {
                    return None;
                }
                let mut data = vec![0u8; w * h * 3];
                if given == 2 {
                    for (i, &y) in y_plane[..w * h].iter().enumerate() {
                        data[i * 3] = y;
                        data[i * 3 + 1] = y;
                        data[i * 3 + 2] = y;
                    }
                    return Some(RgbImage { w, h, data });
                }
                let cw = (w / 2).max(1);
                let ch = if given == 0 { h } else { (h / 2).max(1) };
                let (cb_src, cr_src) = if given == 3 {
                    let cb = mem.read_bytes(self.reg(OUT_C), cw * ch);
                    let cr = mem.read_bytes(self.reg(OUT_Y2), cw * ch);
                    if cb.len() < cw * ch || cr.len() < cw * ch {
                        return None;
                    }
                    (cb, cr)
                } else {
                    let c_interleaved = mem.read_bytes(self.reg(OUT_C), cw * ch * 2);
                    if c_interleaved.len() < cw * ch * 2 {
                        return None;
                    }
                    let mut cb = Vec::with_capacity(cw * ch);
                    let mut cr = Vec::with_capacity(cw * ch);
                    for pair in c_interleaved[..cw * ch * 2].chunks_exact(2) {
                        cb.push(pair[0]);
                        cr.push(pair[1]);
                    }
                    (cb, cr)
                };
                let cb_up = sample_bilinear(&cb_src, cw, ch, w, h);
                let cr_up = sample_bilinear(&cr_src, cw, ch, w, h);
                for i in 0..w * h {
                    let (r, g, b) = ycbcr_to_rgb(y_plane[i], cb_up[i], cr_up[i]);
                    data[i * 3] = r;
                    data[i * 3 + 1] = g;
                    data[i * 3 + 2] = b;
                }
                Some(RgbImage { w, h, data })
            }
            // RGB32 (BGRX)
            4 => {
                let raw = mem.read_bytes(self.reg(OUT_Y), w * h * 4);
                if raw.len() < w * h * 4 {
                    return None;
                }
                let mut data = vec![0u8; w * h * 3];
                for i in 0..w * h {
                    data[i * 3] = raw[i * 4 + 2];
                    data[i * 3 + 1] = raw[i * 4 + 1];
                    data[i * 3 + 2] = raw[i * 4];
                }
                Some(RgbImage { w, h, data })
            }
            // RGB565 (little-endian)
            5 => {
                let raw = mem.read_bytes(self.reg(OUT_Y), w * h * 2);
                if raw.len() < w * h * 2 {
                    return None;
                }
                let mut data = vec![0u8; w * h * 3];
                for i in 0..w * h {
                    let px = u16::from_le_bytes([raw[i * 2], raw[i * 2 + 1]]);
                    data[i * 3] = ((((px >> 11) & 0x1F) as u32) * 255 / 31) as u8;
                    data[i * 3 + 1] = ((((px >> 5) & 0x3F) as u32) * 255 / 63) as u8;
                    data[i * 3 + 2] = (((px & 0x1F) as u32) * 255 / 31) as u8;
                }
                Some(RgbImage { w, h, data })
            }
            _ => None,
        }
    }

    fn write_converter_output(&self, wanted: u32, img: &RgbImage, mem: &mut dyn PictureMem) {
        let count = img.w * img.h;
        match wanted {
            // RGB565 (little-endian)
            2 => {
                let mut out = Vec::with_capacity(count * 2);
                for px in img.data.chunks_exact(3) {
                    let r = px[0];
                    let g = px[1];
                    let b = px[2];
                    out.push(((g << 3) & 0xE0) | (b >> 3));
                    out.push((r & 0xF8) | (g >> 5));
                }
                mem.write_bytes(self.reg(SCAN), &out);
            }
            // RGB32 (BGRA)
            3 => {
                let mut out = Vec::with_capacity(count * 4);
                for px in img.data.chunks_exact(3) {
                    out.extend_from_slice(&[px[2], px[1], px[0], 0]);
                }
                mem.write_bytes(self.reg(SCAN), &out);
            }
            // YCbCr 4:2:2 (0) or 4:2:0 (1)
            _ => {
                let mut y_plane = Vec::with_capacity(count);
                let mut cb_plane = Vec::with_capacity(count);
                let mut cr_plane = Vec::with_capacity(count);
                for px in img.data.chunks_exact(3) {
                    let (y, cb, cr) = rgb_to_ycbcr(px[0], px[1], px[2]);
                    y_plane.push(y);
                    cb_plane.push(cb);
                    cr_plane.push(cr);
                }
                let cw = img.w / 2;
                let ch = if wanted == 0 { img.h } else { img.h / 2 };
                if cw > 0 && ch > 0 {
                    let cb_ds = box_resize(&cb_plane, img.w, img.h, cw, ch);
                    let cr_ds = box_resize(&cr_plane, img.w, img.h, cw, ch);
                    let mut c_out = Vec::with_capacity(cw * ch * 2);
                    for (&cb, &cr) in cb_ds.iter().zip(cr_ds.iter()) {
                        c_out.push(cb);
                        c_out.push(cr);
                    }
                    mem.write_bytes(self.reg(SCAN2), &c_out);
                }
                mem.write_bytes(self.reg(SCAN), &y_plane);
            }
        }
    }
}
