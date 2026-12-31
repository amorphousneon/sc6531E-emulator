//! AON_APB / Global Registers (`0x8B00_0000`) including SC6531E Chip ID.

use crate::config::ChipVariant;
use std::collections::HashMap;

pub const CHIP_ID_0: u32 = 0x3632_0000; // +0x35C
pub const CHIP_ID_1: u32 = 0x5343_3635; // +0x360 ("SC65")
pub const CHIP_ID_2: u32 = 0x0000_0001; // +0x364

/// Spreadtrum AON_APB register block supporting `+0x1000` (SET) and `+0x2000` (CLR) aliases.
#[derive(Clone, Debug, Default)]
pub struct AonApb {
    pub chip: ChipVariant,
    regs: HashMap<u32, u32>,
}

impl AonApb {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_chip(&mut self, chip: ChipVariant) {
        self.chip = chip;
    }

    pub fn read32(&self, offset: u32) -> u32 {
        let base_off = normalize_offset(offset);
        match base_off {
            0x35C => CHIP_ID_0,
            0x360 => CHIP_ID_1,
            0x364 => CHIP_ID_2,
            _ => *self.regs.get(&base_off).unwrap_or(&0),
        }
    }

    pub fn write32(&mut self, offset: u32, val: u32) {
        let base_off = normalize_offset(offset);
        let new_val = if (0x1000..0x2000).contains(&offset) {
            let entry = self.regs.entry(base_off).or_insert(0);
            *entry |= val;
            *entry
        } else if (0x2000..0x3000).contains(&offset) {
            let entry = self.regs.entry(base_off).or_insert(0);
            *entry &= !val;
            *entry
        } else {
            self.regs.insert(offset, val);
            val
        };
        // Power-domain handshake:
        // - SC6531E: 0x274 bit 25 -> 0x278 bits [14:10] = 7 when ON, 0 when OFF.
        // - SC6531BA/DA: 0x274 bit 16 -> 0x278 bits [11:8] = 0xF when ON, 0 when OFF.
        if base_off == 0x274 {
            let sts = self.regs.entry(0x278).or_insert(0);
            match self.chip {
                ChipVariant::Sc6531e => {
                    let field = if (new_val & (1 << 25)) != 0 {
                        7 << 10
                    } else {
                        0
                    };
                    *sts = (*sts & !(0x1F << 10)) | field;
                }
                ChipVariant::Sc6531ba => {
                    let field = if (new_val & (1 << 16)) != 0 {
                        0xF << 8
                    } else {
                        0
                    };
                    *sts = (*sts & !(0xF << 8)) | field;
                }
            }
        }
    }
}

#[inline]
fn normalize_offset(offset: u32) -> u32 {
    if (0x1000..0x2000).contains(&offset) {
        offset - 0x1000
    } else if (0x2000..0x3000).contains(&offset) {
        offset - 0x2000
    } else {
        offset
    }
}
