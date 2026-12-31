//! GC9106 128×160 RGB565 controller, LCM (`0x2080_0000` / `0x6000_0000`),
//! and LCDC (`0x20D0_0000`) display pipeline.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

pub const FB_WIDTH: usize = 128;
pub const FB_HEIGHT: usize = 160;
pub const FB_PIXELS: usize = FB_WIDTH * FB_HEIGHT; // 20,480 (128x160 or 160x128)
pub const QVGA_WIDTH: usize = 240;
pub const QVGA_HEIGHT: usize = 320;
pub const MAX_FB_PIXELS: usize = QVGA_WIDTH * QVGA_HEIGHT; // 76,800 (240x320 or 320x240)

/// Panel geometry mode (supports portrait `128×160` and landscape `160×128`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PanelLayout {
    Auto,
    Portrait128x160,
    Landscape160x128,
}

impl PanelLayout {
    pub const fn next(self) -> Self {
        match self {
            Self::Auto => Self::Portrait128x160,
            Self::Portrait128x160 => Self::Landscape160x128,
            Self::Landscape160x128 => Self::Auto,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Portrait128x160 => "128×160",
            Self::Landscape160x128 => "160×128",
        }
    }
}

/// GC9106 RGB565 display controller state machine (dynamic `128×160` / `160×128`).
#[derive(Clone, Debug)]
pub struct Gc9106 {
    pub framebuffer: Vec<u16>,
    pub fb_width: usize,
    pub fb_height: usize,
    pub layout_mode: PanelLayout,
    cmd: u8,
    params: Vec<u8>,
    read_buf: Vec<u8>,
    read_pos: usize,
    writing_ram: bool,
    pending_hi: Option<u8>,
    pub col_start: u16,
    pub col_end: u16,
    pub row_start: u16,
    pub row_end: u16,
    cur_col: u16,
    cur_row: u16,
    pub madctl: u8,
    /// Latched once `LCDC` reports `disp_w > 160 || disp_h > 160` so partial QVGA
    /// refreshes keep `240×320` / `320×240` geometry without shrinking back.
    qvga: bool,
    /// Tracks whether the active panel orientation is landscape (set from full-frame
    /// `LCDC` `disp_size` or `MADCTL` `MV` bit so partial refreshes keep orientation).
    landscape: bool,
    pub sleeping: bool,
    pub display_on: bool,
    pub inverted: bool,
    pub partial_mode: bool,
    pub colmod: u8,
}

impl Default for Gc9106 {
    fn default() -> Self {
        Self::new()
    }
}

impl Gc9106 {
    pub fn new() -> Self {
        Self {
            framebuffer: vec![0u16; MAX_FB_PIXELS],
            fb_width: FB_WIDTH,
            fb_height: FB_HEIGHT,
            layout_mode: PanelLayout::Auto,
            cmd: 0,
            params: Vec::new(),
            read_buf: Vec::new(),
            read_pos: 0,
            writing_ram: false,
            pending_hi: None,
            col_start: 0,
            col_end: (FB_WIDTH - 1) as u16,
            row_start: 0,
            row_end: (FB_HEIGHT - 1) as u16,
            cur_col: 0,
            cur_row: 0,
            madctl: 0,
            qvga: false,
            landscape: false,
            sleeping: false,
            display_on: true,
            inverted: false,
            partial_mode: false,
            colmod: 0x05,
        }
    }

    /// Resolve effective `(width, height)` given the current layout mode,
    /// `MADCTL` `MV` bit (`0x20`), and an optional `LCDC` width hint.
    pub fn effective_dims(&self, lcdc_width_hint: usize) -> (usize, usize) {
        match self.layout_mode {
            PanelLayout::Portrait128x160 => (FB_WIDTH, FB_HEIGHT),
            PanelLayout::Landscape160x128 => (FB_HEIGHT, FB_WIDTH),
            PanelLayout::Auto => {
                if self.qvga {
                    if lcdc_width_hint > QVGA_WIDTH || self.landscape || (self.madctl & 0x20) != 0 {
                        (QVGA_HEIGHT, QVGA_WIDTH)
                    } else {
                        (QVGA_WIDTH, QVGA_HEIGHT)
                    }
                } else if lcdc_width_hint > FB_WIDTH
                    || self.landscape
                    || (self.madctl & 0x20) != 0
                {
                    (FB_HEIGHT, FB_WIDTH)
                } else {
                    (FB_WIDTH, FB_HEIGHT)
                }
            }
        }
    }

