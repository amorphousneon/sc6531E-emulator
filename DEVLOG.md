# Engineering Devlog — `sc6531e-emu`

A chronological technical log of bring-up milestones, root-cause investigations, and hard-won bugs solved across **Stage 1** (`fpdoom` / `fpj2me`), **Stage 2** (stock SC6531E MOCOR / ThreadX RTOS cold-boot on the itel it2163), and **SC6531BA/DA** bring-up (`feat/sc6531da`).

---

## Stage 1 — Bare-Metal ARM926EJ-S & `fpdoom` Ecosystem (`v0.1-stage1`)

### M0 & M1 — Pure-Rust ARM926EJ-S Core
- Built the ARMv5TE + Thumb-1 interpreter from scratch (`src/cpu/`): full mode banking (`USR/SYS/SVC/IRQ/FIQ/ABT/UND`), `SPSR` save/restore, barrel shifter edge cases (`LSR #0 → 32`, `ASR #0 → 32`, `ROR #0 → RRX`, inverted borrow on `SUB`/`SBC`), `CLZ`, `BLX` imm/reg, `LDRD`/`STRD`, DSP multiplies (`SMULxy`/`SMLAxy`/`SMLAWy`/`SMULWy`/`SMLALxy`), saturating `Q*` ops, unaligned `LDR` rotation, and `LDM`/`STM` writeback rules.
- Added an optional `SingleStepTests/ARM7TDMI` harness in `tests/single_step.rs` alongside targeted ARMv5TE tests in `tests/armv5te.rs`.

### M2 & M3 — `retris.bin` Bring-Up
- **CP15 D-cache clean loop stall (`0x1400_5224`):** `retris.bin` spun on `MRC p15, 0, APSR_nzcv, c7, c14, 3; BNE 0x14005224`. Returning `0x4000_0000` (`Z = 1`) for `(op1=0, crn=7, crm=10|14, op2=3)` broke the loop without overwriting `r15`.
- **SDIO0 (`0x2070_0000`):** Disassembled `0x1400_8A30..0x1400_8A60` and implemented clock-stable/auto-reset semantics on `+0x2C`, then full SDMA block transfers (`CMD17`/`CMD18`/`CMD24`/`CMD25`) backed by a FAT32 `.img` file.
- **NOR Alias (`0x1000_0000`) & Hardware LZMA (`0x20E0_0000`):** Mapping `0x1000_0000` unblocked the firmware pinmap scan, leading directly to the SC6531E `ZIPDEC` decompressor (`0x5A`-prefixed Spreadtrum LZMA). Wrote a zero-dependency native Rust LZMA decoder (`sprd_lzma_decompress`) verified byte-for-byte.
- **`SYST_VALUE` Debounce (`0x8100_300C`):** `fpdoom`'s `sys_timer_ms()` double-reads `SYST_VALUE` until two consecutive reads match, so it must *never* increment on read. Advanced it via CPU cycles in headless mode and wall-clock `Instant` in live GUI mode.
- **SPI1 Status & Keypad Matrix:** Exposed `TX_FIFO_REALLY_EMPTY` (`+0x28` bit 8) and `TX_FIFO_EMPTY` (`+0x34` bit 7, busy bit 8 = 0) to get first pixels in `retris.bin`. Live play caught swapped directions: `KPD_KEY_STATUS` (`+0x2C`) packs **`(col << 4) | row`**, not `(row << 4) | col`.

### Chain-Boot (`sdboot1` → `fpmenu` → `fpdoom` & `fpj2me`)
- **Full chain-boot:** Built `sdboot1.bin`, `fpmenu.bin`, `fpdoom.bin`, and a partitioned FAT32 SD image with `doom1.wad`, achieving live playable Doom 1 through the bootloader menu.
- **UI geometry & orientation:** Implemented dynamic `128×160` ↔ `160×128` framebuffer sizing backed by a `160×128` pixel array, `LCDC` out-of-rect `bg_color` clearing (removing the bottom static strip in Doom), and composed `Rotate` (`F2`) + `Layout` (`F3`) + `KeyRot` (`F4`) auto-rotation (`MADCTL` `0x60` → `90° CCW`, `0xA0` → `90° CW`).
- **SDIO0 write-through persistence:** Added backing-file writeback for `CMD24`/`CMD25` so `fpjvm_err.txt`, RMS saves, and screenshots persist to disk on `--sd`.
- **`fpj2me` `ClassNotFoundException` root cause:** While `blurracing.jar` booted at 30 FPS, `ac1.jar` and `gowb.jar` failed with `ClassNotFoundException: GLoftASCR` even though the class was present inside the JAR. An SDIO read integrity trace proved every sector from `--sd` matched PSRAM byte-for-byte — the bug was inside `fpj2me.bin`'s **8.3 uppercase `.JAR` classpath parser (`0x1401_E70E..0x1401_E74E`)**, not in the emulator's SDIO0 or ARMv5TE core.

---

## Stage 2 — Stock MOCOR / ThreadX Cold-Boot (`flash.bin`)

Goal: cold-boot an unmodified 4 MiB **itel it2163** `flash.bin` from `0x0000_0000` (`CPSR = 0x0000_00D3`).

### 1. CP15 MMU & Dual INTC Dispatch
- Added ARMv5TE MMU translation in `src/cpu/cp15.rs`: 1 MiB sections, 2-level coarse/fine page tables (64 KiB large, 4 KiB small, 1 KiB tiny pages), domain checks, `S`/`R`/`AP` permissions, `DFSR`/`IFSR`/`FAR`, high vectors (`c1.V`), and a lazily allocated 256-entry direct-mapped TLB flushed on `c2`/`c8` and `c1.{M,S,R}` changes (keeping Stage 1 `MMU=0` at zero overhead).
- Replaced the dummy interrupt stubs with `Intc` (`INTC0` `0x8000_0000`, `INTC1` `0x8000_1000`) and wired unmasked IRQ/FIQ entry directly into `Cpu::step`.

### 2. `ADI_RD_DATA` Echoed Offset Bits (`0x8200_000C`)
- **Symptom:** Right after enabling the MMU (`TTBR = 0x043C_0000`), `flash.bin` wrote `0x20A0_0200 = 0x0000_0004` at `pc=0x0000_052C` and branched via `LR=0x0000_6403` into zero-filled PSRAM.
- **Root cause:** `ADI_RD_DATA` (`0x8200_000C`) returned only the 16-bit data without echoing the requested analog offset in **bits `[27:16]`**. The firmware's ADI read wrapper detected the mismatch and jumped into its abort/assert path before unpacking PSRAM.
- **Fix:** Echo `(offset & 0x0FFF) << 16` into `RD_DATA` bits `[27:16]` alongside bit 31 = `0` (ready).

### 3. PMIC Analog Handshake (`0x8200_1000..=0x8200_1FFF`)
- **Symptom:** Boot stalled in the PMIC/LDO polling loop at `0x0000_6ECC` / `0x0000_BDCA`.
- **Fix:** Implemented the SC6531E PMIC analog register bank in `src/periph/adi.rs`:
  - `PWR_PROTECT` (`0x8200_1588`): locked reads `0`, writing key `0x6E7F` unlocks to `0x8000`.
  - Slow-clock calibration (`0x8200_1080..=0x10A8`): `CAL_START → CAL_DONE`, cleared via `CAL_CLR`.
  - ADC (`0x8200_1300..=0x135C`): `ADC_DONE` handshake and valid channel/temp readings (`DEFAULT_TEMP_RAW = 0x0400`).
  - `RTC_SPARE` (`0x8200_11D0 = 0xBB00`), `CODEC` (`0x8200_13D4`), and default LDO supply registers.

### 4. GPIO (`0x8A00_0000`) & Bus Monitor (`0x2040_0000`) → First `ZIPDEC` & UART0
- **Symptom:** After 1.51M real init instructions, `flash.bin` parked at `0x0000_1C2C` (`LR=0x0000_640B`, `r0=2`).
- **Fix:** Added multi-bank `GPIO` (`DATA` masked by `DMSK`, `DIR`, `IEV`, `IE`, `RIS`, `MIS`, `IC`) and `Bus Monitor` R/W storage (`0x2040_0000..=0x2040_0FFF`).
- **Milestone:** Immediately hit **`zip_decodes = 1`**, `unhandled_mmio = 0`, 0 exceptions, and printed the first **UART0 HDLC diag frame** (`~      þ ~`).

### 5. DSP Boot-Ack (`0x3000_0000`) & PMIC EIC (`0x8200_1200`)
- **Symptom:** Stalled inside `dsp_boot_ack` (`0x0000_0C20..0x0000_0C54`) waiting for `[r0, #4] == 1`.
- **Fix:** Implemented `src/periph/dsp.rs` (`0x3000_0FE0 = 3 → 0x3000_0FE4 = 1`, `0x3000_0002` returns `ACK_ALL = 0x0007`, `CMD_START` asserts `INTC0` bit 21, cleared via `0x8B00_0160`).
- Also wired **PMIC EIC** (`0x8200_1200..=0x127C`, `ANA_INT_STS`/`EN` bit 5 → `INTC1` bit 4 / IRQ 36, `BLOCK_RESET` `0x8200_1414` bit 3) with `PBINT` (`1 << 1`) asserted active-high on cold boot (empirically confirmed: `eic_in=0x0002` makes `0x0400_0A28` return `1`, while `0x0000` immediately powers off).

### 6. SFC SPI NOR Command Engine (`0x20A0_0000`) → Demand Paging Live
- **Symptom:** `flash.bin` looped into `SCI_ASSERT` (`0x0000_1CFC → 0x0000_1A86`) because `bl 0x55D08` returned `0x0000_0000` instead of `0x0008_2620`, failing the `"SPRD"`/`"NPAC"` container header check at `0x0000_E534..0xE540`.
- **Fix:** Implemented `Sfc::write32_with_nor` in `src/periph/sfc.rs`:
  - `0x9F` JEDEC ID (`0xEF4016` on chip 0, `0` on unpopulated chip 1)
  - `0x05/0x35/0x15` status regs, `0x06/0x04` WREN/WRDI, `0x01/0x31/0x11` WRSR, `0x4B` unique ID
  - `0x03/0x0B/0x3B/0x6B/0xBB/0xEB` NOR reads
  - `0x02/0x32` page program (1→0 AND semantics + 256-byte wrap) and `0x20/0x52/0xD8` / `0xC7/0x60` erases **strictly in memory** (CPU XIP remains read-only; `flash.bin` on disk is never modified)
- **Milestone:** Cleared `"SPRD"` check and `0x0002_CCF4` NOR NV write (`0x003D_7FE4`); MOCOR enabled demand paging (**`zip_decodes = 5`**, 4 page-fault aborts handled cleanly).

### 7. Digital EIC (`0x8A00_1000`)
- Implemented `src/periph/eic.rs` (`DATA`, `DMSK`, `IEV`, `IE`, `RIS`, `MIS`, `IC`, `TRIG`, `TIME[0..16]`) with active-low `LINE_HEADSET = 1 << 1` default high (unplugged), wired to `INTC0` bit 11.

### 8. itel it2163 VBAT ADC Calibration Curve (`DEFAULT_VBAT_RAW = 3338`)
- **Symptom:** Right after arming `INTC0` and `INTC1`, `flash.bin` entered clean shutdown (`0x0400_2ED0 → 0x0400_19AC → 0x0000_0A1C`).
- **Root cause:** Our initial VBAT raw ADC value (`2568`, borrowed from Nokia 105) decoded under the **itel it2163 NV calibration table** (`[3504, 4200, 1209, 1000]`) to **`3069 mV`** — critical low battery! MOCOR was gracefully shutting down to protect an "empty" battery.
- **Fix:** Set `DEFAULT_VBAT_RAW = 3338` (`~4000 mV` under the it2163 curve).
- **Milestone:** Jumped straight from `zip_decodes = 5` to **`zip_decodes = 27`** (25 demand-paging aborts, including `0x0850_0000` UI resources).

### 9. ARM926EJ-S Base Restored Abort Model → **Official itel Boot Logo** (`v0.2-itel-logo`)
- **Symptom:** Demand-paged load of `sres0001` (`0x0850_0000`) failed its header check after a Data Abort.
- **Root cause:** `LDMIA r1!, {r3-r6}` at `0x0005_33A4` incremented `r1` from `0x0850_0000` to `0x0850_0010` *before* raising the translation abort. After the OS paged in `0x0850_0000` and retried the instruction, it read from `0x0850_0010` instead of `0x0850_0000`.
- **Fix:** Snapshot `cpsr` and `regs` before executing an instruction with `mmu_on`, and restore them before calling `raise_exception(Exception::DataAbort, pc)` when `MmuBus` records a fault (matching ARM926EJ-S Base Restored Abort behavior).
- **Milestone:** Added AHB DMA backing (`0x2010_0000`), and stock `flash.bin` rendered the official red-and-white **itel boot logo** (**`20,480 / 20,480`** non-black pixels, 77 unique colors)!

### 10. AON APB Power Domain, RF Cal, Real Timers/`SYST` & `WFI` → **Live ThreadX RTOS**
- **AON APB power-domain handshake (`0x8B00_0274 → 0x8B00_0278`):** Cleared `SCI_ASSERT` at `0x0002_833B` (`r0=0xEAEA0002`, `r1=5`) by reporting bits `[14:10] = 7` when `0x8B00_0274` bit 25 (`0x0200_0000`) is set (supporting SET/CLR aliases).
- **RF / AFE polls (`0x8800_xxxx`, `0x8D00_xxxx`):** Exposed ready bits on `0x8800_20E0` (bits 28 & 24), `0x8800_2038` (bit 0), and `0x8800_20CC` (bit 16).
- **Real SC6531E timer/`SYST` layout & IRQ table:** Dumped ThreadX's own initialized IRQ table at `0x042C_1A8C` and disassembled `0x0007_D8A0..0x0007_D956` / `0x0003_6CE0..0x0003_6D9C`:
  - Fixed swapped offsets: per-timer **`+0x00 LOAD`, `+0x04 VALUE`, `+0x08 CTRL` (bit 7 = enable, bit 6 = periodic), `+0x0C INT` (bit 0 = `INT_EN`, bit 1 = `INT_RAW`, bit 2 = `INT_MASK`, bit 3 = `INT_CLR`)**.
  - Wired exact `INTC0` bits: `TIM0`/`TIM3` = 4, `TIM1`/`TIM4` = 5, `TIM2` = 6 (26 MHz = 8 CPU cycles/tick), `TIM5` = 9, `SYST` = 24.
- **`WFI` fast-forward & final MMIO stubs:** Handled `MCR p15, 0, rX, c7, c0, 4` (`idle_skip_cycles()`) in headless mode and added R/W backing for `0x8200_3000..=0x3FFF` and `0x8F00_0000..=0x0FFF`.
- **Milestone:** **Live ThreadX RTOS** — **`zip_decodes = 735`**, **`unhandled_mmio = 0`**, **`128` real IRQs** (`INTC0 bit 4 TIM0: x101`, `INTC0 bit 21 DSP: x27`), **`WFI: x23,069`**, and SDIO0 `CMD0` card probe!

### 11. PMIC RTC (`0x8200_1180..=0x11B8`) & ARM926EJ-S `WFI` Wake Semantics → Zero Asserts
- **Symptom:** Trapping `SCI_ASSERT` directly at `0x0000_1CFC` (before it tailed into `0x0000_1A86` / `0x0000_1C2C`) caught the real caller at **`step = 54,708,002`, `LR = 0x0000_A7ED`** (`0x0000_A7CA..0x0000_A7F4`), right after 100 × 20 ms sleeps (`101` `TIM0` ticks).
- **Root cause:** The firmware's RTC driver wrote time fields to `0x8200_1190..=0x119C` and polled RAM state `0x042C_25F8` bits `[11:8]` waiting for the RTC ISR (`0x0000_A676`, `irq = 66`, `INTC2` bit 2) to clear them via `0x8200_11B4` (`RTC_INT_STS`) and `0x8200_11B8` (`RTC_INT_CLR`). Our `Adi` model didn't latch RTC field-update done bits or assert `ANA_INT_RTC` (bit 2 of `0x8200_1020`) → `INTC1` bit 4 (IRQ 36).
- **Fix (PMIC RTC):** Implemented `0x8200_1180..=0x11B8` in `src/periph/adi.rs` (default day `0x20D1` = 2023-01-01, `SET` writes update counters and latch bits `[11:8]`, `ALARM` writes latch bits `[15:12]`, `INT_EN`/`INT_STS`/`INT_CLR`, `ANA_INT_RTC` → `INTC1` bit 4) and widened `Sc6531eBus::read16`/`write16` fast paths from `0x8200_1400..=0x23FF` to `0x8200_1000..=0x23FF`.
- **Follow-up finding (`WFI` with `CPSR.I = 1`):** Once RTC cleared cleanly, MOCOR entered tickless `WFI` at `0x4000_014C` **with `CPSR.I == 1`** (followed by a 256-iteration wake delay at `0x4000_0180..0x4000_018C`) for multi-second `TIM0` sleeps (`LOAD = 0x2CCC` ≈ 350 ms, `LOAD = 0x17F9D` ≈ 3.0 s). Per ARM926EJ-S TRM §2.3.7, `WFI` wakes on any unmasked `INTC` IRQ/FIQ regardless of `CPSR.I/F`. Removed the `CPSR.I` gate in `src/main.rs` and raised `idle_skip_cycles()` cap from `208_000` (1 ms) to `208_000_000` (1 s) in `src/bus/sc6531e.rs`.
- **Milestone:** **Zero asserts and zero unhandled MMIO across `37.13` simulated seconds** (`cycles = 7,723,467,674` in 150M steps, **`29,448` real IRQs**, **`29,423` WFIs**, **`zip_decodes = 732`**, `unhandled_mmio = 0`).

