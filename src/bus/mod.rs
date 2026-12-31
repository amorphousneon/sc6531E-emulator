//! Memory bus abstraction, Stage 2 MMU hook, trace wrapper, and SC6531E system bus.

pub mod sc6531e;

pub use sc6531e::Sc6531eBus;

/// Physical address map constants for the itel i2163 (SC6531E).
pub mod mem_map {
    pub const NOR_BASE: u32 = 0x0000_0000;
    pub const NOR_ALIAS_BASE: u32 = 0x1000_0000;
    pub const NOR_SIZE: usize = 4 * 1024 * 1024;

    pub const PSRAM_BASE: u32 = 0x0400_0000;
    pub const PSRAM_ALIAS_BASE: u32 = 0x1400_0000;
    pub const PSRAM_SIZE: usize = 4 * 1024 * 1024;

    pub const SRAM_BASE: u32 = 0x4000_0000;
    pub const SRAM_SIZE: usize = 128 * 1024;
    pub const SRAM_RESET_SP: u32 = 0x4000_2000;
    pub const NOR_FDL1_BASE: u32 = 0x4000_4000;

    pub const SMC_BASE: u32 = 0x2000_0000;
    pub const BUS_MON_BASE: u32 = 0x2040_0000;
    pub const AHB_CLK_BASE: u32 = 0x2050_0000;
    pub const SDIO0_BASE: u32 = 0x2070_0000;
    pub const SPI1_LCM_BASE: u32 = 0x2080_0000;
    pub const SFC_BASE: u32 = 0x20A0_0000;
    pub const LCDC_BASE: u32 = 0x20D0_0000;
    pub const ZIPDEC_BASE: u32 = 0x20E0_0000;
    pub const LCM_WINDOW_BASE: u32 = 0x6000_0000;
    pub const DSP_SHM_BASE: u32 = 0x3000_0000;
    /// SC6531BA/DA DSP shared-memory window (replaces `DSP_SHM_BASE`).
    pub const DSP_SHM_BA_BASE: u32 = 0x1000_0000;
    pub const SPI1_BASE: u32 = 0x6900_0000;

    pub const INTC0_BASE: u32 = 0x8000_0000;
    pub const INTC1_BASE: u32 = 0x8000_1000;
    pub const AON_TIMER_BASE: u32 = 0x8100_0000;
    pub const ADI_BASE: u32 = 0x8200_0000;
    pub const UART0_BASE: u32 = 0x8300_0000;
    pub const UART1_BASE: u32 = 0x8400_0000;
    pub const KEYPAD_BASE: u32 = 0x8700_0000;
    pub const GPIO_BASE: u32 = 0x8A00_0000;
    pub const AON_APB_BASE: u32 = 0x8B00_0000;
    pub const PINMUX_BASE: u32 = 0x8C00_0000;
    pub const CLK_GEN_BASE: u32 = 0x8D20_0000;
    pub const USB_BASE: u32 = 0x9000_0000;
}

/// Core memory bus trait implemented by flat maps, traced wrappers, and full SoCs.
///
/// All methods take `&mut self` to support read-sensitive MMIO registers
/// (FIFOs, interrupt clear-on-read) and trace logging.
pub trait Bus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn read32(&mut self, addr: u32) -> u32;
    fn write8(&mut self, addr: u32, val: u8);
    fn write16(&mut self, addr: u32, val: u16);
    fn write32(&mut self, addr: u32, val: u32);

    /// Whether an unmasked IRQ line is asserted to the CPU.
    #[inline]
    fn irq_pending(&self) -> bool {
        false
    }

    /// Whether an unmasked FIQ line is asserted to the CPU.
    #[inline]
    fn fiq_pending(&self) -> bool {
        false
    }

    /// Whether this bus supports the CPU decoded-instruction cache.
    ///
    /// Buses that can execute self-modifying / dynamically loaded code should
    /// return `true` and implement the epoch + page-marking hooks below.
    /// Default is `false` so simple test buses keep exact fetch semantics.
    #[inline]
    fn code_cache_supported(&self) -> bool {
        false
    }

    /// Global epoch bumped whenever a write may have modified cached code.
    ///
    /// Cached instructions store this value and are re-decoded when it changes.
    #[inline]
    fn code_epoch(&self) -> u32 {
        0
    }

    /// Mark the 4 KiB page containing `addr` as holding cached instructions.
    ///
    /// Implementations use this to avoid bumping [`Self::code_epoch`] on stores
    /// to ordinary data pages.
    #[inline]
    fn mark_code_page(&mut self, _addr: u32) {}

    /// Fast instruction fetch (defaults to the normal word/halfword reads).
    #[inline]
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.read16(addr)
    }

    #[inline]
    fn fetch32(&mut self, addr: u32) -> u32 {
        self.read32(addr)
    }
}

/// Memory access kind passed into the Stage 2 MMU translation hook.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AccessType {
    Read,
    Write,
    Fetch,
}

/// Fault returned by an `MmuHook` when translation or permission checks fail.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TranslationFault {
    pub vaddr: u32,
    pub access: AccessType,
    /// ARMv5 FSR status encoding (bits `[3:0]`).
    pub fsr_status: u8,
    pub domain: u8,
}