    /// Resolve effective `(width, height)` from `LCDC` `disp_size` (never `pitch`),
    /// latching QVGA mode once `disp_w > 160 || disp_h > 160` in `Auto`, and clearing
    /// it if a full `128×160` / `160×128` frame arrives later.
    pub fn effective_dims_for(&mut self, disp_w: usize, disp_h: usize) -> (usize, usize) {
        if self.layout_mode == PanelLayout::Auto {
            if disp_w > FB_HEIGHT || disp_h > FB_HEIGHT {
                self.qvga = true;
                if disp_w >= QVGA_WIDTH && disp_h >= QVGA_WIDTH {
                    self.landscape = disp_w > disp_h;
                }
            } else if (disp_w == FB_WIDTH && disp_h == FB_HEIGHT)
                || (disp_w == FB_HEIGHT && disp_h == FB_WIDTH)
            {
                self.qvga = false;
                self.landscape = disp_w > disp_h;
            } else if disp_w >= FB_WIDTH && disp_h >= FB_WIDTH {
                self.landscape = disp_w > disp_h;
            }
        }
        self.effective_dims(disp_w)
    }

    /// Update active framebuffer dimensions (fits up to `240×320` / `320×240`).
    pub fn set_dims(&mut self, w: usize, h: usize) {
        let max_px = self.framebuffer.len();
        let (w, h) = if w == 0 || h == 0 {
            (FB_WIDTH, FB_HEIGHT)
        } else if w.saturating_mul(h) > max_px {
            if w > h {
                (QVGA_HEIGHT, QVGA_WIDTH)
            } else {
                (QVGA_WIDTH, QVGA_HEIGHT)
            }
        } else {
            (w, h)
        };
        let dims_changed = self.fb_width != w || self.fb_height != h;
        self.fb_width = w;
        self.fb_height = h;
        let max_c = w.saturating_sub(1) as u16;
        let max_r = h.saturating_sub(1) as u16;
        if dims_changed {
            // Preserve valid pre-programmed QVGA CASET/RASET windows set before
            // the first LCDC refresh promotes fb_width/fb_height.
            if self.col_end > max_c || self.row_end > max_r {
                self.col_start = 0;
                self.col_end = max_c;
                self.row_start = 0;
                self.row_end = max_r;
            }
        } else {
            self.col_start = self.col_start.min(max_c);
            self.col_end = self.col_end.min(max_c).max(self.col_start);
            self.row_start = self.row_start.min(max_r);
            self.row_end = self.row_end.min(max_r).max(self.row_start);
        }
        self.cur_col = self.cur_col.min(max_c);
        self.cur_row = self.cur_row.min(max_r);
    }

    pub fn write_cmd(&mut self, cmd: u8) {
        self.cmd = cmd;
        self.params.clear();
        self.read_buf.clear();
        self.read_pos = 0;
        self.pending_hi = None;
        self.writing_ram = cmd == 0x2C;
        match cmd {
            // RDDID (0x04) and RDID4 (0xD3): dummy + 0x00, 0x91, 0x06 (GC9106 ID 0x009106).
            0x04 | 0xD3 => {
                self.read_buf.extend_from_slice(&[0x00, 0x00, 0x91, 0x06]);
            }
            // RDDST (0x09) and panel status reads (0x0A..=0x0F).
            0x09 => {
                let b1 = (u8::from(!self.sleeping) << 4) | (u8::from(self.partial_mode) << 2);
                let b2 = u8::from(self.display_on) << 2 | u8::from(self.inverted) << 5;
                self.read_buf.extend_from_slice(&[0x00, 0x80, b1, b2, 0x00]);
            }
            0x0A => {
                let pm = 0x08 | (u8::from(!self.sleeping) << 4) | (u8::from(self.display_on) << 2);
                self.read_buf.extend_from_slice(&[0x00, pm]);
            }
            0x0B => self.read_buf.extend_from_slice(&[0x00, self.madctl]),
            0x0C => self.read_buf.extend_from_slice(&[0x00, self.colmod]),
            0x0D..=0x0F => self.read_buf.extend_from_slice(&[0x00, 0x00]),
            0x10 => self.sleeping = true,
            0x11 => self.sleeping = false,
            0x12 => self.partial_mode = true,
            0x13 => self.partial_mode = false,
            0x20 => self.inverted = false,
            0x21 => self.inverted = true,
            0x28 => self.display_on = false,
            0x29 => self.display_on = true,
            0x2C => {
                self.cur_col = self.col_start;
                self.cur_row = self.row_start;
            }
            0x2E => {
                // RAMRD: dummy byte followed by current pixel in RGB565 (or 0 if out of range).
                let idx = (self.cur_row as usize)
                    .saturating_mul(self.fb_width)
                    .saturating_add(self.cur_col as usize);
                let px = self.framebuffer.get(idx).copied().unwrap_or(0);
                self.read_buf.extend_from_slice(&[0x00, (px >> 8) as u8, px as u8]);
            }
            0x30 => {
                // PTLAR: partial area parameters accepted via push_param.
            }
            0x3A => {
                // COLMOD: pixel format parameter accepted via push_param.
            }
            // RDID1..3 (0xDA..=0xDC)
            0xDA => self.read_buf.push(0x00),
            0xDB => self.read_buf.push(0x91),
            0xDC => self.read_buf.push(0x06),
            _ => {}
        }
    }

