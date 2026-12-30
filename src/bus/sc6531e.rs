//! SC6531E (itel i2163) system bus with Stage-1 peripherals and deduplicated MMIO tracing.

use crate::bus::{Bus, mem_map};
use crate::config::{ChipVariant, KeymapProfile, canonical_to_sc_code};
use crate::periph::adi::PMIC_INTC1_BIT;
use crate::periph::display::LcdcRefresh;
use crate::periph::sdio::{SDIO0_INTC1_BIT, SdioAction};
use crate::periph::dsp::{DSP_IRQ_LINE, IPC_RX_IRQ_LINE, IPC_TX_ACK_IRQ_LINE};
use crate::periph::eic::DIGITAL_EIC_INTC0_BIT;
use crate::periph::picture::PICTURE_INTC1_BIT;
use crate::periph::zip::ZIPDEC_INTC1_BIT;
use crate::periph::{
    Adi, AhbClks, AonApb, AonTimer, CgaClks, DigitalEic, Display, Dsp, Gpio, Intc, Keypad,
    PanelLayout, Picture, Pinmux, Sdio, Sfc, Smc, UsbUdc, ZipAction, ZipDec,
    sprd_lzma_decompress_checked, sprd_lzma_header_size,
};
use std::collections::{HashMap, HashSet};

/// Maximum CPU cycles accumulated before deferred peripheral timers are stepped.
/// All instructions report at least one cycle, bounding delivery latency to at
/// most this many instructions while removing per-instruction timer math.
const DEFERRED_TICK_BATCH_CYCLES: u32 = 512;

pub struct Sc6531eBus {
    pub chip: ChipVariant,
    /// Optional decoupled keymap profile overriding the chip's default matrix.
    pub keymap: Option<KeymapProfile>,
    pub nor: Vec<u8>,
    pub psram: Vec<u8>,
    pub sram: Vec<u8>,

    pub aon_apb: AonApb,
    pub ahb_clks: AhbClks,
    pub cga_clks: CgaClks,
    pub timer: AonTimer,
    pub adi: Adi,
    pub display: Display,
    pub dsp: Dsp,
    pub eic: DigitalEic,
    pub gpio: Gpio,
    pub intc0: Intc,
    pub intc1: Intc,
    pub keypad: Keypad,
    pub picture: Picture,
    pub pinmux: Pinmux,
    pub sdio: Sdio,
    pub sfc: Sfc,
    pub smc: Smc,
    pub usb: UsbUdc,
    pub zip: ZipDec,
    bus_mon: HashMap<u32, u32>,
    dma_regs: HashMap<u32, u32>,
    aux_8200_3000: HashMap<u32, u32>,
    rf_8800: HashMap<u32, u32>,
    fm_stc_irq: bool,
    sim0_8900: HashMap<u32, u32>,
    aux_8a00_2000: HashMap<u32, u32>,
    afe_8d00: HashMap<u32, u32>,
    sys_8f00: HashMap<u32, u32>,

    /// Current instruction PC (set before each `Cpu::step`) for MMIO trace logs.
    pub current_pc: u32,
    /// If true, emit newly encountered unhandled MMIO hits to stderr immediately.
    pub print_unhandled: bool,
    /// If true, emit optional peripheral debug output (UART0 TX, panel mismatches).
    pub debug_log: bool,
    /// Cycles accumulated by [`Self::tick_deferred`] since the last timer flush.
    pending_cycles: u32,
    /// Last timer IRQ bitmask pushed into `intc0`.
    timer_irq_bits: u32,
    /// Global epoch bumped when a write touches a page holding cached code.
    code_epoch: u32,
    /// Temporary diagnostic switch to disable the decoded cache.
    pub disable_code_cache: bool,
    pub dbg_mmio_r: u64,
    pub dbg_mmio_w: u64,
    pub dbg_lcdc_copies: u64,
    pub dbg_window_w: u64,
    pub dbg_window_r: u64,
    pub dbg_timer_flushes: u64,
    pub dbg_sdio: u64,
    pub dbg_zip: u64,
    /// Per-4 KiB-page marks for PSRAM (1024 pages) holding cached code.
    psram_code_pages: [bool; mem_map::PSRAM_SIZE >> 12],
    /// Bitset of SRAM 4 KiB pages marked as containing cached code (32 pages).
    sram_code_pages: u64,
    unhandled_seen: HashSet<(u32, u32, bool)>,
    pub unhandled_log: Vec<String>,
}

impl Default for Sc6531eBus {
    fn default() -> Self {
        Self::new()
    }
}

impl Sc6531eBus {
    pub fn new() -> Self {
        Self {
            chip: ChipVariant::Sc6531e,
            keymap: None,
            nor: vec![0xFFu8; mem_map::NOR_SIZE],
            psram: vec![0u8; mem_map::PSRAM_SIZE],
            sram: vec![0u8; mem_map::SRAM_SIZE],
            aon_apb: AonApb::new(),
            ahb_clks: AhbClks::new(),
            cga_clks: CgaClks::new(),
            timer: AonTimer::new(),
            adi: Adi::new(),
            display: Display::new(),
            dsp: Dsp::new(),
            eic: DigitalEic::new(),
            gpio: Gpio::new(),
            intc0: Intc::new(),
            intc1: Intc::new(),
            keypad: Keypad::new(),
            picture: Picture::new(),
            pinmux: Pinmux::new(),
            sdio: Sdio::new(),
            sfc: Sfc::new(),
            smc: Smc::new(),
            usb: UsbUdc::new(),
            zip: ZipDec::new(),
            bus_mon: HashMap::new(),
            dma_regs: HashMap::new(),
            aux_8200_3000: HashMap::new(),
            fm_stc_irq: false,
            rf_8800: HashMap::new(),
            sim0_8900: HashMap::new(),
            aux_8a00_2000: HashMap::new(),
            afe_8d00: HashMap::new(),
            sys_8f00: HashMap::new(),
            current_pc: 0,
            print_unhandled: false,
            debug_log: false,
            pending_cycles: 0,
            timer_irq_bits: 0,
            code_epoch: 0,
            disable_code_cache: false,
            dbg_mmio_r: 0,
            dbg_mmio_w: 0,
            dbg_lcdc_copies: 0,
            dbg_window_w: 0,
            dbg_window_r: 0,
            dbg_timer_flushes: 0,
            dbg_sdio: 0,
            dbg_zip: 0,
            psram_code_pages: [false; mem_map::PSRAM_SIZE >> 12],
            sram_code_pages: 0,
            unhandled_seen: HashSet::new(),
            unhandled_log: Vec::new(),
        }
    }

    /// Select the chip variant for both bus-level windows and the ADI block.
    pub fn set_chip(&mut self, chip: ChipVariant) {
        self.chip = chip;
        self.adi.set_chip(chip);
        self.aon_apb.set_chip(chip);
    }

    #[inline]
    fn ba_dsp_shm_offset(&self, addr: u32) -> Option<usize> {
        if self.chip == ChipVariant::Sc6531ba
            && (mem_map::DSP_SHM_BA_BASE
                ..mem_map::DSP_SHM_BA_BASE + crate::periph::dsp::DSP_SHM_SIZE as u32)
                .contains(&addr)
        {
            Some((addr - mem_map::DSP_SHM_BA_BASE) as usize)
        } else {
            None
        }
    }

    /// Invalidate all cached decoded instructions.
    #[inline]
    fn invalidate_code(&mut self) {
        self.code_epoch = self.code_epoch.wrapping_add(1);
    }

    #[inline(always)]
    fn note_psram_code_write(&mut self, off: usize) {
        let page = (off >> 12) & (mem_map::PSRAM_SIZE / 4096 - 1);
        if self.psram_code_pages[page] {
            self.psram_code_pages[page] = false;
            self.code_epoch = self.code_epoch.wrapping_add(1);
        }
    }

    #[inline(always)]
    fn note_sram_code_write(&mut self, off: usize) {
        let page = off >> 12;
        let mask = 1u64 << (page & 63);
        if (self.sram_code_pages & mask) != 0 {
            self.sram_code_pages &= !mask;
            self.code_epoch = self.code_epoch.wrapping_add(1);
        }
    }

