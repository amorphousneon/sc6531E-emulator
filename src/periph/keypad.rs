//! SC6531E Keypad Controller (`0x8700_0000`) with real itel i2163 matrix coordinates.
//!
//! Register behavior verified directly against `retris.bin` (`0x14002350..0x1400242E`)
//! and stock MOCOR `flash.bin` (`0x0002_7918` ISR + `0x0002_787E` deferred handler):
//! - `+0x08` (`KPD_INT_RAW_STATUS`): bits `0..=3` = press (slots 0..=3),
//!   bits `4..=7` = release (slots 0..=3).
//! - `+0x10` (`KPD_INT_CLR`): write-1-to-clear latches in `INT_RAW`; it does **not**
//!   clear `KPD_KEY_STATUS`. MOCOR clears `INT_RAW` in its ISR before reading
//!   `KPD_KEY_STATUS` to accept the press, and its deferred handler reads the
//!   latched slot byte again to decode the release.
//! - `+0x2C` (`KPD_KEY_STATUS`): one byte per slot (`slot 0..=3`); bits `0..=2` =
//!   row/low coordinate, bits `4..=6` = col/high coordinate. The last code for a
//!   slot is retained across release and `INT_CLR` (see `keypad.py`). Slot byte 0
//!   starts at `0x08` (`KEY_STATUS_EMPTY`) until the first key is pressed.
//!
//! `KEYPAD_INTC0_BIT = 12` is the real SC6531E keypad interrupt line.

use std::collections::HashMap;
use std::collections::VecDeque;

pub const REG_INT_EN: u32 = 0x04;
pub const REG_INT_RAW: u32 = 0x08;
pub const REG_INT_MASK: u32 = 0x0C;
pub const REG_INT_CLR: u32 = 0x10;
pub const REG_KEY_STATUS: u32 = 0x2C;
/// Keypad interrupt line on `INTC0` (verified from ThreadX IRQ table).
pub const KEYPAD_INTC0_BIT: u32 = 12;

pub const INT_PRESS_SLOT0: u32 = 1 << 0;
pub const INT_RELEASE_SLOT0: u32 = 1 << 4;
pub const KEY_STATUS_EMPTY: u32 = 0x08;

/// Encode a matrix `(row, col)` coordinate into a `KPD_KEY_STATUS` slot byte
/// (`(col << 4) | row`: bits `[2:0]` = row, bits `[6:4]` = col).
#[inline]
pub const fn rc(row: u8, col: u8) -> u8 {
    ((col & 0x07) << 4) | (row & 0x07)
}

/// Real itel i2163 5×5 matrix `(row, col)` coordinates extracted from
/// `psram_04000000.bin + 0x5429C`.
pub mod key_code {
    use super::rc;

    pub const LSOFT: u8 = rc(0, 0); // 0x08
    pub const UP: u8 = rc(0, 1); // 0x04
    pub const RSOFT: u8 = rc(0, 2); // 0x09
    pub const DIGIT_1: u8 = rc(0, 3); // 0x31
    pub const DIGIT_2: u8 = rc(0, 4); // 0x32

    pub const LEFT: u8 = rc(1, 0); // 0x06
    pub const CENTER: u8 = rc(1, 1); // 0x0D
    pub const RIGHT: u8 = rc(1, 2); // 0x07
    pub const DIGIT_3: u8 = rc(1, 3); // 0x33
    pub const DIGIT_4: u8 = rc(1, 4); // 0x34

    pub const DOWN: u8 = rc(2, 1); // 0x05
    pub const DIGIT_5: u8 = rc(2, 3); // 0x35
    pub const DIGIT_6: u8 = rc(2, 4); // 0x36

    pub const DIAL: u8 = rc(3, 0); // 0x01
    pub const DIGIT_7: u8 = rc(3, 1); // 0x37
    pub const DIGIT_8: u8 = rc(3, 2); // 0x38
    pub const DIGIT_9: u8 = rc(3, 3); // 0x39
    pub const STAR: u8 = rc(3, 4); // 0x2A

    pub const DIGIT_0: u8 = rc(4, 0); // 0x30
    pub const HASH: u8 = rc(4, 1); // 0x23
}

/// SC6531BA (`ipro_with_nv.bin` table at `0x0006_CA88`, 5×8 `u16` matrix indexed
/// by `(row << 3) | col`) hardware matrix coordinates.
pub mod key_code_ba {
    use super::rc;

