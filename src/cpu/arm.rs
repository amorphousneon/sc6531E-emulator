//! ARMv4T + ARMv5TE 32-bit instruction decoder and executor.

use crate::bus::Bus;
use crate::cpu::barrel::{ShiftType, decode_imm12, shift_imm, shift_reg};
use crate::cpu::cpsr::{Condition, Cpsr};
use crate::cpu::{Cpu, Exception, add_with_carry, sub_with_borrow};

/// Execute a single 32-bit ARM instruction fetched at `instr_pc`.
///
/// On entry, `cpu.regs[15]` equals `instr_pc + 8`.
/// Returns `(cycles, branched)`.
pub fn execute(cpu: &mut Cpu, bus: &mut impl Bus, instr_pc: u32, instr: u32) -> (u32, bool) {
    let cond_bits = instr >> 28;

    // ARMv5TE unconditional instruction space (cond == 0b1111).
    if cond_bits == 0xF {
        return exec_unconditional(cpu, instr_pc, instr);
    }

    if !cpu.cpsr.cond_passed(Condition::from_bits(cond_bits)) {
        return (1, false);
    }

    match (instr >> 25) & 0b111 {
        0b000 => exec_group_000(cpu, bus, instr_pc, instr),
        0b001 => exec_group_001(cpu, instr_pc, instr),
        0b010 => exec_single_data_transfer(cpu, bus, instr_pc, instr, false),
        0b011 => {
            if (instr & (1 << 4)) != 0 {
                // Undefined / media instruction space on ARM926EJ-S.
                cpu.raise_exception(Exception::Undefined, instr_pc);
                (3, true)
            } else {
                exec_single_data_transfer(cpu, bus, instr_pc, instr, true)
            }
        }
        0b100 => exec_block_data_transfer(cpu, bus, instr_pc, instr),
        0b101 => exec_branch(cpu, instr_pc, instr),
        0b110 => crate::cpu::vfp::exec_group_110(cpu, bus, instr_pc, instr),
        _ => exec_group_111(cpu, instr_pc, instr),
    }
}

/// ARMv5TE unconditional encodings (`instr[31:28] == 0b1111`).
fn exec_unconditional(cpu: &mut Cpu, instr_pc: u32, instr: u32) -> (u32, bool) {
    if (instr & 0xFE00_0000) == 0xFA00_0000 {
        // BLX <label> — switches to Thumb state.
        let h = (instr >> 24) & 1;
        let imm24 = sign_extend_24(instr & 0x00FF_FFFF);
        let offset = (imm24 << 2).wrapping_add((h as i32) << 1) as u32;
        cpu.regs[14] = instr_pc.wrapping_add(4);
        cpu.cpsr.set_t(true);
        cpu.regs[15] = instr_pc.wrapping_add(8).wrapping_add(offset) & !1;
        (3, true)
    } else if (instr & 0xFD70_F000) == 0xF550_F000 || (instr & 0xFD70_F010) == 0xF750_F000 {
        // PLD (cache preload hint) — architectural no-op.
        (1, false)
    } else {
        // Other unconditional encodings (CPS/SETEND/CDP2/etc.) are no-ops or undef.
        cpu.raise_exception(Exception::Undefined, instr_pc);
        (3, true)
    }
}

fn exec_group_000(cpu: &mut Cpu, bus: &mut impl Bus, instr_pc: u32, instr: u32) -> (u32, bool) {
    let bit4 = (instr & (1 << 4)) != 0;
    let bit7 = (instr & (1 << 7)) != 0;

    // Miscellaneous instructions: bits[27:23] == 0b00010, bit20 == 0, and !(bit7 && bit4).
    if (instr & 0x0F90_0000) == 0x0100_0000 && !(bit7 && bit4) {
        return exec_misc(cpu, instr_pc, instr);
    }

    // Multiply, Swap, Halfword/Signed/Doubleword Load-Store (bit7 == 1 && bit4 == 1).
    if bit7 && bit4 {
        let sh = (instr >> 5) & 0b11;
        if sh == 0b00 {
            if (instr & 0x0FB0_0FF0) == 0x0100_0090 {
                return exec_swap(cpu, bus, instr);
            } else if (instr & 0x0FC0_00F0) == 0x0000_0090 {
                return exec_mul_mla(cpu, instr);
            } else if (instr & 0x0F80_00F0) == 0x0080_0090 {
                return exec_mul_long(cpu, instr);
            }
            cpu.raise_exception(Exception::Undefined, instr_pc);
            return (3, true);
        }
        return exec_extra_load_store(cpu, bus, instr_pc, instr);
    }

    // Data processing (register operand, immediate or register shift).
    exec_data_proc_reg(cpu, instr_pc, instr)
}

