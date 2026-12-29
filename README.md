<div align="center">

# sc6531e-emu

**A standalone, pure-Rust emulator for the Spreadtrum / UNISOC SC6531E feature-phone SoC — targeting the itel it2163.**

ARM926EJ-S · ARMv5TE + Thumb-1 · MOCOR / ThreadX · `eframe` / `egui` desktop front-end

[![Rust](https://img.shields.io/badge/Rust-2024_edition-DEA584?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Dependencies](https://img.shields.io/badge/deps-eframe_%7C_egui_%7C_serde_%7C_toml-4B8BBE?style=flat-square)](Cargo.toml)
[![Tests](https://img.shields.io/badge/tests-103_passing-2EA44F?style=flat-square)](#testing)
[![Build](https://img.shields.io/badge/build-offline-555555?style=flat-square)]()
[![License](https://img.shields.io/badge/license-AGPL--3.0-blue?style=flat-square)](LICENSE)

**[Highlights](#highlights) · [Architecture](#architecture) · [Getting Started](#getting-started) · [Boot Profiles](#boot-profiles) · [CLI Usage](#cli-usage) · [GUI Controls](#gui-controls) · [Testing](#testing) · [Roadmap](#roadmap)**

</div>

---

> [!NOTE]
> **No proprietary firmware, ROMs, WADs, JARs, or game files are bundled.** You supply your own dumps. Firmware and extra binaries are always opened **read-only**; only `profiles.toml` (and an explicitly attached SD card image) is ever written.

## Highlights

- **Stage 1 — bare-metal `fpdoom` ecosystem (complete, ~72 MIPS):** full chain-boot **`sdboot1.bin → fpmenu.bin → fpdoom.bin / fpj2me.bin`**, running `retris.bin`, Doom 1, and J2ME games (*Blur Racing*, *Assassin's Creed*, *God of War*, …) with write-through FAT32 SDIO0 persistence, dynamic `128×160 ↔ 160×128` LCD geometry, and a pure-Rust decoded block cache (`step_block`, **~71.5–72.7 MIPS** / **~34.4–34.7 ms/frame** on `fpdoom`).
- **Stage 2 — stock MOCOR / ThreadX cold boot (interactive):** boots an unmodified 4 MiB **itel it2163 `flash.bin`** from the ARM926EJ-S reset vector through CP15 MMU, demand-paged ZIPDEC LZMA, SFC/LCDC/OSD1 capture-to-memory, and live keypad IRQs into MOCOR's own ISR. Reaches the composited **home screen**, 3×3 Menu, Contacts, and dialer with working D-pad/digit input.
- **Profile-driven desktop app:** persistent boot profiles (`~/.config/sc6531e-emu/profiles.toml`), a profile editor with native `kdialog`/`zenity` pickers and read-only path validation, leading `~/` expansion, Stage 1 `sdboot1` load/entry parity with `--load-addr 0x40004000`, and CLI overrides for quick boots.
- **Toggleable `itel it2163` virtual handset:** procedural rounded matte-graphite shell with clickable softkeys, Call/End, D-pad/OK, and 3×4 keypad — or bring your own PNG shell overlay from `~/.config/sc6531e-emu/assets/`.
- **Interactive FAT32 SD Image Editor:** OpenIV-style virtual browser/editor for SD card images — create or open an image, browse folders, add/rename/delete entries, drag & drop files recursively, then package atomically and attach as the active profile's `sd` extra bin.
- **Background emulation worker:** the UI never blocks on emulation. CPU + bus run on a dedicated thread behind a double-buffered frame/stat channel with pause, reset, profile reboot, and clean shutdown.
- **100% native Rust:** custom ARM926EJ-S interpreter + decoded block cache with **no Unicorn, no QEMU, no Python bindings**.

## Architecture

```mermaid
flowchart LR
    subgraph Desktop["eframe / egui desktop app"]
        UI["Toolbar · HUD<br/>Profile editor"]
        BODY["itel it2163 shell<br/>procedural / PNG overlay"]
        SD["SD Image Editor<br/>FAT32 virtual tree"]
        UI <--> BODY
        UI <--> SD
    end

    subgraph Worker["sc6531e-emu-worker thread"]
        CPU["ARM926EJ-S core<br/>ARMv5TE + Thumb-1 + block cache"]
        BUS["SC6531E bus & peripherals<br/>LCDC · keypad · timers · SFC · SDIO"]
        CPU <--> BUS
    end

    STORE["~/.config/sc6531e-emu<br/>profiles.toml"] <--> UI
    INPUT["Keyboard / mouse"] --> UI
    UI -- "WorkerCommand<br/>KeyEvent · Pause · Reboot · Shutdown" --> Worker
    Worker -- "FramePacket · Arc&lt;Mutex&gt;<br/>RGBA · FPS · MIPS · PC" --> UI
    FS["read-only firmware & images"] --> Worker
```

### CPU Core (`src/cpu/`)

| Component | Details |
| :--- | :--- |
| **ARM926EJ-S Core** | Pure-Rust ARMv5TE + Thumb-1 interpreter (`r0..r15`, banked `USR/SYS/SVC/IRQ/FIQ/ABT/UND` registers & `SPSR`, `BXJ` fallback to `BX`) |
| **Block Cache (`cache.rs`)** | Decoded basic-block execution (`step_block` + out-of-line `execute_block_ops`) with block-boundary IRQ/FIQ checks and per-4 KiB page invalidation hooks (`code_epoch`) |
| **Barrel Shifter** | Full ARMv5 shift semantics (`LSL/LSR/ASR/ROR/RRX` imm & reg, `LSR #0 → 32`, `ASR #0 → 32`, inverted borrow on `SUB`/`SBC`) |
| **DSP & ARMv5TE** | `CLZ`, `BLX` imm/reg, `LDRD`/`STRD`, `SMULxy`/`SMLAxy`/`SMLAWy`/`SMULWy`/`SMLALxy`, `QADD`/`QSUB`/`QDADD`/`QDSUB`, unaligned `LDR` rotation |
| **CP15 & MMU** | Main ID `0x4106_9265`, 1 MiB sections, 2-level coarse/fine tables (64 KiB / 4 KiB / 1 KiB), lazily allocated 256-entry direct-mapped TLB (`MMU=0` fast path), high vectors (`V`), `WFI` (`c7, c0, 4`), D-cache test/clean (`Z=1`), Base Restored Data Abort |

### Memory Map & Peripherals (`src/bus/sc6531e.rs`, `src/periph/`)

| Base Address | Peripheral / Region | Model Details |
| :--- | :--- | :--- |
| `0x0000_0000` (alias `0x1000_0000`) | **NOR Flash (XIP)** | 4 MiB read-only XIP window (first 4 MiB loaded from 16 MiB mirrored dumps); NV writes go through SFC in memory only |
| `0x0400_0000` (alias `0x1400_0000`) | **External PSRAM** | 4 MiB shared RAM backing both windows |
| `0x2000_0000` | **SMC** | Static Memory Controller + PSRAM ID probe mode |
| `0x2010_0000` | **AHB DMA** | R/W register backing (`dma_regs`) + channel pause handshake (`0x2010_1000 + ch*0x40`: bit 0 → bit 16 ack) |
| `0x2040_0000` | **Bus Monitor** | R/W register backing (`bus_mon`) |
| `0x2050_0000` | **AHB Clocks** | Clock/power gate R/W registers |
| `0x2070_0000` | **SDIO0** | SDHCI/Spreadtrum SDMA block engine (`CMD0/2/3/6/7/8/9/12/13/16/17/18/24/25/55/ACMD41`) with write-through `--sd` image persistence |
| `0x2080_0000` / `0x6000_0000` | **SPI1 / LCM** | LCM bus & window routed to **GC9106** (`CASET`, `RASET`, `RAMWR`, `MADCTL`, `RDDID`, `RDID4`) |
| `0x20A0_0000` | **SFC** | SPI Flash Controller command engine (`0x9F` JEDEC ID `0xEF4016`, `0x03/0x0B/0x3B/0x6B/0xBB/0xEB` read, `0x02/0x32` in-memory page program, `0x20/0x52/0xD8` erase) |
| `0x20D0_0000` | **LCDC** | Display controller with `IMG0` (`+0x20`) + `OSD1` (`+0x50..+0x68`, RGB565 & ARGB8888 alpha-blended) composition routed through the CAP block (`+0xE0..+0xF0`: capture-to-memory at `CAP_BASE<<2` or stream to panel via SPI1 TXD / LCM window), dynamic `128×160` / `160×128` blit, `bg_color` clearing, and frame-end IRQ (`INTC0` bit 22) |
| `0x20E0_0000` | **ZIPDEC** | Zero-dependency native Rust Spreadtrum `0x5A` LZMA decompressor (direct & windowed modes, `INTC1` bit 13) |
| `0x3000_0000` / `0x3010_0000` | **DSP / BT Shared Memory** | Primary boot-ack (`+0xFE0 → +0xFE4 = 1`) & mailbox (`INTC0` bit 21) + secondary 64 KiB SHM2 window (`0x3010_0320` ready handshake on `0x8B00_2068` bit 26; BT/CP2 HCI TX `0x3010_0400` / RX `0x3010_05F4` with Command Complete reply via `0x8B00_0160` bits 12/13 → `INTC0` bits 29/30) |
| `0x4000_0000` | **Internal SRAM** | 128 KiB (reset SVC stack at `0x4000_2000`, FDL1 at `0x4000_4000`) |
| `0x6900_0000` | **SPI1** | Direct SPI1 register path |
| `0x8000_0000` / `0x8000_1000` | **INTC0 / INTC1** | Dual interrupt controllers with IRQ/FIQ raw, masked, enable, disable, and soft registers |
| `0x8100_0000..=0x8100_3FFF` | **Timers & `SYST`** | `TIM0..TIM5` (`+0x00 LOAD`, `+0x04 VALUE`, `+0x08 CTRL`, `+0x0C INT`) + `0x8100_0024` 23-bit free-running counter + `SYST` alarm (`INTC0` bits 4, 5, 6, 9, 24) |
| `0x8200_0000..=0x8200_23FF` | **ADI / PMIC / EIC / RTC** | Indirect ADI bridge with echoed offset bits `[27:16]`, SC1161 ID `0x1161_A000`, `PWR_PROTECT` (`0x6E7F → 0x8000`), slow-clock cal, ADC (itel VBAT `3338` ≈ 4000 mV), PMIC RTC (`0x1180..=0x11B8`, `ANA_INT_RTC` bit 2), RTC spare, CODEC, PMIC EIC (`PBINT`, `INTC1` bit 4) |
| `0x8200_3000..=0x8200_3FFF` | **AUX Analog** | R/W register backing (`aux_8200_3000`) |
| `0x8300_0000` | **UART0** | TX bytes forwarded to `stderr` when verbose logging is enabled |
| `0x8700_0000` | **Keypad** | 5×5 matrix (`(col << 4) \| row` in `KPD_KEY_STATUS`, latched per-slot across release/`INT_CLR`), `INT_EN`/`INT_MASK`/`INT_CLR` (write-1-to-clear `INT_RAW` only, re-latching queued edges for fast repeats), automatic `INTC0` bit 12 IRQ |
| `0x8800_0000` | **RF Cal / Control** | R/W backing with ready bits at `0x2038` (bit 0), `0x20CC` (bit 16), `0x20E0` (bits 28 & 24) |
| `0x8900_0000` | **SIM0** | R/W register backing (`sim0_8900`) |
| `0x8A00_0000` | **GPIO** | Multi-bank `DATA`/`DMSK`/`DIR`/`IEV`/`IE`/`RIS`/`MIS`/`IC` |
| `0x8A00_1000` | **Digital EIC** | Active-low headset detect default high (`1 << 1`), wired to `INTC0` bit 11 |
| `0x8A00_2000` | **AUX (`0x8A00_2xxx`)** | R/W register backing (`aux_8a00_2000`) |
| `0x8B00_0000` | **AON APB / GR** | Chip ID (`0x3632_0000`, `0x5343_3635`, `0x0000_0001`), SET/CLR aliases, power-domain `0x274 → 0x278` handshake, DSP INT status/clear (`0x140`/`0x160`) |
| `0x8C00_0000` | **Pinmux** | R/W register backing |
| `0x8D00_0000` / `0x8D20_0000` | **AFE / Clock Gen** | R/W register backing |
| `0x8F00_0000` | **System Misc** | R/W register backing (`sys_8f00`) |
| `0x9000_0000` | **USB UDC** | R/W stub |

## Getting Started

**Requirements**

- Rust with the **2024 edition** (Rust 1.85+)
- A desktop session for the `eframe`/`egui` GUI (Linux)
- Optional: `kdialog` or `zenity` for native **Browse…** file pickers (manual path entry always works too)
- Optional: `dosfstools` + `mtools` (`mkfs.vfat`/`mkfs.fat` or `mformat`, `mmd`, `mcopy`) for the SD Image Editor
- Your own firmware dumps / payloads and, optionally, game files

**Build and test (offline):**

```bash
# Run the full test suite — 103 unit & integration tests
cargo test --offline

# Build the optimized release binary ([profile.release]: opt-level 3, thin LTO, 1 codegen unit)
cargo build --offline --release

# Optional local-only speedup: tune for the host CPU (not portable)
RUSTFLAGS="-C target-cpu=native" cargo build --offline --release
```

Dependencies are `eframe`/`egui` 0.27.2, `image` 0.24.9 (PNG only), `serde`, and `toml` (`serde_json` is dev-only). This workspace is developed and verified with `--offline`; if your Cargo cache is empty on a fresh clone, run `cargo fetch` once first.

**Launch the desktop app (no arguments):**

```bash
./target/release/sc6531e-emu
```

On first run it creates `~/.config/sc6531e-emu/profiles.toml` with two editable profiles:

| Default profile | Mode | Purpose |
| :--- | :--- | :--- |
| `Stage 1: fpdoom` | `Stage1BareMetal` | `sdboot1 → fpmenu → fpdoom/fpj2me`, optional flash and SD image |
| `Stage 2: MOCOR` | `Stage2Mocor` | Stock itel it2163 `flash.bin` with realtime `SYST` |

Open **Edit Paths…**, point the profiles at your files (**Browse…** or type paths), then **Save & Reboot**. Missing/unreadable paths are validated inline before saving.

## Boot Profiles

Profiles live at `$XDG_CONFIG_HOME/sc6531e-emu/profiles.toml` (defaulting to `~/.config/sc6531e-emu/profiles.toml`). `active` is the zero-based selected profile.

```toml
active = 1

[[profiles]]
name = "Stage 1: fpdoom"
mode = "Stage1BareMetal"
sdboot1 = "/path/to/sdboot1.bin"
fpmenu_or_fpdoom = "/path/to/fpmenu.bin"
flash_bin = "/path/to/flash.bin"
extra_bins = [["sd", "/path/to/fpdoom_sd.img"]]
realtime_syst = true
show_body = true

[[profiles]]
name = "Stage 2: MOCOR"
mode = "Stage2Mocor"
flash_bin = "/path/to/flash.bin"
extra_bins = []
realtime_syst = true
show_body = true
```

- **Profile editor:** add, duplicate, rename, or delete profiles; toggle `realtime_syst` and `show_body`; add/remove dynamic extra bins. **Save** persists without rebooting; **Save & Reboot** validates paths, writes TOML, and boots a fresh CPU + bus in the worker. Stage 1 load failures are reported inline with the resolved payload path and load address instead of failing silently.
- **Stage 1 boot:** if `sdboot1` is set it is loaded at internal SRAM `0x4000_4000` and entered there (matching `--bin sdboot1.bin --load-addr 0x40004000`); otherwise `fpmenu_or_fpdoom` is booted directly at the PSRAM alias `0x1400_0000`. Explicit CLI `--load-addr`/`--entry` overrides still take precedence. `sdboot1` chains to `fpmenu` from the SD image, so `fpmenu_or_fpdoom` may be set or empty. Optional `flash_bin` is loaded read-only as NOR, and `extra_bins` slot `sd` uses the same SDIO0 path as `--sd`. Leading `~/` paths are expanded against `$HOME` for boot, validation, status badges, and picker start directories.
- **Stage 2 boot:** requires `flash_bin`; resets the CPU at `0x0000_0000` and loads the NOR image read-only into memory.
- **`show_body`** is persisted per profile and can be toggled live from the toolbar; the profile editor's **Show phone body** option remembers your choice in the active matching saved profile when using CLI overrides.
- **`extra_bins`** entries are `[slot, path]` pairs:

| Slot | Loaded as |
| :--- | :--- |
| `sd`, `sd_image`, `sdio`, `sdcard` — or empty name with `.img` | FAT32 SDIO0 backing image (write-through on `CMD24`/`CMD25`) |
| empty, `psram`, `psram_alias`, `psram_preset`, `preset` | PSRAM alias at `0x1400_0000` |
| `psram_phys`, `psram_base` | Physical PSRAM at `0x0400_0000` |
| `sram` | Internal SRAM at `0x4000_0000` |
| `flash`, `nor` | In-memory NOR flash image |
| `nv` | Read-only accessibility check (NV storage remains in-memory) |
| `0xADDR` | Raw bytes at an explicit hex address |

Unknown slot names fail with an inline error. Optional **shell PNG overlays** are picked up from `~/.config/sc6531e-emu/assets/` as `itel_it2163_shell.png`, `itel_it2163.png`, or `shell.png` — draw the shell with a transparent screen cutout.

## CLI Usage

| Flag | Description |
| :--- | :--- |
| *(no args)* | Open the GUI using the active profile from `profiles.toml` |
| `--bin <path>` | GUI override: load a bare-metal payload (`sdboot1.bin`, `fpdoom.bin`, `fpj2me.bin`, …) |
| `--load-addr <hex>` | Payload load address for `--bin` (default `0x1400_0000`) |
| `--entry <hex>` | Entry PC (defaults to `--load-addr` with `--bin`, else `0x0000_0000`) |
| `--flash <path>` | Load a 4 MiB (or first 4 MiB of a 16 MiB mirrored) NOR flash dump; GUI boots Stage 2 directly |
| `--sd <path>` | Attach a FAT32 SD card image to SDIO0 (write-through persistence) |
| `--headless` | Run without opening a GUI window |
| `--recon` | Headless diagnostic mode: logs CP15 accesses, deduplicated unhandled MMIO, exception vectors, and hottest PCs |
| `--steps <N>` | Instruction limit for `--headless` / `--recon` (default `100000`) |
| `--stop-pc <hex>` | Stop headless execution on hitting a PC and dump `LR`, `SP`, `r0..r3`, `CPSR` |
| `--dump-fb <out.ppm>` | Save the final framebuffer as a binary PPM image |
| `--verbose` | Enable UART0 TX, unhandled-MMIO, and SDIO/peripheral debug tracing (off by default) |

**Examples**

```bash
# Stage 1 — chain-boot sdboot1 → fpmenu → Doom 1 / fpj2me (GUI override)
./target/release/sc6531e-emu \
  --bin /path/to/sdboot1.bin \
  --load-addr 0x40004000 \
  --flash /path/to/flash.bin \
  --sd /path/to/fpdoom_sd.img

# Stage 2 — cold-boot stock flash.bin with live GUI (~20 s to home screen)
./target/release/sc6531e-emu --flash /path/to/flash.bin

# Stage 2 — headless recon + framebuffer dump
./target/release/sc6531e-emu \
  --flash /path/to/flash.bin \
  --recon \
  --steps 150000000 \
  --dump-fb /tmp/flash_recon.ppm
```

CLI overrides construct an in-memory profile for that launch and do not overwrite your saved profiles. Note that `--bin sdboot1.bin` needs `--load-addr 0x40004000` on the CLI, whereas a Stage 1 GUI profile applies that address automatically when `sdboot1` is configured.

## GUI Controls

**Toolbar (two wrapping rows):** profile switcher · **Edit Paths…** · **SD Image…** · **Pause/Resume** · **Reset** · **Body: ON/OFF** on the first row; **Rotate** · **Layout** · **KeyRot** · **Keys** on the second. The slim monospace status bar below the canvas shows live `MIPS · FPS · PC · Key · profile/CLI` telemetry (with truncation and full hover tooltip) plus inline key hints on wide windows. The matte-graphite theme uses `#111317` canvas, `#171A20` panels, `#20242C` cards, `#3B82F6` accent, rounded 8/6 px cards and controls, and tinted inline status banners.

| Input | Action |
| :--- | :--- |
| Mouse — virtual body | Click/tap or hold any on-screen key: softkeys, D-pad, OK, Call, End/Power, digits, `*`, `#` |
| `Arrow Keys` | D-pad (auto-rotated to match screen & `MADCTL` orientation) |
| `Enter` | Center / OK |
| `Z` / `X` | Left Soft / Right Soft |
| `C` | Dial / Call |
| `Backspace` | End / Power (PMIC EIC `PBINT`) |
| `0`–`9` | Numeric keypad |
| `-` / `=` | `*` / `#` |
| `F2` | Cycle **Rotate** (`0°`, `90° CW`, `180°`, `90° CCW`) — rotates the whole handset shell, LCD texture, and virtual-key hitboxes together while keeping legends upright |
| `F3` | Cycle **Layout** (`Auto`, `128×160`, `160×128`) |
| `F4` | Cycle **KeyRot** (`Auto`, `0°`, `90° CW`, `180°`, `90° CCW`) |
| `Keys` button | Cycle key sensitivity (`Normal`, `Slow (Menu)`, `Tap Only`) |

With **Body: ON**, the procedural matte-graphite it2163 shell — layered gunmetal rim, recessed earpiece slot, smoked-glass LCD bezel, sculpted D-pad ring/OK dome, dark slate Soft/Call/End keys with vector handset icons, and sculpted 3×4 keypad with dim T9 sub-labels — frames the LCD; with it off, the LCD is shown centered and aspect-preserved with nearest-neighbor scaling and a subtle bezel. Hover brightens keys, pressed keys (pointer or keyboard) shift down 1 px with an inner accent glow, and keyboard and virtual buttons share the same key pipeline, so both inject identical scan codes into the emulated keypad.

## SD Image Editor (FAT32)

Open the editor from the toolbar **SD Image…** button or **Edit Profiles & Paths → SD Image Editor…**. It provides an OpenIV-style virtual browse/edit workflow on top of `dosfstools`/`mtools` without adding any Rust dependencies:

- **New Image:** pick a 32 / 64 / 128 MB preset chip or enter a custom 32–2048 MB size and start with an empty staged tree.
- **Open Existing .img…:** pick an MBR-partitioned or superfloppy FAT32 image with `kdialog`/`zenity`. The first 512 bytes are inspected to tell an MBR partition table apart from a raw FAT boot sector; MBR images use the partition's starting LBA (`mcopy -s -i image@@offset`), while superfloppy images use `-i image`. Extraction is **read-only** into a temporary staging folder, then listed with folder navigation. The source image is not modified.
- **Browse & edit:** card-grouped bar with **Up** + clickable breadcrumb pills in a bounded horizontal strip (deep paths never widen the window), an explorer-style scrolling table (`Name`, `Type`, `Size`, `Origin`, `Actions` with alternating rows, hover highlight, folder/file icons, recursive size/subfolder counts, and `existing` vs `newly staged` badges), and **New Folder**, **Rename**, **Delete** actions. An empty folder or an active drag shows a dashed drop-zone callout, and status/task feedback appears in a tinted banner above the fixed footer (**Close**, **Package**, **Package & Attach to Profile (sd)**).
- **Add content:** **Add Files…** / **Add Folder…** native pickers, or drag & drop files/folders from your file manager into the current folder (subdirectories preserved recursively; a subtle drop-zone highlight appears while hovering files).
- **Choose Save Location:** editable output `.img` path + **Save As…** (`kdialog --getsavefilename` / `zenity --file-selection --save`), defaulting to `~/.local/share/sc6531e-emu/sd.img`.
- **Package:** runs on a background thread and writes a fresh disk image: a 512-byte MBR at sector 0 with one primary W95 FAT32 LBA partition (type `0x0C`, start LBA `2048`), a FAT32 filesystem formatted only inside partition 1 (`mkfs.vfat`/`mkfs.fat`/`mformat`), and `mmd`/`mcopy -i <temp>@@1048576` populating that partition. The finished image is atomically renamed over the output path; the existing `.img` is never touched until you explicitly click Package.
- **Package & Attach to Profile (sd):** same as Package, and adds/updates the active profile's `extra_bins` entry with slot `sd` pointing at the saved `.img`.

If `dosfstools` or `mtools` is missing, the editor reports the missing tools inline with install guidance. Closing the window removes its temporary staging directory.

## Testing

```bash
cargo test --offline
cargo build --offline --release
```

| Suite | Tests | Covers |
| :--- | ---: | :--- |
| `lib` (`src/`) | 40 | CPU helpers, controller/display, profile persistence, GUI input bridging, worker boot/reboot/publish, virtual body pointer handling, SD editor virtual tree/MBR FAT32 mtools packaging and cleanup |
| `armv5te` | 16 | ARMv5TE/Thumb decoding, DSP ops, CP15 MMU/abort semantics, block-cache execution/IRQ/self-mod regression tests |
| `sc6531e_bus` | 46 | Peripherals, LCDC/CAP/OSD1, SFC, SDIO, keypad queues/IRQs, timers, AON/ADI/DSP handshakes |
| `single_step` | 1 | Optional SingleStepTests/ARM7TDMI harness (runs when JSON vectors are present, skips otherwise) |

## Project Layout

```text
src/
├── cpu/          ARM926EJ-S core, CP15 MMU, barrel shifter, Thumb, decoded block cache (`cache.rs`)
├── bus/          SC6531E memory map + bus wiring
├── periph/       LCDC/GC9106, SFC, SDIO, keypad, timers, ADI/PMIC, DSP, ZIPDEC…
├── config/       Profile/BootMode model + XDG profile store
├── ui/           egui app, matte-graphite theme, SD image editor, background worker, it2163 shell, native dialogs
└── main.rs       CLI parsing, headless/recon runner, GUI startup
tests/            ARMv5TE, bus/peripheral, single-step integration tests
examples/         Keypad/keymap diagnostics
```

See **[DEVLOG.md](DEVLOG.md)** for the chronological hardware bring-up and root-cause notes, and **[AGENTS.md](AGENTS.md)** for engineering guardrails.

## Roadmap

**Working now:** Stage 1 chain-boot + Doom/J2ME/retris (~72 MIPS block cache) · Stage 2 cold boot to live MOCOR home screen and interactive Menu/Contacts/dialer · profile editor and persistent boot profiles · itel it2163 virtual body with keyboard/mouse input · interactive FAT32 SD Image Editor with drag & drop and atomic packaging · background worker with live HUD.

**Stage 2 remaining gaps:**

- **GSM baseband / `T_P_LAYER1`:** `Q_P_LAYER1` eventually fills at `t ≈ 140 s` because the unmodeled GSM DSP/TDMA baseband never drains it. Minimal baseband event modeling is the next bring-up step for long idle runs.
- **Audio:** audio codec / speaker output is not modeled yet.
- **FM radio:** RF tuning/seek completion is intentionally deferred (`0x0400_51AE` freeze is understood; see DEVLOG #31).

## Legal and Credits

- **No proprietary firmware, ROMs, WADs, JARs, or game files are included** in this repository. Users must supply their own firmware dumps and game files.
- **Hardware references:**
  - [`ilyakurdyukov/fpdoom`](https://github.com/ilyakurdyukov/fpdoom) & `spreadtrum_flash` — bare-metal SC6531E bring-up, timer/SPI/LCDC behavior, and test payloads.
  - [`rohit746/nokia105-emu`](https://github.com/rohit746/nokia105-emu) — SC6531E PMIC, ADI, SFC, DSP, EIC, and cold-boot register documentation (used as a read-only reference).
- **License:** [GNU Affero General Public License v3.0](LICENSE) (AGPL-3.0).