    pub fn set_read_bytes(&mut self, bytes: &[u8]) {
        self.read_buf.clear();
        self.read_buf.extend_from_slice(bytes);
        self.read_pos = 0;
    }

    pub fn read_data8(&mut self) -> u8 {
        if self.read_pos < self.read_buf.len() {
            let b = self.read_buf[self.read_pos];
            self.read_pos += 1;
            b
        } else {
            0
        }
    }

    pub fn read_data16(&mut self) -> u16 {
        self.read_data8() as u16
    }

    pub fn write_data8(&mut self, byte: u8) {
        if self.writing_ram {
            if let Some(hi) = self.pending_hi.take() {
                self.put_pixel(((hi as u16) << 8) | (byte as u16));
            } else {
                self.pending_hi = Some(byte);
            }
            return;
        }
        self.push_param(byte);
    }

    pub fn write_data16(&mut self, val: u16) {
        if self.writing_ram {
            self.put_pixel(val);
            return;
        }
        self.push_param(val as u8);
    }

    fn push_param(&mut self, byte: u8) {
        self.params.push(byte);
        match self.cmd {
            0x2A if self.params.len() == 4 => {
                // CASET: allow up to QVGA bounds in Auto before first LCDC refresh so
                // pre-programmed QVGA windows survive promotion; clamp otherwise.
                let s = ((self.params[0] as u16) << 8) | (self.params[1] as u16);
                let e = ((self.params[2] as u16) << 8) | (self.params[3] as u16);
                let max_c = if self.layout_mode == PanelLayout::Auto && !self.qvga {
                    (QVGA_HEIGHT - 1) as u16
                } else {
                    self.fb_width.saturating_sub(1) as u16
                };
                self.col_start = s.min(max_c);
                self.col_end = e.min(max_c).max(self.col_start);
                self.cur_col = self.col_start;
            }
            0x2B if self.params.len() == 4 => {
                // RASET: allow up to QVGA bounds in Auto before first LCDC refresh.
                let s = ((self.params[0] as u16) << 8) | (self.params[1] as u16);
                let e = ((self.params[2] as u16) << 8) | (self.params[3] as u16);
                let max_r = if self.layout_mode == PanelLayout::Auto && !self.qvga {
                    (QVGA_HEIGHT - 1) as u16
                } else {
                    self.fb_height.saturating_sub(1) as u16
                };
                self.row_start = s.min(max_r);
                self.row_end = e.min(max_r).max(self.row_start);
                self.cur_row = self.row_start;
            }
            0x36 if self.params.len() == 1 => {
                // MADCTL: memory data access control; MV (bit 5) swaps W/H in Auto mode.
                self.madctl = self.params[0];
                if self.layout_mode == PanelLayout::Auto {
                    self.landscape = (self.madctl & 0x20) != 0;
                    let (w, h) = self.effective_dims(0);
                    self.set_dims(w, h);
                }
            }
            0x3A if self.params.len() == 1 => {
                self.colmod = self.params[0];
            }
            _ => {}
        }
    }

