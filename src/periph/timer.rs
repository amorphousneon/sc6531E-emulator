//! Spreadtrum SC6531E Timer & System Timer (`0x8100_0000..=0x8100_3FFF`).
//!
//! Hardware register layout (verified directly against `flash.bin` and `fpdoom/lcd_mono.h`):
//! - Six countdown timers:
//!   - `TIM0` (`+0x0000`): 32.768 kHz, `INTC0` bit 4
//!   - `TIM1` (`+0x0020`): 32.768 kHz, `INTC0` bit 5 (`+0x24` is the 23-bit free-running counter)
//!   - `TIM2` (`+0x0040`): 26 MHz, `INTC0` bit 6
//!   - `TIM3` (`+0x1000`): 32.768 kHz, `INTC0` bit 4 (shared with `TIM0`)
//!   - `TIM4` (`+0x1020`): 32.768 kHz, `INTC0` bit 5 (shared with `TIM1`)
//!   - `TIM5` (`+0x1040`): 26 MHz, `INTC0` bit 9
//!   Per-timer offsets:
//!   - `+0x00`: `LOAD`
//!   - `+0x04`: `VALUE` (counts down when enabled)
//!   - `+0x08`: `CTRL` (bit 7 = enable/run, bit 6 = periodic auto-reload)
//!   - `+0x0C`: `INT` (bit 0 = INT_EN, bit 1 = INT_RAW, bit 2 = INT_MASK, bit 3 = INT_CLR W1C)
//!
//! - System Timer (`SYST`, `+0x3000`, `INTC0` bit 24):
//!   - `+0x3000`: `SYST_ALARM` (target match value)
//!   - `+0x3004`: `SYST_INT` (bit 0 = raw/masked alarm status)
//!   - `+0x3008`: `SYST_CTRL` (bit 0 = alarm enable, bit 3 = INT_CLR W1C)
//!   - `+0x300C`: `SYST_VALUE` 1 kHz ms counter (NEVER incremented on read —
//!     `fpdoom`'s `sys_timer_ms()` performs a double-read equality debounce).
//!
//! In headless/test mode, `SYST_VALUE` advances by `syst_cycles_per_ms` so waits
//! finish quickly. In live GUI mode, call `set_realtime_syst(true)` and call
//! `sync_realtime()` between step chunks so key-repeat and game timers match
//! real wall-clock milliseconds.

use std::time::Instant;

pub const FREE_COUNTER_MASK: u32 = 0x007F_FFFF;

pub const TIM_CTRL_ENABLE: u32 = 1 << 7;
pub const TIM_CTRL_PERIODIC: u32 = 1 << 6;

pub const TIM_INT_EN: u32 = 1 << 0;
pub const TIM_INT_RAW: u32 = 1 << 1;
pub const TIM_INT_MASK: u32 = 1 << 2;
pub const TIM_INT_CLR: u32 = 1 << 3;

pub const SYST_CTRL_ALARM_EN: u32 = 1 << 0;
pub const SYST_CTRL_INT_CLR: u32 = 1 << 3;

pub const INTC0_BIT_TIM0_TIM3: u32 = 4;
pub const INTC0_BIT_TIM1_TIM4: u32 = 5;
pub const INTC0_BIT_TIM2: u32 = 6;
pub const INTC0_BIT_TIM5: u32 = 9;
pub const INTC0_BIT_SYST: u32 = 24;

/// CPU cycles per 32.768 kHz timer tick at 208 MHz (~6,347.66 -> 6,348).
pub const CYCLES_PER_32K_TICK: u32 = 6_348;
/// CPU cycles per 26 MHz timer tick at 208 MHz (exact).
pub const CYCLES_PER_26M_TICK: u32 = 8;

#[derive(Clone, Debug, Default)]
struct HwTimer {
    load: u32,
    value: u32,
    ctrl: u32,
    int_en: bool,
    int_raw: bool,
    cycle_accum: u64,
}

impl HwTimer {
    #[inline]
    fn is_enabled(&self) -> bool {
        (self.ctrl & TIM_CTRL_ENABLE) != 0
    }

    #[inline]
    fn is_periodic(&self) -> bool {
        (self.ctrl & TIM_CTRL_PERIODIC) != 0
    }

