//! Direct-mapped decoded-instruction cache shared by ARM and Thumb.
//!
//! Entries are two 64-bit words: a tag combining the instruction key (PC plus
//! Thumb bit) and a CPU cache epoch, and a compact packed operation word.
//! The cache epoch is bumped whenever the bus code epoch or CP15 translation
//! epoch changes, so self-modifying code and MMU remaps invalidate cached
//! entries without re-translating fetched PCs on every cached step.

use crate::bus::{AccessType, Bus};
use crate::cpu::barrel::{ShiftType, shift_imm, shift_reg};
use crate::cpu::cpsr::Condition;
use crate::cpu::{Cpu, add_with_carry, sub_with_borrow};

pub(crate) const CACHE_SIZE: usize = 1024;

// Packed operation word layout:
//   bits 0..5   operation tag
//   bits 5..9   ARM condition code (0xE for unconditional/Thumb)
//   bits 9..    tag-specific payload
pub(crate) const OP_TAG_MASK: u64 = 0x1F;
pub(crate) const OP_COND_SHIFT: u32 = 5;
pub(crate) const OP_SLOW_ARM: u64 = 1;
pub(crate) const OP_SLOW_THUMB: u64 = 2;
const ARM_ALU_IMM: u64 = 3;
const ARM_ALU_RSHIFT: u64 = 4;
const ARM_ALU_REGSHIFT: u64 = 5;
const ARM_SINGLE_IMM: u64 = 6;
const ARM_SINGLE_REG: u64 = 7;
pub(crate) const ARM_BRANCH: u64 = 8;
pub(crate) const ARM_BX: u64 = 9;
const ARM_MUL: u64 = 10;
const THUMB_MOVE_SHIFT: u64 = 11;
const THUMB_ADDSUB: u64 = 12;
const THUMB_IMMALU: u64 = 13;
const THUMB_ALU: u64 = 14;
pub(crate) const THUMB_HI_BX: u64 = 15;
const THUMB_PCREL_LOAD: u64 = 16;
const THUMB_LS_REG: u64 = 17;
const THUMB_LS_SIGNEXT: u64 = 18;
const THUMB_LS_IMM: u64 = 19;
const THUMB_LS_HALF_IMM: u64 = 20;
const THUMB_SP_REL: u64 = 21;
const THUMB_LOAD_ADDR: u64 = 22;
const THUMB_ADD_SP: u64 = 23;
const THUMB_PUSH_POP: u64 = 24;
const THUMB_COND_BRANCH: u64 = 25;
pub(crate) const THUMB_UNCOND_BRANCH: u64 = 26;
pub(crate) const THUMB_BRANCH_LINK: u64 = 27;
const ARM_SINGLE_PC_IMM: u64 = 28;

#[derive(Clone, Copy, Debug)]
pub(crate) struct CacheEntry {
    pub tag: u64,
    pub op: u64,
}

impl CacheEntry {
    const EMPTY: Self = Self { tag: 0, op: 0 };
}

#[derive(Clone, Debug)]
pub(crate) struct DecodeCache {
    entries: Box<[CacheEntry; CACHE_SIZE]>,
}

impl DecodeCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: Box::new([CacheEntry::EMPTY; CACHE_SIZE]),
        }
    }

    #[inline(always)]
    pub(crate) fn index(key: u32) -> usize {
        // Multiplicative hash spreads functions that are 4 KiB apart.
        (key.wrapping_mul(0x9E37_79B1) >> (32 - CACHE_SIZE.trailing_zeros())) as usize
            & (CACHE_SIZE - 1)
    }

    #[inline(always)]
    pub(crate) fn read(&self, idx: usize) -> (u64, u64) {
        let e = &self.entries[idx];
        (e.tag, e.op)
    }

    #[inline(always)]
    pub(crate) fn write(&mut self, idx: usize, tag: u64, op: u64) {
        let e = &mut self.entries[idx];
        e.tag = tag;
        e.op = op;
    }
}

pub(crate) fn decode_arm_instr(raw: u32) -> u64 {
    let cond = (raw >> 28) as u64;
    let slow = OP_SLOW_ARM | (cond << OP_COND_SHIFT) | ((raw as u64) << 9);
    if cond == 0xF {
        return slow;
    }
    let base = cond << OP_COND_SHIFT;

    match (raw >> 25) & 0b111 {
        0b000 => {
            let bit4 = (raw & (1 << 4)) != 0;
            let bit7 = (raw & (1 << 7)) != 0;
            // Miscellaneous instructions: bits[27:23] == 0b00010, bit20 == 0, !(bit7 && bit4).
            if (raw & 0x0F90_0000) == 0x0100_0000 && !(bit7 && bit4) {
                if (raw & 0x0FFF_FFF0) == 0x012F_FF10 {
                    let rm = (raw & 0xF) as u64;
                    if rm == 15 {
                        return slow;
                    }
                    return base | ARM_BX | (rm << 9);
                }
                return slow;
            }
            // Multiply, Swap, Halfword/Signed/Doubleword Load-Store.
            if bit7 && bit4 {
                let sh = (raw >> 5) & 0b11;
                if sh == 0 && (raw & 0x0FC0_00F0) == 0x0000_0090 {
                    let rd = ((raw >> 16) & 0xF) as u8;
                    let rn_bits = (raw >> 12) & 0xF;
                    let rs_bits = (raw >> 8) & 0xF;
                    let rm_bits = raw & 0xF;
                    if rd != 15 && rn_bits != 15 && rs_bits != 15 && rm_bits != 15 {
                        let accumulate = ((raw & (1 << 21)) != 0) as u64;
                        let s = ((raw & (1 << 20)) != 0) as u64;
                        let rn = rn_bits as u64;
                        let rs = rs_bits as u64;
                        let rm = rm_bits as u64;
                        return base
                            | ARM_MUL
                            | (accumulate << 9)
                            | (s << 10)
                            | ((rd as u64) << 11)
                            | (rn << 15)
                            | (rs << 19)
                            | (rm << 23);
                    }
                }
                return slow;
            }
            // Data processing (register operand).
            let op = ((raw >> 21) & 0xF) as u64;
            let s = ((raw & (1 << 20)) != 0) as u64;
            let rn = ((raw >> 16) & 0xF) as u64;
            let rd = ((raw >> 12) & 0xF) as u64;
            let rm = (raw & 0xF) as u64;
            if rd == 15 || rn == 15 || rm == 15 {
                return slow;
            }
            let shift_type = ((raw >> 5) & 0b11) as u64;
            if bit4 {
                let rs = ((raw >> 8) & 0xF) as u64;
                if rs == 15 {
                    return slow;
                }
                base | ARM_ALU_REGSHIFT
                    | (op << 9)
                    | (s << 13)
                    | (rd << 14)
                    | (rn << 18)
                    | (rm << 22)
                    | (shift_type << 26)
                    | (rs << 28)
            } else {
                let imm5 = ((raw >> 7) & 0x1F) as u64;
                base | ARM_ALU_RSHIFT
                    | (op << 9)
                    | (s << 13)
                    | (rd << 14)
                    | (rn << 18)
                    | (rm << 22)
                    | (shift_type << 26)
                    | (imm5 << 28)
            }
        }
        0b001 => {
            if (raw & 0x0FB0_F000) == 0x0320_F000 || (raw & 0x0FB0_0000) == 0x0300_0000 {
                return slow; // MSR imm / undefined
            }
            let op = ((raw >> 21) & 0xF) as u64;
            let s = ((raw & (1 << 20)) != 0) as u64;
            let rn = ((raw >> 16) & 0xF) as u64;
            let rd = ((raw >> 12) & 0xF) as u64;
            if rd == 15 || rn == 15 {
                return slow;
            }
            let imm8 = (raw & 0xFF) as u32;
            let rot = ((raw >> 8) & 0xF) as u32;
            let (imm, use_imm_carry, imm_carry) = if rot == 0 {
                (imm8, 0u64, 0u64)
            } else {
                let v = imm8.rotate_right(rot * 2);
                (v, 1u64, ((v >> 31) & 1) as u64)
            };
            base | ARM_ALU_IMM
                | (op << 9)
                | (s << 13)
                | (use_imm_carry << 14)
                | (imm_carry << 15)
                | (rd << 16)
                | (rn << 20)
                | ((imm as u64) << 24)
        }
        0b010 => decode_arm_single(raw, false, base, slow),
        0b011 => {
            if (raw & (1 << 4)) != 0 {
                slow
            } else {
                decode_arm_single(raw, true, base, slow)
            }
        }
        0b101 => {
            let link = ((raw & (1 << 24)) != 0) as u64;
            let v = raw & 0x00FF_FFFF;
            let imm24 = ((v << 8) as i32) >> 8;
            let offset = ((imm24 << 2) as u32) as u64;
            base | ARM_BRANCH | (link << 9) | (offset << 10)
        }
        _ => slow,
    }
}

