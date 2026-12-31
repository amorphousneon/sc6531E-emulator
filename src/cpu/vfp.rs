//! Minimal pure-Rust ARM VFP9-S (VFPv2, CP10/CP11) coprocessor implementation.
//!
//! Aliases single-precision `s0..s31` onto the existing double-precision
//! `cpu.vfp_d: [u64; 16]` array (little-endian low/high 32-bit halves).
//! Respects `FPEXC.EN` (bit 30): only `VMRS`/`VMSR` system-register accesses
//! succeed while disabled; all other VFP data/transfer instructions raise
//! `Undefined` so RTOS lazy context switching (`FPEXC` trap handlers) runs.

use crate::bus::Bus;
use crate::cpu::{Cpsr, Cpu, Exception};

/// `FPEXC.EN` enable bit (bit 30).
pub const FPEXC_EN: u32 = 1 << 30;
/// ARM VFP9-S `FPSID` identification value.
pub const VFP9S_FPSID: u32 = 0x4101_1090;

#[inline]
fn get_s(cpu: &Cpu, sn: usize) -> f32 {
    let d = cpu.vfp_d[sn >> 1];
    let bits = if (sn & 1) == 0 {
        d as u32
    } else {
        (d >> 32) as u32
    };
    f32::from_bits(bits)
}

#[inline]
fn set_s(cpu: &mut Cpu, sn: usize, val: f32) {
    let idx = sn >> 1;
    let bits = val.to_bits() as u64;
    if (sn & 1) == 0 {
        cpu.vfp_d[idx] = (cpu.vfp_d[idx] & 0xFFFF_FFFF_0000_0000) | bits;
    } else {
        cpu.vfp_d[idx] = (cpu.vfp_d[idx] & 0x0000_0000_FFFF_FFFF) | (bits << 32);
    }
}

#[inline]
fn get_s_bits(cpu: &Cpu, sn: usize) -> u32 {
    let d = cpu.vfp_d[sn >> 1];
    if (sn & 1) == 0 {
        d as u32
    } else {
        (d >> 32) as u32
    }
}

#[inline]
fn set_s_bits(cpu: &mut Cpu, sn: usize, bits: u32) {
    let idx = sn >> 1;
    let b = bits as u64;
    if (sn & 1) == 0 {
        cpu.vfp_d[idx] = (cpu.vfp_d[idx] & 0xFFFF_FFFF_0000_0000) | b;
    } else {
        cpu.vfp_d[idx] = (cpu.vfp_d[idx] & 0x0000_0000_FFFF_FFFF) | (b << 32);
    }
}

#[inline]
fn get_d(cpu: &Cpu, dn: usize) -> f64 {
    f64::from_bits(cpu.vfp_d[dn & 0xF])
}

#[inline]
fn set_d(cpu: &mut Cpu, dn: usize, val: f64) {
    cpu.vfp_d[dn & 0xF] = val.to_bits();
}

#[inline]
fn fpexc_enabled(cpu: &Cpu) -> bool {
    (cpu.vfp_fpexc & FPEXC_EN) != 0
}

#[inline]
fn set_fpscr_nzcv(cpu: &mut Cpu, nzcv: u32) {
    cpu.vfp_fpscr = (cpu.vfp_fpscr & !Cpsr::NZCV_MASK) | (nzcv & Cpsr::NZCV_MASK);
}

#[inline]
fn f64_to_u32_rz(v: f64) -> u32 {
    if v.is_nan() || v <= 0.0 {
        0
    } else if v >= u32::MAX as f64 {
        u32::MAX
    } else {
        v.trunc() as u32
    }
}

#[inline]
fn f64_to_i32_rz(v: f64) -> i32 {
    if v.is_nan() {
        0
    } else if v <= i32::MIN as f64 {
        i32::MIN
    } else if v >= i32::MAX as f64 {
        i32::MAX
    } else {
        v.trunc() as i32
    }
}

#[inline]
fn f32_to_u32_rz(v: f32) -> u32 {
    f64_to_u32_rz(v as f64)
}

#[inline]
fn f32_to_i32_rz(v: f32) -> i32 {
    f64_to_i32_rz(v as f64)
}