    #[inline]
    fn irq_asserted(&self) -> bool {
        self.int_en && self.int_raw
    }

    fn tick(&mut self, cycles: u32, cycles_per_tick: u32) {
        if !self.is_enabled() {
            self.cycle_accum = 0;
            return;
        }
        let step = cycles_per_tick.max(1) as u64;
        let accum = self.cycle_accum.saturating_add(cycles as u64);
        if accum < step {
            self.cycle_accum = accum;
            return;
        }
        let ticks = (accum / step).min(u32::MAX as u64) as u32;
        self.cycle_accum = accum % step;

        if self.value > ticks {
            self.value -= ticks;
        } else {
            self.int_raw = true;
            if self.is_periodic() && self.load != 0 {
                let rem = (ticks - self.value) % self.load;
                self.value = if rem == 0 { self.load } else { self.load - rem };
            } else {
                self.value = 0;
            }
        }
    }

    fn read_reg(&self, reg: u32) -> u32 {
        match reg {
            0x00 => self.load,
            0x04 => self.value,
            0x08 => self.ctrl,
            0x0C => {
                let mut v = 0;
                if self.int_en {
                    v |= TIM_INT_EN;
                }
                if self.int_raw {
                    v |= TIM_INT_RAW;
                }
                if self.int_en && self.int_raw {
                    v |= TIM_INT_MASK;
                }
                v
            }
            _ => 0,
        }
    }

    fn write_reg(&mut self, reg: u32, val: u32) {
        match reg {
            0x00 => {
                self.load = val;
                self.value = val;
            }
            0x04 => self.value = val,
            0x08 => {
                let was_enabled = self.is_enabled();
                self.ctrl = val;
                if !was_enabled && self.is_enabled() && self.value == 0 && self.load != 0 {
                    self.value = self.load;
                }
            }
            0x0C => {
                self.int_en = (val & TIM_INT_EN) != 0;
                if (val & TIM_INT_CLR) != 0 {
                    self.int_raw = false;
                }
            }
            _ => {}
        }
    }

    fn cycles_until_irq(&self, cycles_per_tick: u32) -> Option<u32> {
        if !self.is_enabled() || !self.int_en || self.int_raw {
            return None;
        }
        let step = cycles_per_tick.max(1);
        let ticks_left = self.value.max(1);
        let total = (ticks_left as u64).saturating_mul(step as u64);
        let remaining = total.saturating_sub(self.cycle_accum).max(1);
        Some(remaining.min(u32::MAX as u64) as u32)
    }
}

#[derive(Clone, Debug)]
pub struct AonTimer {
    free_counter: u32,
    cycle_accum: u64,
    pub cycles_per_tick: u32,

    timers: [HwTimer; 6],

    syst_alarm: u32,
    syst_ctrl: u32,
    syst_irq_raw: bool,
    syst_ms: u32,
    syst_accum: u64,
    pub syst_cycles_per_ms: u32,
    use_realtime_syst: bool,
    realtime_paused: bool,
    realtime_origin: Option<Instant>,
    realtime_base_ms: u32,
}

impl Default for AonTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl AonTimer {
    pub fn new() -> Self {
        Self {
            free_counter: 0,
            cycle_accum: 0,
            cycles_per_tick: 208,
            timers: std::array::from_fn(|_| HwTimer::default()),
            syst_alarm: 0,
            syst_ctrl: 0,
            syst_irq_raw: false,
            syst_ms: 0,
            syst_accum: 0,
            // Fast cycle-driven default for headless mode / unit tests.
            syst_cycles_per_ms: 2_080,
            use_realtime_syst: false,
            realtime_paused: false,
            realtime_origin: None,
            realtime_base_ms: 0,
        }
    }

    #[inline]
    fn timer_index(offset: u32) -> Option<(usize, u32)> {
        let base = offset & !0x1F;
        let reg = offset & 0x1F;
        if reg > 0x0C || (reg & 3) != 0 {
            return None;
        }
        let idx = match base {
            0x0000 => 0,
            0x0020 => 1,
            0x0040 => 2,
            0x1000 => 3,
            0x1020 => 4,
            0x1040 => 5,
            _ => return None,
        };
        Some((idx, reg))
    }