fn exec_group_001(cpu: &mut Cpu, instr_pc: u32, instr: u32) -> (u32, bool) {
    // MSR CPSR/SPSR_<fields>, #imm
    if (instr & 0x0FB0_F000) == 0x0320_F000 {
        let imm8 = (instr & 0xFF) as u8;
        let rot = ((instr >> 8) & 0xF) as u8;
        let val = decode_imm12(imm8, rot, cpu.cpsr.c()).value;
        write_psr(cpu, instr, val);
        return (1, false);
    }
    if (instr & 0x0FB0_0000) == 0x0300_0000 {
        cpu.raise_exception(Exception::Undefined, instr_pc);
        return (3, true);
    }
    exec_data_proc_imm(cpu, instr)
}

fn exec_misc(cpu: &mut Cpu, instr_pc: u32, instr: u32) -> (u32, bool) {
    let op_hi = (instr >> 21) & 0b11;
    let op_lo = (instr >> 4) & 0xF;

    match op_lo {
        0b0000 => {
            if (op_hi & 1) == 0 {
                // MRS Rd, CPSR/SPSR
                let r = (instr & (1 << 22)) != 0;
                let rd = ((instr >> 12) & 0xF) as usize;
                let val = if r {
                    cpu.spsr().unwrap_or(cpu.cpsr).raw()
                } else {
                    cpu.cpsr.raw()
                };
                if rd == 15 {
                    cpu.write_pc_aligned(val);
                    return (1, true);
                }
                cpu.regs[rd] = val;
                (1, false)
            } else {
                // MSR CPSR/SPSR_<fields>, Rm
                let rm = (instr & 0xF) as usize;
                let val = cpu.regs[rm];
                write_psr(cpu, instr, val);
                (1, false)
            }
        }
        0b0001 => {
            if op_hi == 0b01 {
                // BX Rm
                let rm = (instr & 0xF) as usize;
                let target = cpu.regs[rm];
                cpu.bx_to(target);
                (3, true)
            } else if op_hi == 0b11 {
                // CLZ Rd, Rm (ARMv5TE)
                let rd = ((instr >> 12) & 0xF) as usize;
                let rm = (instr & 0xF) as usize;
                cpu.regs[rd] = cpu.regs[rm].leading_zeros();
                (1, false)
            } else {
                cpu.raise_exception(Exception::Undefined, instr_pc);
                (3, true)
            }
        }
        0b0010 => {
            if op_hi == 0b01 {
                // BXJ Rm — Jazelle not implemented; falls back to BX Rm per spec.
                let rm = (instr & 0xF) as usize;
                let target = cpu.regs[rm];
                cpu.bx_to(target);
                (3, true)
            } else {
                cpu.raise_exception(Exception::Undefined, instr_pc);
                (3, true)
            }
        }
        0b0011 => {
            if op_hi == 0b01 {
                // BLX Rm (ARMv5TE)
                let rm = (instr & 0xF) as usize;
                let target = cpu.regs[rm];
                cpu.regs[14] = instr_pc.wrapping_add(4);
                cpu.bx_to(target);
                (3, true)
            } else {
                cpu.raise_exception(Exception::Undefined, instr_pc);
                (3, true)
            }
        }
        0b0101 => {
            // ARMv5TE saturating arithmetic: QADD, QSUB, QDADD, QDSUB.
            let rn = cpu.regs[((instr >> 16) & 0xF) as usize] as i32;
            let rd = ((instr >> 12) & 0xF) as usize;
            let rm = cpu.regs[(instr & 0xF) as usize] as i32;
            let res = match op_hi {
                0b00 => sat_add(cpu, rm, rn),
                0b01 => sat_sub(cpu, rm, rn),
                0b10 => {
                    let doubled = sat_add(cpu, rn, rn);
                    sat_add(cpu, rm, doubled)
                }
                _ => {
                    let doubled = sat_add(cpu, rn, rn);
                    sat_sub(cpu, rm, doubled)
                }
            };
            cpu.regs[rd] = res as u32;
            (1, false)
        }
        0b0111 => {
            if op_hi == 0b01 {
                // BKPT imm16
                cpu.raise_exception(Exception::PrefetchAbort, instr_pc);
                (3, true)
            } else {
                cpu.raise_exception(Exception::Undefined, instr_pc);
                (3, true)
            }
        }
        // ARMv5TE signed halfword DSP multiplies: bit7 == 1, bit4 == 0.
        0b1000 | 0b1010 | 0b1100 | 0b1110 => exec_dsp_mul(cpu, instr),
        _ => {
            cpu.raise_exception(Exception::Undefined, instr_pc);
            (3, true)
        }
    }
}

