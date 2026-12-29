//! ADI controller (`0x8200_0000`) and SC1161 / PMIC analog register window (`0x8200_1000..=0x8200_1FFF`).
//!
//! Protocol and handshake registers cross-referenced from `/mnt/hdd/nokia105-emu/adi.py`,
//! `battery.py`, and `pmic.py`:
//! - `0x8200_0004`: FIFO status (bit 21 = empty, bit 22 = not full)
//! - `0x8200_0008`: `RD_CMD` (analog offset relative to `0x8200_1000`)
//! - `0x8200_000C`: `RD_DATA` (bit 31 = 0 ready, bits 27..16 = echoed offset, bits 15..0 = data)
//! - `0x8200_1020` / `0x1028`: `ANA_INT_STS` / `ANA_INT_EN` (bit 2 = RTC, bit 5 = EIC -> `INTC1` bit 4 / IRQ 36)
//! - `0x8200_1080..=0x10A8`: slow-clock calibration (`CAL_START`, `CAL_N_LO/HI`, `CAL_LO/HI`, `CAL_BUSY`, `CAL_CLR`, `CAL_DONE`)
//! - `0x8200_1180..=0x11B8`: PMIC RTC (counters, set, alarm, `INT_EN`, `INT_STS`, `INT_CLR`)
//! - `0x8200_11D0` / `0x11D4`: RTC spare (`0xBB00` = time kept)
//! - `0x8200_1200..=0x127C`: PMIC EIC (`DATA`, `DMSK`, `IEV`, `IE`, `RIS`, `MIS`, `IC`, `TRIG`, `TIME`)
//! - `0x8200_1300..=0x135C`: PMIC ADC (`ADC_CTRL`, `ADC_CHANNEL`, `ADC_RESULT`, `ADC_CLR`, `ADC_DONE`)
//! - `0x8200_13D4`: audio codec calibration status bits
//! - `0x8200_1400` / `0x1404`: SC1161 chip ID `0x1161_A000`
//! - `0x8200_1414`: `BLOCK_RESET` (bit 3 = reset PMIC EIC)
//! - `0x8200_1588`: `PWR_PROTECT` (write `0x6E7F` to unlock -> reads `0x8000`)

use crate::config::ChipVariant;

pub const SC1161_CHIP_ID: u32 = 0x1161_A000;
pub const ANALOG_WINDOW_OFFSET: u32 = 0x1000;
pub const ANALOG_SIZE: usize = 0x1000; // covers 0x8200_1000..=0x8200_1FFF
/// PMIC analog interrupt line on `INTC1` (IRQ 36).
pub const PMIC_INTC1_BIT: u32 = 4;

// Analog offsets relative to ANA_BASE (0x8200_1000).
pub const ANA_INT_STS: usize = 0x020;
pub const ANA_INT_EN: usize = 0x028;
pub const ANA_INT_RTC: u16 = 1 << 2;
pub const ANA_INT_EIC: u16 = 1 << 5;

pub const ANA_CAL_START: usize = 0x080;
pub const ANA_CAL_N_LO: usize = 0x084;
pub const ANA_CAL_N_HI: usize = 0x088;
pub const ANA_CAL_LO: usize = 0x08C;
pub const ANA_CAL_HI: usize = 0x090;
pub const ANA_CAL_BUSY: usize = 0x094;
pub const ANA_CAL_CLR: usize = 0x0A4;
pub const ANA_CAL_DONE: usize = 0x0A8;

// PMIC RTC (`0x8200_1180..=0x11B8`).
pub const ANA_RTC_COUNT_BASE: usize = 0x180;
pub const ANA_RTC_SET_BASE: usize = 0x190;
pub const ANA_RTC_ALARM_BASE: usize = 0x1A0;
pub const ANA_RTC_INT_EN: usize = 0x1B0;
pub const ANA_RTC_INT_STS: usize = 0x1B4;
pub const ANA_RTC_INT_CLR: usize = 0x1B8;
pub const ANA_RTC_SPARE: usize = 0x1D0;
pub const ANA_RTC_SPARE_SET: usize = 0x1D4;