    #[inline]
    fn timer_cycles_per_tick(idx: usize) -> u32 {
        match idx {
            2 | 5 => CYCLES_PER_26M_TICK,
            _ => CYCLES_PER_32K_TICK,
        }
    }

    /// Enable or disable wall-clock millisecond tracking for `SYST_VALUE` (`+0x300C`).
    pub fn set_realtime_syst(&mut self, enabled: bool) {
        self.use_realtime_syst = enabled;
        if enabled && !self.realtime_paused {
            self.realtime_origin = Some(Instant::now());
            self.realtime_base_ms = self.syst_ms;
        } else {
            self.realtime_origin = None;
        }
    }

    /// Pause or resume wall-clock `SYST_VALUE` progression so paused time is not added on resume.
    pub fn set_realtime_paused(&mut self, paused: bool) {
        if self.realtime_paused == paused {
            return;
        }
        if paused {
            self.sync_realtime();
            self.realtime_paused = true;
            self.realtime_base_ms = self.syst_ms;
            self.realtime_origin = None;
        } else {
            self.realtime_paused = false;
            if self.use_realtime_syst {
                self.realtime_base_ms = self.syst_ms;
                self.realtime_origin = Some(Instant::now());
            }
        }
    }

    /// Whether `SYST_VALUE` is currently driven by wall-clock time.
    #[inline]
    pub fn is_realtime_syst(&self) -> bool {
        self.use_realtime_syst
    }

    /// Synchronize `SYST_VALUE` from wall-clock time.
    /// Call between instruction chunks (never inside `read32`) so `sys_timer_ms()`'s
    /// double-read debounce check stays consistent.
    pub fn sync_realtime(&mut self) {
        if self.use_realtime_syst
            && let Some(origin) = self.realtime_origin
        {
            let new_ms = self
                .realtime_base_ms
                .wrapping_add(origin.elapsed().as_millis() as u32);
            self.advance_syst_to(new_ms);
        }
    }

    #[inline]
    fn advance_syst_to(&mut self, new_ms: u32) {
        let delta = new_ms.wrapping_sub(self.syst_ms);
        if delta == 0 {
            return;
        }
        let prev = self.syst_ms;
        self.syst_ms = new_ms;
        if (self.syst_ctrl & SYST_CTRL_ALARM_EN) != 0 && !self.syst_irq_raw {
            // Check whether `syst_alarm` fell in (prev, new_ms] with 32-bit wrap-around.
            let dist = self.syst_alarm.wrapping_sub(prev);
            if dist != 0 && dist <= delta {
                self.syst_irq_raw = true;
            }
        }
    }

    /// Advance timer counters by `cycles` CPU cycles.
    ///
    /// The common per-instruction call passes only a few cycles, so skip the
    /// integer divide/modulo whenever the accumulator has not reached the next
    /// timer tick yet.
    pub fn tick(&mut self, cycles: u32) {
        let free_accum = self.cycle_accum.saturating_add(cycles as u64);
        let step = self.cycles_per_tick.max(1) as u64;
        if free_accum >= step {
            let ticks = (free_accum / step) as u32;
            self.cycle_accum = free_accum % step;
            self.free_counter = self.free_counter.wrapping_add(ticks) & FREE_COUNTER_MASK;
        } else {
            self.cycle_accum = free_accum;
        }

        for i in 0..6 {
            let cpt = Self::timer_cycles_per_tick(i);
            self.timers[i].tick(cycles, cpt);
        }

        if !self.use_realtime_syst {
            let syst_accum = self.syst_accum.saturating_add(cycles as u64);
            let ms_step = self.syst_cycles_per_ms.max(1) as u64;
            if syst_accum >= ms_step {
                let ms_ticks = (syst_accum / ms_step) as u32;
                self.syst_accum = syst_accum % ms_step;
                self.advance_syst_to(self.syst_ms.wrapping_add(ms_ticks));
            } else {
                self.syst_accum = syst_accum;
            }
        }
    }

