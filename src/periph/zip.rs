//! Spreadtrum SC6531E hardware LZMA/ZIP decompressor (`0x20E0_0000..=0x20E0_0FFF`).
//!
//! SC6531E's `ZIPDEC` engine uses a 13-byte `0x5A` LZMA header followed by a
//! range-coded LZMA1 stream that **omits the `match_byte` literal tree** (using
//! a single 1500-entry probability table). Standard `liblzma` fails after the
//! first match because of this hardware quirk.
//!
//! Register map confirmed from `retris.bin` (`0x14007678..0x140076CE`):
//! - `+0x00`: `START` (bit 0 = 1 starts decompression)
//! - `+0x04`: `CTRL/CFG`
//! - `+0x08`: `INT_STS` (bit 24 = `0x0100_0000` done; writing bits `12..8` clears `28..24`)
//! - `+0x0C`: `SRC_ADDR`
//! - `+0x10`: `DST_ADDR`
//! - `+0x14`: `SRC_LEN`
//! - `+0x18`: `DST_LEN`
//! - `+0x30`: `DEC_LEN` (actual output byte count written)

pub const REG_START: u32 = 0x00;
pub const REG_CTRL: u32 = 0x04;
pub const REG_INT_STS: u32 = 0x08;
pub const REG_SRC_ADDR: u32 = 0x0C;
pub const REG_DST_ADDR: u32 = 0x10;
pub const REG_SRC_LEN: u32 = 0x14;
pub const REG_DST_LEN: u32 = 0x18;
pub const REG_BUF_ADDR: u32 = 0x1C;
pub const REG_BUF_LEN: u32 = 0x20;
pub const REG_WINDOW_OFF: u32 = 0x24;
pub const REG_DEC_LEN: u32 = 0x30;

pub const CTRL_START: u32 = 1 << 0;
pub const CTRL_WINDOWED: u32 = 1 << 2;

pub const INT_DONE: u32 = 1 << 24;
pub const INT_ERR_MASK: u32 = 0x1E00_0000;
/// `ZIPDEC` interrupt line on SC6531E (`INTC1` bit `45 - 32 = 13`).
pub const ZIPDEC_INTC1_BIT: u32 = 13;

/// DMA decompression request emitted on write of bit 0 to `REG_START`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ZipAction {
    pub src_addr: u32,
    pub dst_addr: u32,
    /// `0` means "read until the LZMA stream ends".
    pub src_len: usize,
    pub dst_len: usize,
    pub windowed: bool,
    pub buf_addr: u32,
    pub buf_len: usize,
    pub window_off: usize,
}

#[derive(Clone, Debug, Default)]
pub struct ZipDec {
    pub ctrl: u32,
    pub int_en: u32,
    pub int_sts: u32,
    pub src_addr: u32,
    pub dst_addr: u32,
    pub src_len: u32,
    pub dst_len: u32,
    pub buf_addr: u32,
    pub buf_len: u32,
    pub window_off: u32,
    pub dec_len: u32,
    pub decode_count: u32,
}

impl ZipDec {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub const fn irq_asserted(&self) -> bool {
        (((self.int_sts >> 24) & 0x1F) & (self.int_en & 0x1F)) != 0
    }

    pub fn read32(&self, offset: u32) -> u32 {
        match offset {
            REG_START | REG_CTRL => self.ctrl & !CTRL_START,
            REG_INT_STS => {
                let masked = ((self.int_sts >> 24) & 0x1F) & (self.int_en & 0x1F);
                (self.int_en & 0x1F) | (masked << 16) | (self.int_sts & 0x1F00_0000)
            }
            REG_SRC_ADDR => self.src_addr,
            REG_DST_ADDR => self.dst_addr,
            REG_SRC_LEN => self.src_len,
            REG_DST_LEN => self.dst_len,
            REG_BUF_ADDR => self.buf_addr,
            REG_BUF_LEN => self.buf_len,
            REG_WINDOW_OFF => self.window_off,
            REG_DEC_LEN => self.dec_len,
            _ => 0,
        }
    }