    pub const CENTER: u8 = rc(0, 0); // 0x0D (OK)
    pub const UP: u8 = rc(0, 1); // 0x04
    pub const LSOFT: u8 = rc(0, 2); // 0x08
    pub const RSOFT: u8 = rc(0, 4); // 0x09

    pub const DOWN: u8 = rc(1, 0); // 0x05
    pub const LEFT: u8 = rc(1, 1); // 0x06
    pub const DIAL: u8 = rc(1, 3); // 0x01 (CALL / SEND)
    pub const RIGHT: u8 = rc(1, 4); // 0x07

    pub const STAR: u8 = rc(2, 0); // 0x2A
    pub const DIGIT_7: u8 = rc(2, 1); // 0x37
    pub const DIGIT_4: u8 = rc(2, 2); // 0x34
    pub const DIGIT_1: u8 = rc(2, 3); // 0x31

    pub const DIGIT_0: u8 = rc(3, 0); // 0x30
    pub const DIGIT_8: u8 = rc(3, 1); // 0x38
    pub const DIGIT_5: u8 = rc(3, 2); // 0x35
    pub const DIGIT_2: u8 = rc(3, 3); // 0x32

    pub const HASH: u8 = rc(4, 0); // 0x23
    pub const DIGIT_9: u8 = rc(4, 1); // 0x39
    pub const DIGIT_6: u8 = rc(4, 2); // 0x36
    pub const DIGIT_3: u8 = rc(4, 3); // 0x33
}

/// Map a canonical SC6531E `key_code::*` matrix byte to the target chip's
/// physical `(col << 4) | row` coordinate.
pub fn map_key_for_chip(chip: crate::config::ChipVariant, code: u8) -> u8 {
    match chip {
        crate::config::ChipVariant::Sc6531e => code,
        crate::config::ChipVariant::Sc6531ba => match code {
            key_code::LSOFT => key_code_ba::LSOFT,
            key_code::RSOFT => key_code_ba::RSOFT,
            key_code::DIAL => key_code_ba::DIAL,
            key_code::UP => key_code_ba::UP,
            key_code::DOWN => key_code_ba::DOWN,
            key_code::LEFT => key_code_ba::LEFT,
            key_code::RIGHT => key_code_ba::RIGHT,
            key_code::CENTER => key_code_ba::CENTER,
            key_code::DIGIT_0 => key_code_ba::DIGIT_0,
            key_code::DIGIT_1 => key_code_ba::DIGIT_1,
            key_code::DIGIT_2 => key_code_ba::DIGIT_2,
            key_code::DIGIT_3 => key_code_ba::DIGIT_3,
            key_code::DIGIT_4 => key_code_ba::DIGIT_4,
            key_code::DIGIT_5 => key_code_ba::DIGIT_5,
            key_code::DIGIT_6 => key_code_ba::DIGIT_6,
            key_code::DIGIT_7 => key_code_ba::DIGIT_7,
            key_code::DIGIT_8 => key_code_ba::DIGIT_8,
            key_code::DIGIT_9 => key_code_ba::DIGIT_9,
            key_code::STAR => key_code_ba::STAR,
            key_code::HASH => key_code_ba::HASH,
            other => other,
        },
    }
}

#[derive(Clone, Debug)]
pub struct Keypad {
    regs: HashMap<u32, u32>,
    /// Currently held key code per hardware slot (`0..=3`).
    held: [Option<u8>; 4],
    /// Latched `KPD_KEY_STATUS` byte per slot; retained after release/`INT_CLR`.
    status: [u8; 4],
    /// Latched `KPD_INT_RAW_STATUS` bits: `0..=3` press, `4..=7` release.
    raw: u32,
    /// Edge events that arrived while their slot's raw bit was already latched
    /// (consumers that poll slower than the key tap rate). Each entry is
    /// `(slot, code, is_press)`; re-latched into `raw`/`status` once the
    /// previous event for that slot is acknowledged via `INT_CLR`. Real
    /// hardware drains its ISR in microseconds so this window is tiny, but
    /// Stage 1 `fpmenu`/`fpdoom` poll `sys_event` at frame granularity and
    /// zero-gap GUI taps would otherwise coalesce (and get lost) in `raw`.
    pending: VecDeque<(u8, u8, bool)>,
    last_pressed: Option<u8>,
}