fn decode_arm_single(raw: u32, reg_offset: bool, base: u64, slow: u64) -> u64 {
    let pre = (raw & (1 << 24)) != 0;
    let up = (raw & (1 << 23)) != 0;
    let byte = (raw & (1 << 22)) != 0;
    let w = (raw & (1 << 21)) != 0;
    let load = (raw & (1 << 20)) != 0;
    let rn = ((raw >> 16) & 0xF) as u8;
    let rd = ((raw >> 12) & 0xF) as u8;
    let writeback = !pre || w;
    if rd == 15 || rn == 15 && writeback {
        return slow;
    }
    if reg_offset {
        let rm = (raw & 0xF) as u8;
        if rn == 15 || rm == 15 {
            return slow;
        }
        base | ARM_SINGLE_REG
            | ((load as u64) << 9)
            | ((byte as u64) << 10)
            | ((pre as u64) << 11)
            | ((up as u64) << 12)
            | ((writeback as u64) << 13)
            | ((rd as u64) << 14)
            | ((rn as u64) << 18)
            | ((rm as u64) << 22)
            | ((((raw >> 5) & 0b11) as u64) << 26)
            | ((((raw >> 7) & 0x1F) as u64) << 28)
    } else if rn == 15 {
        // Pre-indexed, no-writeback literal load/store with PC base.
        base | ARM_SINGLE_PC_IMM
            | ((load as u64) << 9)
            | ((byte as u64) << 10)
            | ((pre as u64) << 11)
            | ((up as u64) << 12)
            | ((rd as u64) << 14)
            | (((raw & 0xFFF) as u64) << 22)
    } else {
        base | ARM_SINGLE_IMM
            | ((load as u64) << 9)
            | ((byte as u64) << 10)
            | ((pre as u64) << 11)
            | ((up as u64) << 12)
            | ((writeback as u64) << 13)
            | ((rd as u64) << 14)
            | ((rn as u64) << 18)
            | (((raw & 0xFFF) as u64) << 22)
    }
}