/// Reserved Stage 2 virtual-to-physical translation hook for CP15 MMU support.
pub trait MmuHook {
    fn translate(&mut self, vaddr: u32, access: AccessType, privileged: bool) -> Result<u32, TranslationFault>;
}

/// Stage 1 flat identity mapper (no MMU translation overhead).
#[derive(Copy, Clone, Debug, Default)]
pub struct IdentityMmu;

impl MmuHook for IdentityMmu {
    #[inline]
    fn translate(
        &mut self,
        vaddr: u32,
        _access: AccessType,
        _privileged: bool,
    ) -> Result<u32, TranslationFault> {
        Ok(vaddr)
    }
}

/// Format a catch-all MMIO trace line (`[MMIO R/W] pc=... addr=... val=...`).
#[inline]
pub fn format_mmio_trace(is_write: bool, width_bits: u8, pc: u32, addr: u32, val: u32) -> String {
    let dir = if is_write { "W" } else { "R" };
    format!("[MMIO {dir}{width_bits}] pc=0x{pc:08X} addr=0x{addr:08X} val=0x{val:08X}")
}

/// Optional tracing wrapper around any `Bus` for bring-up diagnostics.
pub struct TraceBus<B: Bus, F: FnMut(&str)> {
    pub inner: B,
    pub pc: u32,
    pub enabled: bool,
    pub logger: F,
}

impl<B: Bus, F: FnMut(&str)> TraceBus<B, F> {
    pub fn new(inner: B, enabled: bool, logger: F) -> Self {
        Self {
            inner,
            pc: 0,
            enabled,
            logger,
        }
    }

    #[inline]
    fn log(&mut self, is_write: bool, width_bits: u8, addr: u32, val: u32) {
        if self.enabled {
            let line = format_mmio_trace(is_write, width_bits, self.pc, addr, val);
            (self.logger)(&line);
        }
    }
}

impl<B: Bus, F: FnMut(&str)> Bus for TraceBus<B, F> {
    fn read8(&mut self, addr: u32) -> u8 {
        let val = self.inner.read8(addr);
        self.log(false, 8, addr, val as u32);
        val
    }
    fn read16(&mut self, addr: u32) -> u16 {
        let val = self.inner.read16(addr);
        self.log(false, 16, addr, val as u32);
        val
    }
    fn read32(&mut self, addr: u32) -> u32 {
        let val = self.inner.read32(addr);
        self.log(false, 32, addr, val);
        val
    }
    fn write8(&mut self, addr: u32, val: u8) {
        self.log(true, 8, addr, val as u32);
        self.inner.write8(addr, val);
    }
    fn write16(&mut self, addr: u32, val: u16) {
        self.log(true, 16, addr, val as u32);
        self.inner.write16(addr, val);
    }
    fn write32(&mut self, addr: u32, val: u32) {
        self.log(true, 32, addr, val);
        self.inner.write32(addr, val);
    }
    fn irq_pending(&self) -> bool {
        self.inner.irq_pending()
    }
    fn fiq_pending(&self) -> bool {
        self.inner.fiq_pending()
    }
    fn code_cache_supported(&self) -> bool {
        self.inner.code_cache_supported()
    }
    fn code_epoch(&self) -> u32 {
        self.inner.code_epoch()
    }
    fn mark_code_page(&mut self, addr: u32) {
        self.inner.mark_code_page(addr)
    }
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.inner.fetch16(addr)
    }
    fn fetch32(&mut self, addr: u32) -> u32 {
        self.inner.fetch32(addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyBus(u32);
    impl Bus for DummyBus {
        fn read8(&mut self, _addr: u32) -> u8 {
            self.0 as u8
        }
        fn read16(&mut self, _addr: u32) -> u16 {
            self.0 as u16
        }
        fn read32(&mut self, _addr: u32) -> u32 {
            self.0
        }
        fn write8(&mut self, _addr: u32, val: u8) {
            self.0 = val as u32;
        }
        fn write16(&mut self, _addr: u32, val: u16) {
            self.0 = val as u32;
        }
        fn write32(&mut self, _addr: u32, val: u32) {
            self.0 = val;
        }
    }

    #[test]
    fn identity_mmu_passes_through() {
        let mut mmu = IdentityMmu;
        assert_eq!(
            mmu.translate(0x1400_1234, AccessType::Fetch, true),
            Ok(0x1400_1234)
        );
    }

    #[test]
    fn trace_bus_logs_rw() {
        let mut logs = Vec::new();
        let mut bus = TraceBus::new(DummyBus(0), true, |s| logs.push(s.to_owned()));
        bus.pc = 0x0400_0100;
        bus.write32(0x8B00_035C, 0x3632_0000);
        let v = bus.read32(0x8B00_035C);
        assert_eq!(v, 0x3632_0000);
        assert_eq!(logs.len(), 2);
        assert_eq!(
            logs[0],
            "[MMIO W32] pc=0x04000100 addr=0x8B00035C val=0x36320000"
        );
        assert_eq!(
            logs[1],
            "[MMIO R32] pc=0x04000100 addr=0x8B00035C val=0x36320000"
        );
    }
}