### 12. Diagnosing the 1 ms `TIM0` Loop (`0x0002_8CEF`) & Locking `SYST_VALUE` to 208 MHz
- **What `0x0002_8CEF` is doing:** `0x0002_8CBE..0x0002_8CEE` (`Sleep_Enter`) returns from the SRAM `WFI` stub (`0x4000_014C..0x4000_0194`) into the `TIM0` ISR (`0x0000_BB98` → `0x0000_BEE0` → `0x0000_F0F4` `_tx_timer_interrupt` → `0x0005_50AD`).
- **Root cause (clock skew):** `SYST_VALUE` (`0x8100_300C`) was still ticking at the fast headless default `syst_cycles_per_ms = 2_080` (**100× faster** than `TIM0` at 32.768 kHz). Every 1 ms `TIM0` wake saw `SYST_VALUE` jump ~100 ms, so `0x0002_8D00` stepped `482 ms → 382 ms` and immediately overwrote `TIM0` with `r1 = 1 ms`.
- **Fix:** In Stage 2 cold-boot (`args.bin.is_none()` in `src/main.rs`), lock `bus.timer.syst_cycles_per_ms = 208_000` (exact 208 MHz 1 kHz ratio matching `TIM0` 32.768 kHz and `TIM2` 26 MHz) on the first `WFI`. Added regression test `syst_208mhz_ratio_matches_tim0_32k_tick`.
- **Finding:** With `SYST_VALUE` locked to `TIM0`, ThreadX's software timer wheel counts down accurately (1 ms per tick) and wakes up at `t = 18.975 s` for demand-paged `ZIP #734..#736`. However, **0 `0x08xx_xxxx` app pages** run between `t = 7.6 s` and `t = 10.96 s` — the last app thread right after `ZIP #733` (`LR = 0x0807_44F5` at `step = 25,554,429`) blocked forever on **`tx_queue_receive(0x0428_7EB8, TX_WAIT_FOREVER)`** via `0x0001_3B4A`.

### 13. ThreadX RAM X-Ray: `T_P_APP` Deadlocked on `Mutex_Stack` (`0x3010_0320` Secondary DSP SHM)
- **ThreadX X-ray:** Dumping `0x0428_7EB8` / `0x0428_7EC8` (`"MUTE"` = `TX_MUTEX`, `"Mutex_Hw"` / `"Mutex_Stack"`) and scanning all 55 `TX_THREAD` (`"THRD"`) control blocks revealed that **`T_P_APP` (`0x0408_28A0`)** was the only `MUTEX`-suspended thread in the OS — blocked on **`Mutex_Stack` (`0x0428_7E88`)**, owned by thread **`0x0409_A7FC`**.
- **Root cause:** `0x0409_A7FC` was running `0x0400_D51E..0x0400_D578`: it copied 272 bytes to a *second* DSP shared-memory window at **`0x3010_0000`**, pulsed `AON_APB` reset bit 26 (`0x8B00_1068` / `0x8B00_2068`), cleared `*(uint8_t*)(0x3010_0320) = 0`, and spun forever in `while (*(uint8_t*)(0x3010_0320) == 0) tx_thread_sleep(1);`. Because `0x3010_0000` wasn't mapped (nor in `is_mmio_space()`), `unhandled_mmio` stayed `0` while `T_P_APP` was deadlocked forever.
- **Fix:** Added a 64 KiB `shm2` window (`0x3010_0000..=0x3010_FFFF`) to `src/periph/dsp.rs` and wired all access widths (`read8/16/32`, `write8/16/32`) in `src/bus/sc6531e.rs`. Writing bit 26 to `0x8B00_2068` calls `dsp.release_shm2()`, arming the ready byte so the first poll of `0x3010_0320` returns `1` (even after `0x0400_D554` clears it to `0`), and subsequent writes of `0` clear it cleanly. Added regression test `dsp_shm2_3010_handshake_on_aon_reset_release`.
- **Milestone:** Unblocked `0x0409_A7FC` — **`zip_decodes` jumped from `735` → `748`** (`+13` new demand-paged chunks, unique exception vector hits `525` → `537`), `unhandled_mmio = 0`, **0 asserts** across `44.22 s`.

### 14. Second ThreadX X-Ray: `0x4000_0130`, `0x0827_32FD`, and the `0x8B00_0140` IPC Doorbell
- **`0x4000_0130..0x4000_0138`:** Simply the 32-iteration pre-`WFI` delay inside `Sleep_Enter()` (`0x4000_0100..0x4000_0194`) when deep sleep (`r0 == 0`) is allowed.
- **Confirmed `0x3010_0320` worked:** `0x3010_032C` was populated (`0x0000_695F`), `0x3010_0320` was consumed and cleared to `0`, and `0x0409_A7FC` advanced past `0x0400_D571` through `ZIP #734..#746` and acquired `Mutex_Hw` (`0x0428_7EC8`) while still holding `Mutex_Stack` (`0x0428_7E88`).
- **Exact next wait (`0x0827_32EC..0x0827_331E`):** `0x0409_A7FC` sends a 7-byte IPC command (`[01, A1, FC, 03, 00, 00, 01]`) via `0x0813_21F0 → 0x0400_8E60` into **`SHM2 +0x400` (`0x3010_0400`)**, rings the ARM→CP doorbell **`0x8B00_0140 = 0x2000` (bit 13)**, and loops on `0x0807_522E(1)` (`((uint8_t*)0x042C_6DC0)[1] != 0`), then sends a 4-byte command and loops on `flag[2] != 0`.
- **IPC ISR mapping (`INTC0` bits 29 & 30):**
  - `0x0400_9008` (`INTC0` bit **30**): TX-ack ISR, clears `0x8B00_0160` bit 15 (`0x8000`).
  - `0x0400_902A` (`INTC0` bit **29**): RX-msg ISR, clears `0x8B00_0160` bit 14 (`0x4000`) and reads the CP reply from `SHM2`.
- **Fix:** Wired `0x8B00_0140` bit 13 (`ARM_TX_DOORBELL`) → bit 15 (`CP_TX_ACK`, `INTC0` bit 30) in `src/periph/dsp.rs` + `src/bus/sc6531e.rs` and extended `dsp_shm2_3010_handshake_on_aon_reset_release`. (The TX-ack alone clears TX-busy; unblocking `0x042C_6DC0[1]`/`[2]` requires modeling the CP/DSP2 RX reply payload over `INTC0` bit 29.)

---

## Current Frontier
At **`step = 150,000,000` (`cycles = 9,197,032,203`, `t = 44.22 s`)** with **zero asserts and zero unhandled MMIO**:
- `PC = 0x0002_89F0`, `CPSR = 0x2000_00F3`, `T = 1`, `MMU = 1`, `V = 0`
- `zip_decodes = 748`, `unhandled_mmio = 0`, `537` unique exception vector hits
- IRQs fired (`36,659` total): `INTC0 bit 4` (`TIM0`) `x36,630`, `INTC1 bit 4` (`PMIC RTC`) `x2`, `INTC0 bit 21` (`DSP`) `x26` + `x1` via `0x0000_EDB8`
- `WFI`: `x36,634`
- Framebuffer: red-and-white **itel** boot logo (`20,480 / 20,480` non-black, `77` unique colors; `0x040D_3300`).

Next step: inspect the CP→ARM RX packet parser behind `0x0400_902A` (`INTC0` bit 29) and the callers of `0x0807_5254(1|2, 1)` to model the minimal exact IPC reply for `[01, A1, FC, 03, 00, 00, 01]`, releasing `Mutex_Stack` and `T_P_APP`.

### 15. BT/CP2 SHM2 Doorbell Routing (`0x8B00_0160`) & HCI Command Complete Reply
Disassembling the SHM2 TX sender (`0x0400_8E90..0x0400_8F00`) and both IPC ISRs (`0x0400_9008` TX-ack, `0x0400_902A` RX-ready) revealed the exact SC6531E IPC doorbell contract:
- `0x3010_0400` (`OFF_SHM2_TX_BUF`), length `0x3010_03FC` (`OFF_SHM2_TX_LEN`): ARM→BT/CP2 HCI Command (`[01, A1, FC, 03, 00, 00, 01]`).
- `0x3010_05F4` (`OFF_SHM2_RX_BUF`), length `0x3010_03F8` (`OFF_SHM2_RX_LEN`): BT/CP2→ARM HCI Event.
- **`0x8B00_0160`** (`+0x20`) serves as **both** the W1C clear register (bits 2/3, 14 `CP_RX_READY`, 15 `CP_TX_ACK`) **and** the ARM→CP doorbell register (bit 12 `ARM_RX_ACK`, bit 13 `ARM_TX_DOORBELL`). Initially routing bits 12/13 only on `0x8B00_0140` silently dropped the firmware's `orrs r0, #(1 << 13); str r0, [r1, #0x20]` write at `0x0400_8EFE`.
- **Fix (`src/periph/dsp.rs`):** `Dsp::write_int_clr` now clears only non-doorbell status bits and dispatches bits 12/13 to `write_int_set`. On bit 13, it asserts bit 15 (`CP_TX_ACK` → `INTC0` bit 30), posts a standard HCI Command Complete `[04, 0E, 04, 01, op_lo, op_hi, 00]` to `0x3010_05F4` (len `7` at `0x3010_03F8`), and asserts bit 14 (`CP_RX_READY` → `INTC0` bit 29). On bit 12 (`ARM_RX_ACK`), it clears `0x3010_03F8 = 0`.
- **Verification:** The `0xFCA1` HCI Command Complete round-trip completed end-to-end (`step=25,636,660` TX doorbell `0xC000` → `step=25,637,260` `ISR_TX` `0x0400_9014` → `step=25,638,136` `ISR_RX` `0x0400_9036` → `step=25,644,232` `ARM_RX_ACK` `0x0400_8E4A`, `rx_len: 7→0`). `dsp_shm2_3010_handshake_on_aon_reset_release` updated to exercise `0x8B00_0160`; **`65/65` tests pass**, `0` warnings.
- **New Frontier (`--steps 150000000`):** `PC = 0x0002_88F0`, `cycles = 9,210,132,575` (`t = 44.28 s`), `CPSR = 0x0000_00F3`, `zip_decodes = 750` (+2), `unhandled_mmio = 0`, `36,726` IRQs (`TIM0`: `x36,695`, `DSP`: `x26` + `x1`, `IPC/RTC`: `x3` + `x1`), `WFI`: `x36,700`. Framebuffer remains the `128×160` itel boot logo (`20,480 / 20,480` non-black, `77` unique colors). `0x0409_A7FC` (`runs=3475`, `state=4` SLEEP, still holding `Mutex_Stack` `0x0428_7E88` with `T_P_APP` at `runs=19` waiting) sits in demand-paged BT init with return address `0x0827_32FD` on its stack (`sp=0x0409_CBD8`).
- **Next step:** Disassemble `0x0827_32FD` (the BT init routine calling `0xFCA1`) to see why `0x0409_A7FC` slept instead of advancing to the 4-byte follow-up command (`0x0827_330A`) and releasing `Mutex_Stack`.

### 16. Exact HCI Event Hex Strings (`0x0400_90B0..0x0400_90E8`), `Mutex_Stack` Released & `zip_decodes = 1,394`
Disassembling `0x0827_32A0..0x0827_3354`, `0x0807_522E`/`0x0807_5254`, and the SHM2 RX consumer (`0x0400_8D80..0x0400_8E4C`) revealed why the generic 7-byte reply `[04, 0E, 04, 01, A1, FC, 00]` was ignored:
- `0x0807_522E`/`0x0807_5254` are **byte** getters/setters on `0x042C_6DC0[0..3]` (not `u32` words).
- The RX consumer hex-formats the first 14 incoming bytes with `"%02x"` (`0x0400_90E8`) and compares them with `strncmp` against three literal strings:
  - Flag 1 (`0x0400_90B0`): `"040e0601a1fc000001"` — 9-byte `0xFCA1` Command Complete echoing `tx[5..7]` (`[0x00, 0x01]`)
  - Flag 2 (`0x0400_90D8`): `"040e0401030c00"` — 7-byte standard HCI Reset (`0x0C03`) Command Complete
  - Flag 3 (`0x0400_90C4`): `"040e0601a1fc000000"` — 9-byte `0xFCA1` Command Complete echoing `[0x00, 0x00]`
- **Fix (`src/periph/dsp.rs`):** For opcode `0xFCA1` with `tx_len >= 7`, return the 9-byte `[0x04, 0x0E, 0x06, 0x01, 0xA1, 0xFC, 0x00, tx[5], tx[6]]` reply; keep the 7-byte Command Complete reply for all other HCI opcodes (including `0x0C03`). Updated `dsp_shm2_3010_handshake_on_aon_reset_release` (`65/65` tests pass, 0 warnings).
- **Result:** Massive Stage 2 breakthrough!
  - `0x042C_6DC0[0..4]` became `[0, 1, 1, 0]`, followed by a full BT init command stream (`0xFCA1`, `0x0C03`, `0x1005`, `0x0C33`, `0x0C18`, `0x0C17`, `0x0C01`, `0x0C44`, `0x0C45`, `0x0C24`, `0x080F`, `0x0C1A`, ...).
  - **`Mutex_Stack` (`0x0428_7E88`) released (`own_cnt = 0`).**
  - **`T_P_APP` (`0x0408_28A0`) unblocked** (`runs: 19 → 47`, `state: 13 MUTEX → 7 EVFLG`); `0x0409_A7FC` finished BT init (`runs: 3475 → 22`, `state = 5` QUEUE).
  - **`zip_decodes` jumped `750 → 1,394` (+644 new demand-paged LZMA pages!)**, `1,154` unique exception vector hits, `cycles = 39,355,277,554` (`189.21 s`).
  - The framebuffer **cleared the itel boot logo** (`0 / 20,480` non-black) before hitting a new `SCI_ASSERT` at **`step = 63,419,460`, `LR = 0x0400_FBA7`**, `SP = 0x0434_C6A0`, `r0 = 0x0002_C4C2`, `r1 = 0x0002_BF20`, `r2 = 0x8100_3000`.
  - **`80` new unhandled MMIO accesses** appeared (`0x8A00_2xxx`, `0x8900_00xx`).
- **Next step:** Disassemble `0x0400_FBA7` (trap `--stop-pc 0x00001cfc` at `step=63,419,460`) and identify the `0x8A00_2xxx` and `0x8900_00xx` peripherals.