    fn put_pixel(&mut self, rgb565: u16) {
        let max_c = self.fb_width.saturating_sub(1) as u16;
        let max_r = self.fb_height.saturating_sub(1) as u16;
        let cs = self.col_start.min(max_c);
        let ce = self.col_end.min(max_c).max(cs);
        let rs = self.row_start.min(max_r);
        let re = self.row_end.min(max_r).max(rs);
        let mut x = self.cur_col.clamp(cs, ce) as usize;
        let mut y = self.cur_row.clamp(rs, re) as usize;

        // Basic MADCTL mirroring support (MY = bit 7, MX = bit 6).
        if (self.madctl & 0x40) != 0 {
            x = self.fb_width.saturating_sub(1).saturating_sub(x);
        }
        if (self.madctl & 0x80) != 0 {
            y = self.fb_height.saturating_sub(1).saturating_sub(y);
        }
        if x < self.fb_width && y < self.fb_height {
            self.framebuffer[y * self.fb_width + x] = rgb565;
        }

        if self.cur_col < ce {
            self.cur_col = self.cur_col.max(cs) + 1;
        } else {
            self.cur_col = cs;
            if self.cur_row < re {
                self.cur_row = self.cur_row.max(rs) + 1;
            } else {
                self.cur_row = rs;
            }
        }
    }

    /// Convert active RGB565 framebuffer into RGBA8888 bytes, returning `(width, height)`.
    pub fn to_rgba8(&self, out: &mut Vec<u8>) -> (usize, usize) {
        let w = self.fb_width;
        let h = self.fb_height;
        let count = w.saturating_mul(h).min(self.framebuffer.len());
        out.resize(count * 4, 0);
        for (dst, &px) in out[..count * 4].chunks_exact_mut(4).zip(self.framebuffer[..count].iter()) {
            dst[0] = RGB5_LUT[((px >> 11) & 0x1F) as usize];
            dst[1] = RGB6_LUT[((px >> 5) & 0x3F) as usize];
            dst[2] = RGB5_LUT[(px & 0x1F) as usize];
            dst[3] = 0xFF;
        }
        (w, h)
    }

    /// Write the active framebuffer as a binary PPM (`P6`) image.
    pub fn write_ppm(&self, path: &Path) -> io::Result<()> {
        let w = self.fb_width;
        let h = self.fb_height;
        let count = w.saturating_mul(h).min(self.framebuffer.len());
        let mut f = File::create(path)?;
        write!(f, "P6\n{w} {h}\n255\n")?;
        let mut rgb = Vec::with_capacity(count * 3);
        for &px in &self.framebuffer[..count] {
            rgb.extend_from_slice(&[
                RGB5_LUT[((px >> 11) & 0x1F) as usize],
                RGB6_LUT[((px >> 5) & 0x3F) as usize],
                RGB5_LUT[(px & 0x1F) as usize],
            ]);
        }
        f.write_all(&rgb)
    }
}

const fn build_channel_lut<const N: usize>() -> [u8; N] {
    let mut table = [0u8; N];
    let mut i = 0;
    while i < N {
        table[i] = ((i * 255) / (N - 1)) as u8;
        i += 1;
    }
    table
}

const RGB5_LUT: [u8; 32] = build_channel_lut::<32>();
const RGB6_LUT: [u8; 64] = build_channel_lut::<64>();

#[inline]
pub fn rgb565_to_rgb8(px: u16) -> (u8, u8, u8) {
    (
        RGB5_LUT[((px >> 11) & 0x1F) as usize],
        RGB6_LUT[((px >> 5) & 0x3F) as usize],
        RGB5_LUT[(px & 0x1F) as usize],
    )
}

/// LCM / SPI1 bridge (`0x2080_0000`) and direct command/data window (`0x6000_0000`).
#[derive(Clone, Debug, Default)]
pub struct Lcm {
    regs: HashMap<u32, u32>,
}