// PMIC EIC (`0x8200_1200..=0x127C`).
pub const ANA_EIC_DATA: usize = 0x200;
pub const ANA_EIC_DMSK: usize = 0x204;
pub const ANA_EIC_IEV: usize = 0x214;
pub const ANA_EIC_IE: usize = 0x218;
pub const ANA_EIC_RIS: usize = 0x21C;
pub const ANA_EIC_MIS: usize = 0x220;
pub const ANA_EIC_IC: usize = 0x224;
pub const ANA_EIC_TRIG: usize = 0x228;
pub const ANA_EIC_TIME_BASE: usize = 0x240;
pub const ANA_EIC_TIME_END: usize = 0x280;

pub const EIC_CHARGER: u16 = 1 << 0;
pub const EIC_PBINT: u16 = 1 << 1;
pub const EIC_BAT_DETECT: u16 = 1 << 8;

pub const ANA_ADC_CTRL: usize = 0x300;
pub const ANA_ADC_CHANNEL: usize = 0x304;
pub const ANA_ADC_RESULT: usize = 0x34C;
pub const ANA_ADC_CLR: usize = 0x354;
pub const ANA_ADC_DONE: usize = 0x35C;
pub const ANA_CODEC: usize = 0x3D4;
pub const ANA_CHIP_ID_LOW: usize = 0x400;
pub const ANA_CHIP_ID_HIGH: usize = 0x404;
pub const ANA_BLOCK_RESET: usize = 0x414;
pub const ANA_BLOCK_RESET_EIC: u16 = 1 << 3;
pub const ANA_PWR_PROTECT: usize = 0x588;

const CAL_HZ: u64 = 3_250_000;
const PWR_KEY: u16 = 0x6E7F;
/// Default battery ADC reading (~4000 mV under itel i2163 NV cal: `4200 + (raw - 3504) * 1209 / 1000`).
pub const DEFAULT_VBAT_RAW: u16 = 3338;
/// Default battery temperature NTC ADC reading (within MOCOR's 985..1058 window).
pub const DEFAULT_TEMP_RAW: u16 = 0x0400;
pub const ANA_ADC_BASE_E: usize = 0x300;
pub const ANA_ADC_BASE_BA: usize = 0x680;

/// ADI bridge with SC1161 / PMIC analog register bank (`0x8200_1000..=0x8200_1FFF`).
#[derive(Clone, Debug)]
pub struct Adi {
    pub chip: ChipVariant,
    analog: Vec<u8>,
    last_rd_cmd: u32,
    last_rd_data: u32,
    cal_done: u16,
    adc_done: u16,
    rtc_int_sts: u16,
    eic_inputs: u16,
    eic_latched: u16,
    eic_armed: u16,
}

impl Default for Adi {
    fn default() -> Self {
        Self::new()
    }
}

impl Adi {
    pub fn new() -> Self {
        let mut adi = Self {
            chip: ChipVariant::Sc6531e,
            analog: vec![0u8; ANALOG_SIZE],
            last_rd_cmd: 0,
            last_rd_data: 0,
            cal_done: 0,
            adc_done: 0,
            rtc_int_sts: 0,
            // Assert power key (PBINT) on cold boot (per nokia105-emu docs/BOOT.md).
            eic_inputs: EIC_PBINT,
            eic_latched: 0,
            eic_armed: 0,
        };
        adi.apply_e_defaults();
        adi
    }