### 17. Framebuffer Timeline, 180s Software Watchdog (`0x0400_FBA7`) & `unhandled_mmio = 0`
- **Framebuffer timeline (checked every 100k steps):** Only two distinct frames were produced before the assert — Frame #00 (`step = 18.0M`, `t = 0.14 s`, `128×160`, `20,480 / 20,480` non-black, `77` unique colors — the **itel** logo) and Frame #01 (`step = 41.6M`, `t = 7.66 s`, `0 / 20,480` non-black — cleared to black). No intermediate UI/animation frame was rendered before the assert.
- **`0x0400_FBA7` (`SCI_ASSERT`) root cause:** Disassembling `0x0400_FB7A..0x0400_FBAC` showed it is a **ThreadX software watchdog checker** (`elapsed = now_ms - start_ms > timeout_ms → SCI_ASSERT`). At `step = 63,419,457`, entry `r4 = 0x0428_7AB0` (`tag0 = 0x0001_76A4`) tripped with `start_ms = 27,218`, `now_ms = 208,660`, `elapsed = 181,442 > timeout_ms = 180,000`. (`r0 = 0x0002_C4C2`/`0x0002_C4BF` and `r1 = 0x0002_BF20` are runtime values rather than readable ROM strings.)
- **Newly reached MMIO wired (`src/bus/sc6531e.rs`):** All 80 unhandled MMIO hits came from **`0x8900_0000..=0x8900_0FFF`** (`sim0_8900`, SIM0 controller) and **`0x8A00_2000..=0x8A00_2FFF`** (`aux_8a00_2000`, auxiliary block with `0x9999` unlock key at `+0x38`). Added clean R/W `HashMap` register stores and regression test `sim0_8900_and_aux_8a00_2000_rw` (`66/66` tests pass, `0` warnings).
- **Verified recon (`--steps 150000000 --stop-pc 0x00001cfc`):** **`unhandled_mmio = 0`**, `zip_decodes = 1,394`, `cycles = 39,354,680,945` (`t = 189.21 s`), `step = 63,424,508`, `WFI = 4,682`, `4,736` IRQs.
- **Next step:** Run a ThreadX X-ray around `t ≈ 30 s` to find which task owns watchdog entry `0x0428_7AB0` (`tag0 = 0x0001_76A4`, armed at `t = 27.2 s`) and what event/flag `T_P_APP` (`state = 7` EVFLG) is waiting on so it finishes before `180 s` and draws the home screen.

### 18. `LCDC` Frame-End IRQ (`INTC0` bit 22) & Live Animated itel Boot Screen!
- **ThreadX X-ray breakthrough:** `T_P_APP` (`0x0408_28A0`) was suspended on `TX_EVENT_FLAGS_GROUP` **`"LCD_SYNC"` (`0x0428_67C8`)**, waiting for the `LCDC` frame-end interrupt (`LCDC+0x110 = 1`, `INTC0` bit 22 enabled at `0x0001_D4FC`). Previously `Lcdc` only returned bit 0 = 1 statically on `+0x11C` for Stage 1 polling and never asserted `INTC0` bit 22.
- **Fix (`src/periph/display.rs`, `src/bus/sc6531e.rs`):** Tracked `irq_en` (`+0x110`), `irq_raw` (`+0x11C`, asserted on `CTRL` `+0x00` bit 3 `START_REFRESH`), W1C clear (`+0x114`), and masked status (`+0x118`) in `Lcdc` (keeping `read32(0x11C)` returning `irq_raw | 1` for Stage 1 compatibility), and wired `Lcdc::irq_asserted()` to **`INTC0` bit 22**. Added regression test `lcdc_frame_end_irq_fires_intc0_bit22_and_clears` (**`67/67` tests pass**, `0` warnings).
- **Result — LIVE BOOT ANIMATION!**
  - **Zero `SCI_ASSERT`s across all 150M steps** (`--stop-pc 0x00001cfc` never fired!), `cycles = 3,002,993,731` (`t = 14.44 s`), **`zip_decodes = 1,648`** (+254), **`unhandled_mmio = 0`**, `1,379` unique exception vector hits, `WFI = 447`, `620` IRQs (including **`96` real `LCDC` frame-end IRQs** at `LR = 0x0001_D560` and `445` `TIM0` ticks).
  - Rendered the full colorful **itel it2163 boot animation** (captured as `mocor_lcdirq_02.png` `1,891` px / `81` colors → `mocor_lcdirq_04.png` `13,698` px / `266` colors → **`mocor_lcdirq_06.png` `20,480 / 20,480` non-black px / `310` unique colors** — red, yellow, blue, cyan, green, orange, slate diamonds!).
  - `T_P_APP` surged from `runs = 47` to **`runs = 155`**.
- **New frontier:** By `step = 150M` (`t = 14.44 s`), the CPU spends ~23.5M iterations in a tight Thumb loop at `PC = 0x0002_5F5C..0x0002_5F60` (`CPSR = 0x0000_00B3`, `T = 1`, zero asserts). Next step: disassemble `0x0002_5F5C` and run a longer step budget (or GUI run!) past the animation into the MOCOR home screen.

### 19. AHB DMA Channel Pause Handshake (`0x2010_1000..=0x2010_1FC0`) & `zip_decodes = 2,174`
- **Root cause:** Disassembling `0x0002_5F56..0x0002_5F60` showed a hardware pause/ack poll (`[r4, #0] |= 1; while (!([r4, #0] & (1 << 16))) {}`). Tracing `r4` revealed `0x2010_1180`, then `0x2010_11C0` — the **SC6531E AHB DMA channel pause registers** (`0x2010_1000 + ch * 0x40`).
- **Fix (`src/bus/sc6531e.rs`):** For writes in `0x2010_1000..=0x2010_1FFF` where `(addr & 0x3F) == 0`, mirror bit `0` (pause request) to bit `16` (paused ack). Added regression test `ahb_dma_pause_handshake_2010_1180` covering `0x2010_1180`, `0x2010_11C0`, and `0x2010_1200` (**`68/68` tests pass**, `0` warnings).
- **Verified recon (`--steps 250000000 --stop-pc 0x00001cfc`):**
  - `0x0002_5F5C` completely cleared!
  - **`zip_decodes = 2,174` (+526 new demand-paged pages!)**, **`unhandled_mmio = 0`**, `1,770` unique exception vector hits, `WFI = 636`, **`735` IRQs** (`TIM0`: `x550`, **`LCDC`: `x104`**, `DSP`: `x26` + `x1`, `0x0005_513C`: `x24`, `0x4000_0014`: `x18`, ...).
  - Never hit `0x0000_1CFC` (`SCI_ASSERT`), instead entering the halt/fault tail **`PC = 0x0000_1C2C`** (`x113,985,349`, around `step ≈ 136M`), `cycles = 29,580,618,083` (`t = 142.21 s`), `CPSR = 0x2000_00F3`.
- **Next step:** Trap `--stop-pc 0x00001c2c` (check `LR`, `SP`, `r0..r3`) and capture the extra 8 `LCDC` frames (`#97..#104`) rendered before `0x0000_1C2C`!

### 20. `LCDC` `OSD1` Status Bar Discovered (SIM1, SIM2 & Battery!) & `0x0000_1C2C` Trace
- **`LCDC` refreshes `#97..#104` root cause:** On refreshes `#90..#104`, MOCOR **disabled `IMG` layer 0** (`LCDC+0x20 = 0x4250`, bit 0 = 0) and rendered through **`OSD1` (`+0x50`, `+0x54`, `+0x5C`, `+0x60`, `+0x68`)**, which `Lcdc` does not composite yet — that is why our `Gc9106` framebuffer read `0` non-black even though real UI buffers were populated in PSRAM:
  - Refresh `#97` (`step = 81,452,079`, `t = 13.67 s`): `OSD1` `+0x54 = 0x0103_4CC0` → **`0x040D_3300`** (`128×160`, `20,480 / 20,480` px, `77` colors) + `0x040E_D500` (`20,480 / 20,480` px, `74` colors — crisp **itel** logo).
  - Refresh `#104` (`step = 82,860,853`, `t = 13.68 s`): `OSD1` `+0x50 = 0x0000_0030` (ARGB8888/32-bit overlay format), `+0x54 = 0x010A_6C40` → **`0x0429_B100`** (**`128×18` top status bar**, `532 / 2,304` non-black px when read as RGB565). Viewing `osd_r104_0429b100.png` clearly shows **two SIM card icons (SIM1, SIM2), a middle status icon, and the battery icon on the right**!
- **`0x0000_1C2C` exact caller:** `0x0000_356F` called **`0x0000_1A86`** (power-off/reset) at **`step = 88,094,047` (`t = 140.04 s`)**, `SP = 0x0427_1C80`, `r0 = 0x0427_1C8C`, which then entered `0x0000_1C2C` (`LR = 0x0000_78B3`, `r0 = 8`) at **`step = 136,014,651`** (`t = 140.57 s`).
- **Next step:** Add `LCDC` **`OSD1` (`+0x50..+0x68`)** compositing (supporting both RGB565 and ARGB8888) in `src/periph/display.rs` + `src/bus/sc6531e.rs`, and inspect `0x0427_1C8C` / `0x0000_3566` to see what triggered the `t = 140.04 s` shutdown.

### 21. Live Composited MOCOR UI (Dual SIM, BT & Green Battery!) + `threadx_os.c:682` Assert
- **`OSD1` exact format (`LCDC+0x50..+0x68`):**
  - `+0x50` `ctrl`: `(ctrl & 0x30) == 0x30` selects **ARGB8888** (`0xAARRGGBB`, 4 B/px — e.g. `0x0000_0030` on `#104`); otherwise **RGB565** (2 B/px — e.g. `0x0000_4254` on `#97`).
  - `+0x54`: base address (`addr >> 2`); `+0x5C`: `(H << 16) | W`; `+0x60`: pitch (px); `+0x64`: `(Y << 16) | X`; `+0x68`: global alpha (`0..255`).
- **Fix (`src/periph/display.rs`, `src/bus/sc6531e.rs`):** Added `OsdFormat` / `OsdLayer` and ARGB8888 alpha-blended compositing onto `Gc9106`. Partial `OSD1` overlays (such as the `128×18` top status bar) preserve existing pixels outside their rectangle instead of clearing the framebuffer to `bg_color`. Added `lcdc_osd1_rgb565_and_argb8888_partial_overlay` (**`69/69` tests pass**, `0` warnings).
- **Result — LIVE COMPOSITED MOCOR UI!**
  - Refresh `#97` (`t = 13.67 s`, `comp_r97.png`): `20,480 / 20,480` non-black, `77` colors — crisp red & white **itel** wallpaper.
  - Refresh `#104` (`t = 13.68 s`, **`comp_r104.png`**): `20,344 / 20,480` non-black, **`84` colors** — **Dual SIM 1 & SIM 2** (orange `!` = No SIM), blue **`BT`** icon (Bluetooth ON from our SHM2 HCI init!), and **green ~80% battery icon** (from our calibrated `DEFAULT_VBAT_RAW = 3338`) alpha-blended cleanly over the red/white **itel** screen!
- **`0x0000_356F → 0x0000_1A86` (`t = 140.04 s`) decoded:**
  - `r0 = 0x0427_1C8C`: **`"ASSERT: Error 0xb,The queue was full"`**
  - `r1 = 0x0001_20F4`: **`"RTOS/source/src/c/threadx_os.c"`**, `r2 = 682` (`0x2AA`).
- **Next step:** Inspect which ThreadX message queue overflowed at `t = 140.04 s` (over 2 minutes after `#104` rendered) and why the phone didn't transition from the boot screen with status bar into the idle clock/home screen!

### 22. `Q_P_LAYER1` Overflow Root Cause & Healthy `T_P_APP` / `T_LCD` Verification
- **Overflowing queue identified:** Scanning all ThreadX `TX_QUEUE` (`0x5155_4555`) control blocks at `t = 140.04 s` (`step = 88,094,047`, `threadx_os.c:682`) pinpointed **`Q_P_LAYER1` (`0x0409_9EE4`, `enq = 40 / cap = 40`, `avail = 0`)**.
- **Blocked consumer:** **`T_P_LAYER1` (`0x0409_9E28`, the GSM Layer 1 baseband task)** stayed at `runs = 1`, waiting on `EVFLG "T_P_LAYER1"` (`0x0409_9F1C`, `cur_flags = 0`) via `0x0003_AAC1`. At `t = 13.68 s`, `Q_P_LAYER1` already had `enq = 3 / 40`; periodic GSM timers keep posting until all 40 slots overflow at `t = 140.04 s` because the unemulated GSM DSP/TDMA baseband core (`INTC0` bit 21 / `0x3000_xxxx`) never wakes `T_P_LAYER1`.
- **UI threads are completely healthy:** Right after refresh `#104` (`t = 13.68 s`):
  - **`T_P_APP` (`0x0408_28A0`)**: `runs = 167`, peacefully idle on its main queue **`"Q_P_APP"` (`0x0408_295C`)**.
  - **`T_LCD` (`0x0428_6800`)**: `runs = 149`, peacefully idle on **`"LCD TASK SEMAPHORE"` (`0x0428_6798`)**.
- **Keypad wake sanity check:** Driving `bus.keypad.set_key(0x11, true/false)` + `INTC0` bit 9 woke `T_P_APP` cleanly (`runs: 167 → 217`), confirming MOCOR's main UI loop is live and responsive!
- **Next step:** Wire `Keypad` → `INTC0` automatically for live Stage 2 GUI interaction (keeping Stage 1 unaffected), and investigate how to transition MOCOR past the boot-completion screen (and/or model minimal GSM DSP TDMA/frame acks to keep `T_P_LAYER1` draining `Q_P_LAYER1`).

### 23. Automatic Keypad → `INTC0` Bit 9 IRQ & GUI `WFI` Fast-Forward
- **`Keypad` IRQ (`src/periph/keypad.rs`, `src/bus/sc6531e.rs`):** Added `REG_INT_EN` (`+0x04`), `REG_INT_MASK` (`+0x0C` = `raw & en`), `KEYPAD_INTC0_BIT = 9`, `Keypad::irq_asserted()`, `Sc6531eBus::sync_keypad_irq()`, and `Sc6531eBus::set_key()`. Verified live that MOCOR sets `KPD_INT_EN = 0xFFF`. Added regression test `keypad_irq_asserts_intc0_bit9_and_clears` (**`70/70` tests pass**, `0` warnings).
- **GUI `WFI` fast-forward (`src/ui/mod.rs`):** Added `take_wfi()` clock skip in the `eframe` step loop (matching `--headless`/`--recon`, zero impact on Stage 1) and called `self.bus.sync_keypad_irq()` after polling keyboard input so live GUI cold-booting of `flash.bin` runs smoothly.
- **Post-`#104` keypress trace:** Injecting `LSOFT` (`0x00`) and `CENTER` (`0x11`) cleanly raised `INTC0` bit 9 (`0x0000_0200`) and woke `T_P_APP` (`runs: 167 → 199 → 217`), with **no new `LCDC` refreshes past `#104`** yet — notably, `KPD_INT_RAW` remained `0x1` across `LSOFT up` and `CENTER down`, pointing straight to `INTC0` bit 9's ISR (`0x0000_BB99`) as the next inspection target!
- **Next step:** Disassemble `0x0000_BB99` (`INTC0` bit 9 keypad ISR) to see which register/bit clears `KPD_INT_RAW` and why `LSOFT`/`CENTER` did not open the menu or trigger `LCDC` refresh `#105`.

### 24. Fixed GUI vs. `--recon` `SYST_VALUE` Divergence
- **Root cause:** `EmulatorApp::new()` in `src/ui/mod.rs` unconditionally enabled wall-clock realtime `SYST_VALUE` (`bus.timer.set_realtime_syst(true)`) even for Stage 2 (`--flash` only), overwriting `SYST_VALUE` every 4,096 steps while `TIM0` jumped ahead on `WFI` fast-forwards — and never locked `syst_cycles_per_ms = 208_000` on first `WFI` like `src/main.rs` does. That `SYST` ↔ `TIM0` desync caused non-deterministic flickering / `0 → 25 FPS → 0 FPS` timing across live GUI runs.
- **Fix (`src/ui/mod.rs`, `src/main.rs`):** Added `realtime_syst: bool` (`args.bin.is_some()`) via `EmulatorApp::with_syst_mode` and `ui::run(cpu, bus, realtime_syst)`. Stage 1 (`--bin`) keeps wall-clock realtime `SYST_VALUE` unchanged; Stage 2 (`--flash` only) keeps cycle-driven `SYST_VALUE` and locks `syst_cycles_per_ms = 208_000` on first `WFI`, matching `--recon` deterministically.
- **Verified:** `cargo test --offline` **70/70 passed**, `cargo build --offline --release` clean (**0 warnings**).