    pub fn write32(&mut self, offset: u32, val: u32) -> Option<ZipAction> {
        match offset {
            REG_START => {
                self.ctrl = val & !CTRL_START;
                if (val & CTRL_START) != 0 {
                    return Some(ZipAction {
                        src_addr: self.src_addr,
                        dst_addr: self.dst_addr,
                        src_len: self.src_len as usize,
                        dst_len: self.dst_len as usize,
                        windowed: (val & CTRL_WINDOWED) != 0,
                        buf_addr: self.buf_addr,
                        buf_len: self.buf_len as usize,
                        window_off: self.window_off as usize,
                    });
                }
                None
            }
            REG_CTRL => {
                self.ctrl = val;
                None
            }
            REG_INT_STS => {
                // Bits 4..0 enable; writing bits 12..8 (`0x1F00`) clears raw status bits 28..24.
                let clr = (val & 0x1F00) << 16;
                self.int_sts &= !clr;
                self.int_en = val & 0x1F;
                None
            }
            REG_SRC_ADDR => {
                self.src_addr = val;
                None
            }
            REG_DST_ADDR => {
                self.dst_addr = val;
                None
            }
            REG_SRC_LEN => {
                self.src_len = val;
                None
            }
            REG_DST_LEN => {
                self.dst_len = val;
                None
            }
            REG_BUF_ADDR => {
                self.buf_addr = val;
                None
            }
            REG_BUF_LEN => {
                self.buf_len = val;
                None
            }
            REG_WINDOW_OFF => {
                self.window_off = val;
                None
            }
            _ => None,
        }
    }

    /// Record completion after `Sc6531eBus` runs `sprd_lzma_decompress`.
    pub fn finish(&mut self, written: usize, ok: bool) {
        self.dec_len = written as u32;
        self.decode_count = self.decode_count.wrapping_add(1);
        if ok {
            self.int_sts = (self.int_sts & !INT_ERR_MASK) | INT_DONE;
        } else {
            // Signal error bit 25 (keeps `INT_STS & 0x1F00_0000 != INT_DONE`).
            self.int_sts = (self.int_sts & !INT_ERR_MASK) | (1 << 25);
        }
    }
}

/// Maximum output allocation allowed for a single hardware ZIP decode (16 MiB).
pub const MAX_ZIP_OUT: usize = 16 * 1024 * 1024;

/// Decompress a Spreadtrum SC6531E hardware-ZIP `0x5A` LZMA stream
/// (13-byte header + range-coded stream without `match_byte` literal tree).
pub fn sprd_lzma_decompress(chunk: &[u8], expected_size: usize) -> Vec<u8> {
    sprd_lzma_decompress_checked(chunk, expected_size).0
}

/// Read the declared uncompressed size from a 13-byte Spreadtrum `0x5A` LZMA header.
#[inline]
pub fn sprd_lzma_header_size(chunk: &[u8]) -> Option<usize> {
    if chunk.len() < 13 || chunk[0] != 0x5A {
        return None;
    }
    let sz = u64::from_le_bytes([
        chunk[5], chunk[6], chunk[7], chunk[8], chunk[9], chunk[10], chunk[11], chunk[12],
    ]);
    usize::try_from(sz).ok()
}

