# AGENTS.md — Operational Playbook & Guardrails

Read this before modifying `sc6531e-emu`. These rules prevent regressions across Stage 1 (`fpdoom`/`fpj2me`), Stage 2 (stock `flash.bin` MOCOR/ThreadX), and the desktop GUI.

---

## Hard Rules

1. **100% Native Rust, Offline Builds, Zero Warnings:**
   - Never add Unicorn, QEMU, Python bindings, or online-only crates.
   - Keep the UI lightweight: existing `eframe`/`egui`, `serde`/`toml`, and `image` (PNG only). No GTK, Electron, or `rfd`; native pickers use `kdialog`/`zenity` on a helper thread with manual path entry as fallback. The SD Image Editor may shell out to `dosfstools`/`mtools` (`mkfs.vfat`/`mkfs.fat`/`mformat`, `mmd`, `mcopy`), never new crates.
   - Always pass `--offline` to Cargo:
     - `cargo check --offline --all-targets`
     - `cargo test --offline`
     - `cargo build --offline --release`
   - Every turn must end with **0 warnings** and **all tests passing** (currently `103/103`: `40` lib, `16` `armv5te`, `46` `sc6531e_bus`, `1` `single_step`).

2. **Protect External Files & Read-Only References:**
   - `/mnt/hdd/nokia105-emu` is a **strictly read-only** hardware reference. Never modify it and never copy proprietary assets from it.
   - Never modify `/home/amorphn/original_firmware_backup/flash.bin` on disk. SFC page program / sector erase **must remain in-memory only** (`Sfc::write32_with_nor` operating on `self.nor: Vec<u8>`).
   - All profile firmware/binary/asset paths are loaded strictly read-only (`std::fs::read` or a read-only open for NV validation). The optional SD card image keeps its intentional write-through `CMD24`/`CMD25` persistence. The SD Image Editor only reads an opened `.img` (via `mcopy -s` extraction) and may replace an output `.img` solely on explicit **Package** via temp-file + atomic rename.
   - Never use `/home/amorphn/Documents/fpdoom` (reference `/tmp/fpdoom-upstream` if present).

3. **Zero Stage 1 Regressions:**
   - Keep `MMU=0` (`Cp15::mmu_enabled() == false`) zero-overhead — do **not** allocate the TLB unless the MMU is actually enabled.
   - Preserve `0x8100_0024` 23-bit free-running counter behavior, `SYST_VALUE` (`0x8100_300C`) double-read equality debounce (never increment on read), and live GUI realtime `SYST` mode.
   - Preserve `sdboot1 → fpmenu → fpdoom / fpj2me` compatibility and write-through SDIO0 persistence.
   - Stage 1 boots (including GUI profiles) must keep releasing EIC `PBINT` via `bus.adi.set_power_key(false)`; otherwise `fpmenu` routes keypad lookups into its all-zero table and appears dead.