impl Lcm {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read32(&self, offset: u32) -> u32 {
        match offset {
            // Bit 1 = 0 (not busy).
            0x00 => *self.regs.get(&0x00).unwrap_or(&0) & !(1 << 1),
            // +0x28 (SPI1/LCM STS2): bit 8 = 1 (TX_FIFO_REALLY_EMPTY).
            0x28 => *self.regs.get(&0x28).unwrap_or(&0) | (1 << 8),
            // +0x34 (SPI1/LCM STS3): bit 7 = 1 (TX_FIFO_EMPTY), bit 8 = 0 (not busy).
            0x34 => (*self.regs.get(&0x34).unwrap_or(&0) & !(1 << 8)) | (1 << 7),
            _ => *self.regs.get(&offset).unwrap_or(&0),
        }
    }

    pub fn write32(&mut self, offset: u32, val: u32) {
        self.regs.insert(offset, val);
    }
}

/// LCDC controller (`0x20D0_0000`) backing registers, refresh trigger, and frame-end IRQ.
#[derive(Clone, Debug, Default)]
pub struct Lcdc {
    regs: HashMap<u32, u32>,
    irq_en: u32,
    irq_raw: u32,
    pub last_refresh: Option<LcdcRefresh>,
}

/// Pixel format for an SC6531E `LCDC` `OSD1` layer (`+0x50`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OsdFormat {
    Rgb565,
    Argb8888,
}

/// Active `OSD` overlay descriptor (`LCDC+0x50`/`+0x80`/`+0xB0`, stride `0x30`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OsdLayer {
    pub format: OsdFormat,
    pub base_addr: u32,
    pub width: usize,
    pub height: usize,
    pub pitch: usize,
    pub dst_x: usize,
    pub dst_y: usize,
    pub alpha: u8,
}

/// Where the composed picture of an LCDC refresh goes (the CAP block, `+0xE0..+0xF0`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    /// Capture the composed picture into PSRAM (`CAP_CTRL` bit 0 = 1): the panel
    /// keeps its previous content. MOCOR composes its UI this way.
    ToMemory {
        base_addr: u32,
        rgb565: bool,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        pitch: usize,
    },
    /// Stream the composed picture to the panel (`CAP_BASE<<2` = SPI1 TXD or the
    /// LCM window, `CAP_CTRL` bit 0 = 0) — fpdoom's `lcdc_init` path.
    ToPanel,
    /// No usable output target; the panel keeps its previous content.
    Discard,
}

/// Active RGB565 layer descriptor returned when LCDC refresh is triggered.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LcdcRefresh {
    pub bg_color: u16,
    pub layer_enabled: bool,
    pub disp_w: usize,
    pub disp_h: usize,
    pub lcm_start_x: usize,
    pub lcm_start_y: usize,
    pub base_addr: u32,
    pub width: usize,
    pub height: usize,
    pub pitch: usize,
    pub dst_x: usize,
    pub dst_y: usize,
    pub osd: [Option<OsdLayer>; 3],
    pub capture: CaptureMode,
}

const MAX_LCDC_PITCH: usize = 4096;

#[inline]
fn rgb888_to_rgb565(c: u32) -> u16 {
    let r = ((c >> 19) & 0x1F) as u16;
    let g = ((c >> 10) & 0x3F) as u16;
    let b = ((c >> 3) & 0x1F) as u16;
    (r << 11) | (g << 5) | b
}

impl Lcdc {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub const fn irq_asserted(&self) -> bool {
        (self.irq_raw & self.irq_en) != 0
    }

    fn parse_osd(&self, base_off: u32, disp_size: u32) -> Option<OsdLayer> {
        let osd_ctrl = *self.regs.get(&base_off).unwrap_or(&0);
        if (osd_ctrl & 1) == 0 {
            return None;
        }
        let &word_addr = self.regs.get(&(base_off + 0x04))?;
        let base_addr = word_addr.wrapping_shl(2);
        if !(0x0400_0000..0x1440_0000).contains(&base_addr) {
            return None;
        }
        let size = *self.regs.get(&(base_off + 0x0C)).unwrap_or(&disp_size);
        let width = (size & 0xFFFF).clamp(1, QVGA_HEIGHT as u32) as usize;
        let height = ((size >> 16) & 0xFFFF).clamp(1, QVGA_HEIGHT as u32) as usize;
        let pitch_raw = *self.regs.get(&(base_off + 0x10)).unwrap_or(&(width as u32)) as usize;
        let pitch = if pitch_raw == 0 {
            width
        } else {
            pitch_raw.min(MAX_LCDC_PITCH)
        };
        let pos = *self.regs.get(&(base_off + 0x14)).unwrap_or(&0);
        let dst_x = (pos & 0xFFFF) as usize;
        let dst_y = ((pos >> 16) & 0xFFFF) as usize;
        let alpha = (*self.regs.get(&(base_off + 0x18)).unwrap_or(&0xFF) & 0xFF) as u8;
        let format = if (osd_ctrl & 0x30) == 0x30 {
            OsdFormat::Argb8888
        } else {
            OsdFormat::Rgb565
        };
        Some(OsdLayer {
            format,
            base_addr,
            width,
            height,
            pitch,
            dst_x,
            dst_y,
            alpha,
        })
    }