/// Decompress a Spreadtrum `0x5A` LZMA stream, returning `(output, ok)`.
/// `ok` is `false` if the input header is too short, `expected_size` exceeds
/// [`MAX_ZIP_OUT`], or the range decoder reads significantly past EOF.
pub fn sprd_lzma_decompress_checked(chunk: &[u8], expected_size: usize) -> (Vec<u8>, bool) {
    if chunk.len() < 18 || expected_size > MAX_ZIP_OUT {
        return (Vec::new(), false);
    }
    let data = &chunk[13..];
    let mut code = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
    let mut pos = 5usize;
    let mut rng = 0xFFFF_FFFFu32;
    let mut probs = [1024u16; 1500];
    let mut state = 0usize;
    let (mut rep0, mut rep1, mut rep2, mut rep3) = (0usize, 0usize, 0usize, 0usize);
    let mut overread = false;
    let mut out = Vec::with_capacity(expected_size.min(chunk.len().saturating_mul(8).max(64)));

    #[inline]
    fn norm(rng: &mut u32, code: &mut u32, data: &[u8], pos: &mut usize, overread: &mut bool) {
        if *rng < 0x0100_0000 {
            *rng <<= 8;
            let b = match data.get(*pos) {
                Some(&v) => v as u32,
                None => {
                    if *pos >= data.len().saturating_add(4) {
                        *overread = true;
                    }
                    0
                }
            };
            *code = (*code << 8) | b;
            *pos += 1;
        }
    }

    #[inline]
    fn bit(
        probs: &mut [u16; 1500],
        rng: &mut u32,
        code: &mut u32,
        data: &[u8],
        pos: &mut usize,
        overread: &mut bool,
        idx: usize,
    ) -> u32 {
        let p = probs[idx] as u32;
        let bound = (*rng >> 11) * p;
        let b = if *code < bound {
            *rng = bound;
            probs[idx] = (p + ((2048 - p) >> 5)) as u16;
            0
        } else {
            *rng = rng.wrapping_sub(bound);
            *code = code.wrapping_sub(bound);
            probs[idx] = (p - (p >> 5)) as u16;
            1
        };
        norm(rng, code, data, pos, overread);
        b
    }

    #[inline]
    fn bittree(
        probs: &mut [u16; 1500],
        rng: &mut u32,
        code: &mut u32,
        data: &[u8],
        pos: &mut usize,
        overread: &mut bool,
        base: usize,
        n: u32,
    ) -> usize {
        let mut m = 1usize;
        for _ in 0..n {
            m = (m << 1) | bit(probs, rng, code, data, pos, overread, base + m) as usize;
        }
        m - (1 << n)
    }

    #[inline]
    fn bittree_rev(
        probs: &mut [u16; 1500],
        rng: &mut u32,
        code: &mut u32,
        data: &[u8],
        pos: &mut usize,
        overread: &mut bool,
        base: usize,
        n: u32,
    ) -> usize {
        let mut m = 1usize;
        let mut s = 0usize;
        for i in 0..n {
            let b = bit(probs, rng, code, data, pos, overread, base + m) as usize;
            m = (m << 1) | b;
            s |= b << i;
        }
        s
    }

    #[inline]
    fn direct_bits(
        rng: &mut u32,
        code: &mut u32,
        data: &[u8],
        pos: &mut usize,
        overread: &mut bool,
        n: u32,
    ) -> usize {
        let mut res = 0usize;
        for _ in 0..n {
            *rng >>= 1;
            res <<= 1;
            if *code >= *rng {
                *code = code.wrapping_sub(*rng);
                res |= 1;
            }
            norm(rng, code, data, pos, overread);
        }
        res
    }

    #[inline]
    fn decode_len(
        probs: &mut [u16; 1500],
        rng: &mut u32,
        code: &mut u32,
        data: &[u8],
        pos: &mut usize,
        overread: &mut bool,
        base: usize,
        ps: usize,
    ) -> usize {
        if bit(probs, rng, code, data, pos, overread, base) == 0 {
            bittree(probs, rng, code, data, pos, overread, base + 2 + ps * 8, 3)
        } else if bit(probs, rng, code, data, pos, overread, base + 1) == 0 {
            8 + bittree(probs, rng, code, data, pos, overread, base + 34 + ps * 8, 3)
        } else {
            16 + bittree(probs, rng, code, data, pos, overread, base + 66, 8)
        }
    }

    while out.len() < expected_size {
        if overread {
            break;
        }
        let ps = out.len() & 3;
        if bit(&mut probs, &mut rng, &mut code, data, &mut pos, &mut overread, state * 4 + ps) == 0
        {
            let mut sym = 1usize;
            while sym < 0x100 {
                let b = bit(
                    &mut probs,
                    &mut rng,
                    &mut code,
                    data,
                    &mut pos,
                    &mut overread,
                    144 + sym,
                ) as usize;
                sym = (sym << 1) | b;
            }
            if overread {
                break;
            }
            out.push((sym - 0x100) as u8);
            state = if state < 4 {
                0
            } else if state < 10 {
                state - 3
            } else {
                state - 6
            };
        } else {
            let (length, next_state) =
                if bit(&mut probs, &mut rng, &mut code, data, &mut pos, &mut overread, 48 + state)
                    == 1
                {
                    if bit(
                        &mut probs,
                        &mut rng,
                        &mut code,
                        data,
                        &mut pos,
                        &mut overread,
                        60 + state,
                    ) == 0
                    {
                        if bit(
                            &mut probs,
                            &mut rng,
                            &mut code,
                            data,
                            &mut pos,
                            &mut overread,
                            96 + state * 4 + ps,
                        ) == 0
                        {
                            if overread {
                                break;
                            }
                            state = if state < 7 { 9 } else { 11 };
                            let src_idx = out.len().saturating_sub(rep0 + 1);
                            let b = out.get(src_idx).copied().unwrap_or(0);
                            out.push(b);
                            continue;
                        }
                        let len = 2 + decode_len(
                            &mut probs,
                            &mut rng,
                            &mut code,
                            data,
                            &mut pos,
                            &mut overread,
                            722,
                            ps,
                        );
                        (len, if state < 7 { 8 } else { 11 })
                    } else {
                        let dist = if bit(
                            &mut probs,
                            &mut rng,
                            &mut code,
                            data,
                            &mut pos,
                            &mut overread,
                            72 + state,
                        ) == 0
                        {
                            rep1
                        } else {
                            let d = if bit(
                                &mut probs,
                                &mut rng,
                                &mut code,
                                data,
                                &mut pos,
                                &mut overread,
                                84 + state,
                            ) == 0
                            {
                                rep2
                            } else {
                                let d3 = rep3;
                                rep3 = rep2;
                                d3
                            };
                            rep2 = rep1;
                            d
                        };
                        rep1 = rep0;
                        rep0 = dist;
                        let len = 2 + decode_len(
                            &mut probs,
                            &mut rng,
                            &mut code,
                            data,
                            &mut pos,
                            &mut overread,
                            722,
                            ps,
                        );
                        (len, if state < 7 { 8 } else { 11 })
                    }
                } else {
                    rep3 = rep2;
                    rep2 = rep1;
                    rep1 = rep0;
                    let len = 2 + decode_len(
                        &mut probs,
                        &mut rng,
                        &mut code,
                        data,
                        &mut pos,
                        &mut overread,
                        400,
                        ps,
                    );
                    let ns = if state < 7 { 7 } else { 10 };
                    let pslot = bittree(
                        &mut probs,
                        &mut rng,
                        &mut code,
                        data,
                        &mut pos,
                        &mut overread,
                        1044 + (len - 2).min(3) * 64,
                        6,
                    );
                    let dist = if pslot >= 4 {
                        let nd = ((pslot >> 1) - 1) as u32;
                        let mut d = (2 | (pslot & 1)) << nd;
                        if pslot < 14 {
                            d += bittree_rev(
                                &mut probs,
                                &mut rng,
                                &mut code,
                                data,
                                &mut pos,
                                &mut overread,
                                1300 + d - pslot,
                                nd,
                            );
                        } else {
                            d += direct_bits(
                                &mut rng,
                                &mut code,
                                data,
                                &mut pos,
                                &mut overread,
                                nd - 4,
                            ) << 4;
                            d += bittree_rev(
                                &mut probs,
                                &mut rng,
                                &mut code,
                                data,
                                &mut pos,
                                &mut overread,
                                1428,
                                4,
                            );
                        }
                        d
                    } else {
                        pslot
                    };
                    if dist == u32::MAX as usize {
                        break;
                    }
                    rep0 = dist;
                    (len, ns)
                };

            if overread {
                break;
            }
            state = next_state;
            for _ in 0..length {
                if out.len() >= expected_size {
                    break;
                }
                let src_idx = out.len().saturating_sub(rep0 + 1);
                let b = out.get(src_idx).copied().unwrap_or(0);
                out.push(b);
            }
        }
    }
    let ok = !overread && out.len() == expected_size;
    (out, ok)
}