pub(crate) fn decode_thumb_instr(raw: u16) -> u64 {
    let base = 0xEu64 << OP_COND_SHIFT;
    let slow = OP_SLOW_THUMB | base | ((raw as u64) << 9);
    match raw >> 13 {
        0b000 => {
            if (raw & 0x1800) == 0x1800 {
                let is_imm = ((raw & (1 << 10)) != 0) as u64;
                let is_sub = ((raw & (1 << 9)) != 0) as u64;
                let rhs = ((raw >> 6) & 0x7) as u64;
                let rs = ((raw >> 3) & 0x7) as u64;
                let rd = (raw & 0x7) as u64;
                base | THUMB_ADDSUB
                    | (is_imm << 9)
                    | (is_sub << 10)
                    | (rhs << 11)
                    | (rs << 14)
                    | (rd << 17)
            } else {
                base | THUMB_MOVE_SHIFT
                    | ((((raw >> 11) & 0b11) as u64) << 9)
                    | ((((raw >> 6) & 0x1F) as u64) << 11)
                    | ((((raw >> 3) & 0x7) as u64) << 16)
                    | (((raw & 0x7) as u64) << 19)
            }
        }
        0b001 => {
            base | THUMB_IMMALU
                | ((((raw >> 11) & 0b11) as u64) << 9)
                | ((((raw >> 8) & 0x7) as u64) << 11)
                | (((raw & 0xFF) as u64) << 14)
        }
        0b010 => match (raw >> 10) & 0b111 {
            0b000 => {
                base | THUMB_ALU
                    | ((((raw >> 6) & 0xF) as u64) << 9)
                    | (((raw & 0x7) as u64) << 13)
                    | ((((raw >> 3) & 0x7) as u64) << 16)
            }
            0b001 => {
                let h1 = (raw & (1 << 7)) != 0;
                let h2 = (raw & (1 << 6)) != 0;
                let rs = (((h2 as u16) << 3) | ((raw >> 3) & 0x7)) as u64;
                let rd = (((h1 as u16) << 3) | (raw & 0x7)) as u64;
                if rd == 15 || rs == 15 {
                    return slow;
                }
                base | THUMB_HI_BX
                    | ((((raw >> 8) & 0b11) as u64) << 9)
                    | (((h1 as u64) << 11))
                    | (rs << 12)
                    | (rd << 16)
            }
            0b010 | 0b011 => {
                let imm = ((raw & 0xFF) as u64) << 2;
                base | THUMB_PCREL_LOAD
                    | ((((raw >> 8) & 0x7) as u64) << 9)
                    | (imm << 12)
            }
            _ => {
                let op = ((raw >> 10) & 0b11) as u64;
                let ro = ((raw >> 6) & 0x7) as u64;
                let rb = ((raw >> 3) & 0x7) as u64;
                let rd = (raw & 0x7) as u64;
                if (raw & (1 << 9)) == 0 {
                    base | THUMB_LS_REG | (op << 9) | (rd << 11) | (rb << 14) | (ro << 17)
                } else {
                    base | THUMB_LS_SIGNEXT | (op << 9) | (rd << 11) | (rb << 14) | (ro << 17)
                }
            }
        },
        0b011 => {
            let byte = (raw & (1 << 12)) != 0;
            let offset = (((raw >> 6) & 0x1F) as u64) << if byte { 0 } else { 2 };
            base | THUMB_LS_IMM
                | ((byte as u64) << 9)
                | ((((raw & (1 << 11)) != 0) as u64) << 10)
                | (((raw & 0x7) as u64) << 11)
                | ((((raw >> 3) & 0x7) as u64) << 14)
                | (offset << 17)
        }
        0b100 => {
            if (raw & (1 << 12)) == 0 {
                base | THUMB_LS_HALF_IMM
                    | ((((raw & (1 << 11)) != 0) as u64) << 9)
                    | (((raw & 0x7) as u64) << 10)
                    | ((((raw >> 3) & 0x7) as u64) << 13)
                    | (((((raw >> 6) & 0x1F) as u64) << 1) << 16)
            } else {
                base | THUMB_SP_REL
                    | ((((raw & (1 << 11)) != 0) as u64) << 9)
                    | ((((raw >> 8) & 0x7) as u64) << 10)
                    | (((((raw & 0xFF) as u64) << 2)) << 13)
            }
        }
        0b101 => {
            if (raw & (1 << 12)) == 0 {
                base | THUMB_LOAD_ADDR
                    | ((((raw & (1 << 11)) != 0) as u64) << 9)
                    | ((((raw >> 8) & 0x7) as u64) << 10)
                    | (((((raw & 0xFF) as u64) << 2)) << 13)
            } else if (raw & 0x0F00) == 0x0000 {
                base | THUMB_ADD_SP
                    | ((((raw & (1 << 7)) != 0) as u64) << 9)
                    | (((((raw & 0x7F) as u64) << 2)) << 10)
            } else if (raw & 0x0F00) == 0x0E00 {
                slow // BKPT
            } else if (raw & 0x0600) == 0x0400 {
                base | THUMB_PUSH_POP
                    | ((((raw & (1 << 11)) != 0) as u64) << 9)
                    | ((((raw & (1 << 8)) != 0) as u64) << 10)
                    | (((raw & 0xFF) as u64) << 11)
            } else {
                slow
            }
        }
        0b110 => {
            if (raw & (1 << 12)) == 0 {
                slow // STMIA / LDMIA
            } else {
                let cond = ((raw >> 8) & 0xF) as u64;
                if cond == 0xF || cond == 0xE {
                    slow
                } else {
                    let off = ((((raw & 0xFF) as i8 as i32) << 1) as u32) as u64;
                    (cond << OP_COND_SHIFT) | THUMB_COND_BRANCH | (off << 9)
                }
            }
        }
        _ => {
            let h = ((raw >> 11) & 0b11) as u64;
            match h {
                0b00 => {
                    let off = (((((raw & 0x07FF) as i32) << 21) >> 20) as u32) as u64;
                    base | THUMB_UNCOND_BRANCH | (off << 9)
                }
                _ => {
                    base | THUMB_BRANCH_LINK
                        | (h << 9)
                        | (((raw & 0x07FF) as u64) << 11)
                }
            }
        }
    }
}

impl Cpu {
    /// Record a fast-path translation fault; kept out of line so permission
    /// failure handling never bloats the hot load/store paths.
    #[cold]
    #[inline(never)]
    pub(crate) fn record_data_fault(&mut self, f: crate::bus::TranslationFault) {
        self.cp15.record_fault(f);
        self.data_fault = true;
    }

    #[inline(always)]
    pub(crate) fn fast_read8<const MMU: bool>(
        &mut self,
        bus: &mut impl Bus,
        addr: u32,
        privileged: bool,
    ) -> u8 {
        if MMU {
            match self
                .cp15
                .translate_enabled(bus, addr, AccessType::Read, privileged)
            {
                Ok(pa) => bus.read8(pa),
                Err(f) => {
                    self.record_data_fault(f);
                    0
                }
            }
        } else {
            bus.read8(addr)
        }
    }

    #[inline(always)]
    pub(crate) fn fast_read16<const MMU: bool>(
        &mut self,
        bus: &mut impl Bus,
        addr: u32,
        privileged: bool,
    ) -> u16 {
        if MMU {
            match self
                .cp15
                .translate_enabled(bus, addr, AccessType::Read, privileged)
            {
                Ok(pa) => bus.read16(pa),
                Err(f) => {
                    self.record_data_fault(f);
                    0
                }
            }
        } else {
            bus.read16(addr)
        }
    }

    #[inline(always)]
    pub(crate) fn fast_read32<const MMU: bool>(
        &mut self,
        bus: &mut impl Bus,
        addr: u32,
        privileged: bool,
    ) -> u32 {
        if MMU {
            match self
                .cp15
                .translate_enabled(bus, addr, AccessType::Read, privileged)
            {
                Ok(pa) => bus.read32(pa),
                Err(f) => {
                    self.record_data_fault(f);
                    0
                }
            }
        } else {
            bus.read32(addr)
        }
    }

    #[inline(always)]
    pub(crate) fn fast_write8<const MMU: bool>(
        &mut self,
        bus: &mut impl Bus,
        addr: u32,
        val: u8,
        privileged: bool,
    ) {
        if MMU {
            match self
                .cp15
                .translate_enabled(bus, addr, AccessType::Write, privileged)
            {
                Ok(pa) => bus.write8(pa, val),
                Err(f) => self.record_data_fault(f),
            }
        } else {
            bus.write8(addr, val);
        }
    }