### 25. FULL MOCOR Home Screen Locked (`00:00`, `01/01/2021 FRI`, `Insert SIM`, `Menu / Contacts` + Status Bar!)
- **Root cause of the home screen flash & overwrite (`COMMIT #08..#13`):**
  - `COMMIT #08` (`step = 82,822,620`): `IMG0` (`+0x20 = 0x4250`, bit 0 = 0) pointed at **`0x040D_D400`** (the vibrant pink/yellow/green/blue `itel` wallpaper, `157` colors), with `OSD1` (`+0x50 = 0x0030`) pointing at **`0x041F_6C00`** (full-screen ARGB8888 text: `00:00`, `01/01/2021 FRI`, `1 Insert SIM`, `2 Insert SIM`, `Menu / Contacts`).
  - `COMMIT #09/#11`: Partial `128×18` `OSD1` status-bar overlays (`0x042A_0300`, `0x0429_B100`) arrived with `IMG0` (`bit 0 = 1`) still pointing at the stale red logo (`0x040D_3300`).
  - `COMMIT #13`: Final self-flip (`IMG0 == OSD1 == 0x040D_3300` RGB565) assumed hardware writeback into `0x040D_3300`, which isn't written back yet — overwriting the screen with the stale red logo.
- **Fix (`src/periph/display.rs`, `src/bus/sc6531e.rs`):**
  - Composite `IMG0` (`img_ctrl & 0x30 == 0x10`) underneath full-screen `OSD1` ARGB8888 overlays.
  - Preserve the existing framebuffer on partial `OSD1` ARGB8888 overlays even when `IMG0` bit 0 is set.
  - Keep `has_composited_frame` across redundant RGB565 self-flips (`IMG0 == OSD1`).
  - Added regression test `lcdc_img0_4250_plus_full_osd1_argb8888_composites_wallpaper_and_partial_bar` (**`71/71` tests pass**, `0` warnings).
- **Result (`mocor_home_complete.png`):** Steady-state **`128×160`**, **`18,253 / 20,480`** non-black px, **`148`** unique colors — **Dual SIM 1/2 (`!`), blue `BT`, green battery, `00:00`, `01/01/2021 FRI`, `1 Insert SIM`, `2 Insert SIM`, `Menu / Contacts`** over the vibrant **pink/yellow/green/blue `itel` wallpaper**!
- **`0x0000_BB99` discovery:** Disassembling `0x0000_BB98..0x0000_BC0C` proved **`INTC0` bit 9 (`0x0000_BB99`) is `TIM5`, NOT `KEYPAD`**! Next step: find the true `KEYPAD` `INTC0` bit from `0x8700_0000` driver init so `Z` (`Menu`) / `X` (`Contacts`) open the menus live!

### 26. `INTC0` Bit 12 Keypad ISR Verified, GUI `WFI` Per-Frame Cap & Live `[LCDC]` Trace
- **Keypad IRQ rewired (`src/periph/keypad.rs`, `tests/sc6531e_bus.rs`):** Updated `KEYPAD_INTC0_BIT` from `9` (`TIM5`) to **`12`**, restored the accidentally dropped `REG_INT_MASK` (`+0x0C`) arm in `Keypad::read32`, and updated the test to `keypad_irq_asserts_intc0_bit12_and_clears` (passing). Kept `REG_KEY_STATUS` (`+0x2C`) returning `code as u32` / `0x08` to preserve Stage 1 regression tests (`gc9106_caset_raset_ramwr_and_lcdc`, `keypad_matrix_press_release_queue_and_clear`).
- **GUI `WFI` speedrun fixed (`src/ui/mod.rs`):** The previous `break;` only exited the inner `for _ in 0..STEP_CHUNK` loop while the outer `while start.elapsed() < FRAME_BUDGET` loop kept chaining `idle_skip_cycles()` skips (up to 1 s of simulated time per WFI), blasting `126 s` of idle uptime straight into the `Q_P_LAYER1` halt (`PC: 0x0000_1C2C`) in ~2 real seconds. Replaced it with a labeled `'frame:` loop and a per-frame `frame_skip_left: u32 = 3_328_000` (~16 ms @ 208 MHz) budget; MOCOR now stays alive in IRAM (`0x4000_014C`/`0x4000_0150`). *(Cosmetic side effect: `0.0 MIPS` shows on the HUD when breaking before `self.stat_steps += STEP_CHUNK as u64;`.)*
- **Live `[KPD IRQ]` + `[LCDC]` trace findings (`src/bus/sc6531e.rs` temporary probes):**
  - `KPD_INT_EN` (`+0x04`) = `0xfff`, `intc0_en12 = 1`. Every press (`raw=0x1`) and release (`raw=0x10`) across `0x00`, `0x11`, `0x20`, `0x30`, `0x40`, `0x31`, `0x41`, `0x32`, `0x42`, `0x13`, `0x23`, `0x33`, and `0x04` reached MOCOR's real keypad ISR at **`0x0002_7926`**, cleared cleanly (`raw=0x0`, `status=0x8`), and returned to WFI (`0x4000_014C`).
  - **Zero** new `[LCDC]` commits fired during any of those keypresses. The only later commit was an idle `pc=0x0001_d50c en=false img0=0x040d3300 osd1=RGB565@0x040d3300 self_flip=true had_comp=true` (blocked by `has_composited_frame`), followed immediately by `pc=0x0002_aa6c` touching `0x8700_0000`.
  - Earlier heavy `Z` spamming reverted the screen to the red `itel` boot logo (`0x040d3300`) before the `[LCDC]` probe was added; keep watching for any path bypassing `src/bus/sc6531e.rs:514`.