4. **Desktop GUI / Worker / Body Contracts:**
   - The worker thread exclusively owns `Armv5te` + `Sc6531eBus`; the UI must never mutate emulator state directly. Use `WorkerCommand::{KeyEvent, SetPaused, Reboot, RebootRequest, SetPanelLayout, Shutdown}` and read the shared `Arc<Mutex<FramePacket>>`.
   - `FramePacket::frame_seq` is a heartbeat for every publish; `pixel_seq` increments only when `pixels`/`fb_w`/`fb_h` refresh. **Metadata-only `publish(false)` must update the shared front in place and never swap `back` pixels** (swapping re-exposes stale/blank buffers). The UI refreshes its texture only when `pixel_seq` changes.
   - Preserve worker pacing semantics: `STEP_CHUNK = 4,096`, `FRAME_BUDGET = 12 ms`, `FRAME_PERIOD = 16 ms`, WFI `frame_skip_left = 3_328_000`, `sync_realtime()` before chunks when `realtime_syst`, and Stage 2 non-realtime `syst_cycles_per_ms = 208_000` on first WFI.
   - Reboots must join/replace cleanly: shutdown joins on `Drop`; failed boot reports inline while retaining the previous machine; `RebootRequest` preserves CLI `--load-addr`/`--entry` overrides across toolbar resets.
   - Persist profiles at `$XDG_CONFIG_HOME/sc6531e-emu/profiles.toml` (default `~/.config/sc6531e-emu/profiles.toml`); keep `Profile { name, mode, sdboot1, fpmenu_or_fpdoom, flash_bin, extra_bins, realtime_syst, show_body }` and `BootMode::{Stage1BareMetal, Stage2Mocor}` serialization stable. Extra-bin slot aliases are documented in `README.md`.
   - Virtual body buttons use `Sense::click_and_drag()` / `is_pointer_button_down_on()` (never naive click-only handling), so dragging off a button still emits release. Suppress body input while the editor is open and release all keys on focus loss, rotation, body hide, or editor open. Same-frame taps are bridged through `merge_virtual_down` without double-pressing normal release frames.
   - Red End/Power uses synthetic `body::KEY_POWER = 0xFE` → `bus.adi.set_power_key` + `INTC1` `PMIC_INTC1_BIT`; other virtual keys share the exact `key_code::*` and `KeyFilter` pipeline with keyboard bindings.
   - Profile `Save & Reboot` must validate readable paths, persist TOML, and then cleanly boot a fresh CPU/bus. Keep inline errors instead of panics. Do not reload the shell overlay every frame; keep its mtime-gated cache and optional `assets/itel_it2163_shell.png` lookup.
   - SD Image Editor (`src/ui/sd_editor.rs`) is a virtual FAT32 tree editor opened from the toolbar **SD Image…** button or **Edit Profiles & Paths → SD Image Editor…**. Keep edits staged in memory, extract opened images read-only into a private temp workspace (auto-detecting MBR partition offset vs. superfloppy and passing `-i image@@offset` to mtools for MBR images), run packaging off the UI thread into a fresh temp **MBR disk image** (partition 1 type `0x0C` at LBA `2048`, FAT32 formatted only in that partition, populated via `mmd`/`mcopy -i <img>@@1048576`) + atomic rename, preserve drag/drop (`ctx.input(|i| i.raw.dropped_files.clone())`) and hover highlight (`hovered_files`), update the active profile's `sd` extra bin on **Package & Attach**, and delete the staging workspace on `Drop`/close. Keep its window width stable (bounded breadcrumb strip, no wrapped-banner/table width feedback; `sd_editor_window_width_stays_stable`). Do not touch `src/periph/*`, `src/cpu/*`, or `src/bus/*` for editor work.

5. **Repository Hygiene & Production Files:**
   - **NEVER delete `src/cpu/cache.rs`** — it is the production decoded block cache (not a temporary file).
   - Delete only temporary diagnostic tests (`tests/diag_*.rs`) and temporary diagnostic examples/scripts (`examples/diag_*.rs`) when finishing a profiling pass.
   - Remove `/tmp/*.ppm` / `*.png` dumps, temporary screenshots, and test-created `profiles.toml`/config dirs before finishing.
   - Do not commit `/target`, firmware dumps, WADs, JARs, SD images, user profiles, or temporary screenshots.

---

## Debugging Methodology