    fn apply_e_defaults(&mut self) {
        let id = SC1161_CHIP_ID.to_le_bytes();
        self.analog[ANA_CHIP_ID_LOW..ANA_CHIP_ID_LOW + 4].copy_from_slice(&id);
        self.analog[ANA_CHIP_ID_HIGH..ANA_CHIP_ID_HIGH + 2].copy_from_slice(&id[2..4]);
        // Keep Stage 1 SC6530/6531-style 0x0000/0x0004 indirect probe working too.
        self.analog[0..4].copy_from_slice(&id);
        self.analog[4..6].copy_from_slice(&id[2..4]);

        // Clear SC6531BA-shifted RTC defaults when returning to SC6531E.
        self.write_analog16(0x650, 0);
        self.write_analog16(0x60C, 0);

        // RTC spare register: high byte 0xBB marks time as valid; default day 2023-01-01 (0x20D1).
        self.write_analog16(ANA_RTC_SPARE, 0xBB00);
        self.write_analog16(ANA_RTC_COUNT_BASE + 0x0C, 0x20D1);

        // Default power-on LDO supply registers (from nokia105-emu adi.py).
        for (off, val) in [
            (0x4A8, 0x23u16),
            (0x4A0, 0x60),
            (0x470, 0xD2),
            (0x498, 0x3C),
            (0x468, 0xA0),
            (0x478, 0x3C),
            (0x45C, 0xB4),
            (0x43C, 0xA0),
            (0x488, 0x3C),
            (0x544, 0xB4),
            (0x444, 0x3C),
            (0x450, 0x3C),
            (0x480, 0xD2),
            (0x490, 0x3C),
        ] {
            self.write_analog16(off, val);
        }
        // Assert power key (PBINT) on cold boot (per nokia105-emu docs/BOOT.md).
        self.eic_inputs = EIC_PBINT;
        self.eic_latched = 0;
        self.eic_armed = 0;
    }

    fn apply_ba_defaults(&mut self) {
        // Clear SC6531E LDO defaults (overlapping BA WDG 0x480..=0x4B0) and E-offset RTC preloads.
        for off in [
            0x18C, 0x1D0, 0x4A8, 0x4A0, 0x470, 0x498, 0x468, 0x478,
            0x45C, 0x43C, 0x488, 0x544, 0x444, 0x450, 0x480, 0x490,
        ] {
            self.write_analog16(off, 0);
        }
        // SC6531BA RTC defaults at 0x600 (shifted +0x480 from SC6531E).
        self.write_analog16(0x650, 0xBB00);
        self.write_analog16(0x60C, 0x20D1);
        // Match 0x76b0..0x76ce halfword order: (read16(0x1000) << 16) | read16(0x1004).
        self.write_analog16(0x000, (SC1161_CHIP_ID >> 16) as u16);
        self.write_analog16(0x002, 0);
        self.write_analog16(0x004, SC1161_CHIP_ID as u16);
        // SC6531BA PBINT (bit 3) is active-low (0 = pressed, 1 = released).
        // Match SC6531E cold-boot behavior by asserting PBINT on power-on; Stage 1
        // callers explicitly invoke `set_power_key(false)` to release it.
        self.eic_inputs = 0;
        self.eic_latched = 0;
        self.eic_armed = 0;
    }

    /// SC6531BA/DA shifts the ADI control registers up by `+0x10`.
    fn control_offset(&self, offset: u32) -> u32 {
        if self.chip == ChipVariant::Sc6531ba {
            match offset {
                0x18 => 0x08,
                0x1C => 0x0C,
                other => other,
            }
        } else {
            offset
        }
    }

    pub fn read32(&self, offset: u32) -> u32 {
        if offset >= ANALOG_WINDOW_OFFSET {
            let ana_off = (offset - ANALOG_WINDOW_OFFSET) as usize;
            return self.read_analog_dynamic32(ana_off);
        }
        match self.control_offset(offset) {
            // FIFO status: bit 21 = 1 (empty), bit 22 = 0 (not full).
            0x04 => 1 << 21,
            // SC6531BA/DA ADI FIFO status: bit 8 = empty/done, bit 9 = 0 (not full)
            0x20 if self.chip == ChipVariant::Sc6531ba => 1 << 8,
            0x08 => self.last_rd_cmd,
            // Bit 31 = 0 (not busy), bits 27..16 = echoed offset, low 16 bits = read value.
            0x0C => ((self.last_rd_cmd & 0x0FFF) << 16) | (self.last_rd_data & 0x0000_FFFF),
            _ => 0,
        }
    }

    pub fn read16(&self, offset: u32) -> u16 {
        if offset >= ANALOG_WINDOW_OFFSET {
            let ana_off = (offset - ANALOG_WINDOW_OFFSET) as usize;
            return self.read_analog_dynamic16(ana_off);
        }
        self.read32(offset & !3) as u16
    }