    /// Load a NOR flash dump (4 MiB, or first 4 MiB of a 16 MiB mirrored dump).
    pub fn load_flash(&mut self, data: &[u8]) {
        let len = data.len().min(mem_map::NOR_SIZE);
        self.nor[..len].copy_from_slice(&data[..len]);
        self.nor[len..].fill(0xFF);
        self.invalidate_code();
    }

    /// Load a payload binary directly into PSRAM (or alias `0x1400_0000`) or SRAM.
    pub fn load_bytes(&mut self, addr: u32, data: &[u8]) -> Result<(), String> {
        if let Some(off) = psram_offset(addr) {
            let end = off.checked_add(data.len()).ok_or("payload overflows address")?;
            if end > self.psram.len() {
                return Err(format!(
                    "payload ({} bytes) exceeds 4 MiB PSRAM at 0x{addr:08X}",
                    data.len()
                ));
            }
            self.psram[off..end].copy_from_slice(data);
            self.invalidate_code();
            Ok(())
        } else if (mem_map::SRAM_BASE..mem_map::SRAM_BASE + mem_map::SRAM_SIZE as u32)
            .contains(&addr)
        {
            let off = (addr - mem_map::SRAM_BASE) as usize;
            let end = off + data.len();
            if end > self.sram.len() {
                return Err(format!(
                    "payload ({} bytes) exceeds 128 KiB SRAM at 0x{addr:08X}",
                    data.len()
                ));
            }
            self.sram[off..end].copy_from_slice(data);
            self.invalidate_code();
            Ok(())
        } else {
            Err(format!("unsupported load address 0x{addr:08X}"))
        }
    }

    /// Synchronize `Keypad` IRQ status onto `INTC0` bit 12.
    #[inline]
    pub fn sync_keypad_irq(&mut self) {
        self.intc0.set_irq(
            crate::periph::keypad::KEYPAD_INTC0_BIT,
            self.keypad.irq_asserted(),
        );
    }

    /// Synchronize SDIO0 interrupt line 40 onto `INTC1` bit 8.
    #[inline]
    pub fn sync_sdio_irq(&mut self) {
        self.intc1
            .set_irq(SDIO0_INTC1_BIT, self.sdio.irq_asserted());
    }

    /// Synchronize picture-block IRQ line 38 onto `INTC1` bit 6.
    #[inline]
    pub fn sync_picture_irq(&mut self) {
        self.intc1
            .set_irq(PICTURE_INTC1_BIT, self.picture.irq_asserted());
    }

    /// Update a keypad matrix key (remapped through `self.keymap` when set,
    /// otherwise `map_key_for_chip(self.chip, code)`) and immediately propagate
    /// `INTC0` bit 12.
    pub fn set_key(&mut self, code: u8, is_down: bool) {
        let hw_code = if let Some(km) = &self.keymap {
            if canonical_to_sc_code(code).is_some() {
                let Some(mapped) = km.map_canonical_key(code) else {
                    return;
                };
                mapped
            } else {
                code
            }
        } else {
            crate::periph::keypad::map_key_for_chip(self.chip, code)
        };
        self.keypad.set_key(hw_code, is_down);
        self.sync_keypad_irq();
    }

    /// Update a keypad matrix cell using a raw `(col << 4) | row` hardware byte
    /// without remapping through `self.keymap` or `self.chip`.
    pub fn set_raw_key(&mut self, hw_code: u8, is_down: bool) {
        self.keypad.set_key(hw_code, is_down);
        self.sync_keypad_irq();
    }

    /// Apply a custom or preset [`KeymapProfile`] live without resetting the VM.
    pub fn set_keymap(&mut self, keymap: KeymapProfile) {
        self.keymap = Some(keymap);
    }

    /// Revert to the default keymap for `self.chip`.
    pub fn clear_keymap_override(&mut self) {
        self.keymap = None;
    }

    /// Advance timed peripherals by `cycles` CPU cycles and sync timer IRQs into `INTC0`.
    #[inline]
    pub fn tick(&mut self, cycles: u32) {
        let total = cycles.saturating_add(self.pending_cycles);
        self.pending_cycles = 0;
        self.timer.tick(total);
        self.sync_timer_irqs();
    }

    /// Defer timer/peripheral stepping into small bounded batches.
    ///
    /// CPU loops should call this instead of [`Self::tick`] for each instruction;
    /// pending cycles are flushed every `DEFERRED_TICK_BATCH_CYCLES` cycles, on
    /// any MMIO access, on WFI, and at frame/batch boundaries.
    #[inline]
    pub fn tick_deferred(&mut self, cycles: u32) {
        self.pending_cycles = self.pending_cycles.saturating_add(cycles);
        if self.pending_cycles >= DEFERRED_TICK_BATCH_CYCLES {
            self.flush_pending_ticks();
        }
    }

    /// Flush timer cycles accumulated by [`Self::tick_deferred`].
    #[inline]
    pub fn debug_epoch(&self) -> u32 { self.code_epoch }
    pub fn reset_dbg(&mut self) { self.dbg_mmio_r=0; self.dbg_mmio_w=0; self.dbg_lcdc_copies=0; self.dbg_window_w=0; self.dbg_window_r=0; self.dbg_timer_flushes=0; self.dbg_sdio=0; self.dbg_zip=0; }

    #[inline]
    pub fn flush_pending_ticks(&mut self) -> u32 {
        let cycles = std::mem::take(&mut self.pending_cycles);
        if cycles != 0 {
            self.dbg_timer_flushes += 1;
            self.timer.tick(cycles);
            self.sync_timer_irqs();
        }
        cycles
    }

    #[inline]
    fn sync_dsp_irqs(&mut self) {
        self.intc0.set_irq(DSP_IRQ_LINE, self.dsp.irq_asserted());
        self.intc0
            .set_irq(IPC_RX_IRQ_LINE, self.dsp.ipc_rx_irq_asserted());
        self.intc0
            .set_irq(IPC_TX_ACK_IRQ_LINE, self.dsp.ipc_tx_ack_irq_asserted());
    }

    #[inline]
    fn sync_timer_irqs(&mut self) {
        use crate::periph::timer::{
            INTC0_BIT_SYST, INTC0_BIT_TIM0_TIM3, INTC0_BIT_TIM1_TIM4, INTC0_BIT_TIM2,
            INTC0_BIT_TIM5,
        };
        let bits = self.timer.intc0_irq_bits();
        let diff = bits ^ self.timer_irq_bits;
        if diff == 0 {
            return;
        }
        self.timer_irq_bits = bits;
        if (diff & (1 << INTC0_BIT_TIM0_TIM3)) != 0 {
            self.intc0
                .set_irq(INTC0_BIT_TIM0_TIM3, (bits & (1 << INTC0_BIT_TIM0_TIM3)) != 0);
        }
        if (diff & (1 << INTC0_BIT_TIM1_TIM4)) != 0 {
            self.intc0
                .set_irq(INTC0_BIT_TIM1_TIM4, (bits & (1 << INTC0_BIT_TIM1_TIM4)) != 0);
        }
        if (diff & (1 << INTC0_BIT_TIM2)) != 0 {
            self.intc0
                .set_irq(INTC0_BIT_TIM2, (bits & (1 << INTC0_BIT_TIM2)) != 0);
        }
        if (diff & (1 << INTC0_BIT_TIM5)) != 0 {
            self.intc0
                .set_irq(INTC0_BIT_TIM5, (bits & (1 << INTC0_BIT_TIM5)) != 0);
        }
        if (diff & (1 << INTC0_BIT_SYST)) != 0 {
            self.intc0
                .set_irq(INTC0_BIT_SYST, (bits & (1 << INTC0_BIT_SYST)) != 0);
        }
    }