fn compare_f64(lhs: f64, rhs: f64) -> u32 {
    if lhs.is_nan() || rhs.is_nan() {
        0b0011 << 28 // unordered: C=1, V=1
    } else if lhs == rhs {
        0b0110 << 28 // equal: Z=1, C=1
    } else if lhs < rhs {
        0b1000 << 28 // less than: N=1
    } else {
        0b0010 << 28 // greater than: C=1
    }
}

/// Execute ARM group `0b110` (`VLDR`/`VSTR`/`VLDM`/`VSTM`, `MCRR`/`MRRC`) for CP10/CP11.
pub fn exec_group_110<B: Bus>(
    cpu: &mut Cpu,
    bus: &mut B,
    instr_pc: u32,
    instr: u32,
) -> (u32, bool) {
    let cp_num = (instr >> 8) & 0xF;
    if cp_num != 10 && cp_num != 11 {
        cpu.raise_exception(Exception::Undefined, instr_pc);
        return (3, true);
    }
    if !fpexc_enabled(cpu) {
        cpu.raise_exception(Exception::Undefined, instr_pc);
        return (3, true);
    }

    // 64-bit transfer: MCRR / MRRC (VMOV dm <-> rt, rt2 or sm, sm+1 <-> rt, rt2).
    if ((instr >> 21) & 0x7F) == 0b1100_010 {
        let to_arm = (instr & (1 << 20)) != 0;
        let rt2 = ((instr >> 16) & 0xF) as usize;
        let rt = ((instr >> 12) & 0xF) as usize;
        let op = (instr >> 4) & 0xF;
        let vm = (instr & 0xF) as usize;
        if op != 1 || rt == 15 || rt2 == 15 {
            cpu.raise_exception(Exception::Undefined, instr_pc);
            return (3, true);
        }
        if cp_num == 11 {
            if to_arm {
                let v = cpu.vfp_d[vm];
                cpu.regs[rt] = v as u32;
                cpu.regs[rt2] = (v >> 32) as u32;
            } else {
                cpu.vfp_d[vm] = (cpu.regs[rt] as u64) | ((cpu.regs[rt2] as u64) << 32);
            }
        } else {
            let m = (vm << 1) | (((instr >> 5) & 1) as usize);
            if m >= 31 {
                cpu.raise_exception(Exception::Undefined, instr_pc);
                return (3, true);
            }
            if to_arm {
                cpu.regs[rt] = get_s_bits(cpu, m);
                cpu.regs[rt2] = get_s_bits(cpu, m + 1);
            } else {
                set_s_bits(cpu, m, cpu.regs[rt]);
                set_s_bits(cpu, m + 1, cpu.regs[rt2]);
            }
        }
        return (2, false);
    }

    let p = (instr & (1 << 24)) != 0;
    let u = (instr & (1 << 23)) != 0;
    let d_bit = ((instr >> 22) & 1) as usize;
    let w = (instr & (1 << 21)) != 0;
    let l = (instr & (1 << 20)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let vd = ((instr >> 12) & 0xF) as usize;
    let imm8 = instr & 0xFF;
    let bytes = imm8 * 4;
    let base = if rn == 15 {
        instr_pc.wrapping_add(8) & !3
    } else {
        cpu.regs[rn]
    };

    // Single load/store (VLDR / VSTR): P=1, W=0.
    if p && !w {
        let addr = if u {
            base.wrapping_add(bytes)
        } else {
            base.wrapping_sub(bytes)
        };
        if cp_num == 11 {
            if l {
                let lo = bus.read32(addr) as u64;
                let hi = bus.read32(addr.wrapping_add(4)) as u64;
                cpu.vfp_d[vd] = lo | (hi << 32);
            } else {
                let v = cpu.vfp_d[vd];
                bus.write32(addr, v as u32);
                bus.write32(addr.wrapping_add(4), (v >> 32) as u32);
            }
        } else {
            let sn = (vd << 1) | d_bit;
            if l {
                set_s_bits(cpu, sn, bus.read32(addr));
            } else {
                bus.write32(addr, get_s_bits(cpu, sn));
            }
        }
        return (3, false);
    }

    // Multiple load/store (VLDM / VSTM / FSTMIAX / FLDMIAX).
    let mut addr = if u { base } else { base.wrapping_sub(bytes) };
    if cp_num == 11 {
        let count = (imm8 / 2) as usize;
        for i in 0..count {
            let idx = (vd + i) & 0xF;
            if l {
                let lo = bus.read32(addr) as u64;
                let hi = bus.read32(addr.wrapping_add(4)) as u64;
                cpu.vfp_d[idx] = lo | (hi << 32);
            } else {
                let v = cpu.vfp_d[idx];
                bus.write32(addr, v as u32);
                bus.write32(addr.wrapping_add(4), (v >> 32) as u32);
            }
            addr = addr.wrapping_add(8);
        }
        if (imm8 & 1) != 0 {
            if l {
                let _ = bus.read32(addr);
            } else {
                bus.write32(addr, 0);
            }
        }
        if w && rn != 15 {
            cpu.regs[rn] = if u {
                base.wrapping_add(bytes)
            } else {
                base.wrapping_sub(bytes)
            };
        }
        (count as u32 + 2, false)
    } else {
        let start = (vd << 1) | d_bit;
        let count = imm8 as usize;
        for i in 0..count {
            let sn = start + i;
            if sn < 32 {
                if l {
                    set_s_bits(cpu, sn, bus.read32(addr));
                } else {
                    bus.write32(addr, get_s_bits(cpu, sn));
                }
            } else if !l {
                bus.write32(addr, 0);
            }
            addr = addr.wrapping_add(4);
        }
        if w && rn != 15 {
            cpu.regs[rn] = if u {
                base.wrapping_add(bytes)
            } else {
                base.wrapping_sub(bytes)
            };
        }
        (count as u32 + 2, false)
    }
}

/// Execute ARM group `0b111` `MCR`/`MRC` (`bit 4 == 1`) for CP10/CP11.
pub fn exec_mcr_mrc(cpu: &mut Cpu, instr_pc: u32, instr: u32) -> (u32, bool) {
    let cp_num = (instr >> 8) & 0xF;
    let opc1 = (instr >> 21) & 0x7;
    let l = (instr & (1 << 20)) != 0;
    let vn = ((instr >> 16) & 0xF) as usize;
    let rt = ((instr >> 12) & 0xF) as usize;
    let n_bit = ((instr >> 7) & 1) as usize;

    // VMRS / VMSR (CP10, opc1 == 7): always permitted even with FPEXC.EN == 0.
    if cp_num == 10 && opc1 == 7 {
        if l {
            let val = match vn {
                0 => VFP9S_FPSID,
                1 => cpu.vfp_fpscr,
                8 => cpu.vfp_fpexc,
                _ => 0,
            };
            if rt == 15 {
                let updated = (cpu.cpsr.raw() & !Cpsr::NZCV_MASK) | (val & Cpsr::NZCV_MASK);
                cpu.cpsr = Cpsr(updated);
            } else {
                cpu.regs[rt] = val;
            }
        } else {
            let val = cpu.regs[rt];
            match vn {
                1 => cpu.vfp_fpscr = val,
                8 => cpu.vfp_fpexc = val,
                _ => {}
            }
        }
        return (2, false);
    }

    if !fpexc_enabled(cpu) {
        cpu.raise_exception(Exception::Undefined, instr_pc);
        return (3, true);
    }

    // VMOV sn <-> rt (CP10, opc1 == 0).
    if cp_num == 10 && opc1 == 0 {
        let sn = (vn << 1) | n_bit;
        if l {
            if rt != 15 {
                cpu.regs[rt] = get_s_bits(cpu, sn);
            }
        } else {
            set_s_bits(cpu, sn, cpu.regs[rt]);
        }
        return (2, false);
    }

    // VMOV dn[31:0] / dn[63:32] <-> rt (CP11, opc1 == 0 or 1).
    if cp_num == 11 && (opc1 == 0 || opc1 == 1) {
        let is_hi = opc1 == 1;
        if l {
            if rt != 15 {
                let d = cpu.vfp_d[vn];
                cpu.regs[rt] = if is_hi { (d >> 32) as u32 } else { d as u32 };
            }
        } else {
            let v = cpu.regs[rt] as u64;
            if is_hi {
                cpu.vfp_d[vn] = (cpu.vfp_d[vn] & 0x0000_0000_FFFF_FFFF) | (v << 32);
            } else {
                cpu.vfp_d[vn] = (cpu.vfp_d[vn] & 0xFFFF_FFFF_0000_0000) | v;
            }
        }
        return (2, false);
    }

    cpu.raise_exception(Exception::Undefined, instr_pc);
    (3, true)
}

/// Execute ARM group `0b111` `CDP` (`bit 4 == 0`) VFPv2 data processing for CP10/CP11.
pub fn exec_cdp(cpu: &mut Cpu, instr_pc: u32, instr: u32) -> (u32, bool) {
    let cp_num = (instr >> 8) & 0xF;
    if (cp_num != 10 && cp_num != 11) || !fpexc_enabled(cpu) {
        cpu.raise_exception(Exception::Undefined, instr_pc);
        return (3, true);
    }

    let p = (instr >> 23) & 1;
    let d_bit = ((instr >> 22) & 1) as usize;
    let q = (instr >> 21) & 1;
    let r = (instr >> 20) & 1;
    let vn = ((instr >> 16) & 0xF) as usize;
    let vd = ((instr >> 12) & 0xF) as usize;
    let n_bit = ((instr >> 7) & 1) as usize;
    let s_bit = ((instr >> 6) & 1) != 0;
    let m_bit = ((instr >> 5) & 1) as usize;
    let vm = (instr & 0xF) as usize;

    let is_double = cp_num == 11;
    let sd = (vd << 1) | d_bit;
    let sn = (vn << 1) | n_bit;
    let sm = (vm << 1) | m_bit;

    match (p, q, r) {
        // VMLA / VMLS
        (0, 0, 0) => {
            if is_double {
                let acc = get_d(cpu, vd);
                let prod = get_d(cpu, vn) * get_d(cpu, vm);
                set_d(cpu, vd, if s_bit { acc - prod } else { acc + prod });
            } else {
                let acc = get_s(cpu, sd);
                let prod = get_s(cpu, sn) * get_s(cpu, sm);
                set_s(cpu, sd, if s_bit { acc - prod } else { acc + prod });
            }
            (2, false)
        }
        // VNMLS / VNMLA
        (0, 0, 1) => {
            if is_double {
                let acc = get_d(cpu, vd);
                let prod = get_d(cpu, vn) * get_d(cpu, vm);
                set_d(cpu, vd, if s_bit { -(acc + prod) } else { prod - acc });
            } else {
                let acc = get_s(cpu, sd);
                let prod = get_s(cpu, sn) * get_s(cpu, sm);
                set_s(cpu, sd, if s_bit { -(acc + prod) } else { prod - acc });
            }
            (2, false)
        }
        // VMUL / VNMUL
        (0, 1, 0) => {
            if is_double {
                let prod = get_d(cpu, vn) * get_d(cpu, vm);
                set_d(cpu, vd, if s_bit { -prod } else { prod });
            } else {
                let prod = get_s(cpu, sn) * get_s(cpu, sm);
                set_s(cpu, sd, if s_bit { -prod } else { prod });
            }
            (2, false)
        }
        // VADD / VSUB
        (0, 1, 1) => {
            if is_double {
                let (a, b) = (get_d(cpu, vn), get_d(cpu, vm));
                set_d(cpu, vd, if s_bit { a - b } else { a + b });
            } else {
                let (a, b) = (get_s(cpu, sn), get_s(cpu, sm));
                set_s(cpu, sd, if s_bit { a - b } else { a + b });
            }
            (2, false)
        }
        // VDIV
        (1, 0, 0) if !s_bit => {
            if is_double {
                set_d(cpu, vd, get_d(cpu, vn) / get_d(cpu, vm));
            } else {
                set_s(cpu, sd, get_s(cpu, sn) / get_s(cpu, sm));
            }
            (4, false)
        }
        // Extended unary / compare / convert operations.
        (1, 1, 1) => match vn {
            // VMOV (s_bit=0) / VABS (s_bit=1)
            0 => {
                if is_double {
                    let v = get_d(cpu, vm);
                    set_d(cpu, vd, if s_bit { v.abs() } else { v });
                } else {
                    let v = get_s(cpu, sm);
                    set_s(cpu, sd, if s_bit { v.abs() } else { v });
                }
                (1, false)
            }
            // VNEG (s_bit=0) / VSQRT (s_bit=1)
            1 => {
                if is_double {
                    let v = get_d(cpu, vm);
                    set_d(cpu, vd, if s_bit { v.sqrt() } else { -v });
                } else {
                    let v = get_s(cpu, sm);
                    set_s(cpu, sd, if s_bit { v.sqrt() } else { -v });
                }
                (2, false)
            }
            // VCMP / VCMPE (against register when vn==4, or 0.0 when vn==5)
            4 | 5 => {
                let cmp_zero = vn == 5;
                let nzcv = if is_double {
                    let lhs = get_d(cpu, vd);
                    let rhs = if cmp_zero { 0.0 } else { get_d(cpu, vm) };
                    compare_f64(lhs, rhs)
                } else {
                    let lhs = get_s(cpu, sd) as f64;
                    let rhs = if cmp_zero { 0.0 } else { get_s(cpu, sm) as f64 };
                    compare_f64(lhs, rhs)
                };
                set_fpscr_nzcv(cpu, nzcv);
                (1, false)
            }
            // VCVT precision conversion: f64.f32 (cp=10) or f32.f64 (cp=11)
            7 if s_bit => {
                if is_double {
                    let v = get_d(cpu, vm) as f32;
                    set_s(cpu, sd, v);
                } else {
                    let v = get_s(cpu, sm) as f64;
                    set_d(cpu, vd, v);
                }
                (2, false)
            }
            // VCVT.{f32,f64}.{u32,s32}: n_bit=1 -> signed, n_bit=0 -> unsigned
            8 if s_bit => {
                let raw = get_s_bits(cpu, sm);
                let signed = n_bit != 0;
                if is_double {
                    let v = if signed {
                        (raw as i32) as f64
                    } else {
                        raw as f64
                    };
                    set_d(cpu, vd, v);
                } else {
                    let v = if signed {
                        (raw as i32) as f32
                    } else {
                        raw as f32
                    };
                    set_s(cpu, sd, v);
                }
                (2, false)
            }
            // VCVT.{u32,s32}.{f32,f64} (round-toward-zero semantics, clamped)
            12 | 13 if s_bit => {
                let to_signed = vn == 13;
                let bits = if is_double {
                    let v = get_d(cpu, vm);
                    if to_signed {
                        f64_to_i32_rz(v) as u32
                    } else {
                        f64_to_u32_rz(v)
                    }
                } else {
                    let v = get_s(cpu, sm);
                    if to_signed {
                        f32_to_i32_rz(v) as u32
                    } else {
                        f32_to_u32_rz(v)
                    }
                };
                set_s_bits(cpu, sd, bits);
                (2, false)
            }
            _ => {
                cpu.raise_exception(Exception::Undefined, instr_pc);
                (3, true)
            }
        },
        _ => {
            cpu.raise_exception(Exception::Undefined, instr_pc);
            (3, true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Sc6531eBus;

    fn exec_arm(cpu: &mut Cpu, bus: &mut Sc6531eBus, instr: u32) -> (u32, bool) {
        crate::cpu::arm::execute(cpu, bus, 0x0400_59FC, instr)
    }

    #[test]
    fn fpexc_disabled_traps_data_and_transfer_but_allows_vmrs_vmsr() {
        let mut cpu = Cpu::new();
        let mut bus = Sc6531eBus::new();
        cpu.vfp_fpexc = 0;

        // vmov s2, r0 (0xEE01_0A10) raises UND when FPEXC.EN == 0.
        let (_, exc) = exec_arm(&mut cpu, &mut bus, 0xEE01_0A10);
        assert!(exc);
        assert_eq!(cpu.pc(), 0x04);

        // vmsr fpexc, r0 (0xEEE8_0A10) succeeds even with FPEXC.EN == 0.
        cpu.reset(0x0400_59FC, 0x4000_2000);
        cpu.set_reg(0, FPEXC_EN);
        let (_, exc) = exec_arm(&mut cpu, &mut bus, 0xEEE8_0A10);
        assert!(!exc);
        assert_eq!(cpu.vfp_fpexc, FPEXC_EN);

        // vmrs r1, fpsid (0xEEF0_1A10) returns VFP9S_FPSID.
        let (_, exc) = exec_arm(&mut cpu, &mut bus, 0xEEF0_1A10);
        assert!(!exc);
        assert_eq!(cpu.reg(1), VFP9S_FPSID);
    }

    #[test]
    fn mixx_040059fc_sequence_computes_exact_vfp_result() {
        let mut cpu = Cpu::new();
        let mut bus = Sc6531eBus::new();
        cpu.vfp_fpexc = FPEXC_EN;
        cpu.set_reg(0, 100);
        set_d(&mut cpu, 8, 3.0);

        // Exact 5 instructions from MIXX flash-16MiB.bin at 0x0400_59FC..0x0400_5A0C.
        for instr in [
            0xEE01_0A10u32, // vmov         s2, r0
            0xEEB8_1A41,    // vcvt.f32.u32 s2, s2
            0xEEB7_0AC1,    // vcvt.f64.f32 d0, s2
            0xEE80_0B08,    // vdiv.f64     d0, d0, d8
            0xEEBC_8BC0,    // vcvt.u32.f64 s16, d0
        ] {
            let (_, exc) = exec_arm(&mut cpu, &mut bus, instr);
            assert!(!exc, "instruction 0x{instr:08X} unexpectedly trapped");
        }
        // 100.0 / 3.0 = 33.333... -> round toward zero -> 33.
        assert_eq!(get_s_bits(&cpu, 16), 33);
    }

    #[test]
    fn vcmp_and_vmrs_apsr_update_nzcv_flags() {
        let mut cpu = Cpu::new();
        let mut bus = Sc6531eBus::new();
        cpu.vfp_fpexc = FPEXC_EN;

        // d0 = 2.0, d1 = 5.0 -> vcmp.f64 d0, d1 sets N=1 (0x8000_0000).
        set_d(&mut cpu, 0, 2.0);
        set_d(&mut cpu, 1, 5.0);
        let (_, exc) = exec_arm(&mut cpu, &mut bus, 0xEEB4_0B41); // vcmp.f64 d0, d1
        assert!(!exc);
        let (_, exc) = exec_arm(&mut cpu, &mut bus, 0xEEF1_FA10); // vmrs APSR_nzcv, fpscr
        assert!(!exc);
        assert_eq!(cpu.cpsr.raw() & Cpsr::NZCV_MASK, 0x8000_0000);

        // d0 = 5.0 == d1 = 5.0 -> Z=1, C=1 (0x6000_0000).
        set_d(&mut cpu, 0, 5.0);
        exec_arm(&mut cpu, &mut bus, 0xEEB4_0B41);
        exec_arm(&mut cpu, &mut bus, 0xEEF1_FA10);
        assert_eq!(cpu.cpsr.raw() & Cpsr::NZCV_MASK, 0x6000_0000);

        // d0 = 9.0 > d1 = 5.0 -> C=1 (0x2000_0000).
        set_d(&mut cpu, 0, 9.0);
        exec_arm(&mut cpu, &mut bus, 0xEEB4_0B41);
        exec_arm(&mut cpu, &mut bus, 0xEEF1_FA10);
        assert_eq!(cpu.cpsr.raw() & Cpsr::NZCV_MASK, 0x2000_0000);

        // NaN unordered -> C=1, V=1 (0x3000_0000).
        set_d(&mut cpu, 0, f64::NAN);
        exec_arm(&mut cpu, &mut bus, 0xEEB4_0B41);
        exec_arm(&mut cpu, &mut bus, 0xEEF1_FA10);
        assert_eq!(cpu.cpsr.raw() & Cpsr::NZCV_MASK, 0x3000_0000);
    }

    #[test]
    fn vcvt_rz_clamps_nan_and_overflow() {
        assert_eq!(f64_to_u32_rz(f64::NAN), 0);
        assert_eq!(f64_to_u32_rz(-4.5), 0);
        assert_eq!(f64_to_u32_rz(1e20), u32::MAX);
        assert_eq!(f64_to_u32_rz(9.9), 9);
        assert_eq!(f64_to_i32_rz(f64::NAN), 0);
        assert_eq!(f64_to_i32_rz(-1e20), i32::MIN);
        assert_eq!(f64_to_i32_rz(1e20), i32::MAX);
        assert_eq!(f64_to_i32_rz(-7.9), -7);
    }
}