    pub fn read32(&self, offset: u32) -> u32 {
        match offset {
            0x110 => self.irq_en,
            // Masked IRQ status (raw & en).
            0x118 => self.irq_raw & self.irq_en,
            // IRQ raw: bit 0 = 1 (frame-end ready) for bare-metal Stage 1 polling.
            0x11C => self.irq_raw | 1,
            _ => *self.regs.get(&offset).unwrap_or(&0),
        }
    }

    /// Write an LCDC register. Returns `Some(LcdcRefresh)` if CTRL (`+0x00`) bit 3
    /// (start-refresh) is set.
    ///
    /// Per upstream `fpdoom/syscode.c`:
    /// - `+0x04` = `disp_size` (`w | h << 16`, e.g. `128×160` or `160×128`).
    /// - `+0x10` = `bg_color` (RGB888, used to clear unused/out-of-rect rows).
    /// - `+0x20` = `img.ctrl` (bit 0 = layer enable).
    /// - `+0x24` = `img.y_base_addr` (**word-shifted `addr >> 2`**).
    /// - `+0x2C` = `img.size_xy` (`w | h << 16`).
    /// - `+0x30` = `img.pitch` (in pixels).
    /// - `+0x34` = `img.disp_xy` (`x | y << 16`).
    pub fn write32(&mut self, offset: u32, val: u32) -> Option<LcdcRefresh> {
        // CTRL bit 3 (START_REFRESH) is self-clearing in hardware; MOCOR's driver
        // read-modify-writes the other CTRL bits (bits 1/2/4/etc.), so keeping
        // bit 3 latched here would spuriously re-trigger refreshes with stale layers.
        let stored = if offset == 0x00 { val & !(1 << 3) } else { val };
        self.regs.insert(offset, stored);
        match offset {
            0x110 => {
                self.irq_en = val;
                return None;
            }
            0x114 => {
                self.irq_raw &= !val;
                return None;
            }
            _ => {}
        }
        if offset == 0x00 && (val & (1 << 3)) != 0 && (val & 1) != 0 {
            self.irq_raw |= 1;
            // CAP block (`+0xE0..+0xF0`, fpdoom `lcdc_base_t.cap` / nokia105 `lcd.py`):
            // bit 0 = 1 captures the composed picture to memory at `base_addr << 2`;
            // bit 0 = 0 streams it to the panel when `base_addr << 2` is the SPI1 TXD
            // (or the LCM window); otherwise the panel keeps its previous content.
            let capture = {
                let cap_ctrl = *self.regs.get(&0xE0).unwrap_or(&0);
                let cap_base = *self.regs.get(&0xE4).unwrap_or(&0);
                let cap_addr = cap_base.wrapping_shl(2);
                if (cap_ctrl & 1) != 0 && (0x0400_0000..0x1440_0000).contains(&cap_addr) {
                    // CAP bits [2:1] select the memory format: 2 = RGB565, 0 = RGB888.
                    // +0xE8 start_xy, +0xEC size_xy, +0xF0 pitch (fpdoom `lcdc_base_t.cap`).
                    let start = *self.regs.get(&0xE8).unwrap_or(&0);
                    let size = *self
                        .regs
                        .get(&0xEC)
                        .unwrap_or(&((FB_HEIGHT as u32) << 16 | FB_WIDTH as u32));
                    let w = (size & 0xFFFF).clamp(1, QVGA_HEIGHT as u32) as usize;
                    let h = ((size >> 16) & 0xFFFF).clamp(1, QVGA_HEIGHT as u32) as usize;
                    let pitch_raw =
                        *self.regs.get(&0xF0).unwrap_or(&(w as u32)) as usize;
                    CaptureMode::ToMemory {
                        base_addr: cap_addr,
                        rgb565: (cap_ctrl & 0x6) == 0b100,
                        x: (start & 0xFFF) as usize,
                        y: ((start >> 16) & 0xFFF) as usize,
                        w,
                        h,
                        pitch: if pitch_raw == 0 {
                            w
                        } else {
                            pitch_raw.min(MAX_LCDC_PITCH)
                        },
                    }
                } else if cap_addr == crate::bus::mem_map::SPI1_BASE
                    || (cap_addr & !0xFF_FFFF) == 0x6000_0000
                {
                    CaptureMode::ToPanel
                } else {
                    CaptureMode::Discard
                }
            };
            let disp_size = *self
                .regs
                .get(&0x04)
                .unwrap_or(&((FB_HEIGHT as u32) << 16 | FB_WIDTH as u32));
            let disp_w = (disp_size & 0xFFFF).clamp(1, QVGA_HEIGHT as u32) as usize;
            let disp_h = ((disp_size >> 16) & 0xFFFF).clamp(1, QVGA_HEIGHT as u32) as usize;
            let lcm_start = *self.regs.get(&0x08).unwrap_or(&0);
            let lcm_start_x = (lcm_start & 0xFFFF) as usize;
            let lcm_start_y = ((lcm_start >> 16) & 0xFFFF) as usize;
            let bg_color = rgb888_to_rgb565(*self.regs.get(&0x10).unwrap_or(&0));
            let img_ctrl = *self.regs.get(&0x20).unwrap_or(&0);
            let osd = [
                self.parse_osd(0x50, disp_size),
                self.parse_osd(0x80, disp_size),
                self.parse_osd(0xB0, disp_size),
            ];
            let refresh = if let Some(&word_addr) = self.regs.get(&0x24) {
                let base_addr = word_addr.wrapping_shl(2);
                if (0x0400_0000..0x1440_0000).contains(&base_addr) {
                    let size = *self.regs.get(&0x2C).unwrap_or(&disp_size);
                    let width = (size & 0xFFFF).clamp(1, QVGA_HEIGHT as u32) as usize;
                    let height = ((size >> 16) & 0xFFFF).clamp(1, QVGA_HEIGHT as u32) as usize;
                    let pitch_raw = *self.regs.get(&0x30).unwrap_or(&(width as u32)) as usize;
                    let pitch = if pitch_raw == 0 {
                        width
                    } else {
                        pitch_raw.min(MAX_LCDC_PITCH)
                    };
                    let pos = *self.regs.get(&0x34).unwrap_or(&0);
                    let dst_x = (pos & 0xFFFF) as usize;
                    let dst_y = ((pos >> 16) & 0xFFFF) as usize;
                    let img_is_full_argb_base = (img_ctrl & 1) == 0
                        && (img_ctrl & 0x30) == 0x10
                        && osd[0].is_some_and(|o| {
                            o.format == OsdFormat::Argb8888
                                && o.dst_x == 0
                                && o.dst_y == 0
                                && o.width >= disp_w
                                && o.height >= disp_h
                        });
                    LcdcRefresh {
                        bg_color,
                        layer_enabled: (img_ctrl & 1) != 0 || img_is_full_argb_base,
                        disp_w,
                        disp_h,
                        lcm_start_x,
                        lcm_start_y,
                        base_addr,
                        width,
                        height,
                        pitch,
                        dst_x,
                        dst_y,
                        osd,
                        capture,
                    }
                } else {
                    LcdcRefresh {
                        bg_color,
                        layer_enabled: false,
                        disp_w,
                        disp_h,
                        lcm_start_x,
                        lcm_start_y,
                        base_addr: 0,
                        width: 0,
                        height: 0,
                        pitch: 0,
                        dst_x: 0,
                        dst_y: 0,
                        osd,
                        capture,
                    }
                }
            } else {
                let mut found = None;
                for &base_off in &[0x20u32, 0x44, 0x50, 0x70, 0x80] {
                    if let Some(&addr) = self.regs.get(&base_off)
                        && (0x0400_0000..0x1440_0000).contains(&addr)
                    {
                        found = Some(addr);
                        break;
                    }
                }
                if let Some(addr) = found {
                    LcdcRefresh {
                        bg_color,
                        layer_enabled: true,
                        disp_w,
                        disp_h,
                        lcm_start_x,
                        lcm_start_y,
                        base_addr: addr,
                        width: disp_w,
                        height: disp_h,
                        pitch: disp_w,
                        dst_x: 0,
                        dst_y: 0,
                        osd,
                        capture,
                    }
                } else {
                    LcdcRefresh {
                        bg_color,
                        layer_enabled: false,
                        disp_w,
                        disp_h,
                        lcm_start_x,
                        lcm_start_y,
                        base_addr: 0,
                        width: 0,
                        height: 0,
                        pitch: 0,
                        dst_x: 0,
                        dst_y: 0,
                        osd,
                        capture,
                    }
                }
            };
            self.last_refresh = Some(refresh);
            return Some(refresh);
        }
        None
    }
}