    /// Bounded cycle fast-forward distance for ARM926EJ-S `WFI` idle.
    #[inline]
    pub fn idle_skip_cycles(&self) -> u32 {
        let fallback = self.timer.syst_cycles_per_ms.max(1);
        self.timer
            .cycles_until_next_irq(self.intc0.irq_en | self.intc0.fiq_en)
            .map(|c| c.min(208_000_000).max(1))
            .unwrap_or(fallback)
    }

    /// Number of unique `(pc, addr, is_write)` unhandled MMIO sites recorded.
    pub fn unhandled_count(&self) -> usize {
        self.unhandled_log.len()
    }

    fn log_unhandled(&mut self, is_write: bool, width: u8, addr: u32, val: u32) {
        if !is_mmio_space(addr) {
            return;
        }
        let key = (self.current_pc, addr, is_write);
        if self.unhandled_seen.insert(key) {
            let dir = if is_write { "W" } else { "R" };
            let line = format!(
                "[MMIO UNHANDLED {dir}{width}] pc=0x{:08X} addr=0x{addr:08X} val=0x{val:08X}",
                self.current_pc
            );
            if self.print_unhandled {
                eprintln!("{line}");
            }
            self.unhandled_log.push(line);
        }
    }

    fn mmio_read32(&mut self, addr: u32) -> u32 {
        self.dbg_mmio_r += 1;
        // Timer/SYST state must be exact for firmware that polls MMIO clocks.
        self.flush_pending_ticks();
        match addr {
            0x2000_0000..=0x2000_0FFF => self.smc.read32(addr - mem_map::SMC_BASE),
            0x2020_0000..=0x2021_FFFF => self.picture.read32(addr),
            0x2010_0000..=0x2010_FFFF => *self.dma_regs.get(&(addr - 0x2010_0000)).unwrap_or(&0),
            0x2040_0000..=0x2040_3FFF => {
                *self.bus_mon.get(&(addr - mem_map::BUS_MON_BASE)).unwrap_or(&0)
            }
            0x2050_03FC if self.chip == ChipVariant::Sc6531ba => 0x6531_0001,
            0x2050_0000..=0x2050_FFFF => self.ahb_clks.read32(addr - mem_map::AHB_CLK_BASE),
            0x2070_0000..=0x2070_0FFF => {
                let off = addr - mem_map::SDIO0_BASE;
                let v = self.sdio.read32(off);
                if self.debug_log {
                    eprintln!("[SDIO R32] pc={:#010x} off={:#05x} val={:#010x}", self.current_pc, off, v);
                }
                v
            }
            0x2080_0000..=0x2080_FFFF => self.display.lcm.read32(addr - mem_map::SPI1_LCM_BASE),
            0x20A0_0000..=0x20A0_0FFF => self.sfc.read32(addr - mem_map::SFC_BASE),
            0x20D0_0000..=0x20D0_FFFF => {
                let off = addr - mem_map::LCDC_BASE;
                let v = self.display.lcdc.read32(off);
                if self.debug_log { eprintln!("[LCDC R] pc={:#010x} off={:#05x} val={:#010x}", self.current_pc, off, v); }
                v
            }
            0x20E0_0000..=0x20E0_0FFF => self.zip.read32(addr - mem_map::ZIPDEC_BASE),
            0x3000_0000..=0x3000_FFFF => self.dsp.read32((addr - mem_map::DSP_SHM_BASE) as usize),
            0x3010_0000..=0x3010_FFFF => self
                .dsp
                .read_shm2_32((addr - crate::periph::dsp::DSP_SHM2_BASE) as usize),
            0x6000_0000..=0x60FF_FFFF => {
                self.dbg_window_r += 1;
                let lo = self.display.window_read16(addr) as u32;
                let hi = self.display.window_read16(addr) as u32;
                lo | (hi << 16)
            }
            0x6900_0000..=0x6900_0FFF => {
                let off = addr - mem_map::SPI1_BASE;
                let v = self.display.spi1_read32(off);
                if self.debug_log { eprintln!("[SPI1 R] pc={:#010x} off={:#05x} val={:#010x}", self.current_pc, off, v); }
                v
            }
            0x8000_0000..=0x8000_0FFF => self.intc0.read32(addr - mem_map::INTC0_BASE),
            0x8000_1000..=0x8000_1FFF => self.intc1.read32(addr - mem_map::INTC1_BASE),
            0x8100_0000..=0x8100_FFFF => self.timer.read32(addr - mem_map::AON_TIMER_BASE),
            0x8200_0000..=0x8200_23FF => self.adi.read32(addr - mem_map::ADI_BASE),
            0x8200_3000..=0x8200_3FFF => {
                *self.aux_8200_3000.get(&(addr - 0x8200_3000)).unwrap_or(&0)
            }
            0x8300_0000..=0x8300_00FF => 0, // UART0: TX FIFO empty / RX empty
            0x8700_0000..=0x8700_FFFF => self.keypad.read32(addr - mem_map::KEYPAD_BASE),
            0x8800_202C | 0x8800_2034 => {
                let off = addr - 0x8800_0000;
                let base = *self.rf_8800.get(&off).unwrap_or(&0);
                if self.fm_stc_irq { base | 1 } else { base }
            }
            0x8800_2038 => *self.rf_8800.get(&0x2038).unwrap_or(&0) | 1,
            0x8800_20CC => *self.rf_8800.get(&0x20CC).unwrap_or(&0) | (1 << 16),
            0x8800_20E0 => *self.rf_8800.get(&0x20E0).unwrap_or(&0) | (1 << 28) | (1 << 24),
            0x8800_0000..=0x8800_FFFF => *self.rf_8800.get(&(addr - 0x8800_0000)).unwrap_or(&0),
            0x8900_0000..=0x8900_0FFF => *self.sim0_8900.get(&(addr - 0x8900_0000)).unwrap_or(&0),
            0x8A00_0000..=0x8A00_0FFF => self.gpio.read32(addr - mem_map::GPIO_BASE),
            0x8A00_1000..=0x8A00_10FF => self.eic.read32(addr - 0x8A00_1000),
            0x8A00_2000..=0x8A00_2FFF => {
                *self.aux_8a00_2000.get(&(addr - 0x8A00_2000)).unwrap_or(&0)
            }
            0x8B00_0140 => self.dsp.read_int_sts(),
            0x8B00_0000..=0x8B00_FFFF => self.aon_apb.read32(addr - mem_map::AON_APB_BASE),
            0x8C00_0000..=0x8C00_0FFF => self.pinmux.read32(addr - mem_map::PINMUX_BASE),
            0x8D00_0000..=0x8D00_0FFF => *self.afe_8d00.get(&(addr - 0x8D00_0000)).unwrap_or(&0),
            0x8D20_0000..=0x8D20_FFFF => self.cga_clks.read32(addr - mem_map::CLK_GEN_BASE),
            0x8F00_0000..=0x8F00_0FFF => *self.sys_8f00.get(&(addr - 0x8F00_0000)).unwrap_or(&0),
            0x9000_0000..=0x9000_0FFF => self.usb.read32(addr - mem_map::USB_BASE),
            _ => {
                self.log_unhandled(false, 32, addr, 0);
                0
            }
        }
    }