    #[inline(always)]
    pub(crate) fn fast_write16<const MMU: bool>(
        &mut self,
        bus: &mut impl Bus,
        addr: u32,
        val: u16,
        privileged: bool,
    ) {
        if MMU {
            match self
                .cp15
                .translate_enabled(bus, addr, AccessType::Write, privileged)
            {
                Ok(pa) => bus.write16(pa, val),
                Err(f) => self.record_data_fault(f),
            }
        } else {
            bus.write16(addr, val);
        }
    }

    #[inline(always)]
    pub(crate) fn fast_write32<const MMU: bool>(
        &mut self,
        bus: &mut impl Bus,
        addr: u32,
        val: u32,
        privileged: bool,
    ) {
        if MMU {
            match self
                .cp15
                .translate_enabled(bus, addr, AccessType::Write, privileged)
            {
                Ok(pa) => bus.write32(pa, val),
                Err(f) => self.record_data_fault(f),
            }
        } else {
            bus.write32(addr, val);
        }
    }
}

#[inline(always)]
fn arm_alu_apply(
    cpu: &mut Cpu,
    op: u8,
    s: bool,
    rd: usize,
    op1: u32,
    op2: u32,
    shifter_carry: bool,
) {
    let mut write_rd = true;
    let (result, is_arith, carry, overflow) = match op {
        0x0 => (op1 & op2, false, shifter_carry, false),
        0x1 => (op1 ^ op2, false, shifter_carry, false),
        0x2 => {
            let (r, c, v) = sub_with_borrow(op1, op2, true);
            (r, true, c, v)
        }
        0x3 => {
            let (r, c, v) = sub_with_borrow(op2, op1, true);
            (r, true, c, v)
        }
        0x4 => {
            let (r, c, v) = add_with_carry(op1, op2, false);
            (r, true, c, v)
        }
        0x5 => {
            let (r, c, v) = add_with_carry(op1, op2, cpu.cpsr.c());
            (r, true, c, v)
        }
        0x6 => {
            let (r, c, v) = sub_with_borrow(op1, op2, cpu.cpsr.c());
            (r, true, c, v)
        }
        0x7 => {
            let (r, c, v) = sub_with_borrow(op2, op1, cpu.cpsr.c());
            (r, true, c, v)
        }
        0x8 => {
            write_rd = false;
            (op1 & op2, false, shifter_carry, false)
        }
        0x9 => {
            write_rd = false;
            (op1 ^ op2, false, shifter_carry, false)
        }
        0xA => {
            write_rd = false;
            let (r, c, v) = sub_with_borrow(op1, op2, true);
            (r, true, c, v)
        }
        0xB => {
            write_rd = false;
            let (r, c, v) = add_with_carry(op1, op2, false);
            (r, true, c, v)
        }
        0xC => (op1 | op2, false, shifter_carry, false),
        0xD => (op2, false, shifter_carry, false),
        0xE => (op1 & !op2, false, shifter_carry, false),
        _ => (!op2, false, shifter_carry, false),
    };
    if s {
        if is_arith {
            cpu.cpsr.set_nzcv(result, carry, overflow);
        } else {
            cpu.cpsr.set_nzc(result, carry);
        }
    }
    if write_rd {
        cpu.regs[rd & 15] = result;
    }
}

#[inline(always)]
fn arm_single_transfer<const MMU: bool>(
    cpu: &mut Cpu,
    bus: &mut impl Bus,
    load: bool,
    byte: bool,
    pre: bool,
    up: bool,
    writeback: bool,
    rd: usize,
    rn: usize,
    offset: u32,
    privileged: bool,
) -> (u32, bool) {
    let rn = rn & 15;
    let rd = rd & 15;
    let base = cpu.regs[rn];
    let offset_addr = if up {
        base.wrapping_add(offset)
    } else {
        base.wrapping_sub(offset)
    };
    let addr = if pre { offset_addr } else { base };
    if load {
        let val = if byte {
            let v = cpu.fast_read8::<MMU>(bus, addr, privileged) as u32;
            if cpu.data_fault {
                return (0, false);
            }
            v
        } else {
            let raw = cpu.fast_read32::<MMU>(bus, addr & !3, privileged);
            if cpu.data_fault {
                return (0, false);
            }
            raw.rotate_right((addr & 3) * 8)
        };
        if writeback && rn != rd {
            cpu.regs[rn] = offset_addr;
        }
        cpu.regs[rd] = val;
        (3, false)
    } else {
        let val = cpu.regs[rd];
        if byte {
            cpu.fast_write8::<MMU>(bus, addr, val as u8, privileged);
        } else {
            cpu.fast_write32::<MMU>(bus, addr & !3, val, privileged);
        }
        if cpu.data_fault {
            return (0, false);
        }
        if writeback && rn != 15 {
            cpu.regs[rn] = offset_addr;
        }
        (2, false)
    }
}

#[inline(always)]
fn arm_single_pc_transfer<const MMU: bool>(
    cpu: &mut Cpu,
    bus: &mut impl Bus,
    instr_pc: u32,
    load: bool,
    byte: bool,
    up: bool,
    rd: usize,
    offset: u32,
    privileged: bool,
) -> (u32, bool) {
    let base = instr_pc.wrapping_add(8);
    let addr = if up {
        base.wrapping_add(offset)
    } else {
        base.wrapping_sub(offset)
    };
    if load {
        let val = if byte {
            let v = cpu.fast_read8::<MMU>(bus, addr, privileged) as u32;
            if cpu.data_fault {
                return (0, false);
            }
            v
        } else {
            let raw = cpu.fast_read32::<MMU>(bus, addr & !3, privileged);
            if cpu.data_fault {
                return (0, false);
            }
            raw.rotate_right((addr & 3) * 8)
        };
        cpu.regs[rd & 15] = val;
        (3, false)
    } else {
        let val = cpu.regs[rd & 15];
        if byte {
            cpu.fast_write8::<MMU>(bus, addr, val as u8, privileged);
        } else {
            cpu.fast_write32::<MMU>(bus, addr & !3, val, privileged);
        }
        if cpu.data_fault {
            return (0, false);
        }
        (2, false)
    }
}

macro_rules! fld {
    ($op:expr, $sh:expr, $mask:expr) => {
        (($op >> $sh) & $mask) as u32
    };
}
macro_rules! bit {
    ($op:expr, $sh:expr) => {
        ($op & (1u64 << $sh)) != 0
    };
}