#[inline]
fn sat_add(cpu: &mut Cpu, a: i32, b: i32) -> i32 {
    let wide = (a as i64) + (b as i64);
    if wide > i32::MAX as i64 {
        cpu.cpsr.set_q(true);
        i32::MAX
    } else if wide < i32::MIN as i64 {
        cpu.cpsr.set_q(true);
        i32::MIN
    } else {
        wide as i32
    }
}

#[inline]
fn sat_sub(cpu: &mut Cpu, a: i32, b: i32) -> i32 {
    let wide = (a as i64) - (b as i64);
    if wide > i32::MAX as i64 {
        cpu.cpsr.set_q(true);
        i32::MAX
    } else if wide < i32::MIN as i64 {
        cpu.cpsr.set_q(true);
        i32::MIN
    } else {
        wide as i32
    }
}

#[inline]
fn half_signed(val: u32, top: bool) -> i64 {
    let h = if top {
        (val >> 16) as i16
    } else {
        val as i16
    };
    h as i64
}

fn exec_dsp_mul(cpu: &mut Cpu, instr: u32) -> (u32, bool) {
    let op = (instr >> 21) & 0b11;
    let rd = ((instr >> 16) & 0xF) as usize;
    let rn_idx = ((instr >> 12) & 0xF) as usize;
    let rs = cpu.regs[((instr >> 8) & 0xF) as usize];
    let rm = cpu.regs[(instr & 0xF) as usize];
    let x_top = (instr & (1 << 5)) != 0;
    let y_top = (instr & (1 << 6)) != 0;

    match op {
        0b00 => {
            // SMLAxy Rd, Rm, Rs, Rn
            let prod = (half_signed(rm, x_top) * half_signed(rs, y_top)) as i32;
            let acc = cpu.regs[rn_idx] as i32;
            let (res, overflow) = prod.overflowing_add(acc);
            if overflow {
                cpu.cpsr.set_q(true);
            }
            cpu.regs[rd] = res as u32;
            (1, false)
        }
        0b01 => {
            // SMLAWy (x_top == false) / SMULWy (x_top == true)
            let prod = ((rm as i32 as i64) * half_signed(rs, y_top)) >> 16;
            let prod32 = prod as i32;
            if x_top {
                cpu.regs[rd] = prod32 as u32;
            } else {
                let acc = cpu.regs[rn_idx] as i32;
                let (res, overflow) = prod32.overflowing_add(acc);
                if overflow {
                    cpu.cpsr.set_q(true);
                }
                cpu.regs[rd] = res as u32;
            }
            (1, false)
        }
        0b10 => {
            // SMLALxy RdLo, RdHi, Rm, Rs
            let prod = half_signed(rm, x_top) * half_signed(rs, y_top);
            let acc = ((cpu.regs[rd] as u64) << 32) | (cpu.regs[rn_idx] as u64);
            let res = (acc as i64).wrapping_add(prod) as u64;
            cpu.regs[rn_idx] = res as u32;
            cpu.regs[rd] = (res >> 32) as u32;
            (2, false)
        }
        _ => {
            // SMULxy Rd, Rm, Rs
            let prod = half_signed(rm, x_top) * half_signed(rs, y_top);
            cpu.regs[rd] = prod as u32;
            (1, false)
        }
    }
}