    fn mmio_write32(&mut self, addr: u32, val: u32) {
        self.dbg_mmio_w += 1;
        self.flush_pending_ticks();
        match addr {
            0x2000_0000..=0x2000_0FFF => {
                let was_id = self.smc.in_id_mode();
                self.smc.write32(addr - mem_map::SMC_BASE, val);
                if self.smc.in_id_mode() != was_id {
                    self.invalidate_code();
                }
            }
            0x2020_0000..=0x2021_FFFF => {
                let mut pic = std::mem::take(&mut self.picture);
                pic.write32_with_mem(addr, val, self);
                self.picture = pic;
                self.sync_picture_irq();
            }
            0x2010_0000..=0x2010_FFFF => {
                // On AHB DMA channel pause registers (0x2010_1000 + ch*0x40, polled at
                // flash.bin 0x0002_5F5C), bit 0 requests pause and bit 16 acknowledges paused.
                if (0x2010_1000..=0x2010_1FFF).contains(&addr) && (addr & 0x3F) == 0 {
                    let ack = if (val & 1) != 0 {
                        val | (1 << 16)
                    } else {
                        val & !(1 << 16)
                    };
                    self.dma_regs.insert(addr - 0x2010_0000, ack);
                } else {
                    self.dma_regs.insert(addr - 0x2010_0000, val);
                }
            }
            0x2040_0000..=0x2040_3FFF => {
                self.bus_mon.insert(addr - mem_map::BUS_MON_BASE, val);
            }
            0x2050_0000..=0x2050_FFFF => {
                let off = addr - mem_map::AHB_CLK_BASE;
                if off == 0x1040 {
                    // AHB syscon picture-block reset bits (converter 3<<1, decoder 1<<3).
                    self.picture.reset(val);
                    self.sync_picture_irq();
                }
                self.ahb_clks.write32(off, val);
            }
            0x2070_0000..=0x2070_0FFF => {
                let off = addr - mem_map::SDIO0_BASE;
                if self.debug_log {
                    eprintln!("[SDIO W32] pc={:#010x} off={:#05x} val={:#010x}", self.current_pc, off, val);
                }
                let action = self.sdio.write32(off, val);
                self.handle_sdio_action(action);
                self.sync_sdio_irq();
            }
            0x2080_0000..=0x2080_FFFF => {
                let off = addr - mem_map::SPI1_LCM_BASE;
                if self.debug_log { eprintln!("[LCM W] pc={:#010x} off={:#05x} val={:#010x}", self.current_pc, off, val); }
                self.display.lcm.write32(off, val);
            }
            0x20A0_0000..=0x20A0_0FFF => {
                self.sfc
                    .write32_with_nor(addr - mem_map::SFC_BASE, val, &mut self.nor);
                self.invalidate_code();
            }
            0x20D0_0000..=0x20D0_FFFF => {
                let off = addr - mem_map::LCDC_BASE;
                if let Some(refresh) = self.display.lcdc.write32(off, val) {
                    self.copy_lcdc_framebuffer(refresh);
                }
                let irq = self.display.lcdc.irq_asserted();
                if self.debug_log { eprintln!("[LCDC W] pc={:#010x} off={:#05x} val={:#010x} irq={}", self.current_pc, off, val, irq); }
                self.intc0.set_irq(22, irq);
            }
            0x20E0_0000..=0x20E0_0FFF => {
                if let Some(action) = self.zip.write32(addr - mem_map::ZIPDEC_BASE, val) {
                    self.handle_zip_action(action);
                }
                self.intc1.set_irq(ZIPDEC_INTC1_BIT, self.zip.irq_asserted());
            }
            0x3000_0000..=0x3000_FFFF => {
                self.dsp.write32((addr - mem_map::DSP_SHM_BASE) as usize, val);
                self.intc0.set_irq(DSP_IRQ_LINE, self.dsp.irq_asserted());
            }
            0x3010_0000..=0x3010_FFFF => self
                .dsp
                .write_shm2_32((addr - crate::periph::dsp::DSP_SHM2_BASE) as usize, val),
            0x6000_0000..=0x60FF_FFFF => {
                self.dbg_window_w += 1;
                self.display.window_write16(addr, val as u16);
                self.display.window_write16(addr, (val >> 16) as u16);
            }
            0x6900_0000..=0x6900_0FFF => {
                let off = addr - mem_map::SPI1_BASE;
                if self.debug_log { eprintln!("[SPI1 W] pc={:#010x} off={:#05x} val={:#010x}", self.current_pc, off, val); }
                self.display.spi1_write32(off, val);
            }
            0x8000_0000..=0x8000_0FFF => self.intc0.write32(addr - mem_map::INTC0_BASE, val),
            0x8000_1000..=0x8000_1FFF => self.intc1.write32(addr - mem_map::INTC1_BASE, val),
            0x8100_0000..=0x8100_FFFF => {
                self.timer.write32(addr - mem_map::AON_TIMER_BASE, val);
                self.sync_timer_irqs();
            }
            0x8200_0000..=0x8200_23FF => {
                self.adi.write32(addr - mem_map::ADI_BASE, val);
                self.intc1.set_irq(PMIC_INTC1_BIT, self.adi.irq_asserted());
            }
            0x8200_3000..=0x8200_3FFF => {
                self.aux_8200_3000.insert(addr - 0x8200_3000, val);
            }
            0x8300_0000 => {
                // UART0 TX byte -> optional debug console (gated to keep hot loops quiet).
                if self.debug_log {
                    let ch = (val & 0xFF) as u8;
                    eprint!("{}", ch as char);
                }
            }
            0x8300_0004..=0x8300_00FF => {} // UART0 config/status stub
            0x8700_0000..=0x8700_FFFF => {
                self.keypad.write32(addr - mem_map::KEYPAD_BASE, val);
                self.sync_keypad_irq();
            }
            0x8800_0000..=0x8800_FFFF => {
                let off = addr - 0x8800_0000;
                self.rf_8800.insert(off, val);
                match off {
                    // FM_EN: bit 31 starts tune/seek; assert STC completion on INTC1 bit 12.
                    0x2004 if (val & (1 << 31)) != 0 => {
                        self.fm_stc_irq = true;
                        let en = *self.rf_8800.get(&0x2018).unwrap_or(&0);
                        self.intc1.set_irq(12, (en & 1) != 0);
                    }
                    // FM_INT_EN: bit 0 enables STC IRQ.
                    0x2018 => {
                        self.intc1.set_irq(12, self.fm_stc_irq && (val & 1) != 0);
                    }
                    // FM_INT_CLR: bit 0 clears STC IRQ.
                    0x2030 if (val & 1) != 0 => {
                        self.fm_stc_irq = false;
                        self.intc1.set_irq(12, false);
                    }
                    _ => {}
                }
            }
            0x8900_0000..=0x8900_0FFF => {
                self.sim0_8900.insert(addr - 0x8900_0000, val);
            }
            0x8A00_0000..=0x8A00_0FFF => self.gpio.write32(addr - mem_map::GPIO_BASE, val),
            0x8A00_1000..=0x8A00_10FF => {
                self.eic.write32(addr - 0x8A00_1000, val);
                self.intc0
                    .set_irq(DIGITAL_EIC_INTC0_BIT, self.eic.irq_asserted());
            }
            0x8A00_2000..=0x8A00_2FFF => {
                self.aux_8a00_2000.insert(addr - 0x8A00_2000, val);
            }
            0x8B00_0140 => {
                self.dsp.write_int_set(val);
                self.sync_dsp_irqs();
            }
            0x8B00_0160 => {
                self.dsp.write_int_clr(val);
                self.sync_dsp_irqs();
            }
            0x8B00_0000..=0x8B00_FFFF => {
                if addr == 0x8B00_2068 && (val & (1 << 26)) != 0 {
                    self.dsp.release_shm2();
                }
                self.aon_apb.write32(addr - mem_map::AON_APB_BASE, val);
            }
            0x8C00_0000..=0x8C00_0FFF => self.pinmux.write32(addr - mem_map::PINMUX_BASE, val),
            0x8D00_0000..=0x8D00_0FFF => {
                self.afe_8d00.insert(addr - 0x8D00_0000, val);
            }
            0x8D20_0000..=0x8D20_FFFF => self.cga_clks.write32(addr - mem_map::CLK_GEN_BASE, val),
            0x8F00_0000..=0x8F00_0FFF => {
                self.sys_8f00.insert(addr - 0x8F00_0000, val);
            }
            0x9000_0000..=0x9000_0FFF => self.usb.write32(addr - mem_map::USB_BASE, val),
            _ => self.log_unhandled(true, 32, addr, val),
        }
    }

    fn read_ram_span(&self, addr: u32, max_len: usize) -> Vec<u8> {
        const MAX_DMA_SPAN: usize = 16 * 1024 * 1024;
        let len = max_len.min(MAX_DMA_SPAN);
        let mut src = vec![0u8; len];
        for (i, slot) in src.iter_mut().enumerate() {
            *slot = self.read_ram8(addr.wrapping_add(i as u32)).unwrap_or(0);
        }
        src
    }