#[inline(always)]
pub(crate) fn execute_fast<const MMU: bool>(
    cpu: &mut Cpu,
    bus: &mut impl Bus,
    instr_pc: u32,
    op: u64,
    privileged: bool,
) -> (u32, bool) {
    match op & OP_TAG_MASK {
        ARM_ALU_IMM => {
            let opc = fld!(op, 9, 0xF) as u8;
            let s = bit!(op, 13);
            let rd = fld!(op, 16, 0xF) as usize;
            let rn = fld!(op, 20, 0xF) as usize;
            let imm = (op >> 24) as u32;
            let op1 = cpu.regs[rn];
            let shifter_carry = if bit!(op, 14) {
                bit!(op, 15)
            } else {
                cpu.cpsr.c()
            };
            arm_alu_apply(cpu, opc, s, rd, op1, imm, shifter_carry);
            (1, false)
        }
        ARM_ALU_RSHIFT => {
            let opc = fld!(op, 9, 0xF) as u8;
            let s = bit!(op, 13);
            let rd = fld!(op, 14, 0xF) as usize;
            let rn = fld!(op, 18, 0xF) as usize;
            let rm = fld!(op, 22, 0xF) as usize;
            let shift_type = fld!(op, 26, 0b11) as u32;
            let imm5 = fld!(op, 28, 0x1F) as u8;
            let op1 = cpu.regs[rn];
            let shifted = shift_imm(
                cpu.regs[rm],
                ShiftType::from_bits(shift_type),
                imm5,
                cpu.cpsr.c(),
            );
            arm_alu_apply(cpu, opc, s, rd, op1, shifted.value, shifted.carry);
            (1, false)
        }
        ARM_ALU_REGSHIFT => {
            let opc = fld!(op, 9, 0xF) as u8;
            let s = bit!(op, 13);
            let rd = fld!(op, 14, 0xF) as usize;
            let rn = fld!(op, 18, 0xF) as usize;
            let rm = fld!(op, 22, 0xF) as usize;
            let shift_type = fld!(op, 26, 0b11) as u32;
            let rs = fld!(op, 28, 0xF) as usize;
            let op1 = cpu.regs[rn];
            let shifted = shift_reg(
                cpu.regs[rm],
                ShiftType::from_bits(shift_type),
                cpu.regs[rs],
                cpu.cpsr.c(),
            );
            arm_alu_apply(cpu, opc, s, rd, op1, shifted.value, shifted.carry);
            (2, false)
        }
        ARM_SINGLE_IMM => arm_single_transfer::<MMU>(
            cpu,
            bus,
            bit!(op, 9),
            bit!(op, 10),
            bit!(op, 11),
            bit!(op, 12),
            bit!(op, 13),
            fld!(op, 14, 0xF) as usize,
            fld!(op, 18, 0xF) as usize,
            fld!(op, 22, 0xFFF),
            privileged,
        ),
        ARM_SINGLE_PC_IMM => arm_single_pc_transfer::<MMU>(
            cpu,
            bus,
            instr_pc,
            bit!(op, 9),
            bit!(op, 10),
            bit!(op, 12),
            fld!(op, 14, 0xF) as usize,
            fld!(op, 22, 0xFFF),
            privileged,
        ),
        ARM_SINGLE_REG => {
            let rm = fld!(op, 22, 0xF) as usize;
            let shift_type = fld!(op, 26, 0b11);
            let imm5 = fld!(op, 28, 0x1F) as u8;
            let rm_val = cpu.regs[rm];
            let offset = if shift_type == 0 && imm5 == 0 {
                rm_val
            } else {
                shift_imm(
                    rm_val,
                    ShiftType::from_bits(shift_type),
                    imm5,
                    cpu.cpsr.c(),
                )
                .value
            };
            arm_single_transfer::<MMU>(
                cpu,
                bus,
                bit!(op, 9),
                bit!(op, 10),
                bit!(op, 11),
                bit!(op, 12),
                bit!(op, 13),
                fld!(op, 14, 0xF) as usize,
                fld!(op, 18, 0xF) as usize,
                offset,
                privileged,
            )
        }
        ARM_BRANCH => {
            if bit!(op, 9) {
                cpu.regs[14] = instr_pc.wrapping_add(4);
            }
            let offset = (op >> 10) as u32;
            cpu.regs[15] = instr_pc.wrapping_add(8).wrapping_add(offset) & !3;
            (3, true)
        }
        ARM_BX => {
            let rm = fld!(op, 9, 0xF) as usize;
            let target = cpu.regs[rm];
            cpu.bx_to(target);
            (3, true)
        }
        ARM_MUL => {
            let accumulate = bit!(op, 9);
            let s = bit!(op, 10);
            let rd = fld!(op, 11, 0xF) as usize;
            let rn = fld!(op, 15, 0xF) as usize;
            let rs = fld!(op, 19, 0xF) as usize;
            let rm = fld!(op, 23, 0xF) as usize;
            let mut res = cpu.regs[rm].wrapping_mul(cpu.regs[rs]);
            if accumulate {
                res = res.wrapping_add(cpu.regs[rn]);
            }
            cpu.regs[rd] = res;
            if s {
                cpu.cpsr.set_nz(res);
            }
            (if accumulate { 3 } else { 2 }, false)
        }
        THUMB_MOVE_SHIFT => {
            let shift_type = fld!(op, 9, 0b11);
            let imm5 = fld!(op, 11, 0x1F) as u8;
            let rs = fld!(op, 16, 0x7) as usize;
            let rd = fld!(op, 19, 0x7) as usize;
            let res = shift_imm(
                cpu.regs[rs],
                ShiftType::from_bits(shift_type),
                imm5,
                cpu.cpsr.c(),
            );
            cpu.regs[rd] = res.value;
            cpu.cpsr.set_nzc(res.value, res.carry);
            (1, false)
        }
        THUMB_ADDSUB => {
            let is_imm = bit!(op, 9);
            let is_sub = bit!(op, 10);
            let rhs = fld!(op, 11, 0x7) as usize;
            let rs = fld!(op, 14, 0x7) as usize;
            let rd = fld!(op, 17, 0x7) as usize;
            let lhs = cpu.regs[rs];
            let r = if is_imm {
                rhs as u32
            } else {
                cpu.regs[rhs]
            };
            let (res, c, v) = if is_sub {
                sub_with_borrow(lhs, r, true)
            } else {
                add_with_carry(lhs, r, false)
            };
            cpu.regs[rd] = res;
            cpu.cpsr.set_nzcv(res, c, v);
            (1, false)
        }
        THUMB_IMMALU => {
            let opc = fld!(op, 9, 0x3);
            let rd = fld!(op, 11, 0x7) as usize;
            let imm = fld!(op, 14, 0xFF);
            match opc {
                0 => {
                    cpu.regs[rd] = imm;
                    cpu.cpsr.set_nz(imm);
                }
                1 => {
                    let (res, c, v) = sub_with_borrow(cpu.regs[rd], imm, true);
                    cpu.cpsr.set_nzcv(res, c, v);
                }
                2 => {
                    let (res, c, v) = add_with_carry(cpu.regs[rd], imm, false);
                    cpu.regs[rd] = res;
                    cpu.cpsr.set_nzcv(res, c, v);
                }
                _ => {
                    let (res, c, v) = sub_with_borrow(cpu.regs[rd], imm, true);
                    cpu.regs[rd] = res;
                    cpu.cpsr.set_nzcv(res, c, v);
                }
            }
            (1, false)
        }
        THUMB_ALU => {
            let opc = fld!(op, 9, 0xF);
            let rd = fld!(op, 13, 0x7) as usize;
            let rs = fld!(op, 16, 0x7) as usize;
            let a = cpu.regs[rd];
            let b = cpu.regs[rs];
            match opc {
                0x0 => {
                    let r = a & b;
                    cpu.regs[rd] = r;
                    cpu.cpsr.set_nz(r);
                }
                0x1 => {
                    let r = a ^ b;
                    cpu.regs[rd] = r;
                    cpu.cpsr.set_nz(r);
                }
                0x2 => {
                    let res = shift_reg(a, ShiftType::Lsl, b, cpu.cpsr.c());
                    cpu.regs[rd] = res.value;
                    cpu.cpsr.set_nzc(res.value, res.carry);
                    return (2, false);
                }
                0x3 => {
                    let res = shift_reg(a, ShiftType::Lsr, b, cpu.cpsr.c());
                    cpu.regs[rd] = res.value;
                    cpu.cpsr.set_nzc(res.value, res.carry);
                    return (2, false);
                }
                0x4 => {
                    let res = shift_reg(a, ShiftType::Asr, b, cpu.cpsr.c());
                    cpu.regs[rd] = res.value;
                    cpu.cpsr.set_nzc(res.value, res.carry);
                    return (2, false);
                }
                0x5 => {
                    let (r, c, v) = add_with_carry(a, b, cpu.cpsr.c());
                    cpu.regs[rd] = r;
                    cpu.cpsr.set_nzcv(r, c, v);
                }
                0x6 => {
                    let (r, c, v) = sub_with_borrow(a, b, cpu.cpsr.c());
                    cpu.regs[rd] = r;
                    cpu.cpsr.set_nzcv(r, c, v);
                }
                0x7 => {
                    let res = shift_reg(a, ShiftType::Ror, b, cpu.cpsr.c());
                    cpu.regs[rd] = res.value;
                    cpu.cpsr.set_nzc(res.value, res.carry);
                    return (2, false);
                }
                0x8 => cpu.cpsr.set_nz(a & b),
                0x9 => {
                    let (r, c, v) = sub_with_borrow(0, b, true);
                    cpu.regs[rd] = r;
                    cpu.cpsr.set_nzcv(r, c, v);
                }
                0xA => {
                    let (r, c, v) = sub_with_borrow(a, b, true);
                    cpu.cpsr.set_nzcv(r, c, v);
                }
                0xB => {
                    let (r, c, v) = add_with_carry(a, b, false);
                    cpu.cpsr.set_nzcv(r, c, v);
                }
                0xC => {
                    let r = a | b;
                    cpu.regs[rd] = r;
                    cpu.cpsr.set_nz(r);
                }
                0xD => {
                    let r = a.wrapping_mul(b);
                    cpu.regs[rd] = r;
                    cpu.cpsr.set_nz(r);
                    return (2, false);
                }
                0xE => {
                    let r = a & !b;
                    cpu.regs[rd] = r;
                    cpu.cpsr.set_nz(r);
                }
                _ => {
                    let r = !b;
                    cpu.regs[rd] = r;
                    cpu.cpsr.set_nz(r);
                }
            }
            (1, false)
        }
        THUMB_HI_BX => {
            let opc = fld!(op, 9, 0x3);
            let h1 = bit!(op, 11);
            let rs = fld!(op, 12, 0xF) as usize;
            let rd = fld!(op, 16, 0xF) as usize;
            match opc {
                0 => {
                    let res = cpu.regs[rd].wrapping_add(cpu.regs[rs]);
                    cpu.regs[rd] = res;
                    (1, false)
                }
                1 => {
                    let (res, c, v) = sub_with_borrow(cpu.regs[rd], cpu.regs[rs], true);
                    cpu.cpsr.set_nzcv(res, c, v);
                    (1, false)
                }
                2 => {
                    let val = cpu.regs[rs];
                    cpu.regs[rd] = val;
                    (1, false)
                }
                _ => {
                    let target = cpu.regs[rs];
                    if h1 {
                        cpu.regs[14] = instr_pc.wrapping_add(2) | 1;
                    }
                    cpu.bx_to(target);
                    (3, true)
                }
            }
        }
        THUMB_PCREL_LOAD => {
            let rd = fld!(op, 9, 0x7) as usize;
            let imm = fld!(op, 12, 0x3FF);
            let base = instr_pc.wrapping_add(4) & !3;
            let val = cpu.fast_read32::<MMU>(bus, base.wrapping_add(imm), privileged);
            if cpu.data_fault {
                return (0, false);
            }
            cpu.regs[rd] = val;
            (3, false)
        }
        THUMB_LS_REG => {
            let opc = fld!(op, 9, 0x3);
            let rd = fld!(op, 11, 0x7) as usize;
            let rb = fld!(op, 14, 0x7) as usize;
            let ro = fld!(op, 17, 0x7) as usize;
            let addr = cpu.regs[rb].wrapping_add(cpu.regs[ro]);
            match opc {
                0 => {
                    cpu.fast_write32::<MMU>(bus, addr & !3, cpu.regs[rd], privileged);
                    if cpu.data_fault {
                        return (0, false);
                    }
                    (2, false)
                }
                1 => {
                    cpu.fast_write8::<MMU>(bus, addr, cpu.regs[rd] as u8, privileged);
                    if cpu.data_fault {
                        return (0, false);
                    }
                    (2, false)
                }
                2 => {
                    let raw = cpu.fast_read32::<MMU>(bus, addr & !3, privileged);
                    if cpu.data_fault {
                        return (0, false);
                    }
                    cpu.regs[rd] = raw.rotate_right((addr & 3) * 8);
                    (3, false)
                }
                _ => {
                    let val = cpu.fast_read8::<MMU>(bus, addr, privileged);
                    if cpu.data_fault {
                        return (0, false);
                    }
                    cpu.regs[rd] = val as u32;
                    (3, false)
                }
            }
        }
        THUMB_LS_SIGNEXT => {
            let opc = fld!(op, 9, 0x3);
            let rd = fld!(op, 11, 0x7) as usize;
            let rb = fld!(op, 14, 0x7) as usize;
            let ro = fld!(op, 17, 0x7) as usize;
            let addr = cpu.regs[rb].wrapping_add(cpu.regs[ro]);
            match opc {
                0 => {
                    cpu.fast_write16::<MMU>(bus, addr & !1, cpu.regs[rd] as u16, privileged);
                    if cpu.data_fault {
                        return (0, false);
                    }
                    (2, false)
                }
                1 => {
                    let val = cpu.fast_read8::<MMU>(bus, addr, privileged) as i8 as i32 as u32;
                    if cpu.data_fault {
                        return (0, false);
                    }
                    cpu.regs[rd] = val;
                    (3, false)
                }
                2 => {
                    let raw = cpu.fast_read16::<MMU>(bus, addr & !1, privileged) as u32;
                    if cpu.data_fault {
                        return (0, false);
                    }
                    cpu.regs[rd] = if (addr & 1) != 0 {
                        raw.rotate_right(8)
                    } else {
                        raw
                    };
                    (3, false)
                }
                _ => {
                    let val = if (addr & 1) != 0 {
                        cpu.fast_read8::<MMU>(bus, addr, privileged) as i8 as i32 as u32
                    } else {
                        cpu.fast_read16::<MMU>(bus, addr, privileged) as i16 as i32 as u32
                    };
                    if cpu.data_fault {
                        return (0, false);
                    }
                    cpu.regs[rd] = val;
                    (3, false)
                }
            }
        }
        THUMB_LS_IMM => {
            let byte = bit!(op, 9);
            let load = bit!(op, 10);
            let rd = fld!(op, 11, 0x7) as usize;
            let rb = fld!(op, 14, 0x7) as usize;
            let offset = fld!(op, 17, 0x7F);
            let addr = cpu.regs[rb].wrapping_add(offset);
            match (byte, load) {
                (false, false) => {
                    cpu.fast_write32::<MMU>(bus, addr & !3, cpu.regs[rd], privileged);
                    if cpu.data_fault {
                        return (0, false);
                    }
                    (2, false)
                }
                (false, true) => {
                    let raw = cpu.fast_read32::<MMU>(bus, addr & !3, privileged);
                    if cpu.data_fault {
                        return (0, false);
                    }
                    cpu.regs[rd] = raw.rotate_right((addr & 3) * 8);
                    (3, false)
                }
                (true, false) => {
                    cpu.fast_write8::<MMU>(bus, addr, cpu.regs[rd] as u8, privileged);
                    if cpu.data_fault {
                        return (0, false);
                    }
                    (2, false)
                }
                (true, true) => {
                    let val = cpu.fast_read8::<MMU>(bus, addr, privileged);
                    if cpu.data_fault {
                        return (0, false);
                    }
                    cpu.regs[rd] = val as u32;
                    (3, false)
                }
            }
        }
        THUMB_LS_HALF_IMM => {
            let load = bit!(op, 9);
            let rd = fld!(op, 10, 0x7) as usize;
            let rb = fld!(op, 13, 0x7) as usize;
            let offset = fld!(op, 16, 0x3F);
            let addr = cpu.regs[rb].wrapping_add(offset);
            if load {
                let raw = cpu.fast_read16::<MMU>(bus, addr & !1, privileged) as u32;
                if cpu.data_fault {
                    return (0, false);
                }
                cpu.regs[rd] = if (addr & 1) != 0 {
                    raw.rotate_right(8)
                } else {
                    raw
                };
                (3, false)
            } else {
                cpu.fast_write16::<MMU>(bus, addr & !1, cpu.regs[rd] as u16, privileged);
                if cpu.data_fault {
                    return (0, false);
                }
                (2, false)
            }
        }
        THUMB_SP_REL => {
            let load = bit!(op, 9);
            let rd = fld!(op, 10, 0x7) as usize;
            let offset = fld!(op, 13, 0x3FF);
            let addr = cpu.regs[13].wrapping_add(offset);
            if load {
                let raw = cpu.fast_read32::<MMU>(bus, addr & !3, privileged);
                if cpu.data_fault {
                    return (0, false);
                }
                cpu.regs[rd] = raw.rotate_right((addr & 3) * 8);
                (3, false)
            } else {
                cpu.fast_write32::<MMU>(bus, addr & !3, cpu.regs[rd], privileged);
                if cpu.data_fault {
                    return (0, false);
                }
                (2, false)
            }
        }
        THUMB_LOAD_ADDR => {
            let use_sp = bit!(op, 9);
            let rd = fld!(op, 10, 0x7) as usize;
            let imm = fld!(op, 13, 0x3FF);
            let base = if use_sp {
                cpu.regs[13]
            } else {
                instr_pc.wrapping_add(4) & !3
            };
            cpu.regs[rd] = base.wrapping_add(imm);
            (1, false)
        }
        THUMB_ADD_SP => {
            let neg = bit!(op, 9);
            let imm = fld!(op, 10, 0x1FF);
            cpu.regs[13] = if neg {
                cpu.regs[13].wrapping_sub(imm)
            } else {
                cpu.regs[13].wrapping_add(imm)
            };
            (1, false)
        }
        THUMB_PUSH_POP => {
            let load = bit!(op, 9);
            let pclr = bit!(op, 10);
            let rlist = fld!(op, 11, 0xFF);
            let saved_regs = cpu.regs;
            let saved_cpsr = cpu.cpsr;
            let count = rlist.count_ones() + (pclr as u32);
            if load {
                let mut addr = cpu.regs[13] & !3;
                let mut bits = rlist;
                while bits != 0 {
                    let r = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let val = cpu.fast_read32::<MMU>(bus, addr, privileged);
                    if cpu.data_fault {
                        if MMU {
                            cpu.regs = saved_regs;
                            cpu.cpsr = saved_cpsr;
                        }
                        return (0, false);
                    }
                    cpu.regs[r & 15] = val;
                    addr = addr.wrapping_add(4);
                }
                let mut branched = false;
                if pclr {
                    let target = cpu.fast_read32::<MMU>(bus, addr, privileged);
                    if cpu.data_fault {
                        if MMU {
                            cpu.regs = saved_regs;
                            cpu.cpsr = saved_cpsr;
                        }
                        return (0, false);
                    }
                    cpu.bx_to(target);
                    branched = true;
                }
                cpu.regs[13] = cpu.regs[13].wrapping_add(count * 4);
                (2 + count, branched)
            } else {
                let new_sp = cpu.regs[13].wrapping_sub(count * 4);
                let mut addr = new_sp & !3;
                let mut bits = rlist;
                while bits != 0 {
                    let r = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    cpu.fast_write32::<MMU>(bus, addr, cpu.regs[r & 15], privileged);
                    if cpu.data_fault {
                        if MMU {
                            cpu.regs = saved_regs;
                            cpu.cpsr = saved_cpsr;
                        }
                        return (0, false);
                    }
                    addr = addr.wrapping_add(4);
                }
                if pclr {
                    cpu.fast_write32::<MMU>(bus, addr, cpu.regs[14], privileged);
                    if cpu.data_fault {
                        if MMU {
                            cpu.regs = saved_regs;
                            cpu.cpsr = saved_cpsr;
                        }
                        return (0, false);
                    }
                }
                cpu.regs[13] = new_sp;
                (1 + count, false)
            }
        }
        THUMB_COND_BRANCH => {
            let cond = fld!(op, 5, 0xF);
            if !cpu
                .cpsr
                .cond_passed(Condition::from_bits(cond))
            {
                return (1, false);
            }
            let offset = (op >> 9) as u32;
            cpu.regs[15] = instr_pc.wrapping_add(4).wrapping_add(offset) & !1;
            (3, true)
        }
        THUMB_UNCOND_BRANCH => {
            let offset = (op >> 9) as u32;
            cpu.regs[15] = instr_pc.wrapping_add(4).wrapping_add(offset) & !1;
            (3, true)
        }
        THUMB_BRANCH_LINK => {
            let h = fld!(op, 9, 0x3);
            let low11 = fld!(op, 11, 0x7FF);
            match h {
                0b10 => {
                    let off = (((low11 as i32) << 21) >> 9) as u32;
                    cpu.regs[14] = instr_pc.wrapping_add(4).wrapping_add(off);
                    (1, false)
                }
                0b11 => {
                    let off = low11 << 1;
                    let target = cpu.regs[14].wrapping_add(off) & !1;
                    cpu.regs[14] = instr_pc.wrapping_add(2) | 1;
                    cpu.regs[15] = target;
                    (3, true)
                }
                _ => {
                    let off = low11 << 1;
                    let target = cpu.regs[14].wrapping_add(off) & !3;
                    cpu.regs[14] = instr_pc.wrapping_add(2) | 1;
                    cpu.cpsr.set_t(false);
                    cpu.regs[15] = target;
                    (3, true)
                }
            }
        }
        _ => unreachable!(),
    }
}