fn write_psr(cpu: &mut Cpu, instr: u32, val: u32) {
    let r = (instr & (1 << 22)) != 0;
    let field_mask = (instr >> 16) & 0xF;
    let mut byte_mask = 0u32;
    if (field_mask & 0b0001) != 0 {
        byte_mask |= 0x0000_00FF;
    }
    if (field_mask & 0b0010) != 0 {
        byte_mask |= 0x0000_FF00;
    }
    if (field_mask & 0b0100) != 0 {
        byte_mask |= 0x00FF_0000;
    }
    if (field_mask & 0b1000) != 0 {
        byte_mask |= 0xFF00_0000;
    }

    const USER_MASK: u32 = 0xF800_0000;
    const PRIV_MASK: u32 = 0x0000_00DF; // I, F, M (MSR cannot alter T in CPSR)
    const STATE_MASK: u32 = 0x0000_0020; // T bit (writable only in SPSR)

    if r {
        if let Some(spsr) = cpu.spsr() {
            let mask = byte_mask & (USER_MASK | PRIV_MASK | STATE_MASK);
            cpu.set_spsr(Cpsr((spsr.raw() & !mask) | (val & mask)));
        }
    } else {
        let allowed = if cpu.mode().is_privileged() {
            USER_MASK | PRIV_MASK
        } else {
            USER_MASK
        };
        let mask = byte_mask & allowed;
        let updated = (cpu.cpsr.raw() & !mask) | (val & mask);
        cpu.set_cpsr(Cpsr(updated));
    }
}