    fn read_ram_to_end(&self, addr: u32) -> Vec<u8> {
        let len = if let Some(off) = self.ba_dsp_shm_offset(addr) {
            crate::periph::dsp::DSP_SHM_SIZE.saturating_sub(off)
        } else if let Some(off) = nor_offset(addr) {
            self.nor.len().saturating_sub(off)
        } else if let Some(off) = psram_offset(addr) {
            self.psram.len().saturating_sub(off)
        } else if let Some(off) = sram_offset(addr) {
            self.sram.len().saturating_sub(off)
        } else {
            0
        };
        self.read_ram_span(addr, len)
    }

    fn handle_zip_action(&mut self, action: ZipAction) {
        const MAX_ZIP_OUT: usize = 16 * 1024 * 1024;
        self.dbg_zip += 1;
        let src = if action.src_len == 0 {
            self.read_ram_to_end(action.src_addr)
        } else {
            self.read_ram_span(action.src_addr, action.src_len)
        };
        let (out, ok) = if action.windowed {
            if action.buf_len > MAX_ZIP_OUT {
                (Vec::new(), false)
            } else {
                // Windowed demand-paging requests may specify a full 4 KiB buffer even
                // for the final shorter chunk; stop at the 0x5A header's declared length
                // so the range decoder doesn't overread past EOF and raise bit 25.
                let target_len = sprd_lzma_header_size(&src)
                    .filter(|&sz| sz > 0 && sz <= action.buf_len)
                    .unwrap_or(action.buf_len);
                let (full, dec_ok) = sprd_lzma_decompress_checked(&src, target_len);
                for (i, &b) in full.iter().enumerate() {
                    self.write_ram8(action.buf_addr.wrapping_add(i as u32), b);
                }
                let start = action.window_off.min(full.len());
                let end = start.saturating_add(action.dst_len).min(full.len());
                let slice = full[start..end].to_vec();
                let ok = dec_ok && full.len() == target_len;
                (slice, ok)
            }
        } else if action.dst_len > MAX_ZIP_OUT {
            (Vec::new(), false)
        } else {
            let (dec, dec_ok) = sprd_lzma_decompress_checked(&src, action.dst_len);
            let ok = dec_ok && dec.len() == action.dst_len;
            (dec, ok)
        };
        for (i, &b) in out.iter().enumerate() {
            self.write_ram8(action.dst_addr.wrapping_add(i as u32), b);
        }
        self.zip.finish(out.len(), ok);
    }

    fn handle_sdio_action(&mut self, action: SdioAction) {
        if !matches!(action, SdioAction::None) { self.dbg_sdio += 1; }
        match action {
            SdioAction::None => {}
            SdioAction::Read {
                sdma_addr,
                byte_offset,
                len,
            } => {
                let mut buf = vec![0u8; len];
                if let Err(_e) = self.sdio.read_sectors(byte_offset, &mut buf) {
                    self.sdio.set_error_status();
                }
                for (i, b) in buf.into_iter().enumerate() {
                    self.write_ram8(sdma_addr.wrapping_add(i as u32), b);
                }
            }
            SdioAction::Write {
                sdma_addr,
                byte_offset,
                len,
            } => {
                let mut buf = vec![0u8; len];
                for (i, slot) in buf.iter_mut().enumerate() {
                    *slot = self
                        .read_ram8(sdma_addr.wrapping_add(i as u32))
                        .unwrap_or(0);
                }
                if let Err(_e) = self.sdio.write_sectors(byte_offset, &buf) {
                    self.sdio.set_error_status();
                }
            }
            SdioAction::SwitchStatus { sdma_addr, len } => {
                for i in 0..len {
                    self.write_ram8(sdma_addr.wrapping_add(i as u32), 0);
                }
            }
        }
    }

    /// Set panel geometry mode (`Auto` / `128×160` / `160×128`) and re-blit
    /// the last LCDC refresh immediately so UI toggles take effect right away.
    pub fn set_panel_layout(&mut self, layout: PanelLayout) {
        self.display.gc9106.layout_mode = layout;
        if let Some(last) = self.display.lcdc.last_refresh {
            self.copy_lcdc_framebuffer(last);
        } else {
            let (w, h) = self.display.gc9106.effective_dims(0);
            self.display.gc9106.set_dims(w, h);
        }
    }