/// Combined SC6531E display subsystem (GC9106 + LCM + LCDC + SPI1 at `0x6900_0000`).
#[derive(Clone, Debug, Default)]
pub struct Display {
    pub gc9106: Gc9106,
    pub lcm: Lcm,
    pub lcdc: Lcdc,
    pub refreshed: bool,
    spi1_regs: HashMap<u32, u32>,
}

impl Display {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read from SC6531E SPI1 (`0x6900_0000..=0x6900_0FFF`).
    pub fn spi1_read32(&mut self, offset: u32) -> u32 {
        match offset {
            // +0x00: RX data from GC9106 (used for RDDID / RDID4 probes).
            0x00 => self.gc9106.read_data8() as u32,
            // +0x28: INT_RAW — bit 8 = 1 (TX_FIFO_REALLY_EMPTY).
            0x28 => *self.spi1_regs.get(&0x28).unwrap_or(&0) | (1 << 8),
            // +0x34: STS2 — bit 7 = 1 (TX_FIFO_EMPTY), bit 8 = 0 (not busy),
            // bit 5 = 0 (RX_FIFO not empty so spi_recv completes immediately).
            0x34 => {
                (*self.spi1_regs.get(&0x34).unwrap_or(&0) & !((1 << 8) | (1 << 5))) | (1 << 7)
            }
            _ => *self.spi1_regs.get(&offset).unwrap_or(&0),
        }
    }