// ---------------------------------------------------------------------------
// Basic-block cache: straight-line runs of decoded fast operations executed
// without per-instruction instruction-cache lookup/dispatch bookkeeping.
// ---------------------------------------------------------------------------
pub(crate) const MAX_BLOCK_OPS: usize = 32;
const BLOCK_CACHE_SIZE: usize = 1024;
const BLOCK_POOL_CAP: usize = 32768;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockEntry {
    pub tag: u64,
    pub offset: u32,
    pub len: u16,
}

impl BlockEntry {
    const EMPTY: Self = Self { tag: 0, offset: 0, len: 0 };
}

#[derive(Clone, Debug)]
pub(crate) struct BlockCache {
    entries: Box<[BlockEntry; BLOCK_CACHE_SIZE]>,
    pool: Vec<u64>,
}

impl BlockCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: Box::new([BlockEntry::EMPTY; BLOCK_CACHE_SIZE]),
            pool: Vec::with_capacity(BLOCK_POOL_CAP),
        }
    }

    #[inline(always)]
    pub(crate) fn index(key: u32) -> usize {
        (key.wrapping_mul(0x9E37_79B1) >> (32 - 10)) as usize & (BLOCK_CACHE_SIZE - 1)
    }

    #[inline(always)]
    pub(crate) fn lookup(&self, idx: usize, tag: u64) -> Option<(u32, usize)> {
        let e = &self.entries[idx];
        if e.tag == tag && e.len != 0 {
            Some((e.offset, e.len as usize))
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) fn slice(&self, offset: u32, len: usize) -> &[u64] {
        let start = offset as usize;
        &self.pool[start..start + len]
    }

    pub(crate) fn store(&mut self, idx: usize, tag: u64, ops: &[u64]) -> (u32, usize) {
        let len = ops.len();
        if self.pool.len() + len > BLOCK_POOL_CAP {
            self.entries.fill(BlockEntry::EMPTY);
            self.pool.clear();
        }
        let offset = self.pool.len() as u32;
        self.pool.extend_from_slice(ops);
        self.entries[idx] = BlockEntry { tag, offset, len: len as u16 };
        (offset, len)
    }

    pub(crate) fn reset(&mut self) {
        self.entries.fill(BlockEntry::EMPTY);
        self.pool.clear();
    }
}

/// True if a fast decoded op unconditionally ends a straight-line block.
#[inline(always)]
pub(crate) fn block_terminator(thumb: bool, op: u64) -> bool {
    let tag = op & OP_TAG_MASK;
    if thumb {
        match tag {
            THUMB_UNCOND_BRANCH => true,
            THUMB_BRANCH_LINK => ((op >> 9) & 0b11) != 0b10,
            THUMB_HI_BX => ((op >> 9) & 0b11) == 0b11,
            _ => false,
        }
    } else {
        match tag {
            ARM_BX => true,
            ARM_BRANCH => ((op >> OP_COND_SHIFT) & 0xF) == 0xE,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_cache_index_uses_full_table_range() {
        let mut saw_upper = false;
        let mut saw_lower = false;
        for pc in (0x0400_0000u32..0x0401_0000).step_by(4) {
            let idx = BlockCache::index(pc);
            assert!(idx < BLOCK_CACHE_SIZE);
            if idx >= BLOCK_CACHE_SIZE / 2 {
                saw_upper = true;
            } else {
                saw_lower = true;
            }
        }
        assert!(saw_lower && saw_upper, "BlockCache::index must cover slots 512..1023");
    }
}