impl Default for Keypad {
    fn default() -> Self {
        Self {
            regs: HashMap::new(),
            held: [None; 4],
            status: [KEY_STATUS_EMPTY as u8, 0, 0, 0],
            raw: 0,
            pending: VecDeque::new(),
            last_pressed: None,
        }
    }
}

impl Keypad {
    pub fn new() -> Self {
        Self::default()
    }

    /// Latch a `(slot, code, is_press)` edge into `raw`/`status`, or queue it
    /// if that slot's edge bit is already latched and not yet acknowledged.
    fn latch(&mut self, slot: usize, code: u8, is_press: bool) {
        let press_bit = 1u32 << slot;
        let release_bit = 1u32 << (4 + slot);
        let bit = if is_press { press_bit } else { release_bit };
        // Never overwrite `status[slot]` while the slot's release edge is still
        // unacknowledged, and preserve FIFO ordering behind already-queued edges.
        let busy = if is_press {
            (self.raw & (press_bit | release_bit)) != 0
        } else {
            (self.raw & release_bit) != 0
        };
        let has_pending = self.pending.iter().any(|&(s, _, _)| s as usize == slot);
        if busy || has_pending {
            self.pending.push_back((slot as u8, code, is_press));
            return;
        }
        self.raw |= bit;
        if is_press {
            self.status[slot] = code;
        }
    }

    /// Update key state; latches a press/release raw bit in the first free slot.
    pub fn set_key(&mut self, code: u8, is_down: bool) {
        if is_down {
            if self.held.iter().any(|s| *s == Some(code)) {
                return;
            }
            if let Some(slot) = self.held.iter().position(|s| s.is_none()) {
                self.held[slot] = Some(code);
                self.latch(slot, code, true);
                self.last_pressed = Some(code);
            }
        } else if let Some(slot) = self.held.iter().position(|s| *s == Some(code)) {
            self.held[slot] = None;
            // `status[slot]` stays latched (the consumer decodes the key from it);
            // only the release raw bit is latched here.
            self.latch(slot, code, false);
            if self.held.iter().all(|s| s.is_none()) {
                self.last_pressed = None;
            }
        }
    }

    pub fn clear(&mut self) {
        self.held = [None; 4];
        self.status = [KEY_STATUS_EMPTY as u8, 0, 0, 0];
        self.raw = 0;
        self.pending.clear();
        self.last_pressed = None;
    }

    /// Currently held or last pressed matrix coordinate byte (for HUD display).
    pub fn current_code(&self) -> u8 {
        self.held
            .iter()
            .find_map(|s| *s)
            .or(self.last_pressed)
            .unwrap_or(KEY_STATUS_EMPTY as u8)
    }

    #[inline]
    pub fn irq_asserted(&self) -> bool {
        (self.raw & self.read32(REG_INT_EN)) != 0
    }

    pub fn read32(&self, offset: u32) -> u32 {
        match offset {
            REG_INT_RAW => self.raw,
            REG_INT_MASK => self.raw & self.read32(REG_INT_EN),
            REG_KEY_STATUS => {
                u32::from_le_bytes(self.status)
            }
            _ => *self.regs.get(&offset).unwrap_or(&0),
        }
    }

    pub fn write32(&mut self, offset: u32, val: u32) {
        match offset {
            REG_INT_CLR => {
                // Write-1-to-clear only the latched raw status bits, then
                // re-latch the oldest queued edge event for each acknowledged slot
                // whose raw bits are now clear enough to accept it.
                self.raw &= !val;
                for slot in 0..4u32 {
                    let press_bit = 1u32 << slot;
                    let release_bit = 1u32 << (4 + slot);
                    if (val & (press_bit | release_bit)) == 0 {
                        continue; // this slot's bits were not written 1
                    }
                    if let Some(pos) = self
                        .pending
                        .iter()
                        .position(|&(s, _, _)| s as u32 == slot)
                    {
                        let (_, code, is_press) = self.pending[pos];
                        let can_latch = if is_press {
                            (self.raw & (press_bit | release_bit)) == 0
                        } else {
                            (self.raw & release_bit) == 0
                        };
                        if can_latch {
                            self.pending.remove(pos);
                            self.raw |= if is_press { press_bit } else { release_bit };
                            if is_press {
                                self.status[slot as usize] = code;
                            }
                        }
                    }
                }
            }
            _ => {
                self.regs.insert(offset, val);
            }
        }
    }
}