    /// Compose one LCDC refresh (IMG0 + OSD1 over `bg_color`) and route it through
    /// the CAP block exactly like the SC6531E hardware does:
    /// - `CAP_CTRL` (`+0xE0`) bit 0 = 1 → capture the composed picture to memory
    ///   at `CAP_BASE<<2`; the panel is untouched.
    /// - bit 0 = 0 and `CAP_BASE<<2` = SPI1 TXD / LCM window → stream to the panel.
    /// - otherwise → discard; the panel keeps its previous content.
    fn copy_lcdc_framebuffer(&mut self, r: LcdcRefresh) {
        self.dbg_lcdc_copies += 1;
        let (fb_w, fb_h) = self
            .display
            .gc9106
            .effective_dims_for(r.disp_w, r.disp_h);
        self.display.gc9106.set_dims(fb_w, fb_h);

        // Compose into a scratch RGB565 picture of the full display size, starting
        // from bg_color, then IMG0, then OSD1..OSD3 (hardware layer order).
        let total = fb_w * fb_h;
        let mut pic = vec![r.bg_color; total];

        if r.layer_enabled {
            for y in 0..r.height {
                let dy = r.dst_y + y;
                if dy >= fb_h {
                    break;
                }
                let Some(row_off) = y.checked_mul(r.pitch) else {
                    break;
                };
                for x in 0..r.width {
                    let dx = r.dst_x + x;
                    if dx >= fb_w {
                        break;
                    }
                    let Some(px_off) = row_off.checked_add(x).and_then(|o| o.checked_mul(2)) else {
                        break;
                    };
                    let paddr = r.base_addr.wrapping_add(px_off as u32);
                    pic[dy * fb_w + dx] = self.read_ram16(paddr);
                }
            }
        }
        for osd in r.osd.into_iter().flatten() {
            for y in 0..osd.height {
                let dy = osd.dst_y + y;
                if dy >= fb_h {
                    break;
                }
                let Some(row_off) = y.checked_mul(osd.pitch) else {
                    break;
                };
                for x in 0..osd.width {
                    let dx = osd.dst_x + x;
                    if dx >= fb_w {
                        break;
                    }
                    let idx = dy * fb_w + dx;
                    match osd.format {
                        crate::periph::display::OsdFormat::Rgb565 => {
                            let Some(px_off) = row_off.checked_add(x).and_then(|o| o.checked_mul(2)) else {
                                break;
                            };
                            let paddr = osd.base_addr.wrapping_add(px_off as u32);
                            pic[idx] = self.read_ram16(paddr);
                        }
                        crate::periph::display::OsdFormat::Argb8888 => {
                            let Some(px_off) = row_off.checked_add(x).and_then(|o| o.checked_mul(4)) else {
                                break;
                            };
                            let paddr = osd.base_addr.wrapping_add(px_off as u32);
                            let argb = self.read_ram32(paddr);
                            let sa = ((argb >> 24) & 0xFF) * (osd.alpha as u32) / 255;
                            if sa == 0 {
                                continue;
                            }
                            let sr = (argb >> 16) & 0xFF;
                            let sg = (argb >> 8) & 0xFF;
                            let sb = argb & 0xFF;
                            let (r8, g8, b8) = if sa >= 255 {
                                (sr, sg, sb)
                            } else {
                                let dst = pic[idx];
                                let dr = (((dst >> 11) & 0x1F) as u32) * 255 / 31;
                                let dg = (((dst >> 5) & 0x3F) as u32) * 255 / 63;
                                let db = ((dst & 0x1F) as u32) * 255 / 31;
                                let inv = 255 - sa;
                                (
                                    (sr * sa + dr * inv) / 255,
                                    (sg * sa + dg * inv) / 255,
                                    (sb * sa + db * inv) / 255,
                                )
                            };
                            let r5 = ((r8 >> 3) & 0x1F) as u16;
                            let g6 = ((g8 >> 2) & 0x3F) as u16;
                            let b5 = ((b8 >> 3) & 0x1F) as u16;
                            pic[idx] = (r5 << 11) | (g6 << 5) | b5;
                        }
                    }
                }
            }
        }

        if self.debug_log {
            let nz = pic.iter().filter(|&&p| p != 0).count();
            eprintln!(
                "[FB] pc={:#010x} base={:#010x} {}x{} nz={}/{} id_mode={} cap={:?}",
                self.current_pc, r.base_addr, fb_w, fb_h, nz, total, self.smc.in_id_mode(), r.capture
            );
        }
        match r.capture {
            crate::periph::display::CaptureMode::ToMemory {
                base_addr,
                rgb565,
                x,
                y: cap_y,
                w,
                h,
                pitch,
            } => {
                // Write the requested crop of the composed picture back into RAM
                // (RGB565, CAP format 2 — MOCOR's composition buffer).
                if rgb565 {
                    for row in 0..h {
                        let py = cap_y + row;
                        if py >= fb_h {
                            break;
                        }
                        let Some(row_off) = row.checked_mul(pitch) else {
                            break;
                        };
                        for col in 0..w {
                            let px = x + col;
                            if px >= fb_w {
                                break;
                            }
                            let Some(px_off) = row_off.checked_add(col).and_then(|o| o.checked_mul(2)) else {
                                break;
                            };
                            let v = pic[py * fb_w + px];
                            self.write_ram8(base_addr.wrapping_add(px_off as u32), (v & 0xFF) as u8);
                            self.write_ram8(base_addr.wrapping_add((px_off + 1) as u32), (v >> 8) as u8);
                        }
                    }
                }
                // The panel is untouched on a capture refresh.
            }
            crate::periph::display::CaptureMode::ToPanel => {
                let g = &mut self.display.gc9106;
                let cs = g.col_start as usize;
                let ce = g.col_end as usize;
                let rs = g.row_start as usize;
                let re = g.row_end as usize;
                let win_w = ce.saturating_sub(cs) + 1;
                let win_h = re.saturating_sub(rs) + 1;

                if r.disp_w == fb_w && r.disp_h == fb_h {
                    g.framebuffer[..total].copy_from_slice(&pic);
                    self.display.refreshed = true;
                } else if cs < fb_w && rs < fb_h {
                    // Honor GC9106 CASET/RASET window for partial updates (never wipe
                    // the full framebuffer with bg_color when disp_size is smaller).
                    let copy_w = win_w.min(r.disp_w).min(fb_w - cs);
                    let copy_h = win_h.min(r.disp_h).min(fb_h - rs);
                    let (src_x, src_y) = if r.lcm_start_x != 0 || r.lcm_start_y != 0 {
                        (r.lcm_start_x, r.lcm_start_y)
                    } else if r.layer_enabled
                        && r.dst_x + copy_w <= fb_w
                        && r.dst_y + copy_h <= fb_h
                    {
                        (r.dst_x, r.dst_y)
                    } else {
                        (0, 0)
                    };
                    let copy_w = copy_w.min(fb_w.saturating_sub(src_x));
                    let copy_h = copy_h.min(fb_h.saturating_sub(src_y));
                    for y in 0..copy_h {
                        let dy = rs + y;
                        let src_row = (src_y + y) * fb_w + src_x;
                        let dst_row = dy * fb_w + cs;
                        g.framebuffer[dst_row..dst_row + copy_w]
                            .copy_from_slice(&pic[src_row..src_row + copy_w]);
                    }
                    if copy_w > 0 && copy_h > 0 {
                        self.display.refreshed = true;
                    }
                    if self.debug_log && (win_w != r.disp_w || win_h != r.disp_h) {
                        eprintln!(
                            "[PANEL WIN MISMATCH] pc={:#010x} disp={}x{} fb={}x{} caset=({cs}..={ce}) raset=({rs}..={re}) madctl={:#04x}",
                            self.current_pc, r.disp_w, r.disp_h, fb_w, fb_h, g.madctl
                        );
                    }
                }
            }
            crate::periph::display::CaptureMode::Discard => {}
        }
    }
    #[inline(always)]
    fn read_ram8(&self, addr: u32) -> Option<u8> {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            return Some(self.dsp.read8(off));
        }
        match addr & 0xFFC0_0000 {
            0x0000_0000 | 0x1000_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                self.nor.get(off).copied()
            }
            0x0400_0000 | 0x1400_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                if self.smc.in_id_mode() {
                    match off {
                        1 => return Some(crate::periph::smc::PSRAM_ID_BYTE1),
                        2 => return Some(crate::periph::smc::PSRAM_ID_BYTE2),
                        _ => return Some(0),
                    }
                }
                self.psram.get(off).copied()
            }
            _ if (addr & 0xFFFE_0000) == 0x4000_0000 => {
                self.sram.get((addr & 0x0001_FFFF) as usize).copied()
            }
            _ => None,
        }
    }

    #[inline]
    fn read_ram16(&self, addr: u32) -> u16 {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            return self.dsp.read16(off);
        }
        match addr & 0xFFC0_0000 {
            0x0000_0000 | 0x1000_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                if let Some(b) = self.nor.get(off..off + 2) {
                    return u16::from_le_bytes([b[0], b[1]]);
                }
            }
            0x0400_0000 | 0x1400_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                if !self.smc.in_id_mode()
                    && let Some(b) = self.psram.get(off..off + 2)
                {
                    return u16::from_le_bytes([b[0], b[1]]);
                }
            }
            _ if (addr & 0xFFFE_0000) == 0x4000_0000 => {
                let off = (addr & 0x0001_FFFF) as usize;
                if let Some(b) = self.sram.get(off..off + 2) {
                    return u16::from_le_bytes([b[0], b[1]]);
                }
            }
            _ => {}
        }
        let lo = self.read_ram8(addr).unwrap_or(0) as u16;
        let hi = self.read_ram8(addr.wrapping_add(1)).unwrap_or(0) as u16;
        lo | (hi << 8)
    }

    #[inline]
    fn read_ram32(&self, addr: u32) -> u32 {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            return self.dsp.read32(off);
        }
        match addr & 0xFFC0_0000 {
            0x0000_0000 | 0x1000_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                if let Some(b) = self.nor.get(off..off + 4) {
                    return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                }
            }
            0x0400_0000 | 0x1400_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                if !self.smc.in_id_mode()
                    && let Some(b) = self.psram.get(off..off + 4)
                {
                    return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                }
            }
            _ if (addr & 0xFFFE_0000) == 0x4000_0000 => {
                let off = (addr & 0x0001_FFFF) as usize;
                if let Some(b) = self.sram.get(off..off + 4) {
                    return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                }
            }
            _ => {}
        }
        let lo = self.read_ram16(addr) as u32;
        let hi = self.read_ram16(addr.wrapping_add(2)) as u32;
        lo | (hi << 16)
    }

    #[inline(always)]
    fn write_ram8(&mut self, addr: u32, val: u8) -> bool {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            self.dsp.write8(off, val);
            self.intc0.set_irq(DSP_IRQ_LINE, self.dsp.irq_asserted());
            return true;
        }
        if (addr & 0xEFC0_0000) == 0x0400_0000 {
            let off = (addr & 0x003F_FFFF) as usize;
            if !self.smc.in_id_mode()
                && let Some(slot) = self.psram.get_mut(off)
            {
                *slot = val;
                self.note_psram_code_write(off);
            }
            true
        } else if (addr & 0xEFC0_0000) == 0 {
            true // NOR flash is read-only.
        } else if (addr & 0xFFFE_0000) == 0x4000_0000 {
            let off = (addr & 0x0001_FFFF) as usize;
            if let Some(slot) = self.sram.get_mut(off) {
                *slot = val;
                self.note_sram_code_write(off);
            }
            true
        } else {
            false
        }
    }
}