fn exec_data_proc_imm(cpu: &mut Cpu, instr: u32) -> (u32, bool) {
    let opcode = (instr >> 21) & 0xF;
    let s = (instr & (1 << 20)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;
    let imm8 = (instr & 0xFF) as u8;
    let rot = ((instr >> 8) & 0xF) as u8;

    let op1 = cpu.regs[rn];
    let shift = decode_imm12(imm8, rot, cpu.cpsr.c());
    let branched = apply_data_proc(cpu, opcode, s, rd, op1, shift.value, shift.carry);
    (if branched { 3 } else { 1 }, branched)
}

fn exec_data_proc_reg(cpu: &mut Cpu, instr_pc: u32, instr: u32) -> (u32, bool) {
    let opcode = (instr >> 21) & 0xF;
    let s = (instr & (1 << 20)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;
    let rm = (instr & 0xF) as usize;
    let shift_type = ShiftType::from_bits((instr >> 5) & 0b11);
    let reg_shift = (instr & (1 << 4)) != 0;

    let (op1, shift, extra_cyc) = if reg_shift {
        let rs = ((instr >> 8) & 0xF) as usize;
        // On ARM7TDMI/ARM926EJ-S, register shifts advance PC by an extra +4 (instr_pc + 12).
        let pc12 = instr_pc.wrapping_add(12);
        let r1 = if rn == 15 { pc12 } else { cpu.regs[rn] };
        let r2 = if rm == 15 { pc12 } else { cpu.regs[rm] };
        let rs_val = cpu.regs[rs];
        (r1, shift_reg(r2, shift_type, rs_val, cpu.cpsr.c()), 1)
    } else {
        let imm5 = ((instr >> 7) & 0x1F) as u8;
        let r1 = cpu.regs[rn];
        let r2 = cpu.regs[rm];
        (r1, shift_imm(r2, shift_type, imm5, cpu.cpsr.c()), 0)
    };

    let branched = apply_data_proc(cpu, opcode, s, rd, op1, shift.value, shift.carry);
    (if branched { 3 + extra_cyc } else { 1 + extra_cyc }, branched)
}

fn apply_data_proc(
    cpu: &mut Cpu,
    opcode: u32,
    s: bool,
    rd: usize,
    op1: u32,
    op2: u32,
    shifter_carry: bool,
) -> bool {
    let mut write_rd = true;
    let (result, is_arith, carry, overflow) = match opcode {
        0x0 => (op1 & op2, false, shifter_carry, false), // AND
        0x1 => (op1 ^ op2, false, shifter_carry, false), // EOR
        0x2 => {
            // SUB
            let (r, c, v) = sub_with_borrow(op1, op2, true);
            (r, true, c, v)
        }
        0x3 => {
            // RSB
            let (r, c, v) = sub_with_borrow(op2, op1, true);
            (r, true, c, v)
        }
        0x4 => {
            // ADD
            let (r, c, v) = add_with_carry(op1, op2, false);
            (r, true, c, v)
        }
        0x5 => {
            // ADC
            let (r, c, v) = add_with_carry(op1, op2, cpu.cpsr.c());
            (r, true, c, v)
        }
        0x6 => {
            // SBC
            let (r, c, v) = sub_with_borrow(op1, op2, cpu.cpsr.c());
            (r, true, c, v)
        }
        0x7 => {
            // RSC
            let (r, c, v) = sub_with_borrow(op2, op1, cpu.cpsr.c());
            (r, true, c, v)
        }
        0x8 => {
            // TST
            write_rd = false;
            (op1 & op2, false, shifter_carry, false)
        }
        0x9 => {
            // TEQ
            write_rd = false;
            (op1 ^ op2, false, shifter_carry, false)
        }
        0xA => {
            // CMP
            write_rd = false;
            let (r, c, v) = sub_with_borrow(op1, op2, true);
            (r, true, c, v)
        }
        0xB => {
            // CMN
            write_rd = false;
            let (r, c, v) = add_with_carry(op1, op2, false);
            (r, true, c, v)
        }
        0xC => (op1 | op2, false, shifter_carry, false), // ORR
        0xD => (op2, false, shifter_carry, false),       // MOV
        0xE => (op1 & !op2, false, shifter_carry, false), // BIC
        _ => (!op2, false, shifter_carry, false),        // MVN
    };

    if write_rd && rd == 15 {
        if s && let Some(spsr) = cpu.spsr() {
            cpu.set_cpsr(spsr);
        }
        cpu.write_pc_aligned(result);
        return true;
    }

    if s {
        if is_arith {
            cpu.cpsr.set_nzcv(result, carry, overflow);
        } else {
            cpu.cpsr.set_nzc(result, carry);
        }
    }

    if write_rd {
        cpu.regs[rd] = result;
    }
    false
}

fn exec_mul_mla(cpu: &mut Cpu, instr: u32) -> (u32, bool) {
    let accumulate = (instr & (1 << 21)) != 0;
    let s = (instr & (1 << 20)) != 0;
    let rd = ((instr >> 16) & 0xF) as usize;
    let rn = ((instr >> 12) & 0xF) as usize;
    let rs = ((instr >> 8) & 0xF) as usize;
    let rm = (instr & 0xF) as usize;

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

fn exec_mul_long(cpu: &mut Cpu, instr: u32) -> (u32, bool) {
    let signed = (instr & (1 << 22)) != 0;
    let accumulate = (instr & (1 << 21)) != 0;
    let s = (instr & (1 << 20)) != 0;
    let rd_hi = ((instr >> 16) & 0xF) as usize;
    let rd_lo = ((instr >> 12) & 0xF) as usize;
    let rs = ((instr >> 8) & 0xF) as usize;
    let rm = (instr & 0xF) as usize;

    let mut res = if signed {
        ((cpu.regs[rm] as i32 as i64).wrapping_mul(cpu.regs[rs] as i32 as i64)) as u64
    } else {
        (cpu.regs[rm] as u64).wrapping_mul(cpu.regs[rs] as u64)
    };
    if accumulate {
        let acc = ((cpu.regs[rd_hi] as u64) << 32) | (cpu.regs[rd_lo] as u64);
        res = res.wrapping_add(acc);
    }

    let lo = res as u32;
    let hi = (res >> 32) as u32;
    cpu.regs[rd_lo] = lo;
    cpu.regs[rd_hi] = hi;
    if s {
        cpu.cpsr.set_n((hi & 0x8000_0000) != 0);
        cpu.cpsr.set_z(res == 0);
    }
    (if accumulate { 4 } else { 3 }, false)
}

fn exec_swap(cpu: &mut Cpu, bus: &mut impl Bus, instr: u32) -> (u32, bool) {
    let byte = (instr & (1 << 22)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;
    let rm = (instr & 0xF) as usize;

    let addr = cpu.regs[rn];
    if byte {
        let old = bus.read8(addr) as u32;
        bus.write8(addr, cpu.regs[rm] as u8);
        cpu.regs[rd] = old;
    } else {
        // SWP rotates unaligned word reads just like LDR.
        let old = bus.read32(addr & !3).rotate_right((addr & 3) * 8);
        bus.write32(addr & !3, cpu.regs[rm]);
        cpu.regs[rd] = old;
    }
    (4, false)
}

fn exec_single_data_transfer(
    cpu: &mut Cpu,
    bus: &mut impl Bus,
    instr_pc: u32,
    instr: u32,
    reg_offset: bool,
) -> (u32, bool) {
    let p = (instr & (1 << 24)) != 0;
    let u = (instr & (1 << 23)) != 0;
    let b = (instr & (1 << 22)) != 0;
    let w = (instr & (1 << 21)) != 0;
    let l = (instr & (1 << 20)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;

    let offset = if reg_offset {
        let rm = (instr & 0xF) as usize;
        let shift_type = ShiftType::from_bits((instr >> 5) & 0b11);
        let imm5 = ((instr >> 7) & 0x1F) as u8;
        shift_imm(cpu.regs[rm], shift_type, imm5, cpu.cpsr.c()).value
    } else {
        instr & 0xFFF
    };

    let base = cpu.regs[rn];
    let offset_addr = if u {
        base.wrapping_add(offset)
    } else {
        base.wrapping_sub(offset)
    };
    let addr = if p { offset_addr } else { base };
    let writeback = !p || w;

    // `LDRT`/`STRT` (`!p && w`) force User-bank access conceptually; on flat bus we
    // perform the transfer normally with writeback.
    if l {
        let val = if b {
            bus.read8(addr) as u32
        } else {
            // ARMv5 unaligned LDR right-rotation by (addr & 3) * 8.
            let raw = bus.read32(addr & !3);
            if rd == 15 {
                // ARMv5 interworking LDR pc does not rotate.
                raw
            } else {
                raw.rotate_right((addr & 3) * 8)
            }
        };
        if writeback && rn != rd {
            cpu.regs[rn] = offset_addr;
        }
        if rd == 15 {
            if !b {
                cpu.bx_to(val);
            } else {
                cpu.write_pc_aligned(val);
            }
            return (5, true);
        }
        cpu.regs[rd] = val;
        (3, false)
    } else {
        // STR/STRB storing r15 writes instr_pc + 12 on ARM7TDMI/ARM926EJ-S.
        let val = if rd == 15 {
            instr_pc.wrapping_add(12)
        } else {
            cpu.regs[rd]
        };
        if b {
            bus.write8(addr, val as u8);
        } else {
            bus.write32(addr & !3, val);
        }
        if writeback && rn != 15 {
            cpu.regs[rn] = offset_addr;
        }
        (2, false)
    }
}

fn exec_extra_load_store(
    cpu: &mut Cpu,
    bus: &mut impl Bus,
    instr_pc: u32,
    instr: u32,
) -> (u32, bool) {
    let p = (instr & (1 << 24)) != 0;
    let u = (instr & (1 << 23)) != 0;
    let imm_flag = (instr & (1 << 22)) != 0;
    let w = (instr & (1 << 21)) != 0;
    let l = (instr & (1 << 20)) != 0;
    let s = (instr & (1 << 6)) != 0;
    let h = (instr & (1 << 5)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;

    let offset = if imm_flag {
        ((instr >> 4) & 0xF0) | (instr & 0xF)
    } else {
        cpu.regs[(instr & 0xF) as usize]
    };

    let base = cpu.regs[rn];
    let offset_addr = if u {
        base.wrapping_add(offset)
    } else {
        base.wrapping_sub(offset)
    };
    let addr = if p { offset_addr } else { base };
    let writeback = !p || w;

    match (l, s, h) {
        // STRH
        (false, false, true) => {
            let val = if rd == 15 {
                instr_pc.wrapping_add(12)
            } else {
                cpu.regs[rd]
            };
            bus.write16(addr & !1, val as u16);
            if writeback && rn != 15 {
                cpu.regs[rn] = offset_addr;
            }
            (2, false)
        }
        // LDRD (ARMv5TE)
        (false, true, false) => {
            if (rd & 1) != 0 || rd == 14 {
                cpu.raise_exception(Exception::Undefined, instr_pc);
                return (3, true);
            }
            let lo = bus.read32(addr & !3);
            let hi = bus.read32((addr & !3).wrapping_add(4));
            cpu.regs[rd] = lo;
            cpu.regs[rd + 1] = hi;
            if writeback && rn != rd && rn != rd + 1 {
                cpu.regs[rn] = offset_addr;
            }
            (4, false)
        }
        // STRD (ARMv5TE)
        (false, true, true) => {
            if (rd & 1) != 0 || rd == 14 {
                cpu.raise_exception(Exception::Undefined, instr_pc);
                return (3, true);
            }
            let lo = cpu.regs[rd];
            let hi = cpu.regs[rd + 1];
            bus.write32(addr & !3, lo);
            bus.write32((addr & !3).wrapping_add(4), hi);
            if writeback && rn != 15 {
                cpu.regs[rn] = offset_addr;
            }
            (3, false)
        }
        // LDRH
        (true, false, true) => {
            let raw = bus.read16(addr & !1) as u32;
            let val = if (addr & 1) != 0 {
                raw.rotate_right(8)
            } else {
                raw
            };
            if writeback && rn != rd {
                cpu.regs[rn] = offset_addr;
            }
            if rd == 15 {
                cpu.write_pc_aligned(val);
                return (5, true);
            }
            cpu.regs[rd] = val;
            (3, false)
        }
        // LDRSB
        (true, true, false) => {
            let val = bus.read8(addr) as i8 as i32 as u32;
            if writeback && rn != rd {
                cpu.regs[rn] = offset_addr;
            }
            if rd == 15 {
                cpu.write_pc_aligned(val);
                return (5, true);
            }
            cpu.regs[rd] = val;
            (3, false)
        }
        // LDRSH
        (true, true, true) => {
            let val = if (addr & 1) != 0 {
                bus.read8(addr) as i8 as i32 as u32
            } else {
                bus.read16(addr) as i16 as i32 as u32
            };
            if writeback && rn != rd {
                cpu.regs[rn] = offset_addr;
            }
            if rd == 15 {
                cpu.write_pc_aligned(val);
                return (5, true);
            }
            cpu.regs[rd] = val;
            (3, false)
        }
        _ => {
            cpu.raise_exception(Exception::Undefined, instr_pc);
            (3, true)
        }
    }
}

fn exec_block_data_transfer(
    cpu: &mut Cpu,
    bus: &mut impl Bus,
    instr_pc: u32,
    instr: u32,
) -> (u32, bool) {
    let p = (instr & (1 << 24)) != 0;
    let u = (instr & (1 << 23)) != 0;
    let s = (instr & (1 << 22)) != 0;
    let w = (instr & (1 << 21)) != 0;
    let l = (instr & (1 << 20)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let reg_list = (instr & 0xFFFF) as u16;

    let base = cpu.regs[rn];
    let empty_list = reg_list == 0;
    let count = if empty_list {
        16u32
    } else {
        reg_list.count_ones()
    };

    let (start_addr, final_base) = match (p, u) {
        (false, false) => {
            // DA
            let end = base.wrapping_sub(count * 4);
            (end.wrapping_add(4), end)
        }
        (false, true) => {
            // IA
            (base, base.wrapping_add(count * 4))
        }
        (true, false) => {
            // DB
            let end = base.wrapping_sub(count * 4);
            (end, end)
        }
        (true, true) => {
            // IB
            (base.wrapping_add(4), base.wrapping_add(count * 4))
        }
    };

    let loads_pc = (reg_list & (1 << 15)) != 0 || empty_list;
    let rn_in_list = (reg_list & (1 << rn)) != 0;
    let effective_list = if empty_list { 1u16 << 15 } else { reg_list };

    let mut addr = start_addr & !3;
    let mut branched = false;

    if l {
        let user_bank = s && !loads_pc;
        let mut new_pc = 0u32;
        for r in 0..16 {
            if (effective_list & (1 << r)) == 0 {
                continue;
            }
            let val = bus.read32(addr);
            addr = addr.wrapping_add(4);
            if r == 15 {
                new_pc = val;
            } else if user_bank {
                cpu.write_user_reg(r, val);
            } else {
                cpu.regs[r] = val;
            }
        }
        // ARMv5TE writeback rule: skip writeback if Rn is in reg_list (loaded value wins).
        if w && !rn_in_list {
            cpu.regs[rn] = final_base;
        }
        if loads_pc {
            if s {
                if let Some(spsr) = cpu.spsr() {
                    cpu.set_cpsr(spsr);
                }
                cpu.write_pc_aligned(new_pc);
            } else {
                // ARMv5TE interworking on LDM {..., pc}.
                cpu.bx_to(new_pc);
            }
            branched = true;
        }
        (2 + count, branched)
    } else {
        let user_bank = s;
        let lowest_reg = effective_list.trailing_zeros() as usize;
        let mut wrote_back_early = false;
        for r in 0..16 {
            if (effective_list & (1 << r)) == 0 {
                continue;
            }
            let val = if r == 15 {
                instr_pc.wrapping_add(12)
            } else if r == rn && w && rn_in_list && r != lowest_reg {
                // STM writeback rule: if Rn is in list and NOT lowest, store new base.
                final_base
            } else if user_bank {
                cpu.read_user_reg(r)
            } else {
                cpu.regs[r]
            };
            bus.write32(addr, val);
            addr = addr.wrapping_add(4);
            if w && !wrote_back_early && r == rn {
                cpu.regs[rn] = final_base;
                wrote_back_early = true;
            }
        }
        if w && !wrote_back_early {
            cpu.regs[rn] = final_base;
        }
        (1 + count, false)
    }
}

fn exec_branch(cpu: &mut Cpu, instr_pc: u32, instr: u32) -> (u32, bool) {
    let link = (instr & (1 << 24)) != 0;
    let offset = (sign_extend_24(instr & 0x00FF_FFFF) << 2) as u32;
    if link {
        cpu.regs[14] = instr_pc.wrapping_add(4);
    }
    cpu.regs[15] = instr_pc.wrapping_add(8).wrapping_add(offset) & !3;
    (3, true)
}

fn exec_group_111(cpu: &mut Cpu, instr_pc: u32, instr: u32) -> (u32, bool) {
    if (instr & (1 << 24)) != 0 {
        // SWI
        cpu.raise_exception(Exception::Swi, instr_pc);
        return (3, true);
    }
    if (instr & (1 << 4)) == 0 {
        // CDP — VFPv2 data processing (CP10/CP11).
        return crate::cpu::vfp::exec_cdp(cpu, instr_pc, instr);
    }
    // MRC / MCR
    let cp_num = (instr >> 8) & 0xF;
    if cp_num == 10 || cp_num == 11 {
        return crate::cpu::vfp::exec_mcr_mrc(cpu, instr_pc, instr);
    }
    if cp_num != 15 {
        cpu.raise_exception(Exception::Undefined, instr_pc);
        return (3, true);
    }
    let op1 = ((instr >> 21) & 0x7) as u8;
    let l = (instr & (1 << 20)) != 0;
    let crn = ((instr >> 16) & 0xF) as u8;
    let rd = ((instr >> 12) & 0xF) as usize;
    let op2 = ((instr >> 5) & 0x7) as u8;
    let crm = (instr & 0xF) as u8;

    if l {
        let val = cpu.cp15.read(op1, crn, crm, op2);
        if rd == 15 {
            // Special MRC p15 form writes NZCV flags from bits [31:28].
            let updated = (cpu.cpsr.raw() & !Cpsr::NZCV_MASK) | (val & Cpsr::NZCV_MASK);
            cpu.cpsr = Cpsr(updated);
        } else {
            cpu.regs[rd] = val;
        }
    } else {
        let val = cpu.regs[rd];
        cpu.cp15.write(op1, crn, crm, op2, val);
    }
    (2, false)
}

#[inline]
const fn sign_extend_24(val: u32) -> i32 {
    ((val << 8) as i32) >> 8
}