    /// Return the current timer/SYST `INTC0` IRQ lines as a bitmask.
    #[inline]
    pub fn intc0_irq_bits(&self) -> u32 {
        let mut mask = 0u32;
        if self.timers[0].irq_asserted() || self.timers[3].irq_asserted() {
            mask |= 1 << INTC0_BIT_TIM0_TIM3;
        }
        if self.timers[1].irq_asserted() || self.timers[4].irq_asserted() {
            mask |= 1 << INTC0_BIT_TIM1_TIM4;
        }
        if self.timers[2].irq_asserted() {
            mask |= 1 << INTC0_BIT_TIM2;
        }
        if self.timers[5].irq_asserted() {
            mask |= 1 << INTC0_BIT_TIM5;
        }
        if self.syst_irq_raw {
            mask |= 1 << INTC0_BIT_SYST;
        }
        mask
    }

    /// Compute CPU cycles until the next armed (and INTC0-enabled) timer or SYST IRQ.
    /// Returns `None` if no matching interrupt source is armed.
    pub fn cycles_until_next_irq(&self, intc0_en: u32) -> Option<u32> {
        let mut best: Option<u32> = None;
        let mut consider = |c: u32| {
            best = Some(match best {
                Some(prev) => prev.min(c),
                None => c,
            });
        };

        const TIMER_BITS: [u32; 6] = [
            INTC0_BIT_TIM0_TIM3,
            INTC0_BIT_TIM1_TIM4,
            INTC0_BIT_TIM2,
            INTC0_BIT_TIM0_TIM3,
            INTC0_BIT_TIM1_TIM4,
            INTC0_BIT_TIM5,
        ];
        for i in 0..6 {
            if (intc0_en & (1 << TIMER_BITS[i])) == 0 {
                continue;
            }
            if let Some(c) = self.timers[i].cycles_until_irq(Self::timer_cycles_per_tick(i)) {
                consider(c);
            }
        }

        if !self.use_realtime_syst
            && (intc0_en & (1 << INTC0_BIT_SYST)) != 0
            && (self.syst_ctrl & SYST_CTRL_ALARM_EN) != 0
            && !self.syst_irq_raw
        {
            let ms_left = self.syst_alarm.wrapping_sub(self.syst_ms);
            if ms_left > 0 && ms_left < 0x8000_0000 {
                let step = self.syst_cycles_per_ms.max(1) as u64;
                let total = (ms_left as u64)
                    .saturating_mul(step)
                    .saturating_sub(self.syst_accum)
                    .max(1);
                consider(total.min(u32::MAX as u64) as u32);
            }
        }

        best
    }

    pub fn read32(&mut self, offset: u32) -> u32 {
        if offset == 0x24 {
            // Preserve Stage 1 23-bit free-running counter behavior.
            return self.free_counter & FREE_COUNTER_MASK;
        }
        if let Some((idx, reg)) = Self::timer_index(offset) {
            return self.timers[idx].read_reg(reg);
        }
        match offset {
            0x3000 => self.syst_alarm,
            0x3004 => u32::from(self.syst_irq_raw && (self.syst_ctrl & SYST_CTRL_ALARM_EN) != 0),
            0x3008 => (self.syst_ctrl & !SYST_CTRL_INT_CLR) | (u32::from(self.syst_irq_raw) << 1),
            // Never increment on read: sys_timer_ms() double-reads for equality.
            0x300C => self.syst_ms,
            _ => 0,
        }
    }

    pub fn write32(&mut self, offset: u32, val: u32) {
        if offset == 0x24 {
            self.free_counter = val & FREE_COUNTER_MASK;
            return;
        }
        if let Some((idx, reg)) = Self::timer_index(offset) {
            self.timers[idx].write_reg(reg, val);
            return;
        }
        match offset {
            0x3000 => self.syst_alarm = val,
            0x3004 => {
                if (val & 1) != 0 {
                    self.syst_irq_raw = false;
                }
            }
            0x3008 => {
                self.syst_ctrl = val & !SYST_CTRL_INT_CLR;
                if (val & SYST_CTRL_INT_CLR) != 0 {
                    self.syst_irq_raw = false;
                }
            }
            0x300C => {
                self.syst_ms = val;
                self.realtime_base_ms = val;
                if self.use_realtime_syst && !self.realtime_paused {
                    self.realtime_origin = Some(Instant::now());
                }
            }
            _ => {}
        }
    }
}