impl crate::periph::picture::PictureMem for Sc6531eBus {
    fn read_bytes(&mut self, addr: u32, len: usize) -> Vec<u8> {
        self.read_ram_span(addr, len)
    }

    fn write_bytes(&mut self, addr: u32, data: &[u8]) {
        for (i, &b) in data.iter().enumerate() {
            self.write_ram8(addr.wrapping_add(i as u32), b);
        }
    }
}

impl Bus for Sc6531eBus {
    #[inline(always)]
    fn read8(&mut self, addr: u32) -> u8 {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            self.flush_pending_ticks();
            return self.dsp.read8(off);
        }
        if (addr & 0xEFC0_0000) == 0x0400_0000 {
            let off = (addr & 0x003F_FFFF) as usize;
            if !self.smc.in_id_mode() {
                if let Some(&b) = self.psram.get(off) {
                    return b;
                }
            } else {
                return match off {
                    1 => crate::periph::smc::PSRAM_ID_BYTE1,
                    2 => crate::periph::smc::PSRAM_ID_BYTE2,
                    _ => 0,
                };
            }
            if let Some(&b) = self.psram.get(off) {
                return b;
            }
        } else if (addr & 0xEFC0_0000) == 0 {
            let off = (addr & 0x003F_FFFF) as usize;
            if let Some(&b) = self.nor.get(off) {
                return b;
            }
        } else if (addr & 0xFFFE_0000) == 0x4000_0000 {
            let off = (addr & 0x0001_FFFF) as usize;
            if let Some(&b) = self.sram.get(off) {
                return b;
            }
        }
        if (0x3010_0000..=0x3010_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            return self
                .dsp
                .read_shm2_8((addr - crate::periph::dsp::DSP_SHM2_BASE) as usize);
        }
        if (0x6000_0000..=0x60FF_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            self.dbg_window_r += 1;
            return self.display.window_read16(addr) as u8;
        }
        let word = self.mmio_read32(addr & !3);
        (word >> ((addr & 3) * 8)) as u8
    }

    #[inline(always)]
    fn read16(&mut self, addr: u32) -> u16 {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            self.flush_pending_ticks();
            return self.dsp.read16(off);
        }
        if (addr & 0xEFC0_0000) == 0x0400_0000 {
            let off = (addr & 0x003F_FFFF) as usize;
            if !self.smc.in_id_mode()
                && let Some(b) = self.psram.get(off..off + 2)
            {
                return u16::from_le_bytes([b[0], b[1]]);
            }
            return self.read_ram16(addr);
        } else if (addr & 0xEFC0_0000) == 0 {
            let off = (addr & 0x003F_FFFF) as usize;
            if let Some(b) = self.nor.get(off..off + 2) {
                return u16::from_le_bytes([b[0], b[1]]);
            }
            return self.read_ram16(addr);
        } else if (addr & 0xFFFE_0000) == 0x4000_0000 {
            let off = (addr & 0x0001_FFFF) as usize;
            if let Some(b) = self.sram.get(off..off + 2) {
                return u16::from_le_bytes([b[0], b[1]]);
            }
            return self.read_ram16(addr);
        }
        if (0x3000_0000..=0x3000_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            return self.dsp.read16((addr - mem_map::DSP_SHM_BASE) as usize);
        }
        if (0x3010_0000..=0x3010_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            return self
                .dsp
                .read_shm2_16((addr - crate::periph::dsp::DSP_SHM2_BASE) as usize);
        }
        if (0x8200_1000..=0x8200_23FF).contains(&addr) {
            self.flush_pending_ticks();
            let off = addr - mem_map::ADI_BASE;
            let v = self.adi.read16(off);
            return v;
        }
        if (0x6000_0000..=0x60FF_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            self.dbg_window_r += 1;
            let v = self.display.window_read16(addr);
            if self.debug_log { eprintln!("[WIN R16] pc={:#010x} addr={:#010x} val={:#06x}", self.current_pc, addr, v); }
            return v;
        }
        let word = self.mmio_read32(addr & !3);
        (word >> ((addr & 2) * 8)) as u16
    }

    #[inline(always)]
    fn read32(&mut self, addr: u32) -> u32 {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            self.flush_pending_ticks();
            return self.dsp.read32(off);
        }
        if (addr & 0xEFC0_0000) == 0x0400_0000 {
            let off = (addr & 0x003F_FFFF) as usize;
            if off + 4 <= self.psram.len() {
                if self.smc.in_id_mode() {
                    return self.read_ram32(addr);
                }
                let b = &self.psram[off..off + 4];
                return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
        } else if (addr & 0xEFC0_0000) == 0 {
            let off = (addr & 0x003F_FFFF) as usize;
            if off + 4 <= mem_map::NOR_SIZE
                && let Some(b) = self.nor.get(off..off + 4)
            {
                return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
        } else if (addr & 0xFFFE_0000) == 0x4000_0000 {
            let off = (addr & 0x0001_FFFF) as usize;
            if off + 4 <= mem_map::SRAM_SIZE
                && let Some(b) = self.sram.get(off..off + 4)
            {
                return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
        }
        self.mmio_read32(addr)
    }

    #[inline(always)]
    fn write8(&mut self, addr: u32, val: u8) {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            self.flush_pending_ticks();
            self.dsp.write8(off, val);
            self.intc0.set_irq(DSP_IRQ_LINE, self.dsp.irq_asserted());
            return;
        }
        if self.write_ram8(addr, val) {
            return;
        }
        if (0x3000_0000..=0x3000_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            self.dsp.write8((addr - mem_map::DSP_SHM_BASE) as usize, val);
            self.intc0.set_irq(DSP_IRQ_LINE, self.dsp.irq_asserted());
            return;
        }
        if (0x3010_0000..=0x3010_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            self.dsp
                .write_shm2_8((addr - crate::periph::dsp::DSP_SHM2_BASE) as usize, val);
            return;
        }
        if (0x6000_0000..=0x60FF_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            self.dbg_window_w += 1;
            if self.debug_log { eprintln!("[WIN W8] pc={:#010x} addr={:#010x} val={:#04x}", self.current_pc, addr, val); }
            self.display.window_write8(addr, val);
            return;
        }
        if (0x8200_1000..=0x8200_23FF).contains(&addr) {
            self.flush_pending_ticks();
            let off = addr - mem_map::ADI_BASE;
            let aligned = off & !1;
            let cur = self.adi.read16(aligned);
            let next = if (off & 1) == 0 {
                (cur & 0xFF00) | val as u16
            } else {
                (cur & 0x00FF) | ((val as u16) << 8)
            };
            self.adi.write16(aligned, next);
            self.intc1.set_irq(PMIC_INTC1_BIT, self.adi.irq_asserted());
            return;
        }
        if (addr & !3) == 0x8B00_0160 {
            self.flush_pending_ticks();
            let shift = (addr & 3) * 8;
            self.dsp.write_int_clr((val as u32) << shift);
            self.sync_dsp_irqs();
            return;
        }
        let shift = (addr & 3) * 8;
        let cur = self.mmio_read32(addr & !3);
        let next = (cur & !(0xFF << shift)) | ((val as u32) << shift);
        self.mmio_write32(addr & !3, next);
    }

    #[inline(always)]
    fn write16(&mut self, addr: u32, val: u16) {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            self.flush_pending_ticks();
            self.dsp.write16(off, val);
            self.intc0.set_irq(DSP_IRQ_LINE, self.dsp.irq_asserted());
            return;
        }
        if (addr & 0xEFC0_0000) == 0x0400_0000 {
            let off = (addr & 0x003F_FFFF) as usize;
            if !self.smc.in_id_mode()
                && let Some(slot) = self.psram.get_mut(off..off + 2)
            {
                slot.copy_from_slice(&val.to_le_bytes());
                self.note_psram_code_write(off);
                if ((off + 1) >> 12) != (off >> 12) {
                    self.note_psram_code_write(off + 1);
                }
            }
            return;
        } else if (addr & 0xEFC0_0000) == 0 {
            return; // NOR flash is read-only.
        } else if (addr & 0xFFFE_0000) == 0x4000_0000 {
            let off = (addr & 0x0001_FFFF) as usize;
            if let Some(slot) = self.sram.get_mut(off..off + 2) {
                slot.copy_from_slice(&val.to_le_bytes());
                self.note_sram_code_write(off);
                if ((off + 1) >> 12) != (off >> 12) {
                    self.note_sram_code_write(off + 1);
                }
            }
            return;
        }
        if (0x3000_0000..=0x3000_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            self.dsp.write16((addr - mem_map::DSP_SHM_BASE) as usize, val);
            self.intc0.set_irq(DSP_IRQ_LINE, self.dsp.irq_asserted());
            return;
        }
        if (0x3010_0000..=0x3010_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            self.dsp
                .write_shm2_16((addr - crate::periph::dsp::DSP_SHM2_BASE) as usize, val);
            return;
        }
        if (0x6000_0000..=0x60FF_FFFF).contains(&addr) {
            self.flush_pending_ticks();
            self.dbg_window_w += 1;
            if self.debug_log { eprintln!("[WIN W16] pc={:#010x} addr={:#010x} val={:#06x}", self.current_pc, addr, val); }
            self.display.window_write16(addr, val);
            return;
        }
        if (0x8200_1000..=0x8200_23FF).contains(&addr) {
            self.flush_pending_ticks();
            let off = addr - mem_map::ADI_BASE;
            self.adi.write16(off, val);
            self.intc1.set_irq(PMIC_INTC1_BIT, self.adi.irq_asserted());
            return;
        }
        if (addr & !3) == 0x8B00_0160 {
            self.flush_pending_ticks();
            let shift = (addr & 2) * 8;
            self.dsp.write_int_clr((val as u32) << shift);
            self.sync_dsp_irqs();
            return;
        }
        let shift = (addr & 2) * 8;
        let cur = self.mmio_read32(addr & !3);
        let next = (cur & !(0xFFFF << shift)) | ((val as u32) << shift);
        self.mmio_write32(addr & !3, next);
    }

    #[inline(always)]
    fn write32(&mut self, addr: u32, val: u32) {
        if let Some(off) = self.ba_dsp_shm_offset(addr) {
            self.flush_pending_ticks();
            self.dsp.write32(off, val);
            self.intc0.set_irq(DSP_IRQ_LINE, self.dsp.irq_asserted());
            return;
        }
        if (addr & 0xEFC0_0000) == 0x0400_0000 {
            let off = (addr & 0x003F_FFFF) as usize;
            if !self.smc.in_id_mode()
                && let Some(slot) = self.psram.get_mut(off..off + 4)
            {
                slot.copy_from_slice(&val.to_le_bytes());
                self.note_psram_code_write(off);
                if ((off + 3) >> 12) != (off >> 12) {
                    self.note_psram_code_write(off + 3);
                }
            }
            return;
        } else if (addr & 0xEFC0_0000) == 0 {
            return; // NOR flash is read-only.
        } else if (addr & 0xFFFE_0000) == 0x4000_0000 {
            let off = (addr & 0x0001_FFFF) as usize;
            if let Some(slot) = self.sram.get_mut(off..off + 4) {
                slot.copy_from_slice(&val.to_le_bytes());
                self.note_sram_code_write(off);
                if ((off + 3) >> 12) != (off >> 12) {
                    self.note_sram_code_write(off + 3);
                }
            }
            return;
        }
        self.mmio_write32(addr, val);
    }

    #[inline]
    fn irq_pending(&self) -> bool {
        self.intc0.irq_pending() || self.intc1.irq_pending()
    }

    #[inline]
    fn fiq_pending(&self) -> bool {
        self.intc0.fiq_pending() || self.intc1.fiq_pending()
    }

    #[inline]
    fn code_cache_supported(&self) -> bool {
        !self.disable_code_cache
    }

    #[inline]
    fn code_epoch(&self) -> u32 {
        self.code_epoch
    }

    #[inline]
    fn mark_code_page(&mut self, addr: u32) {
        if (addr & 0xEFC0_0000) == 0x0400_0000 {
            let page = ((addr & 0x003F_FFFF) >> 12) as usize;
            self.psram_code_pages[page] = true;
        } else if (addr & 0xFFFE_0000) == 0x4000_0000 {
            let page = ((addr & 0x0001_FFFF) >> 12) as usize;
            self.sram_code_pages |= 1u64 << (page & 63);
        }
        // NOR writes are rare (SFC page program) and invalidate globally.
    }

    #[inline]
    fn fetch16(&mut self, addr: u32) -> u16 {
        if self.ba_dsp_shm_offset(addr).is_some() {
            return self.read16(addr);
        }
        match addr & 0xFFC0_0000 {
            0x0000_0000 | 0x1000_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                if let Some(b) = self.nor.get(off..off + 2) {
                    return u16::from_le_bytes([b[0], b[1]]);
                }
            }
            0x0400_0000 | 0x1400_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                if !self.smc.in_id_mode()
                    && let Some(b) = self.psram.get(off..off + 2)
                {
                    return u16::from_le_bytes([b[0], b[1]]);
                }
            }
            _ if (addr & 0xFFFE_0000) == 0x4000_0000 => {
                let off = (addr & 0x0001_FFFF) as usize;
                if let Some(b) = self.sram.get(off..off + 2) {
                    return u16::from_le_bytes([b[0], b[1]]);
                }
            }
            _ => {}
        }
        self.read16(addr)
    }

    #[inline]
    fn fetch32(&mut self, addr: u32) -> u32 {
        if self.ba_dsp_shm_offset(addr).is_some() {
            return self.read32(addr);
        }
        match addr & 0xFFC0_0000 {
            0x0000_0000 | 0x1000_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                if let Some(b) = self.nor.get(off..off + 4) {
                    return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                }
            }
            0x0400_0000 | 0x1400_0000 => {
                let off = (addr & 0x003F_FFFF) as usize;
                if !self.smc.in_id_mode()
                    && let Some(b) = self.psram.get(off..off + 4)
                {
                    return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                }
            }
            _ if (addr & 0xFFFE_0000) == 0x4000_0000 => {
                let off = (addr & 0x0001_FFFF) as usize;
                if let Some(b) = self.sram.get(off..off + 4) {
                    return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                }
            }
            _ => {}
        }
        self.read32(addr)
    }
}