    pub fn write32(&mut self, offset: u32, val: u32) {
        if offset >= ANALOG_WINDOW_OFFSET {
            let ana_off = (offset - ANALOG_WINDOW_OFFSET) as usize;
            self.write_analog_with_hooks(ana_off, val, true);
            return;
        }
        if self.control_offset(offset) == 0x08 {
            self.last_rd_cmd = val;
            let addr = (val as usize) & (ANALOG_SIZE - 2);
            self.last_rd_data = self.read_analog_dynamic16(addr) as u32;
        }
    }

    pub fn write16(&mut self, offset: u32, val: u16) {
        if offset >= ANALOG_WINDOW_OFFSET {
            let ana_off = (offset - ANALOG_WINDOW_OFFSET) as usize;
            self.write_analog_with_hooks(ana_off, val as u32, false);
        } else {
            self.write32(offset & !3, val as u32);
        }
    }

    fn cal_ticks(&self) -> u32 {
        let lo = self.read_analog16(ANA_CAL_N_LO) as u64;
        let hi = (self.read_analog16(ANA_CAL_N_HI) & 0x00FF) as u64;
        let n = (hi << 16) | lo;
        (((n + 1) * CAL_HZ) / 32_768) as u32
    }

    #[inline]
    fn adc_base(&self) -> usize {
        match self.chip {
            ChipVariant::Sc6531e => ANA_ADC_BASE_E,
            ChipVariant::Sc6531ba => ANA_ADC_BASE_BA,
        }
    }

    fn adc_result(&self) -> u16 {
        let channel = self.read_analog16(self.adc_base() + 0x04) & 0x1F;
        match channel {
            0 => DEFAULT_TEMP_RAW,
            2 => DEFAULT_VBAT_RAW,
            5 if self.chip == ChipVariant::Sc6531ba => DEFAULT_VBAT_RAW,
            _ => 0,
        }
    }

    #[inline]
    fn ana_int_sts_off(&self) -> usize {
        match self.chip {
            ChipVariant::Sc6531ba => 0x5A0,
            _ => ANA_INT_STS,
        }
    }

    #[inline]
    fn ana_int_en_off(&self) -> usize {
        match self.chip {
            ChipVariant::Sc6531ba => 0x5A8,
            _ => ANA_INT_EN,
        }
    }

    #[inline]
    fn pbint_mask(&self) -> u16 {
        match self.chip {
            ChipVariant::Sc6531ba => 1 << 3,
            _ => EIC_PBINT,
        }
    }

    #[inline]
    fn rtc_base(&self) -> usize {
        match self.chip {
            ChipVariant::Sc6531ba => 0x600,
            _ => ANA_RTC_COUNT_BASE,
        }
    }

    #[inline]
    fn eic_base(&self) -> usize {
        match self.chip {
            ChipVariant::Sc6531ba => 0x900,
            _ => ANA_EIC_DATA,
        }
    }

    /// Switch chip variant and restore that variant's default analog preloads.
    pub fn set_chip(&mut self, chip: ChipVariant) {
        if self.chip == chip {
            return;
        }
        self.chip = chip;
        match chip {
            ChipVariant::Sc6531e => self.apply_e_defaults(),
            ChipVariant::Sc6531ba => self.apply_ba_defaults(),
        }
    }

    /// Current raw PMIC EIC input line levels (`bit 0`=charger, `bit 1`=PBINT, `bit 8`=bat detect).
    #[inline]
    pub fn eic_inputs(&self) -> u16 {
        self.eic_inputs
    }

    /// Set raw PMIC EIC input line levels and re-evaluate armed trigger lines.
    pub fn set_eic_inputs(&mut self, inputs: u16) {
        self.eic_inputs = inputs;
        self.update_eic();
    }

    /// Set or clear the power key (`PBINT`, bit 1) on the PMIC EIC.
    pub fn set_power_key(&mut self, pressed: bool) {
        let pbint = self.pbint_mask();
        let high = match self.chip {
            ChipVariant::Sc6531ba => !pressed,
            _ => pressed,
        };
        if high {
            self.eic_inputs |= pbint;
        } else {
            self.eic_inputs &= !pbint;
        }
        self.update_eic();
    }