### What TO Do
- **Zero guessing:** Always disassemble `flash.bin` (`arm-none-eabi-objdump -D -b binary -m arm [-M force-thumb]`) and inspect live `PC`, `LR`, `SP`, and registers before modeling or stubbing a peripheral.
- **Cross-reference hardware docs:** Check `/mnt/hdd/nokia105-emu/` (`docs/BOOT.md`, `adi.py`, `battery.py`, `dsp.py`, `efuse.py`, `eic.py`, `gpio.py`, `lzma_engine.py`, `pmic.py`, `sfc.py`).
- **Trap `SCI_ASSERT` at entry (`0x0000_1CFC`):** `LR=0x0000_78B3`, `0x0000_1C2C`, and `0x0000_1A86` are post-assert shutdown/halt tails. Always use `--stop-pc 0x00001cfc` (or a temporary entry trace) to catch the *real* caller and arguments.
- **Verify IRQ mappings from RAM:** ThreadX's live 58-entry IRQ table at `0x042C_1A8C` is the ground truth for `INTC0`/`INTC1`/`INTC2` bit assignments.
- **Add focused regression tests:** Every new CPU invariant or peripheral handshake gets a unit test in `tests/armv5te.rs` or `tests/sc6531e_bus.rs`; UI/config/worker invariants get focused inline `#[cfg(test)]` tests (`src/config/profiles.rs`, `src/ui/worker.rs`, `src/ui/body.rs`, `src/ui/dialogs.rs`, `src/ui/sd_editor.rs`, `src/ui/mod.rs`).
- **Benchmark with explicit env vars & pinned core:** For `examples/diag_fpdoom` gameplay benchmarks, always pass `GAME=1` and `MEASURE_START=...` with `chrt -f 50 taskset -c 1`, and verify `end_pc=0x14017226`, `cycles=131528226`, and `refreshes=24`.
- **Keep Stage 2 loops fast:** Use `./target/release/sc6531e-emu --flash <path> --recon --steps <N>` for multi-million-step traces. For the live GUI, Stage 2 `realtime_syst = true` normally takes ~20 s wall-clock to reach the MOCOR home screen; 4–10 s WFI pauses at `PC=0x40000150` are normal boot behavior, not a stall.
- **Isolate GUI changes:** Exercise no-arg launch with an isolated `XDG_CONFIG_HOME` (e.g. `XDG_CONFIG_HOME=$(mktemp -d)`) to verify first-run profile creation without touching the user's real config. `libEGL warning: egl: failed to create dri2 screen` on this host is harmless.

### What NOT to Do
- Do **not** blindly stub MMIO addresses with magic ready values without disassembling the caller first.
- Do **not** break **ARM926EJ-S Base Restored Abort semantics** in `src/cpu/mod.rs` (restoring `cpsr` and `regs` on `MmuBus` Data Abort is required for demand-paged `LDMIA r1!` instructions).
- Do **not** assume Nokia 105 calibration constants (e.g., VBAT ADC raw values) match the itel it2163 without checking the firmware's own NV calibration table.
- Do **not** mutate `SYST_VALUE` inside `read32()`.
- Do **not** gate ARM926EJ-S `WFI` fast-forward on `CPSR.I == 0` — real ARM926EJ-S wakes from `WFI` (`MCR p15, 0, rX, c7, c0, 4`) on any unmasked `INTC` IRQ/FIQ regardless of `CPSR.I/F`, and ThreadX enters `WFI` at `0x4000_014C` with `I = 1`.
- Do **not** break `unhandled_mmio_is_deduplicated` (it uses unmapped `0x8E00_0010`).
- Do **not** treat `BodyOutput::clicked` as a press on every clicked frame — only same-frame taps not already held (`merge_virtual_down`); normal clicks report `clicked` on their release frame after an earlier `pressed` frame.
- Do **not** block or freeze the UI thread with synchronous file dialogs or emulator stepping; keep dialogs async, packaging/extraction on background threads, and stepping in the worker.
- Do **not** write an `.img` during editing/open/extraction or delete/rename source files; only **Package** (temp file + atomic rename) writes the output image.

---

## Current State & Next Fronts

The emulator is now a **profile-driven desktop app** plus a live interactive Stage 2 phone, with **Pass 2 block-cache execution (~72 MIPS on `fpdoom`)**:

- **Desktop front-end:** persistent boot profiles (`Stage 1: fpdoom`, `Stage 2: MOCOR` defaults), profile editor with read-only path validation, `~/` expansion, and async native browse, interactive FAT32 **SD Image Editor** (virtual tree, drag/drop, atomic packaging + attach to `sd`, stable-width explorer table), two-row toolbar + monospace status bar, centralized matte-graphite theme (`src/ui/theme.rs`), toggleable procedural **itel it2163** shell with rotated geometry/LCD UV inverse mapping and clickable keypad (plus optional PNG shell overlay), and a dedicated worker thread publishing RGBA frames + stats through `FramePacket`. Stage 1 profile `sdboot1` boots from internal SRAM `0x4000_4000` with CLI `--load-addr 0x40004000` parity and visible `FramePacket.error` reporting.
- **Stage 1:** `sdboot1 → fpmenu → fpdoom / fpj2me` with real-time `SYST`, write-through SDIO0, dynamic `128×160` ↔ `160×128` LCD, and complete retris/Doom/J2ME compatibility. Pure-Rust block-cache execution (`step_block` + out-of-line `execute_block_ops`, `src/cpu/cache.rs`, `DEFERRED_TICK_BATCH_CYCLES = 512`, `#[inline(always)]` on `Cpsr::cond_passed`) reaches **~71.5–72.7 MIPS** (~34.4–34.7 ms/frame on `65M→70M`) in `fpdoom`.
- **Stage 2:** stock 4 MiB `flash.bin` cold-boots through CP15 MMU, ZIPDEC LZMA demand paging (`zip_decodes = 2,174`), SFC/LCDC/OSD1 capture-to-memory, and live `INTC0` bit 12 keypad input into MOCOR's own ISR (`0x0002_7926`). Home screen (`00:00`, `01/01/2021 FRI`, `1/2 Insert SIM`, `Menu / Contacts`, Dual SIM, BT, battery), 3×3 Menu, Contacts, and dialer are all live with zero red-logo reverts; `unhandled_mmio = 0`, `0` warnings, `103/103` tests green.
- **Root causes preserved for reference:**
  - **Red `itel` logo revert (fixed):** SC6531E LCDC composes bg_color → IMG0 → OSD1 and routes every `CTRL` bit-3 refresh through the **CAP block** (`+0xE0..+0xF0`): `CAP_CTRL` bit 0 = 1 captures to memory at `CAP_BASE<<2` (MOCOR composites into `0x040d3300`; panel untouched); bit 0 = 0 with `CAP_BASE<<2` = SPI1 TXD (`0x6900_0000`) streams to panel; else discard. Modeled as `CaptureMode` in `src/periph/display.rs` + `copy_lcdc_framebuffer` (`src/bus/sc6531e.rs`); no `self_flip`/partial-preserve hacks.
  - **Stage 1 profile boot parity (fixed):** GUI profiles previously loaded `sdboot1` at `PSRAM_ALIAS_BASE` (`0x1400_0000`) with no CLI load override, unlike `--bin sdboot1.bin --load-addr 0x40004000`; `boot_request` now defaults `sdboot1` to `NOR_FDL1_BASE` (`0x4000_4000`) and enters there, with `stage1_profile_toml_matches_cli_boot_config` asserting identical load address, entry PC, NOR flash, SRAM payload, and SD backing/image bytes.
  - **Keypad contract (fixed):** `KPD_INT_CLR` (`+0x10`) write-1 clears `INT_RAW` latches only; `KPD_KEY_STATUS` (`+0x2C`) latches the last per-slot byte across release/`INT_CLR`; slots start at `0x08`; IRQ line = `INTC0` bit **12**. Per-slot overflow queues preserve fast repeated taps for Stage 1's frame-granular `fpmenu` polling.
  - **FM Radio freeze (deferred):** `0x0400_51AE` waits on `0x042C_2E44` from the unemulated FM RF/seek completion path (`INTC1` bit 12 on `0x8800_2004` bit 31); intentionally out of scope.
- **Known remaining gaps:** `T_P_LAYER1` never drains because GSM DSP/TDMA baseband is unmodeled, so long Stage 2 idle runs eventually overflow `Q_P_LAYER1` (`t ≈ 140 s`); audio codec/speaker output is not modeled. Next bring-up work is minimal baseband DMA/TDMA event modeling to keep `Q_P_LAYER1` healthy, then audio/UI polish as needed. Next performance work targets stripping temporary `dbg_*` counters in `src/bus/sc6531e.rs`, tightening hot handlers in `src/cpu/cache.rs`, TLB translation hoisting, or block chaining.