#[inline]
fn nor_offset(addr: u32) -> Option<usize> {
    if (mem_map::NOR_BASE..mem_map::NOR_BASE + mem_map::NOR_SIZE as u32).contains(&addr) {
        Some((addr - mem_map::NOR_BASE) as usize)
    } else if (mem_map::NOR_ALIAS_BASE..mem_map::NOR_ALIAS_BASE + mem_map::NOR_SIZE as u32)
        .contains(&addr)
    {
        Some((addr - mem_map::NOR_ALIAS_BASE) as usize)
    } else {
        None
    }
}

#[inline]
fn psram_offset(addr: u32) -> Option<usize> {
    if (mem_map::PSRAM_BASE..mem_map::PSRAM_BASE + mem_map::PSRAM_SIZE as u32).contains(&addr) {
        Some((addr - mem_map::PSRAM_BASE) as usize)
    } else if (mem_map::PSRAM_ALIAS_BASE..mem_map::PSRAM_ALIAS_BASE + mem_map::PSRAM_SIZE as u32)
        .contains(&addr)
    {
        Some((addr - mem_map::PSRAM_ALIAS_BASE) as usize)
    } else {
        None
    }
}

#[inline]
fn sram_offset(addr: u32) -> Option<usize> {
    if (mem_map::SRAM_BASE..mem_map::SRAM_BASE + mem_map::SRAM_SIZE as u32).contains(&addr) {
        Some((addr - mem_map::SRAM_BASE) as usize)
    } else {
        None
    }
}

#[inline]
fn is_mmio_space(addr: u32) -> bool {
    (0x2000_0000..=0x20FF_FFFF).contains(&addr)
        || (0x6000_0000..=0x6FFF_FFFF).contains(&addr)
        || (0x8000_0000..=0x90FF_FFFF).contains(&addr)
}