    /// Write to SC6531E SPI1 (`0x6900_0000..=0x6900_0FFF`).
    pub fn spi1_write32(&mut self, offset: u32, val: u32) {
        if offset == 0x00 {
            let ctl64 = *self.spi1_regs.get(&0x64).unwrap_or(&0);
            let ctl54 = *self.spi1_regs.get(&0x54).unwrap_or(&0);
            if (ctl64 & 1) != 0 && (ctl54 & 0x8000) == 0 {
                let cmd_hi = (val >> 8) as u8;
                match cmd_hi {
                    0xDA..=0xDC => self.gc9106.write_cmd(cmd_hi),
                    _ => self.gc9106.write_cmd(val as u8),
                }
            } else if (ctl54 & 0x8000) == 0 {
                self.gc9106.write_cmd(val as u8);
            } else {
                self.gc9106.write_data8(val as u8);
            }
        } else {
            self.spi1_regs.insert(offset, val);
        }
    }

    /// Handle an 8-bit write to the LCM window (`0x6000_0000`).
    pub fn window_write8(&mut self, addr: u32, val: u8) {
        if (addr & (1 << 17)) == 0 {
            self.gc9106.write_cmd(val);
        } else {
            self.gc9106.write_data8(val);
        }
    }

    /// Handle a 16-bit or 32-bit write to the LCM window (`0x6000_0000`).
    pub fn window_write16(&mut self, addr: u32, val: u16) {
        if (addr & (1 << 17)) == 0 {
            self.gc9106.write_cmd(val as u8);
        } else {
            self.gc9106.write_data16(val);
        }
    }

    /// Handle a read from the LCM window (`0x6000_0000`).
    pub fn window_read16(&mut self, addr: u32) -> u16 {
        if (addr & (1 << 17)) == 0 {
            0
        } else {
            self.gc9106.read_data16()
        }
    }
}