    #[inline]
    fn eic_masked(&self) -> u16 {
        self.eic_latched & self.read_analog16(self.eic_base() + 0x18)
    }

    #[inline]
    fn rtc_masked(&self) -> u16 {
        self.rtc_int_sts & self.read_analog16(self.rtc_base() + 0x30)
    }

    #[inline]
    fn ana_int_sts(&self) -> u16 {
        let mut raw = 0u16;
        if self.rtc_masked() != 0 {
            raw |= ANA_INT_RTC;
        }
        if self.eic_masked() != 0 {
            raw |= ANA_INT_EIC;
        }
        raw & self.read_analog16(self.ana_int_en_off())
    }

    /// Whether the PMIC analog interrupt line (`INTC1` bit 4 / IRQ 36) is asserted.
    #[inline]
    pub fn irq_asserted(&self) -> bool {
        self.ana_int_sts() != 0
    }

    fn update_eic(&mut self) {
        let iev = self.read_analog16(self.eic_base() + 0x14);
        let matching = self.eic_armed & !(self.eic_inputs ^ iev);
        if matching != 0 {
            self.eic_armed &= !matching;
            self.eic_latched |= matching;
        }
    }

    fn reset_eic(&mut self) {
        let eic = self.eic_base();
        for off in [eic + 0x04, eic + 0x14, eic + 0x18] {
            self.write_analog16(off, 0);
        }
        for off in (eic + 0x40..eic + 0x80).step_by(4) {
            self.write_analog16(off, 0);
        }
        self.eic_latched = 0;
        self.eic_armed = 0;
    }

    fn read_analog_dynamic16(&self, off: usize) -> u16 {
        let rtc = self.rtc_base();
        let eic = self.eic_base();
        match off {
            x if x == self.ana_int_sts_off() => self.ana_int_sts(),
            ANA_CAL_DONE => self.cal_done,
            ANA_CAL_LO => self.cal_ticks() as u16,
            ANA_CAL_HI => (self.cal_ticks() >> 16) as u16,
            ANA_CAL_BUSY => self.read_analog16(ANA_CAL_BUSY) & !1,
            x if x == rtc + 0x34 => self.rtc_int_sts,
            x if x == rtc + 0x38 => 0,
            x if x == eic + 0x00 => self.eic_inputs & self.read_analog16(eic + 0x04),
            x if x == eic + 0x1C => self.eic_latched,
            x if x == eic + 0x20 => self.eic_masked(),
            x if x == eic + 0x24 || x == eic + 0x28 => 0,
            x if x == self.adc_base() + 0x5C => self.adc_done,
            x if x == self.adc_base() + 0x4C => self.adc_result() & 0x0FFF,
            ANA_CODEC => {
                let mut v = self.read_analog16(ANA_CODEC);
                if (v & (1 << 15)) != 0 {
                    v |= (1 << 12) | (1 << 10);
                }
                if (v & 0x01A0) == 0x01A0 {
                    v |= (1 << 4) | (1 << 3);
                }
                v
            }
            ANA_PWR_PROTECT if self.chip != ChipVariant::Sc6531ba => {
                if self.read_analog16(ANA_PWR_PROTECT) == PWR_KEY {
                    0x8000
                } else {
                    0
                }
            }
            _ => self.read_analog16(off),
        }
    }

    fn read_analog_dynamic32(&self, off: usize) -> u32 {
        let lo = self.read_analog_dynamic16(off) as u32;
        let hi = self.read_analog_dynamic16(off + 2) as u32;
        lo | (hi << 16)
    }

    fn write_analog_with_hooks(&mut self, off: usize, val: u32, is_u32: bool) {
        if is_u32 {
            self.write_analog32(off, val);
            self.apply_analog_hook(off, val as u16);
            self.apply_analog_hook(off + 2, (val >> 16) as u16);
        } else {
            self.write_analog16(off, val as u16);
            self.apply_analog_hook(off, val as u16);
        }
    }