- **Next step:** Disassemble `0x278a0..0x27980` (`0x0002_7926`) and `0x2aa60..0x2aab0` in `flash.bin`, trace `0x8700_0000` **reads**, verify `KPD_KEY_STATUS` bit/nibble expectations (`keypad.rs` uses `(col << 4) | row` vs. `keypad.py`'s `(row << 4) | col`), fix the root cause, and remove both temporary `eprintln!` probes.

### 27. Root Cause of the Red `itel` Logo Revert: LCDC CAP Block (`+0xE0..+0xF0`) Capture-to-Memory Never Modeled
- **Root cause (verified against two independent references):** The SC6531E LCDC **never paints the panel directly**. Every `CTRL` bit-3 refresh composes a full picture (bg_color → IMG0 → OSD1) and routes it through the **CAP block**:
  - `CAP_CTRL` (`+0xE0`) bit 0 = 1 → **capture the composed picture to memory** at `CAP_BASE<<2` (`+0xE4`, word-shifted; `+0xE8` start_xy, `+0xEC` size_xy, `+0xF0` pitch; CAP bits `[2:1]` = memory format: `2` = RGB565, `0` = RGB888). The **panel is untouched**.
  - bit 0 = 0 and `CAP_BASE<<2` = SPI1 TXD (`0x6900_0000`) or the LCM window (`0x6000_xxxx`) → **stream to the panel**.
  - anything else → discard; panel keeps its content.
  - References: `/mnt/hdd/nokia105-emu/lcd.py` (`Lcdc.refresh`/`capture`, `CAP_FORMATS = {0: RGB888, 2: RGB565}`, fpdoom `lcdc_base_t.cap`) and `/tmp/fpdoom-upstream/ums9117/syscode.c:lcdc_init` (`lcdc->cap.ctrl |= 0x20; lcdc->cap.base_addr = addr >> 2` — Stage 1 payloads configure CAP → SPI TXD stream, `mode << 6` byte order).
  - Live MOCOR trace confirmed the contract exactly: `cE0=0x55 cE4=0x1034cc0` = capture → `0x040d3300` (compose UI into PSRAM); `cE0=0x34 cE4=0x1a400000` = stream `0x040d3300` → panel. Our emulator painted the panel on **every** commit and never performed the capture writeback — so `0x040d3300` kept the ancient boot logo and every stream commit repainted it. The old `self_flip` skip, `partial-preserve`, and `img_is_full_argb_base` heuristics were masking this missing hardware model.
- **Fix (`src/periph/display.rs`, `src/bus/sc6531e.rs`):**
  - `LcdcRefresh` now carries a `CaptureMode` descriptor (`ToMemory`/`ToPanel`/`Discard`) built from `+0xE0..+0xF0` on every bit-3 refresh.
  - `copy_lcdc_framebuffer` composes into a scratch RGB565 picture (bg_color → IMG0 → OSD1 ARGB8888 alpha-blend), then either writes the crop back into PSRAM (capture), blits to `Gc9106` (stream), or drops it. All `has_composited_frame`/`self_flip`/partial-preserve hacks removed.
  - Stage 1 unaffected: fpdoom/fpmenu/retris configure CAP → SPI1 TXD (`lcdc_init`), so their refreshes are `ToPanel` — identical rendering to before.
- **Keypad contract finalized (`src/periph/keypad.rs`):** Verified against `keypad.py` + MOCOR ISR `0x27918`/deferred `0x2787e`: `INT_CLR` (`+0x10`) is write-1-to-clear for `INT_RAW` latches only; `KPD_KEY_STATUS` (`+0x2C`) retains the last slot byte across release and `INT_CLR` (MOCOR decodes the release key from it); slot bytes start at `0x08` (`KEY_STATUS_EMPTY`). IRQ line = `INTC0` bit **12**.
- **Result — Live MOCOR keypress UI, zero red-logo reverts:**
  - Home screen renders identically (`18,253` non-black, `148` colors) with `refreshes=50` (half the old count — no more phantom double commits).
  - **LSOFT opens the real menu: `528` colors** with the true blue theme `(0,48,98)`/`(0,89,131)` + white + orange (the old `524`-color "menu" was composited over the stale red logo).
  - **RSOFT opens Contacts** (name-list, `5` colors). **DIAL opens the dialer** ("Enter number", `7` colors, dark navy + orange). **Digits enter numbers** into the dialer.
  - `LSOFT DOWN CENTER` (previously the FM-app hang on `0x042c2e44`) now ends cleanly in WFI with the menu intact — no splash, no hang.
  - `71/71` tests pass, `0` warnings; `zip_decodes = 2,174`, `unhandled_mmio = 0` unchanged.
- **Remaining known gap (not a regression):** `T_P_LAYER1` still drains nothing (unemulated GSM DSP TDMA baseband), so long idle runs still eventually overflow `Q_P_LAYER1` (`t ≈ 140 s`) like before.

### 28. Stage 1 `fpmenu` Keypad Regression: Fast Repeats Lost in Per-Slot Raw Bits
- **Symptom:** In the GUI, rapid taps of the same key in `fpmenu` (Stage 1 `sdboot1 → fpmenu`) moved the menu by only one step per several taps; `DOWN DOWN` behaved like a single `DOWN`.
- **Root cause (traced with a GUI-mimicking probe: TapOnly zero-gap press+release at frame granularity, realtime `SYST`, `sync_keypad_irq` per frame):** the per-slot raw model latches edge bits idempotently (`raw |= 1 << slot`). A second tap arriving before the consumer drains the first (`fpmenu` polls `sys_event` per frame; its `keypad_init` runs late in boot) coalesced into the already-set bits and was silently dropped. The old `VecDeque` event queue preserved every tap; the MOCOR slot rewrite did not. Trace proof: after the ack, `raw` went straight to `0x0` and stayed there (tap swallowed) vs. the old tree's sequential `0x1 → 0x10 → 0x1 → 0x10 → 0x0` delivery.
- **Fix (`src/periph/keypad.rs`):** kept the MOCOR hardware contract exactly (per-slot `held`/`status` latches, bitwise `INT_CLR`, `KEY_STATUS` retention) and added a per-slot **overflow queue**: `latch()` queues an edge when its raw bit is already set; `INT_CLR` write-1 re-latches the oldest queued edge for each acknowledged slot. Real hardware drains its ISR in microseconds so the queue never engages on-device; Stage 1's slow poll consumers get old-queue semantics back.
- **Verification:** GUI-mode probe trace now delivers every tap sequentially (`0x11 → ack → 0x1(0x12) → ack → 0x1(0x11) → ack → 0x10 → ack → 0x0`); final fpmenu framebuffer byte-identical to the `v0.6-oc` reference tree under the same sequence; Stage 2 MOCOR cold-boot unchanged (`zip_decodes = 2,174`, `unhandled_mmio = 0`, home = `18,253/148`); new regression test `keypad_fpmenu_tap_queue_survives_fast_repeats` (**72/72** tests, `0` warnings).

### 29. Stage 1 `fpmenu` Dead Keypad Root Cause: Cold-Boot `EIC_PBINT` Stuck High (`0x8200_1200`)
- **Symptom:** Even after the per-slot overflow/replay queue fix (entry #28), live Stage 1 `sdboot1 → fpmenu` dropped every keypress—cursor stayed stuck on `\\AmorphN////`, and framebuffer hashes between idle and `DOWN`, `CENTER`, `RIGHT`, `LEFT`, and `LSOFT` runs were bit-for-bit identical (`697afb6c08b95c3139421131908b606e881bfb0144439b6b15831c7a28000e2d`).
- **False lead ruled out:** Nibble transposition (`(col << 4) | row` vs `(row << 4) | col`) was disproved by testing both diagonal (`CENTER`, `LSOFT`) and transposed (`RIGHT` `0x21` vs `DOWN` `0x12`) keys—all fired `INTC0` bit 12 and cleared `KPD_INT_CLR` at `pc=0x14002674` identically, with zero screen change.
- **Root cause (single-instruction trace from `0x14002674` → `0x140044a2`):**
  - `Adi::new()` (`src/periph/adi.rs`) defaults `eic_inputs` to `EIC_PBINT` (`1 << 1`) for Stage 2 MOCOR cold-boot power-on, so `ANA_EIC_DATA` (`0x8200_1200`) returned `0x2` permanently.
  - Inside `fpmenu`'s `sys_event()`, `0x140026a4` calls `0x1400227c(0x8200_1200)` and shifts bit 1 of that read into bit 12 (`0x1000`), turning `KPD_INT_RAW = 0x001` into `r0 = 0x1001`.
  - At `0x14002624` (`cmp r0, r6` where `r6 = 0x1000`), `0x1001 >= 0x1000` took `bcs 0x1400262e` and routed every key lookup into the all-zero `+0x90` table (`0x1400784c..0x140078cc`) instead of the populated `+0x10` table (`0x140077cc..0x1400784c`), reading `0x0000` at `0x14002650` and returning `r0 = 2` (no event).
  - Table dump confirmed `+0x10` matches `src/periph/keypad.rs` entry-for-entry (`LSOFT=0x0008`, `LEFT=0x0006`, `UP=0x0004`, `CENTER=0x000d`, `DOWN=0x0005`, `RSOFT=0x0009`, `RIGHT=0x0007`), so `rc(row, col)` required no changes.
- **Fix (`src/main.rs`):** Called `bus.adi.set_power_key(false);` right after `bus.load_bytes(args.load_addr, &payload)` succeeds on the Stage 1 `--bin` load path, leaving `Adi::new()` (`eic_inputs: EIC_PBINT`) untouched for Stage 2 MOCOR cold-boot.
  - *(Side note caught during live verification: initially placing `set_power_key(false)` inside the `Err(e)` branch meant it only ran on load failure; moving it below the `if let Err(e)` block fixed the live GUI.)*
- **Verification:**
  - `diag_keymap` `DOWN DOWN` trace took `0x14002628` (`+0x10`), read `r2 = 0x5` at `0x14002650`, returned `r0 = 0x0` at `0x140044a2`, and moved the framebuffer hash to `e2949b1e54c09b1041fab7e1e52ed3f74b83c054eef551b8d79e4bea8beb260a` (scrolling down to `GTA 1`).
  - Live GUI verified working in **both** Stage 1 (`sdboot1 → fpmenu` / `fpdoom`) and Stage 2 (stock MOCOR `flash.bin`).
  
### 30. Partial Window Redraws (`SPI1` `RX_EN` Drop), `Gc9106::set_dims` Clamp & `OSD1` Bit-0 Gate (`v0.7-noblackshift`)
- **Symptoms:**
  - Stage 2 MOCOR partial updates (3×3 menu highlights, Multimedia headers, Phone settings, Tetris®) either shifted to `(0, 0)` with black wipes or stopped redrawing because `Gc9106` `CASET`/`RASET` stayed glued to `(0..=127)` / `(0..=159)`.
  - Entering Video Player (`160×128` landscape) and exiting back to `128×160` portrait left `row_end` permanently clamped at `127`.
  - Stale `OSD1` strips persisted over subsequent full-screen `IMG0` `ToMemory` captures (e.g., the `128×98` 3×3 menu icons stamped over the top half of FM Radio, and the highlighted `2.Play 5 free trial(s` row stamped over the top of Tetris®'s splash).
- **Root causes:**
  1. **`SPI1` `RX_EN` silently dropping data bytes (`src/periph/display.rs`):** MOCOR leaves `SPI1` `+0x64` (`ctl64`) at `0x0000_0003` (`RX_EN` bit 0 set) even during normal LCD writes. Inside `Display::spi1_write32`, the `(ctl64 & 1) != 0` branch only handled `0xDA`/`0xDB`/`0xDC` ID probes and command bytes (`ctl54 & 0x8000 == 0`), hitting `_ => {}` on every data byte (`ctl54 & 0x8000 != 0`) and discarding all four `CASET` (`0x2A`) and `RASET` (`0x2B`) parameter bytes.
  2. **`Gc9106::set_dims` window bounds (`src/periph/display.rs`):** Switching from `160×128` back to `128×160` clamped `row_end` down to `127` and never restored it to `159`.
  3. **`OSD1` missing `LAYER_ENABLE` bit-0 gate (`src/periph/display.rs`):** `Lcdc::write32` checked `if osd_ctrl != 0` on `+0x50` instead of `if (osd_ctrl & 1) != 0` (`LAYER_ENABLE = 1 << 0`, confirmed against `lcd.py`). When MOCOR disabled `OSD1` by clearing bit 0 while leaving format/endian bits non-zero, the emulator kept compositing the previous `OSD1` rectangle.
- **Fixes (`src/periph/display.rs`, `src/bus/sc6531e.rs`, `tests/sc6531e_bus.rs`):**
  - Routed data writes in `Display::spi1_write32`'s `RX_EN` branch to `self.gc9106.write_data8(val as u8)`.
  - Implemented partial window-aware blitting in `CaptureMode::ToPanel` honoring `col_start..=col_end` and `row_start..=row_end` when `win_w == r.disp_w && win_h == r.disp_h` (preserving Stage 1 full-frame `MADCTL` rotation).
  - Reset `col_start..=col_end` and `row_start..=row_end` to full frame bounds inside `Gc9106::set_dims` whenever `(fb_width, fb_height)` changes.
  - Gated `OSD1` (`+0x50`) on `(osd_ctrl & 1) != 0` and updated the three legacy `OSD1` test writes in `tests/sc6531e_bus.rs` (`0x4254 → 0x4255`, `0x0030 → 0x0031`).
- **Verification (`3e6090f`, tagged `v0.7-noblackshift`):**
  - Boot animation restored cleanly with zero black shifts, zero `(0, 0)` partial-redraw jumps, and zero stale `OSD1` stamps across homescreen, 3×3 menu, Settings, Multimedia, Contacts, and built-in games (including Tetris®).
  - Temporary debug probes removed; **`72/72` tests pass**, `0` warnings.

### 31. FM Radio Freeze Recon (`0x0400_51AE`, `0x8800_20xx`, `INTC1` Bit 12 — Deferred)
- **Symptom:** Launching FM Radio from the 3×3 grid pinned the CPU at ~7–9 MIPS and ignored all keypad input (including `Exit`).
- **Root cause (disassembled from `0x0400_5080..0x0400_5440` and `[FM STRUCT]` `0x042C_2E0C..0x042C_2E4C`):**
  - FM init wrote target frequency `87,500 kHz` (`0x0801_55CC`) to `0x8800_200C`, enabled `FM_INT_EN` (`0x8800_2018 = 1`), unmasked **`INTC1` bit 12** (`0x0000_1000`, global IRQ 44), cleared `0x8800_2030`, started tune/seek via `0x8800_2004` bit 31 (`0x8001_12EE`), and entered a non-yielding Thumb spin loop at **`0x0400_519E..0x0400_51B6`** waiting on `*(volatile uint8_t*)0x042C_2E44 == 1` (set by the FM Seek/Tune Complete ISR).
- **Status:** Asserting `INTC1` bit 12 on `0x8800_2004` bit 31 (with STC status on `0x8800_202C`/`0x8800_2034` and W1C on `0x8800_2030`) cleared the `0x0400_51AE` busy-wait, after which FM Radio parked on the next unemulated RF/audio stage. Intentionally deferred as out-of-scope (FM RF tuner is not needed).

---

## Desktop Application — Profiles, Virtual Handset & Worker Thread

### 32. Profile-Driven GUI, Toggleable `itel it2163` Body & Background Emulation Worker (`v0.8-desktop-gui`)
- **Goal:** Turn the single-machine `eframe`/`egui` shell into a desktop emulator front-end without changing CPU, LCDC/SPI1, timer, or bus behavior. The existing `egui` UI remains the only UI toolkit (no GTK/Electron/`rfd`); dependencies added were `serde`/`toml` for profiles and the already-cached `image 0.24` PNG feature for optional shell artwork.
- **Persistent boot profiles (`src/config/profiles.rs`):**
  - `BootMode::{Stage1BareMetal, Stage2Mocor}` and `Profile { name, mode, sdboot1, fpmenu_or_fpdoom, flash_bin, extra_bins, realtime_syst, show_body }`.
  - Stored at `$XDG_CONFIG_HOME/sc6531e-emu/profiles.toml` (default `~/.config/sc6531e-emu/profiles.toml`); first run creates **`Stage 1: fpdoom`** and **`Stage 2: MOCOR`** defaults.
  - Every firmware path is read with `std::fs::read` (or a read-only open/validation for NV assets) and never written back. The optional SD image keeps its existing write-through behavior.
  - Extra-bin slots: `sd`/`sdio`/`sd_image`/`sdcard` (or empty name + `.img`) → SDIO0 image; empty/`psram`/`preset` → PSRAM alias; `psram_phys` → physical PSRAM; `sram` → SRAM; `flash`/`nor` → NOR; `nv` → read-only validation; `0xADDR` → `load_bytes`.
  - Profile editor supports add/duplicate/delete/rename, editable paths with inline `ok`/`unreadable`/`not a file`/`missing` status, async native `kdialog`/`zenity` browse (manual text entry/clear always available), dynamic extra bins, `realtime_syst`, and `show_body`.
  - `Save & Reboot` validates readable paths and persists the TOML before cleanly reinitializing CPU + bus in the worker; invalid profiles produce inline errors instead of panics. CLI `--flash`/`--bin`/`--load-addr`/`--entry`/`--sd` remain startup overrides and are preserved across toolbar resets.
- **Background worker (`src/ui/worker.rs`):**
  - The worker thread exclusively owns `Armv5te` + `Sc6531eBus`; the UI only sends `WorkerCommand::{KeyEvent, SetPaused, Reboot, RebootRequest, SetPanelLayout, Shutdown}` and reads an `Arc<Mutex<FramePacket>>`.
  - Preserves the previous frame loop's `STEP_CHUNK = 4,096`, `12 ms` slice budget, `16 ms` pacing, `3_328_000`-cycle WFI skip budget, `realtime_syst` synchronization, and Stage 2 non-realtime `syst_cycles_per_ms = 208_000` lock. Stage 2 cold-boot with `realtime_syst = true` still reaches the MOCOR home screen (~20 s wall clock; long WFI sleeps during boot are expected).
  - Reboots swap in a newly booted machine; a failed boot reports its error inline while leaving the previous machine alive. Worker shutdown is joined from `Drop`.
  - **Double-buffer regression caught and fixed:** metadata-only publishes (HUD/key/pause heartbeats with `refresh_pixels = false`) previously swapped `self.back` into the shared front, replacing the latest framebuffer with a stale/blank buffer. `FramePacket` now carries separate `frame_seq` (every publish) and `pixel_seq` (pixel refresh only); metadata-only heartbeats update the front in place and never swap pixel storage, while the UI refreshes its texture only when `pixel_seq` changes. Covered by `metadata_publish_keeps_latest_pixels_and_auto_rotation`.
- **Toggleable virtual `itel it2163` shell (`src/ui/body.rs`):**
  - Procedural matte-black rounded body with earpiece slot, screen bezel, Menu/Back softkeys, green Call / red End, 4-way D-pad + OK, and 3×4 `1–9, *, 0, #` grid with pressed-state highlights.
  - Optional external PNG overlay lookup in `~/.config/sc6531e-emu/assets/` (`itel_it2163_shell.png`, `itel_it2163.png`, or `shell.png`) with transparent screen cutout.
  - Virtual keys use `Sense::click_and_drag()` / `is_pointer_button_down_on()` so a release generated by dragging the pointer off a button still releases the key; same-frame press+release clicks are bridged into a one-frame tap. All keys enter the shared `KeyFilter`/worker pipeline with keyboard bindings, and are force-released on focus loss, rotation, body hide, or editor open.
  - Red End/Power maps to synthetic `KEY_POWER = 0xFE` → `bus.adi.set_power_key` + `INTC1` `PMIC_INTC1_BIT` (no matrix key overhead). Keyboard `Backspace` mirrors it; `-`/`=` map to `*`/`#`.
- **Toolbar, rendering & startup (`src/ui/mod.rs`, `src/main.rs`):**
  - Slim toolbar: profile switcher, `Edit Paths…`, Pause/Resume, Reset, `Show Body` toggle (persisted per profile), `Rotate` / `Layout` / `KeyRot` / `Keys`, and MIPS/FPS/PC/Key/profile HUD. `F2`/`F3`/`F4` remain shortcuts for Rotate/Layout/KeyRot.
  - Bezel off: centered, aspect-preserved LCD texture with `TextureOptions::NEAREST`. Bezel on: shell + LCD composited at an aspect-preserving scale.
  - No-arg launch opens the GUI from `profiles.toml` (inline guidance if paths are unset); `--flash <path>` still boots Stage 2 directly; `--bin ...` keeps Stage 1 chain semantics with PBINT released; headless/`--recon` paths are unchanged.
- **Verification:**
  - `cargo check --offline` clean; `cargo build --offline --release` clean; **`cargo test --offline` 81/81 passed** (`24` lib, `10` `armv5te`, `46` `sc6531e_bus`, `1` `single_step`), `0` warnings.
  - Tests include profile round-trip/init, worker read-only boot/reboot/key events, metadata-publish pixel preservation, virtual button hold/release after drag-off, and same-frame click bridging.
  - Manual smoke launches of no-arg (default `profiles.toml` creation) and `--flash` Stage 2 GUI exit cleanly on timeout with no panics; temporary diagnostics/config artifacts removed.


### 33. Matte-Graphite Desktop UI, Rotated Handset Rendering & SD Editor Table
- **Theme system (`src/ui/theme.rs`):** centralized matte-graphite tokens (`#111317` canvas, `#171A20` panels, `#20242C` cards, `#3B82F6` accent, rounded 8/6 px controls/cards, tinted info/success/warning/error banners, cards, pills, badges, primary/danger buttons) and applied once at GUI startup, keeping all desktop surfaces visually consistent without adding crates.
- **Toolbar / status / profile editor (`src/ui/mod.rs`):**
  - Rebuilt the toolbar into two wrapping rows: profile switcher, **Edit Paths…**, **SD Image…**, Pause/Resume, Reset, **Body: ON/OFF**; second row **Rotate**, **Layout**, **KeyRot**, **Keys**.
  - Added a slim monospace status bar below the canvas with `MIPS · FPS · PC · Key · profile/CLI` telemetry, truncation + full hover tooltip, and inline key hints on wide windows.
  - Reworked the profile editor into a sidebar list with `S1`/`S2` badges and card-grouped Profile / Paths / Extra Bins / Options sections, inline file status badges, and tinted inline error/warning/info banners. **Body: ON/OFF** persistence uses the profile editor's `Show phone body` option for CLI-override launches.
- **Rotated `itel it2163` shell (`src/ui/body.rs`):**
  - Procedural shell upgraded to layered matte-graphite/gunmetal construction: rim bevel, recessed earpiece slot, smoked-glass LCD bezel, sculpted D-pad ring/OK dome, dark slate Soft/Call/End keys with vector handset icons, sculpted 3×4 keypad with dim T9 sub-labels, hover/press lighting, glass specular gradients, and pressed-key 1 px down-shift + inner accent glow.
  - Introduced `BodyTransform` as the single logical-to-screen transform shared by shell painter, LCD cutout, labels, and virtual-key hitboxes so `F2` rotation rotates the complete handset coherently while legends stay upright and fitted inside rotated keycaps.
  - LCD mesh UVs now use the inverse orientation mapping (`lcd_uv_for_source_point`) so the source framebuffer stays upright and keeps its source aspect ratio inside the rotated screen cutout; body-off mode remains centered/aspect-preserved with nearest-neighbor scaling.
  - Added tests `lcd_mesh_uvs_keep_source_upright_for_all_orientations` and `rotated_body_hitboxes_follow_shared_transform`.
- **SD Image Editor layout (`src/ui/sd_editor.rs`):**
  - Added card-framed layout with a bounded horizontal breadcrumb strip (clickable pills, deep paths never widen the window), stable default/min window size (`760×540` / `660×480`), explorer-style scrolling table (`Name`, `Type`, `Size`, `Origin`, `Actions`) with alternating rows, hover highlight, folder/file icons, recursive sizes, and dashed drop-zone callouts for empty folders or active drag.
  - Pinned tinted status banner + fixed footer (**Close**, **Package**, **Package & Attach to Profile (sd)**); added `sd_editor_window_width_stays_stable` regression test.
- **Verification:** `97/97` tests passing (`40` lib, `10` `armv5te`, `46` `sc6531e_bus`, `1` `single_step`), `0` warnings; prior keypad/SD editor/packaging guarantees preserved.

### 34. Stage 1 GUI Profile Boot Parity with CLI `sdboot1` & Tilde Paths
- **Root cause:** the CLI path passed `--load-addr 0x40004000` and entered `sdboot1.bin` there, placing the SRAM-linked FDL1 payload at internal SRAM `0x4000_4000`. The GUI Stage 1 worker path ignored the payload role and always defaulted Stage 1 to `mem_map::PSRAM_ALIAS_BASE` (`0x1400_0000`), so `sdboot1` executed from the wrong linked address and silently stalled.
- **Fix (`src/ui/worker.rs`):**
  - When `sdboot1` is configured, load/enter at `mem_map::NOR_FDL1_BASE` (`0x4000_4000`); direct `fpmenu_or_fpdoom` profiles without `sdboot1` keep the legacy PSRAM-alias default (`0x1400_0000`). Explicit `BootRequest` `--load-addr`/`--entry` overrides still win.
  - `fpmenu_or_fpdoom` remains optional validation/direct-boot metadata; `sdboot1` chains `fpmenu` from the SD image whether it is set or empty.
  - Stage 1 load failures now return descriptive errors with resolved path and load address, flowing through `FramePacket.error` to the inline UI boot-error banner.
- **Path handling (`src/config/profiles.rs`, `src/ui/mod.rs`, `src/ui/worker.rs`):**
  - Added shared `config::expand_tilde_path` for leading `~/` and bare `~`, applied to boot loading, read-only validation, status badges, and native dialog start directories without rewriting stored TOML paths.
  - Confirmed SD slot `sd`/aliases use the same `Sdio::load_image_file` path as CLI `--sd`; flash loads read-only as NOR before extras.
- **Tests:** added `stage1_profile_toml_matches_cli_boot_config` (parsed Stage 1 `profiles.toml` vs CLI `--bin sdboot1.bin --load-addr 0x40004000 --flash … --sd …` asserts identical load address, entry PC, SRAM payload, NOR contents, and SD backing path/image bytes), `stage1_sdboot1_boots_with_or_without_fpmenu_reference`, `worker_publishes_stage1_boot_failure`, and `leading_tilde_profile_paths_expand_with_home`; updated Stage 1 boot expectations to internal SRAM `0x4000_4000`.
- **Docs:** corrected README Stage 1 `0x4000_4000` default and added `--load-addr 0x40004000` to the CLI example.
- **Verification:** `cargo check --offline --all-targets` clean, `cargo test --offline` `97/97` passed, `cargo build --offline --release` clean, `git diff --check` clean. No changes to `src/periph/*`, `src/cpu/*`, `src/bus/*`, `flash.bin`, or the user's `profiles.toml`.

### 35. CPU / Emulator Loop Performance Pass 1
- **Measurement harness (temporary, removed after measurement):** release build on the host i3-7020U with a fixed-budget headless benchmark (`tick_only`, no-tick tight ARM/Thumb loops, and 10M-step `sdboot1.bin` chain-boot with `flash.bin` + `sd2.img`).
- **Baseline:** `tick_only` ~58 M/s, tight ARM loop ~25 MIPS, tight Thumb loop ~24 MIPS, `sdboot1` ~12 MIPS (per-instruction `bus.tick` + SDIO command `eprintln!` + unoptimized release profile).
- **Changes:**
  - **Batched deferred timer stepping (`src/bus/sc6531e.rs`, `src/main.rs`, `src/ui/worker.rs`):** CPU loops call `tick_deferred(cyc)`, accumulating cycles and flushing `AonTimer`/timer IRQs every 128 cycles, on any MMIO access, on WFI, and at frame/batch boundaries. `Cpu::step` remains single-step testable.
  - **Timer/IRQ fast paths (`src/periph/timer.rs`, `src/bus/sc6531e.rs`):** skip integer divide/modulo when accumulators have not reached the next tick; skip disabled timers; track the last timer IRQ bitmask so `INTC0` is only updated when an interrupt line changes. `SYST_VALUE` still never increments on read.
  - **Bus RAM fast paths (`src/bus/sc6531e.rs`):** range-mask dispatch for NOR/PSRAM/SRAM 8/16/32-bit reads and 8/16/32-bit writes, preserving NOR read-only protection, PSRAM ID-probe mode, MMIO fallback, and unhandled-MMIO logging. CPU no longer decodes the CPSR privilege mode when `MMU=0`.
  - **Quiet hot paths (`src/periph/sdio.rs`, `src/bus/sc6531e.rs`, `src/main.rs`):** SDIO command/unhandled traces and unhandled-MMIO prints default off; `--verbose` enables UART0 TX, unhandled MMIO, and SDIO/peripheral debug output. Unhandled MMIO records are still collected for `--recon`.
  - **Display/UI polish (`src/periph/display.rs`):** RGB565→RGB888 conversion uses exact 32/64-entry channel lookup tables; existing worker `pixel_seq`/`texture_dirty` gating already avoids redundant RGBA conversion and texture uploads when the framebuffer is unchanged.
  - **Release profile (`Cargo.toml`):** `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`; README documents optional `RUSTFLAGS="-C target-cpu=native"`.
- **After (representative runs):** `tick_only` ~73–86 M/s, tight ARM/Thumb loops ~36–43 MIPS, `sdboot1` ~17–18 MIPS (~1.5× baseline) with identical `end_pc=0x140008BA`, cycle count (`19,732,644`), and framebuffer refresh.
- **Verification:** `cargo check --offline --all-targets`, `cargo test --offline` (`97/97`), `cargo build --offline --release`, `git diff --check`; all temporary benchmark/scratch files removed.

### 36. Performance Pass 2 — Decoded Block Cache (`~72 MIPS` on `fpdoom`)
- **Changes:**
  - **Production block cache (`src/cpu/cache.rs`, `src/cpu/mod.rs`, `src/ui/worker.rs`):** Added decoded basic-block execution (`step_block` + out-of-line `execute_block_ops`) with block-boundary IRQ/FIQ checks, `#[inline(always)]` on `Cpsr::cond_passed`, `code_epoch` / per-4 KiB page invalidation hooks (`mark_code_page`, `note_psram_code_write`, `note_sram_code_write`), and `step_block` wired into `src/ui/worker.rs`.
  - **Tick batch tuning (`src/bus/sc6531e.rs`):** Increased `DEFERRED_TICK_BATCH_CYCLES` from `128` to `512`.
  - **Regression tests (`tests/armv5te.rs`):** Added 6 new block-cache regression tests using `MemBus::with_cache()` (including pending IRQ and self-modifying Thumb store checks; fixed test encodings `0xE3A0_1002` for `MOV r1, #2` and `0x5288` for `STRH r0, [r1, r2]`), bringing total tests to **`103/103`**.
- **Experiment reverted (`src/bus/sc6531e.rs`):** Tested explicit `off + N <= self.psram.len()` slice indexing and flipped `in_id_mode()` branches in `read8`/`read16`/`read32`/`write16`/`write32`, which regressed gameplay performance (~64.8–66.2 MIPS on `65M→70M` and ~61.1–63.7 MIPS on `56M→70M`). Reverted those 5 hunks back to `.get()` / `.get_mut()` and `!self.smc.in_id_mode()`.
- **Verified `fpdoom` benchmarks (`GAME=1`, `chrt -f 50 taskset -c 1`, `end_pc=0x14017226`, `cycles=131528226`, `refreshes=24`):**
  - `MEASURE_START=65000000 → 70000000` (`4,999,999` steps, `2` refreshes): **71.98–72.66 MIPS** (median **72.16**, **34.41–34.73 ms/frame**).
  - `MEASURE_START=56000000 → 70000000` (`13,999,999` steps, `3` refreshes): **71.51–72.54 MIPS** (median **71.87**, **64.33–65.26 ms/frame**).
  - Full `DONE` (`70,000,003` steps): **52.44–56.17 MIPS** (`1.246–1.335s`).
- **Verification:** `cargo test --offline` (`103/103`), `cargo build --offline --release` (0 warnings), `git diff --check` clean.
---

## SC6531BA/DA Bring-Up (`feat/sc6531da`)

### 37. Chip Variant Plumbing, CLI/UI Selector & `[profile.fast]` (`3310bf3`)
- **Branch & scope:** Branched `feat/sc6531da` from `1ac7482` (`v0.12`, same code as `main` prior to docs commit `f126f28`) to boot the SC6531BA/DA itel i2163 (`iPro`) firmware (`/tmp/ipro_with_nv.bin`) without regressing Stage 1 or SC6531E Stage 2 defaults. Committed as `3310bf3` (`15 files changed, 933 insertions(+), 68 deletions(-)`, adding `src/periph/picture.rs`).
- **Files touched (`15` total):** `Cargo.toml`, `src/bus/mod.rs`, `src/bus/sc6531e.rs`, `src/config/mod.rs`, `src/config/profiles.rs`, `src/cpu/arm.rs`, `src/cpu/mod.rs`, `src/main.rs`, `src/periph/adi.rs`, `src/periph/aon_apb.rs`, `src/periph/mod.rs`, `src/periph/picture.rs` (new), `src/ui/mod.rs`, `src/ui/worker.rs`, and `tests/sc6531e_bus.rs`.
- **Chip selection plumbing:**
  - Added `ChipVariant::{Sc6531e, Sc6531ba}` in `src/config/profiles.rs` and `src/config/mod.rs` with `#[serde(default)]` so legacy `profiles.toml` entries default to `Sc6531e`.
  - Added a `Chip:` radio selector in `src/ui/mod.rs` and wired `bus.set_chip(profile.chip)` in `src/ui/worker.rs`.
  - Added CLI flag `--chip e|ba|da` in `src/main.rs`, calling `bus.set_chip(...)`.
  - Added `pub chip: ChipVariant` (default `Sc6531e`) and `set_chip()` on `Sc6531eBus` (`src/bus/sc6531e.rs`) to keep bus and `Adi` chip state synchronized.
- **Fast iteration profile (`Cargo.toml`):** Added `[profile.fast]` (`inherits = "release"`, `lto = false`, `codegen-units = 16`), cutting optimized rebuild time on the dual-core i3-7020U from `1m 22s` (`--release`) to `28.28 s`.
- **Tests:** Added `legacy_profile_without_chip_defaults_to_sc6531e` (`src/config/profiles.rs`) and BA assertions in `worker::tests` (`src/ui/worker.rs`).

### 38. SC6531BA Memory Map, `0x1000_0000` DSP SHM Window & Minimal VFP9-S
- **BA DSP shared-memory routing (`src/bus/mod.rs`, `src/bus/sc6531e.rs`):**
  - Added `mem_map::DSP_SHM_BA_BASE = 0x1000_0000` (`64 KiB`).
  - Added `ba_dsp_shm_offset()` gated to `ChipVariant::Sc6531ba`, routing `0x1000_0000..=0x1000_FFFF` to `self.dsp` across `read8`, `read16`, `read32`, `write8`, `write16`, `write32`, `fetch16`, and `fetch32` **before** NOR-alias handling.
  - Writes update `INTC0` `DSP_IRQ_LINE` identically to the existing `0x3000_0000` path.
  - SC6531E `0x1000_0000` NOR-alias and `0x3000_0000` DSP routes remain unchanged.
- **Other bus adjustments (`src/bus/sc6531e.rs`):**
  - Expanded `BUS_MON` window from `0x2040_0000..=0x2040_0FFF` to `0x2040_0000..=0x2040_3FFF`.
  - Returned `0x6531_0001` at `0x2050_03FC` for `Sc6531ba`.
  - Changed NOR flash initialization from `0x00` to `0xFF` to match erased SPI NOR flash semantics.
- **Minimal VFP9-S stub (`src/cpu/arm.rs`, `src/cpu/mod.rs`):**
  - Added `vfp_fpexc`, `vfp_fpscr`, and `vfp_d: [u64; 16]` for ThreadX lazy context switching.
  - Implemented `CP10` `VMRS`/`VMSR` (`FPSID = 0x4101_1090`) and `CP11` `VLDR`/`VSTR`/`VLDM`/`VSTM` (group `0b110`).
  - Left the Thumb decoded block cache (`src/cpu/cache.rs`) untouched; ARM falls through to `arm::execute`.
- **Tests:** Added `sc6531ba_dsp_shm_window_at_0x1000_0000` in `tests/sc6531e_bus.rs`, covering 16-bit boot-ack, `ACK_ALL`, 8/32-bit access, IRQ `21`, and SC6531E isolation.

### 39. SC6531BA PMIC / ADI Remaps, RTC IRQ 36 & Active-Low `PBINT` (`src/periph/adi.rs`)
- **Shifted ADI/PMIC register map:**
  - Shifted control registers `0x18`/`0x1C → 0x08`/`0x0C` and added BA FIFO status at `0x20` (`1 << 8`).
  - `WDG` → `0x1480` (lock `0x14A0`), clearing overlapping SC6531E LDO defaults in `0x480..=0x4B0`.
  - `RTC` → `0x1600` (`0x1630..=0x1638` INT regs, `0x1654` spare).
  - `ADC` → `0x1680` (parameterized via `adc_base()`).
  - `EIC_A` → `0x1900` (IRQ `69` / `0x45`, `dmsk`/`ie` `0x003C`).
  - `ANA_INT_STS` → `0x8200_15A0` and `ANA_INT_EN` → `0x8200_15A8` (IRQ `36` / `INTC1` bit 4).
  - Gated off `ANA_PWR_PROTECT` (`0x588`) for `Sc6531ba` so bank-2 FIQ RMWs do not collide.
  - Adjusted analog die-ID halfword order at `0x1000`/`0x1004` to produce `0x1161_A000` under `(read16(0x1000) << 16) | read16(0x1004)`.
- **Active-low `PBINT` root cause (`0x44A4 → 0x77CE` instant power-off):**
  - Setting `eic_inputs = 1 << 3` (`0x0008`) on cold boot made `0x449E: bl 0x22460` return non-zero, falling through to `0x44A6: bl 0x204E6 → 0x2F2C0` (charger fallback probing bit 2 / `0x0004` in `DMSK`), which saw `0` and jumped straight to `0x451C: bl 0x77CE` (power-off).
  - Inverted `PBINT` polarity for `Sc6531ba` in `set_power_key(pressed)` (`0` = pressed, `1` = released; charger bit 2 remains active-high) and initialized cold-boot `eic_inputs = 0`.
- **Hardware trace verification (`500M`-step run, prior to picture model):**
  - Cleared `0x44A4` into Mocor (`zip_decodes = 740`, `window_w = 30`, `lcdc_copies = 1`, `layer_enabled = true`, `128×160` at `0x040D_4500`, `buf_040d4500_nz = 0`).
  - Confirmed `ANA_INT_STS = 0x15A0` (`0x0004` = RTC) and `ANA_INT_EN = 0x15A8` (`0x0004 → 0x0024`) with RTC IRQ `36`: `0x160C = 0x20D1`, `0x1630 = 0xFF02`, `0x1634 = 0x0800 → 0x0F00`, W1C via `0x1638`, and `EIC_A` setup (`0x1904 = 0x0008`, `0x1914`/`0x1918 = 0x20 → 0x30 → 0x34`, debounce regs `0x1948 = 0x12C`, `0x194C = 0x32`, `0x1950 = 0x64`, `0x1954 = 0xC8`).
  - That run later entered `0x12D6` after `DISPOFF` (`0x28`), `SLPIN` (`0x10`), LCDC disable (`0x000 = 2`), and PMIC watchdog arm (`0x1484 = 0`, `0x1480 = 0x50`).
- **Tests:** Added `2` SC6531BA tests in `src/periph/adi.rs`.

### 40. `AON_APB` Power-Domain Handshake (`0x274 → 0x278`) & Watchdog Assert Forensics
- **First fatal early-boot assert fixed (`src/periph/aon_apb.rs`):**
  - Added BA power-domain handshake `0x274` bit 16 → `0x278[11:8] = 0xF` (ON) / `0` (OFF), preserving SC6531E's bit 25 → `[14:10] = 7`.
  - Cleared the `0x23FFE` timeout (`→ 0x12D6`) so boot entered ThreadX and MMI (`0x0406xxxx`).
  - Added regression test `aon_apb_ba_power_domain_274_278_handshake`.
- **`SCI_ASSERT` / diag-packetizer disassembly (`0x1260..=0x12D6`):**
  - `0x1294: bl 0xB2A` formats `(exp, file, line)` into `r6`; `0x129C..=0x12A6` computes `strlen(r6)` (`0x6355C`) and passes `(r6, len)` to `0x549C`.
  - `0x549C` is **not** plain `UART0` ASCII — it wraps payload bytes in an HDLC `0x7E`-framed diag packet (`0x7E`, 8-byte header from `0x589C`, payload, `0x7E`) via `0x53C2`, which is why plain `UART0` logging alone didn't expose assert text.
  - `0x12B4..=0x12D6` calls `0x5494` (panel `DISPOFF`/`SLPIN`, LCDC disable, PMIC watchdog `0x1480 = 0x50`) and spins at `0x12D6: b .`.
- **Root cause of the `~674M`-step watchdog assert (`0x1146 → 0x12B4 → 0x12D6`):**
  - Watchdog node `0x0428_0DE0` enables around `~400–450M` steps (`timeout = 0x2BF20`).
  - The APP loop (`0x14E08`) only kicks its heartbeat (`0x0428_0DE8`) on the idle branch (`0x14FBC`) when its message queue is empty. That ran once at step `~406M` (`heartbeat = 0x5A876`), after which the queue never emptied and periodic checker `0x2EB9A`/`0x2EB9B` asserted around `~674M` steps.
  - APP TCB (`0x0408_2AE8`) was alive (`TX_DELAY`), repeatedly traversing `0x82D1D26 → 0x82D1B2C → 0x82D0DD8 → 0x82FBD44 / 0x82FBD00 → 0x8311xxx → 0x817B378` (`mDelay(1)`).
  - The SC6531BA picture/JPEG block (`0x2020_0000` / `0x2021_0000`) was unmodeled (reads returned `0`), so `CTRL_DONE` (bit 7) polls via helper `0x817CD24` (`0x82FBD00`, `0x8311208`) burned up to `0x1FFFFF` iterations each and routed into the retry/`mDelay` failure path, starving `0x14FBC`.

### 41. Status-Level Picture/JPEG Block (`src/periph/picture.rs`, `0x2020_0000` / `0x2021_0000`)
- **Design & scope:** Zero-dependency status-level model derived from `iPro` driver disassembly + Nokia 105 reference `/mnt/hdd/nokia105-emu/jpeg_hw.py`. Registered in `src/periph/mod.rs` and wired into `src/bus/sc6531e.rs` (`read`/`write` dispatch, `sync_picture_irq()`, and AHB-syscon `0x2050_1040` reset hook). Decoded planes and converter output are intentionally **not** written to PSRAM yet.
- **Modeled register semantics:**
  - `CTRL` (`0x2020_0000`): read returns `reg | CTRL_DONE` (bit 7 = `0x80`).
  - `STREAM_STATE`: bit 31 `STREAM_READY` (plus `0x8`); `DECODE` bit 30 (`DECODE_BAD`) stays clear; `BUSY = 0`.
  - `BAND_START` (`0x2021_1818`) + `BAND_MCUS`/grid → advances `PROGRESS`, sets `BAND_SEL` (bit 2 when all MCUs done) / `SEL_DONE`.
  - `CONVERT` (`0x2020_0130`): start bit self-clears, updates `LINES`, raises `INT_CONVERTED` (`0x10` / bit 4).
  - `INT_STS` / `INT_EN` (`0x2020_0024`) / `INT_CLR` (`0x2020_0028`, W1C) → IRQ line `38` (`INTC1` bit 6).
  - Decoder reset on `STREAM_WORDS` (`0x2021_0400`) bit 31, plus reset bits hook on `0x2050_1040`.
- **SC6531E compatibility:** `0x2020_0000..=0x2021_FFFF` exists on SC6531E as well (per `jpeg_hw.py`) and was previously unhandled; Stage 1 payloads (`retris`/`fpdoom`/`fpmenu`) do not use it, and all pre-existing tests pass.
- **`460M`-step driver flow trace (`SC6531_TRACE_PIC`):**
  - `0x8311208` `CTRL_DONE` poll completed immediately.
  - `0x82EE026` band decode completed (`BAND_SEL=1`, `BAND_START`, `MCU_COUNT`, `DECODE`), followed by cleanup `0x82FBD44` (clearing `0x2021_0400` top bits, `0x2021_1818 = 0`, `mDelay(1)`, `0x2050_0070 = 2`, `0x2050_0020`/`0x30 = 8`, clearing `CTRL` bit 3).
  - Converter path (`0x0401xxxx`) completed: `0x0402_B41C` `INT_EN = 0xFFFF`, `0x0402_B3B4` `INT_CLR = 0x200` (`INT_BAND`), `0x0401_C4BC` `ORDER = 0x14001`, `0x0401_C508` `ORDER = 0x14009`, `0x0401_C524` `CONVERT = 0x3`, `0x0402_B3B4` `INT_CLR = 0x10` (`INT_CONVERTED`), then power-down `CTRL = 0` / `0x80` writes (`0x0402_B104`/`0x0402_B118`).
- **Tests (`tests/sc6531e_bus.rs`, now `52` bus tests):** Added `4` `picture_*` regression tests covering `CTRL_DONE`/storage, band progress + `SEL_DONE` + stream reset, `INT` enable/clear → `INTC1` bit 6, and converter start/`LINES`/reset.

### 42. `2B`-Step Watchdog Soak, Diagnostic Cleanup, Gates & Open Items (`3310bf3`)
- **Headless verification (`/tmp/ipro_with_nv.bin`, `--chip ba --headless`):**
  - **`460M` steps:** `cycles = 850,001,109`, `PC = 0x4000_0334` (ThreadX idle, `T = 0`, `MMU = 1`), `zip_decodes = 1,535`, `unhandled_mmio = 92`.
  - **`800M` steps (`--stop-pc 0x00001cfc`):** `31.674 s`, `cycles = 1,475,914,761`, `PC = 0x0006_5B64` (kernel, `T = 0`), `zip_decodes = 1,684`, `unhandled_mmio = 92`, zero asserts; APP heartbeat at `0x0428_0DE8` advanced **`0x5A876 → 0xA72ED`** (within timeout `0x2BF20`, watchdog node still enabled).
  - **`2B` steps (`--stop-pc 0x00001cfc`):** `76.954 s`, `cycles = 3,688,941,753`, `PC = 0x4000_0334` (ThreadX idle WFI), `zip_decodes = 1,735`, `unhandled_mmio = 92`, zero asserts.
  - **Release sanity check:** `100M` steps with no env vars reached kernel code cleanly (Thumb, `MMU = 1`).
- **Before vs. after picture model (pre-fix `500M` → post-fix `460M–2B`):**
  - `unhandled_mmio`: **`355 → 92`** (remaining 92 are pre-existing `0x8400_0000`/`0x8600_2000` host/HOB and SPI2 boot-code accesses; zero picture-related sites).
  - `lcdc_copies`: **`5 → 13`**; `window_w`: `34 → 78` (`460M`) / `96` (later idle summary), `window_r = 4`.
  - `buf_040d4500_nz`: **`740 → 20,480`** (entire `128×160` composition buffer non-zero).
  - `last_refresh`: `128×20` strip at `0x040F_1300` (`68,096,768`), `layer_enabled = false`, `bg_color = 0`, `osd1 = None`, `capture: ToPanel` (pre-fix `500M`: `128×160` at `0x040E_8700` / `68,060,928`, `layer_enabled = false`).
- **Temporary diagnostic cleanup:**
  - Removed from `src/main.rs`: `dump_guest_bytes`, `format_bytes`, `SC6531_DUMP_ASSERT`, `SC6531_WATCH_PSRAM` (plus the dangling `watch_psram`/`watch_reports`/`watch_prev` `E0425` block left mid-edit), `SC6531_TRACE_APP_MSG`, `SC6531_DUMP_PSRAM`, `SC6531_DUMP_SRAM`, `bus.trace_pic = ...`, and the new `Display dbg`/`INTC/FB dbg`/`ADI EIC dbg` summary prints.
  - Removed from `src/bus/sc6531e.rs` / `src/periph/adi.rs`: `trace_pic`/`pic_trace_count`/`pic_trace_seen` + trace blocks, `adi_trace` + call sites, and `debug_eic_state`.
  - Preserved pre-existing `1ac7482` `dbg_*` counters (`dbg_mmio_r/w`, `dbg_lcdc_copies`, `dbg_window_r/w`, `dbg_timer_flushes`, `dbg_sdio`, `dbg_zip`) and CLI flags (`--chip`, `--stop-pc`, `--recon`, `--dump-fb`).
  - Removed session `/tmp` artifacts (`/tmp/pic_trace.log`, `/tmp/pic_trace2.log`, `/tmp/psram_800m_ok.bin`, `/tmp/ba_800m.ppm`).
- **Final gates (`3310bf3`):** `cargo check --offline --all-targets` (`0` warnings) · **`cargo test --offline` `112/112`** (`43` lib, `16` `armv5te`, `52` `sc6531e_bus`, `1` `single_step`; up from `103/103` at `1ac7482`) · `cargo build --offline --release` clean.
- **Open items & minor review cleanups:**
  - **Black panel framebuffer (`--dump-fb` at `800M` = uniform `#000000`):** pending trace to separate (a) status-only `picture.rs` writing no decoded YCbCr/RGB pixels to converter/scan buffers, (b) firmware parking in baseband-wait idle (`T_P_LAYER1`/`Q_P_LAYER1` GSM DSP gap, shared with SC6531E), or (c) an LCDC/panel window-copy mismatch (`128×20` strip at `0x040F_1300`, `layer_enabled = false`).
  - `src/periph/adi.rs`: replace literal `0x680` in `adc_base()` with existing unused `ANA_ADC_BASE_E`/`ANA_ADC_BASE_BA` constants; switch BA tests to call `adi.set_chip(ChipVariant::Sc6531ba)` instead of mutating `adi.chip` directly; note `Adi::set_chip()` is currently one-way (safe while `boot_request` creates a fresh bus).
  - `src/bus/sc6531e.rs`: simplify `ba_dsp_shm_offset()` from `self.chip || self.adi.chip` to `self.chip`.
  - `src/periph/picture.rs`: guard `run_band` so `BAND_MCUS < cols` cannot round `asked / cols * cols` down to `0` and silently skip `mcus_done`/`INT_BAND`; note `STREAM_STATE` hardcodes `STREAM_READY | 0x8` and `START` (`0x2021_0400`) only stores the written value.
  - `src/cpu/arm.rs`: odd `imm8` words in `exec_vfp_ldm_stm` read/discard or write `0` rather than preserving a half-D register.
  - `src/main.rs`: confirm whether the unhandled-MMIO printout cap (raised `40 → 200` during debugging) was reverted back to `40`.
  - Pre-existing repo-wide items left out of this commit: unconditional `dbg_*` increments in bus hot paths and committed `examples/diag_*.rs` harnesses.

### 43. `OSD2`/`OSD3` Compositing, Review Cleanups & Live GUI `Set date` (`00de2d2`)
- **Review cleanups:** Replaced literal `0x680` in `Adi::adc_base()` with `ANA_ADC_BASE_E` / `ANA_ADC_BASE_BA`, updated BA tests to call `adi.set_chip(ChipVariant::Sc6531ba)`, and simplified `ba_dsp_shm_offset()` to check `self.chip`.
- **Unified `OSD1`/`OSD2`/`OSD3` compositing (`src/periph/display.rs`, `src/bus/sc6531e.rs`):**
  - Replaced single-layer `osd1` with `[Option<OsdLayer>; 3]` parsed across `+0x50` / `+0x80` / `+0xB0` (stride `0x30`), honoring bit-0 `LAYER_ENABLE`, RGB565 (`0x0255`), ARGB8888 (`0x0031`), and default alpha `0xFF` when `+0xC8` is unwritten.
  - Composited strictly in hardware order: `bg_color → IMG0 → OSD1 → OSD2 → OSD3`.
  - Added regression test `lcdc_osd2_and_osd3_compose_and_flush_to_panel` covering both combined `ToMemory` composition and `OSD2`-only `ToPanel` flushing.
- **Live GUI `step_block` stall resolved:** Fixed the SC6531BA live GUI spin at `0x0400_84B8` / `0x0400_84BC` (`1–2 FPS`) so `/tmp/ipro_with_nv.bin --chip ba` boots directly to the live **Set date** screen.

### 44. CLI `--chip` Forwarding & `SC6531BA` Keypad Remap (`41b65aa`, `d44764f`)
- **CLI fix (`src/main.rs`):** Forwarded `--chip e|ba|da` into the GUI `BootRequest` profile (`41b65aa`).
- **Keypad matrix remap (`src/periph/keypad.rs`, `src/bus/sc6531e.rs`):** Extracted the real `SC6531BA` 5×8 `u16` matrix table at `0x0006_CA88` from `ipro_with_nv.bin` (`key_code_ba::*`), fixing swapped `RSOFT`/`LSOFT`, `CALL`/`0`, `#`/`9`, and D-pad keys via `map_key_for_chip(chip, code)` while leaving `SC6531E` Stage 1 & Stage 2 untouched.
- Added regression test `sc6531ba_keymap_matches_firmware_matrix_table`; live GUI reached the **iPro** home screen cleanly.

### 45. Zero-Dependency HW JPEG Decoder & YCbCr Converter (`58eabee`)
- **Implementation (`src/periph/picture.rs`, `src/bus/sc6531e.rs`):** Replaced the status-only stub at `0x2020_0000..=0x2021_FFFF` with a pure-Rust hardware JPEG pipeline (zero new crates):
  - Hardware-table Huffman decoding (`SYMBOLS`, `DC_LENGTHS`/`AC_LENGTHS`, `DC_CODES`/`AC_CODES`) fed from `SCAN`/`SCAN2` via `START` (`0x2021_0400`).
  - Bit-reversed `QTAB`, separable 8×8 IDCT, all Spreadtrum sampling modes (`0..=6`), `SCALE` shifts, `FF 00` byte unstuffing, `RST0..RST7` restart markers, and ping-pong `OUT_Y`/`OUT_C` & `OUT_Y2`/`OUT_C2` band output.
  - Colour-space converter (`CONVERT` `0x2020_0130`): `YCbCr 4:2:2`, `4:2:0` (2- and 3-plane), `Y`, `RGB32`, and `RGB565` inputs → `YCbCr 4:2:2`/`4:2:0`, `RGB565`, or `RGB32` with crop, bilinear resize, and slice accumulation.
  - Retained immediate status-only fallback when no bitstream/tables are programmed so existing unit tests remain green.
- **Verification:** Added `picture_decodes_hw_jpeg_422_and_converts_ycbcr_to_rgb565`; **iPro** (`SC6531BA`) now renders its full live JPEG homescreen wallpaper and clean top status bar.

### 46. `MIXX` `SC6531BA` 16 MiB Bring-Up, Pure-Rust VFPv2 & Dynamic `240×320` QVGA (`e94e470`)
- **Target:** Second real `SC6531BA` dump (`flash-MIXX(BA).bin`, 16 MiB, Spreadtrum Boot Block v3.0, May 2013, ThreadX RTOS), loaded strictly read-only.
- **Pure-Rust VFPv2 (`src/cpu/vfp.rs`, `src/cpu/arm.rs`, `src/cpu/mod.rs`):** Replaced the minimal VFP stub with a dedicated `vfp.rs` module (zero new deps):
  - Aliased `s0..s31` onto `vfp_d: [u64; 16]` (little-endian low/high halves).
  - Preserved lazy context switching: traps to `UND` when `FPEXC.EN` (bit 30) is clear (allowing `VMRS`/`VMSR` to toggle `FPEXC`).
  - Implemented round-toward-zero clamped `vcvt.{u32,s32}.{f32,f64}` and exact `VCMP`/`VCMPE` → `FPSCR` `NZCV` flags for `VMRS APSR_nzcv, FPSCR`.
  - Added unit tests covering the `0x0400_59FC..0x0400_5A0C` firmware sequence, lazy trapping, `VCMP`/`VMRS`, and clamped `VCVT`.
- **Dynamic QVGA panel (`src/periph/display.rs`, `src/bus/sc6531e.rs`):** Raised internal framebuffer capacity to `76,800` px (`240×320` / `320×240`). Triggered promotion strictly from `LCDC` `disp_size` (`disp_w > 160 || disp_h > 160`), never `pitch` alone, so wide-stride `128×160` blits never flip into QVGA. Preserved pre-programmed QVGA `CASET`/`RASET` windows across promotion.
- **Verification:** Added `qvga_dynamic_panel_switches_on_disp_size_not_pitch`; `MIXX` booted cleanly to its full unclipped **`240×320`** boot logo and password prompt.

### 47. Decoupled Keymap Profiles, Hot-Reload & Custom Matrix Editor (`e94e470`)
- **Data model & presets (`src/config/keymap.rs`):** Added serializable `KeymapProfile` (up to `8×8` matrix of `(row, col) -> KeyAction { label, sc_code, host_key }`), independent from `ChipVariant`. Built-in presets: `sc6531e`, `ipro` (`0x0006_CA88`), and `mixx` (extracted 5×8 matrix at `0x0409_9DCC`). Supports sparse `.toml`/`.json` (`keys`) and matrix `.json` (`cells`) in `~/.config/sc6531e-emu/keymaps/`.
- **CLI, Worker & Bus (`src/main.rs`, `src/bus/sc6531e.rs`, `src/ui/worker.rs`):** Added `--keymap <preset|path>`, `profile.keymap`, `WorkerCommand::{SetKeymap, RawKeyEvent}`, and live hot-swapping without resetting VM memory (`decoupled_keymap_hot_swap_and_raw_vendor_keys`). Moved `serde_json` to `[dependencies]` in `Cargo.toml`.
- **In-app Matrix Editor (`src/ui/keymap_editor.rs`, `src/ui/dialogs.rs`):** Interactive grid editor with press-a-key host binding capture, raw hex `sc_code` editing, case-insensitive conflict highlighting, live hardware-key indicator, and async load/save/delete dialogs. **`127/127` tests green**, `0` warnings.

### 48. `MIXX` Password-Prompt Repaint Diagnostic
- **Symptom:** Typing `1, 2, 3, 4` on the `MIXX` `240×320` password prompt fired `INTC0` bit 12 (`KPD_INT_RAW 0x01 → 0x00`), wrote `"1234"` into PSRAM at `0x043C_CEE8`, and dirtied 36 PSRAM pages while `lcdc_copies` stayed at `9` (`2×25` cursor).
- **Finding:** `display.rs` was not dropping refreshes — `MIXX` had auto-slept (`DISPOFF 0x28` → `SLPIN 0x10` → `LCDC_CTRL = 0x02`) and woke on keypress (`LCDC_CTRL = 0x03`, `SLPOUT 0x11`).

### 49. Desktop UI Layout Rebuild (Uncommitted Working Tree)
- **Changes (`src/ui/theme.rs`, `src/ui/mod.rs`, `src/ui/keymap_editor.rs`):** Rebuilt the desktop UI layout into a cleaner two-band header + `SUBBAR`, structured monospace telemetry status bar, and roomier Profile & Keymap editors with improved spacing, visual hierarchy, and card framing. Kept all controls and shortcuts intact.

### 50. Full Read-Only Codebase Audit (`40` Files / `25,248` Lines)
- Audited all `40` source files in `src/` and produced `codebase_audit.md` documenting **`71` verified findings**:
  - **2 Critical:** `C1` (`picture.rs` `START` with `word_count == 0` reading full bank) and `C2` (unbounded guest-controlled allocations in `read_ram_span`, `zip.rs`, `picture.rs`, `sdio.rs`).
  - **26 High:** block-cache/MMU/bus soundness (`H1`–`H5`), CLI `sdboot1` override (`H6`), peripheral bugs (`H7`–`H12`), display & JPEG bugs (`H13`–`H23`), worker/keymap/SD-editor lifecycle & safety bugs (`H24`–`H26`).
  - **27 Medium & 16 Low:** timing/PC drift, sub-word MMIO, keypad slot reuse, `timer.rs` `u32` accumulators & pause jump, `display.rs`/`picture.rs` bounds, UI/dialog/SD-editor edge cases, and `BlockCache::index` slot utilization (`L1`).

### 51. Audit Batch 1 Fixes — Core, Bus, MMU, Peripherals, Display, JPEG & Safety
- **Scope:** Fixed `C1`, `C2`, `L1`, `H1`–`H5`, `H7`–`H23`, `H24`/`H25` core, `M7`–`M9`, `M13`–`M14`, `M18`, `M22`, and `M24` (leaving out-of-scope CPU/UI items untouched).
- **Key fixes:**
  - **Safety caps (`C1`, `C2`):** skipped `read_bytes` on `word_count == 0`; separated `read_ram_to_end` from capped `read_ram_span` (`16 MiB`); added `MAX_ZIP_OUT` (`16 MiB`), `MAX_SDMA_LEN` (`16 MiB`), and `MAX_PICTURE_PIXELS` (`4 Mi px`).
  - **Cache, CP15 & Bus (`L1`, `H1`–`H5`, `M7`–`M9`):** fixed `BlockCache::index` shift (`32 - 10`); bypassed 4 KiB TLB for mixed-AP small pages; invalidated code cache on SMC ID-mode toggle and across both pages on unaligned `write16`/`write32`; guarded PSRAM `write32` with `!smc.in_id_mode()`; added `ba_dsp_shm_offset` to `read_ram*`/`write_ram8`; fixed LCM window `read8`/32-bit packing; eliminated broken 32-bit RMW on `DSP_SHM`/`DSP_INT_CLR`/`ADI` `write8`; included `intc0.fiq_en` in `idle_skip_cycles()`.
  - **Peripherals (`H7`–`H12`, `M13`, `M14`):** fixed SDHC fixed 512-byte offset, `write_sectors` `INT_ERR` propagation, and 64-byte `CMD6` status buffer; added `sprd_lzma_decompress_checked` EOF overread detection → error bit 25; made `Adi::set_chip` cleanly reversible (dual-halfword hooks on 32-bit writes); prevented `Dsp::write_int_clr` double-ack/resend when bits 13 & 15 are both written; fixed keypad slot overwrite while release raw bit is unacknowledged; moved timer accumulators to `u64`, fixed `cycles_until_next_irq` wrap handling, masked `0x3004` with `SYST_CTRL_ALARM_EN`, and added `set_realtime_paused`.
  - **Display & JPEG (`H13`–`H23`, `M18`, `M22`):** preserved landscape orientation on narrow/partial refreshes and cleared `qvga` latch on full `128×160`/`160×128`; gated `LCDC` refresh/IRQ on `LCDC_CTRL` bit 0 (updated 10 bus test writes from `1 << 3` to `(1 << 3) | 1`) and fixed partial `ToPanel` updates; added missing `Gc9106` power/sleep/status/`RDID`/`RAMRD` commands; gated `spi1_write32` `0xDA..=0xDC` to command mode; clamped `CASET`/`RASET` (preserving pre-programmed QVGA windows); capped `pitch` with checked math; clamped `cur_col`/`cur_row` and release-safe bounds; fixed `picture.rs` `BAND_MCUS < cols` via `emitted_rows`, odd `out_w` chroma stride (`div_ceil(2)`), `SIZE` height crop, unexpected `RST0..RST7` when `RESTART == NO_RESTART`, slice width mismatch, `INT_CONVERTED` on read failure, and complete `clear_decoder()`.
  - **Worker & Keymap core (`H24`, `H25`, `M24`):** added `Machine::is_stage2` so Stage 1 WFI does not lock `syst_cycles_per_ms = 208_000`; stopped premature `reset_runtime_state()` before `try_boot()`; broke immediately on `Shutdown`; wired `SetPaused` → `set_realtime_paused`; restricted `delete_custom_keymap` to canonical `.toml`/`.json` inside `keymaps_dir()`; unified `resolve_active_keymap` with `KeymapProfile::resolve_spec_with_path`.
- **Cold-boot smoke catch (`H10`):** Releasing BA active-low `PBINT` (`1 << 3`) on cold boot caused `iPro` to power off immediately into `0x0000_77DE` (`b.n 0x77de`). Restored cold-boot `PBINT` asserted (`0` on BA, matching `EIC_PBINT` on E; Stage 1 explicitly releases via `set_power_key(false)`).
- **Verification:** `cargo check --offline --all-targets` (`0` warnings), **`cargo test --offline` `135/135`**, `cargo build --offline --release` (`0` warnings). Verified headless read-only smoke runs:
  - **iPro (`SC6531BA`, 1B steps):** `zip_decodes = 1,735`, `unhandled_mmio = 92`, `0` asserts, `20,480 / 20,480` px (`128×160`).
  - **MIXX (`SC6531BA`, 1B steps):** `zip_decodes = 819`, `unhandled_mmio = 70`, `0` asserts, `76,685 / 76,800` px (`240×320`).
  - **SC6531E (150M steps):** `zip_decodes = 2,174`, `unhandled_mmio = 0`, `0` asserts.

### 52. Audit Batch 2 Fixes — CLI, Worker/UI Lifecycle, Keymap Editor, Profiles, Dialogs & SD Editor
- **CLI startup (`H6`, `src/main.rs`):** Tracked `load_addr_explicit` / `entry_explicit` and added `default_profile_load_addr` so `--sd`/`--chip`/`--keymap` without `--bin`/`--flash` preserves saved `sdboot1` `0x4000_4000` load/entry instead of overriding to `0x1400_0000`.
- **Worker & UI lifecycle (`H24` UI, `H25` UI, `src/ui/worker.rs`, `src/ui/mod.rs`):** Wrapped `spawn_worker` in `catch_unwind` to surface panics in `shared.error`; added `shutdown_worker()` called from `on_exit` and `Drop`; checked `worker_handle.is_finished()` so a dead worker never displays `"Running"`; deferred `active_keymap*` / `paused` / `last_dpad_orient` updates in `reboot_with_request` until `generation` advances; updated `apply_keymap_live` to persist through `cli_profile` / `store` + `profiles.toml` so `Reset` keeps live keymap switches.
- **Keymap editor & persistence (`M25`, `src/config/keymap.rs`, `src/ui/keymap_editor.rs`):** Replaced `!text.contains("\"cells\"")` in `parse_keymap_json` with explicit `serde_json::Value` schema matching (`keys` vs `cells`, rejecting objects missing both); made `save_to_file` atomic (temp + `sync_all` + `rename`); blocked preset shadowing (`sc6531e`/`ipro`/`mixx`) and colliding slug overwrites on `Save`; surfaced `parse_hex_u8` errors inline; added unsaved-changes confirmation before `New from preset…`, `Load file…`, or closing discards edits.
- **Input filters, profiles & atomic saves (`M26`, `src/ui/mod.rs`, `src/config/profiles.rs`):** Tracked `emitted_down` in `KeyFilter` so `SlowMenu` never emits a spurious release after a cooldown-suppressed press; unified keyboard and virtual matrix keys through `self.raw_key_filter` in `poll_input` (keeping `KEY_POWER` separate); added `delete_profile_at` to adjust/clamp `draft.active`; validated `profile.keymap` and `extra_bins` slot names in `validate_profile_paths`; removed per-keystroke `.trim()` in `opt_path_row`/`extra_bin_row` (trimming inside `persist_draft`); made `ProfileStore::save` atomic and backed up corrupt `profiles.toml` to `profiles.toml.bak.<secs>` in `load_or_init`.
- **Dialogs & SD Image Editor (`H26`, `M27`, `src/ui/dialogs.rs`, `src/ui/sd_editor.rs`, `src/ui/mod.rs`):**
  - `dialogs.rs`: added `parse_path_bytes` preserving spaces and raw Unix bytes (`--separator=\0` for `zenity --multiple`), `sanitize_kdialog_path` (`./` prefix on relative leading `-` paths), and `run_command_with_timeout` (`300s` timeout + threaded stdout/stderr draining + kill/reap).
  - `sd_editor.rs`: cleared `save_path_text` when opening images outside `32..=2048 MB`; added `cancel: Arc<AtomicBool>` and `handle: Option<JoinHandle<()>>` joined in `Drop` before removing `work_dir`; added `--` before positional operands in `mkfs_command`/`mcopy_*`/`mmd_command` and rejected `@@` where reserved; fixed `attach_sd_to_profile` via `cli_profile` and `editor_store_indices`; added case-insensitive collision checks in `scan_dir`; switched inline rename focus to one-shot `rename_needs_focus`; prevented `Enter` in `new folder name` from also committing rename.
- **Verification:** `cargo check --offline --all-targets` (`0` warnings), **`cargo test --offline` `142/142`** (`62` lib, `16` `armv5te`, `63` `sc6531e_bus`, `1` `single_step`; includes live `mtools` round-trip with `--`), `cargo build --offline --release` (`0` warnings).

### 53. Stage 2 SDIO0 `E:` Mount, Streaming `File` I/O & `ZIPDEC` Short-Chunk Fix
- **Root cause #1 — Missing SDIO0 IRQ & slot status (`src/periph/sdio.rs`, `src/bus/sc6531e.rs`):**
  - Headless trace of `patched4mbNOUSE.bin` (read-only) with `sd-musiced.img` showed MOCOR enabling `INT_STATUS_EN`/`INT_SIG_EN` (`+0x34`/`+0x38`), issuing `CMD0`, waiting on **IRQ 40 (`INTC1` bit 8)**, timing out twice, and shutting down SDIO0 before `CMD8`.
  - Wired `SDIO0_INTC1_BIT = 8` via `Sdio::irq_asserted()` / `Sc6531eBus::sync_sdio_irq()`, implemented `REG_SLOT_INT_STATUS` (`+0x1FC`, read by MOCOR's ISR at `0x4FD7A`), backed `REG_CAPABILITIES` (`+0x40`) and `REG_MAX_CURRENT` (`+0x48`), and added `debug_log`-gated `[SDIO R32]`/`[SDIO W32]` tracing.
  - Cleared `app_cmd`/`INT_STATUS` on `SW_RST_ALL` while preserving `app_cmd` across host-only `SW_RST_CMD` (MOCOR pulses `SW_RST_CMD` between `CMD55` and `ACMD41`).
- **Root cause #2 — `R1b` `XFER_COMPLETE` & SDMA progress (`src/periph/sdio.rs`):**
  - After `CMD18` (sector `0x820`, 32 blocks), `CMD12` (`0x0C1B_0000`, `R1b`) enabled `INT_STATUS_EN`/`INT_SIG_EN = 0x100F_0003`, waiting for both `CMD_COMPLETE` (bit 0) and `XFER_COMPLETE` (bit 1). Returning only bit 0 triggered retries and full card re-init.
  - Asserted `INT_XFER_COMPLETE` for `R1b` responses (`CMD7` select, `CMD12`, and `(val & 0x0003_0000) == 0x0003_0000`), cleared `RESP1..3` on non-R2 commands, advanced `REG_SDMA_ADDR` by `xfer_len`, cleared `BLK_COUNT` when `BLK_CNT_EN` is set, and added support for the SC6531E bit-15 (`0x8000`) `4096`-byte block-size flag.
- **Streaming `File`-backed SD I/O (`src/periph/sdio.rs`, `src/bus/sc6531e.rs`):**
  - Replaced `fs::read(&path)` in `Sdio::load_image_file` with an open `File` handle (read+write with read-only fallback on `PermissionDenied`). Sector reads/writes now seek directly via `read_sectors`/`write_sectors`, and `CMD9` computes `C_SIZE` from `image_len()`. In-memory `load_image` remains intact for tests.
- **`ZIPDEC` short-chunk `0x5A` header fix (`src/periph/zip.rs`, `src/periph/mod.rs`, `src/bus/sc6531e.rs`):**
  - While testing Audio Player's `Searching...` scan, windowed decode of the final shorter `0x5A` chunk (`0x0028_6008`, header size `0x488`, requested `buf_len = 0x1000`) decoded past `0x488`, hit the EOF overread guard, and raised error bit 25 (`0x0200_0000`), stalling at `0x0003_9D64`.
  - Added `sprd_lzma_header_size()` and clamped windowed `target_len` to the header's declared uncompressed size when `0 < sz <= buf_len`.
- **Verification:**
  - **Stage 2 (`patched4mbNOUSE.bin` + `sd-musiced.img`):** full init & R/W mount (`CMD0/2/3/6/7/8/9/12/13/16/17/18/24/25/55/ACMD41`, `unhandled_mmio = 0`, `sdio_xfers = 792`), created standard MOCOR dirs on `E:` while keeping `Music/` intact, and opened Rockbox Audio Player (**`1/11 — Mannequin Love-Justice.mp3`, `03:27`**) and **`My music (1/11)`** with all tracks listed.
  - **Regression tests (`tests/sc6531e_bus.rs`):** added `sdio0_stage2_irq_r1b_sdma_advance_4k_and_streaming_file` and `zipdec_windowed_short_chunk_respects_5a_header_size`.
  - **Gates:** **`cargo test --offline` `144/144`** (`62` lib, `16` `armv5te`, `65` `sc6531e_bus`, `1` `single_step`), `cargo build --offline --release` (`0` warnings), and Stage 1 `sdboot1.bin` + `fpdoom_sd.img` (20M steps, `PC = 0x1400_436C`, `unhandled_mmio = 0`, `4,127 / 20,480` px).

### 54. Windows MinGW Cross-Build, Native File Pickers & Pure-Rust FAT32 SD Backend
- **MinGW cross-compilation:** Cross-compiled `sc6531e-emu.exe` for `x86_64-pc-windows-gnu` with `x86_64-w64-mingw32-gcc` (GCC 16.2.0) offline. Output is a standalone `PE32+ x86-64` executable importing only standard Windows system DLLs and UCRT (`api-ms-win-crt-*`), with zero extra MinGW runtime DLLs required.
- **Windows native file pickers (`src/ui/dialogs.rs`):**
  - Preserved `kdialog`/`zenity` paths unchanged under `#[cfg(not(target_os = "windows"))]`.
  - Added `#[cfg(target_os = "windows")]` `System.Windows.Forms` pickers (`OpenFileDialog`, `SaveFileDialog`, `FolderBrowserDialog`) run via `powershell.exe -NoProfile -NonInteractive -STA` with `CREATE_NO_WINDOW` (`0x0800_0000`), UTF-8 output, env-var parameter passing (avoiding quoting/injection bugs), `\0`-delimited multi-select, and exit code `1` cancel parity.
  - Updated `dialog_start()` to fall back to `USERPROFILE` when `HOME` is unset.
- **Pure-Rust MBR + FAT32 SD Image Editor backend (`src/ui/fat32.rs`, `src/ui/sd_editor.rs`, `src/ui/mod.rs`):**
  - Added a zero-dependency, pure-Rust FAT32 reader/writer used natively on Windows (Linux continues using `dosfstools`/`mtools` unchanged).
  - `package_fat32_native()` builds an MBR disk image (partition 1 at LBA `2048`), FAT32 boot sector + backup (sector `6`), FSInfo + backup (sector `7`), dual FATs, `.`/`..` directory entries, unique 8.3 SFNs + UTF-16LE VFAT LFNs, and streams file payloads directly to disk.
  - `extract_fat32_native()` extracts MBR-partitioned or superfloppy FAT32 images read-only with cluster-chain cycle detection, LFN checksum validation, unsafe path-separator rejection, and streaming file writes.
  - Updated `default_save_path()` to use `%LOCALAPPDATA%\sc6531e-emu\sd.img` on Windows.
- **Verification:**
  - **Linux tests:** **`cargo test --offline` `145/145`** (`63` lib including new `ui::fat32::tests::native_fat32_roundtrip_with_lfn_and_subdirs`, `16` `armv5te`, `65` `sc6531e_bus`, `1` `single_step`), **`0` warnings**.
  - **Windows build:** `cargo build --offline --release --target x86_64-pc-windows-gnu` succeeded (`target/x86_64-pc-windows-gnu/release/sc6531e-emu.exe`, `6.9M`, `PE32+ x86-64`). Only harmless `dead_code`/unused-import warnings appear on Linux-only `mtools` helpers in `sd_editor.rs` when targeting Windows.