    fn apply_analog_hook(&mut self, off: usize, v16: u16) {
        let rtc = self.rtc_base();
        let eic = self.eic_base();
        match off {
            ANA_CAL_START => self.cal_done |= v16 & 1,
            ANA_CAL_CLR => self.cal_done &= !v16,
            // RTC time field writes (E: 0x1190..9C, BA: 0x1610..1C) update counter and latch done bits [11:8].
            x if x == rtc + 0x10 || x == rtc + 0x14 || x == rtc + 0x18 || x == rtc + 0x1C => {
                let field = (off - (rtc + 0x10)) / 4;
                self.write_analog16(rtc + field * 4, v16);
                self.rtc_int_sts |= 1 << (8 + field);
            }
            // RTC alarm field writes (E: 0x11A0..AC, BA: 0x1620..2C) latch done bits [15:12].
            x if x == rtc + 0x20 || x == rtc + 0x24 || x == rtc + 0x28 || x == rtc + 0x2C => {
                let field = (off - (rtc + 0x20)) / 4;
                self.rtc_int_sts |= 1 << (12 + field);
            }
            x if x == rtc + 0x38 => self.rtc_int_sts &= !v16,
            x if x == rtc + 0x54 => self.write_analog16(rtc + 0x50, v16),
            x if x == eic + 0x04 || x == eic + 0x14 || x == eic + 0x18 => self.update_eic(),
            x if x == eic + 0x24 => {
                self.eic_latched &= !v16;
                self.update_eic();
            }
            x if x == eic + 0x28 => {
                self.eic_armed |= v16;
                self.update_eic();
            }
            x if (eic + 0x40..eic + 0x80).contains(&x) => self.update_eic(),
            ANA_BLOCK_RESET => {
                if (v16 & ANA_BLOCK_RESET_EIC) != 0 {
                    self.reset_eic();
                }
            }
            x if x == self.adc_base() => {
                if (v16 & 0x0003) == 0x0003 {
                    self.adc_done = 1;
                }
            }
            x if x == self.adc_base() + 0x54 => self.adc_done &= !v16,
            _ => {}
        }
    }

    fn read_analog16(&self, off: usize) -> u16 {
        if off + 2 <= self.analog.len() {
            u16::from_le_bytes([self.analog[off], self.analog[off + 1]])
        } else {
            0
        }
    }

    fn write_analog16(&mut self, off: usize, val: u16) {
        if off + 2 <= self.analog.len() {
            self.analog[off..off + 2].copy_from_slice(&val.to_le_bytes());
        }
    }

    fn write_analog32(&mut self, off: usize, val: u32) {
        if off + 4 <= self.analog.len() {
            self.analog[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_status_0x20_is_gated_to_sc6531ba() {
        let mut adi = Adi::new();
        assert_eq!(adi.chip, ChipVariant::Sc6531e);
        assert_eq!(adi.read32(0x04), 1 << 21);
        assert_eq!(adi.read32(0x20), 0);

        adi.set_chip(ChipVariant::Sc6531ba);
        assert_eq!(adi.read32(0x04), 1 << 21);
        assert_eq!(adi.read32(0x20), 1 << 8);
    }

    #[test]
    fn sc6531ba_control_registers_shift_by_0x10() {
        let mut adi = Adi::new();
        adi.set_chip(ChipVariant::Sc6531ba);

        // Write analog offset 0x400 (SC1161 chip ID) through 0x18, read via 0x1C.
        adi.write32(0x18, 0x400);
        let rd = adi.read32(0x1C);
        assert_eq!(rd & (1 << 31), 0);
        assert_eq!((rd >> 16) & 0x0FFF, 0x400);
        assert_eq!(rd & 0xFFFF, 0xA000);
        assert_eq!(rd, (0x400 << 16) | 0xA000);

        // SC6531E keeps 0x18/0x1C inert.
        let mut e = Adi::new();
        e.write32(0x18, 0x400);
        assert_eq!(e.read32(0x1C), 0);
        assert_eq!(e.read32(0x08), 0);
        assert_eq!(e.read32(0x0C), 0);
    }
}
