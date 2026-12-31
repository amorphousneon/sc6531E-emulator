<div align="center">

# sc6531e-emu

**A standalone, pure-Rust emulator for Spreadtrum / UNISOC SC6531E and SC6531BA/DA feature-phone SoCs — targeting the itel it2163, iPro, and MIXX.**

ARM926EJ-S · ARMv5TE + Thumb-1 + VFPv2 · MOCOR / ThreadX · `eframe` / `egui` desktop front-end

[![Rust](https://img.shields.io/badge/Rust-2024_edition-DEA584?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Dependencies](https://img.shields.io/badge/deps-eframe_%7C_egui_%7C_serde_%7C_serde__json_%7C_toml-4B8BBE?style=flat-square)](Cargo.toml)
[![Tests](https://img.shields.io/badge/tests-145_passing-2EA44F?style=flat-square)](#testing)
[![Build](https://img.shields.io/badge/build-offline-555555?style=flat-square)]()
[![License](https://img.shields.io/badge/license-AGPL--3.0-blue?style=flat-square)](LICENSE)

**[Highlights](#highlights) · [Architecture](#architecture) · [Getting Started](#getting-started) · [Boot Profiles](#boot-profiles) · [Custom Keymaps](#custom-keymaps) · [CLI Usage](#cli-usage) · [GUI Controls](#gui-controls) · [Testing](#testing) · [Roadmap](#roadmap)**

</div>

---

> [!NOTE]
> **No proprietary firmware, ROMs, WADs, JARs, or game files are bundled.** You supply your own dumps. Firmware and extra binaries are always opened **read-only**; only `profiles.toml` (and an explicitly attached SD card image) is ever written.

## Highlights

- **Stage 1 — bare-metal `fpdoom` ecosystem (complete, ~72 MIPS):** full chain-boot **`sdboot1.bin → fpmenu.bin → fpdoom.bin / fpj2me.bin`**, running `retris.bin`, Doom 1, and J2ME games (*Blur Racing*, *Assassin's Creed*, *God of War*, …) with write-through FAT32 SDIO0 persistence, dynamic `128×160 ↔ 160×128` LCD geometry, and a pure-Rust decoded block cache (`step_block`, **~71.5–72.7 MIPS** / **~34.4–34.7 ms/frame** on `fpdoom`).
- **Stage 2 — stock MOCOR / ThreadX cold boot (`SC6531E` & `SC6531BA/DA`):**
  - **itel it2163 (`SC6531E`):** cold-boots an unmodified 4 MiB `flash.bin` through CP15 MMU, demand-paged ZIPDEC LZMA, SFC/LCDC/`OSD1` capture-to-memory, streaming **SDIO0 `E:` FAT32 R/W mounting** (IRQ 40, `R1b`, `File`-backed sector I/O), and live keypad IRQs into the composited **home screen**, 3×3 Menu, Contacts, dialer, and Audio Player track list.
  - **iPro (`SC6531BA`):** cold-boots through shifted ADI/PMIC/RTC/ADC/EIC maps, `0x1000_0000` DSP SHM, `OSD1..OSD3` compositing, and real **hardware JPEG decoding** into the live wallpapered home screen with working keypad navigation.
  - **MIXX (`SC6531BA`, 16 MiB dump):** boots through **pure-Rust VFPv2** (`s0..s31`, lazy `FPEXC.EN` trapping) and **dynamic `240×320`/`320×240` QVGA** LCDC geometry to the boot logo and password prompt.
- **Decoupled keymaps & matrix editor:** independent from `--chip`, with built-in presets (`sc6531e`, `ipro`, `mixx`), custom `.toml`/`.json` profiles in `~/.config/sc6531e-emu/keymaps/`, live hot-swap without resetting the VM, press-a-key capture, conflict highlighting, and unsaved-changes confirmation.
- **Profile-driven desktop app (Linux & Windows):** two-band header + subbar, persistent boot profiles (`~/.config/sc6531e-emu/profiles.toml`, atomic saves with automatic `.bak` backup on corrupt TOML), native file pickers (`kdialog`/`zenity` on Linux; hidden-window `System.Windows.Forms` via PowerShell on Windows), leading `~/` expansion, `sdboot1` `0x4000_4000` load/entry parity, and CLI overrides.
- **Toggleable `itel it2163` virtual handset:** procedural rounded matte-graphite shell with clickable softkeys, Call/End, D-pad/OK, and 3×4 keypad — or bring your own PNG shell overlay from `~/.config/sc6531e-emu/assets/`.
- **Interactive FAT32 SD Image Editor (Linux & Windows):** OpenIV-style virtual browser/editor for SD card images — create or open an image (protects out-of-range `< 32 MB` / `> 2048 MB` images from accidental resize), browse folders, add/rename/delete entries, drag & drop files recursively with case-insensitive collision checks, cancel+join background tasks cleanly on close, and package atomically (`dosfstools`/`mtools` with `--` safety on Linux; zero-dep pure-Rust MBR + FAT32 backend in `src/ui/fat32.rs` on Windows).
- **Hardened background emulation worker:** CPU + bus run on a dedicated thread with `catch_unwind` panic surfacing, `on_exit`/`Drop` shutdown & `join()`, generation-gated reboot commits, unified keyboard/virtual input filters, and clean pause-aware realtime `SYST`.
- **100% native Rust:** custom ARM926EJ-S + VFPv2 interpreter, decoded block cache, LZMA, and baseline JPEG decoder with **no Unicorn, no QEMU, no Python bindings**.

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
| **CP15 & MMU** | Main ID `0x4106_9265`, 1 MiB sections, 2-level coarse/fine tables (64 KiB / 4 KiB / 1 KiB), lazily allocated 256-entry direct-mapped TLB (`MMU=0` fast path; mixed-AP 1 KiB subpage small pages bypass the 4 KiB TLB), high vectors (`V`), `WFI` (`c7, c0, 4`), D-cache test/clean (`Z=1`), Base Restored Data Abort |
| **VFPv2 (`vfp.rs`)** | Pure-Rust VFP9-S / VFPv2 (`CP10`/`CP11`): lazy context-switch trapping when `FPEXC.EN == 0`, `s0..s31` aliased onto `vfp_d: [u64; 16]`, `VLDR`/`VSTR`/`VLDM`/`VSTM`, `VMRS`/`VMSR`, arithmetic CDP ops, clamped round-toward-zero `VCVT`, and `VCMP`/`VCMPE` → `FPSCR` `NZCV` flags |

### Memory Map & Peripherals (`src/bus/sc6531e.rs`, `src/periph/`)

| Base Address | Peripheral / Region | Model Details |
| :--- | :--- | :--- |
| `0x0000_0000` (alias `0x1000_0000` on E) | **NOR Flash (XIP)** | 4 MiB read-only XIP window (first 4 MiB loaded from 16 MiB mirrored dumps); NV writes go through SFC in memory only. On `SC6531BA`, `0x1000_0000..=0x1000_FFFF` routes to **DSP SHM** |
| `0x0400_0000` (alias `0x1400_0000`) | **External PSRAM** | 4 MiB shared RAM backing both windows (write32/write16/write8 guarded by SMC ID mode; dual-page code-cache invalidation on unaligned writes) |
| `0x2000_0000` | **SMC** | Static Memory Controller + PSRAM ID probe mode (invalidates code cache on ID-mode toggle) |
| `0x2010_0000` | **AHB DMA** | R/W register backing (`dma_regs`) + channel pause handshake (`0x2010_1000 + ch*0x40`: bit 0 → bit 16 ack) |
| `0x2020_0000..=0x2021_FFFF` | **Picture / JPEG** | Zero-dependency HW JPEG decoder (Huffman tables, bit-reversed `QTAB`, separable 8×8 IDCT, all Spreadtrum sampling modes, restart markers, ping-pong bands) + YCbCr/RGB565/RGB32 colour-space converter with crop/bilinear resize/slice accumulation (`INTC1` bit 6 / IRQ 38), with safe bounds/caps |
| `0x2040_0000..=0x2040_3FFF` | **Bus Monitor** | R/W register backing (`bus_mon`) |
| `0x2050_0000` | **AHB Clocks** | Clock/power gate R/W registers (`0x2050_03FC = 0x6531_0001` on `SC6531BA`; `0x2050_1040` picture-block resets) |
| `0x2070_0000` | **SDIO0** | SDHCI/Spreadtrum SDMA block engine (`CMD0/2/3/6/7/8/9/12/13/16/17/18/24/25/55/ACMD41`), `INTC1` bit 8 (IRQ 40) + `SLOT_INT_STATUS` (`+0x1FC`), `R1b` `XFER_COMPLETE`, `SDMA_ADDR` advance & `BLK_COUNT` clear, bit-15 `4096`-byte blocks, fixed 512-byte SDHC addressing, 64-byte `CMD6` status, `INT_ERR` propagation, and streaming `File`-backed R/W persistence |
| `0x2080_0000` / `0x6000_0000` | **SPI1 / LCM** | LCM bus & window (full 8/16/32-bit packing) routed to **GC9106** (`CASET`, `RASET`, `RAMWR`, `RAMRD`, `MADCTL`, `COLMOD`, `SLPIN`/`SLPOUT`, `DISPON`/`DISPOFF`, `PTLON`/`NORON`, `INVON`/`INVOFF`, `RDDID`, `RDID1..4`, status `0x09..=0x0F`) |
| `0x20A0_0000` | **SFC** | SPI Flash Controller command engine (`0x9F` JEDEC ID `0xEF4016`, `0x03/0x0B/0x3B/0x6B/0xBB/0xEB` read, `0x02/0x32` in-memory page program, `0x20/0x52/0xD8` erase) |
| `0x20D0_0000` | **LCDC** | Display controller with `IMG0` (`+0x20`) + `OSD1`/`OSD2`/`OSD3` (`+0x50`/`+0x80`/`+0xB0`, RGB565 & ARGB8888 alpha-blended) routed through CAP (`+0xE0..+0xF0`: capture-to-memory or stream to panel), `LCDC_CTRL` bit-0 enable gating, dynamic `128×160` ↔ `160×128` ↔ `240×320` ↔ `320×240` geometry, partial `ToPanel` windowing, checked pitch math, and frame-end IRQ (`INTC0` bit 22) |
| `0x20E0_0000` | **ZIPDEC** | Zero-dependency native Rust Spreadtrum `0x5A` LZMA decompressor (direct & windowed modes respecting declared `0x5A` header length on short final chunks, 16 MiB output cap, EOF overread detection → error bit 25, `INTC1` bit 13) |
| `0x3000_0000` / `0x3010_0000` | **DSP / BT Shared Memory** | Primary boot-ack (`+0xFE0 → +0xFE4 = 1`) & mailbox (`INTC0` bit 21; `0x1000_0000` on `SC6531BA`, sub-word safe) + secondary 64 KiB SHM2 window (`0x3010_0320` ready handshake on `0x8B00_2068` bit 26; BT/CP2 HCI TX `0x3010_0400` / RX `0x3010_05F4` via `0x8B00_0160` bits 12/13 → `INTC0` bits 29/30 without double-ack) |
| `0x4000_0000` | **Internal SRAM** | 128 KiB (reset SVC stack at `0x4000_2000`, FDL1 at `0x4000_4000`) |
| `0x6900_0000` | **SPI1** | Direct SPI1 register path (`0xDA..=0xDC` ID probes gated to command mode) |
| `0x8000_0000` / `0x8000_1000` | **INTC0 / INTC1** | Dual interrupt controllers with IRQ/FIQ raw, masked, enable, disable, and soft registers (WFI wake checks both `irq_en` and `fiq_en`) |
| `0x8100_0000..=0x8100_3FFF` | **Timers & `SYST`** | `TIM0..TIM5` (`+0x00 LOAD`, `+0x04 VALUE`, `+0x08 CTRL`, `+0x0C INT`) + `0x8100_0024` 23-bit free-running counter + `SYST` alarm (`u64` accumulators, pause-aware realtime mode, `INTC0` bits 4, 5, 6, 9, 24) |
| `0x8200_0000..=0x8200_23FF` | **ADI / PMIC / EIC / RTC** | Indirect ADI bridge (SC6531E & shifted SC6531BA offsets + FIFO `0x20`), reversible `set_chip`, dual-halfword hooks on 32-bit writes, SC1161 ID `0x1161_A000`, `PWR_PROTECT` (`0x6E7F → 0x8000`), slow-clock cal, ADC (itel VBAT `3338` ≈ 4000 mV), PMIC RTC (`ANA_INT_RTC` bit 2), RTC spare, CODEC, PMIC EIC (`PBINT` active-high on E / active-low on BA, `INTC1` bit 4) |
| `0x8200_3000..=0x8200_3FFF` | **AUX Analog** | R/W register backing (`aux_8200_3000`) |
| `0x8300_0000` | **UART0** | TX bytes forwarded to `stderr` when verbose logging is enabled |
| `0x8700_0000` | **Keypad** | Up to 8×8 matrix via decoupled `KeymapProfile` (`(col << 4) \| row` in `KPD_KEY_STATUS`, latched per-slot across release/`INT_CLR`), FIFO-ordered per-slot overflow queue guarding unacknowledged releases, automatic `INTC0` bit 12 IRQ |
| `0x8800_0000` | **RF Cal / Control** | R/W backing with ready bits at `0x2038` (bit 0), `0x20CC` (bit 16), `0x20E0` (bits 28 & 24) |
| `0x8900_0000` | **SIM0** | R/W register backing (`sim0_8900`) |
| `0x8A00_0000` | **GPIO** | Multi-bank `DATA`/`DMSK`/`DIR`/`IEV`/`IE`/`RIS`/`MIS`/`IC` |
| `0x8A00_1000` | **Digital EIC** | Active-low headset detect default high (`1 << 1`), wired to `INTC0` bit 11 |
| `0x8A00_2000` | **AUX (`0x8A00_2xxx`)** | R/W register backing (`aux_8a00_2000`) |
| `0x8B00_0000` | **AON APB / GR** | Chip ID (`0x3632_0000`, `0x5343_3635`, `0x0000_0001`), SET/CLR aliases, power-domain `0x274 → 0x278` handshakes (E bit 25 & BA bit 16), DSP INT status/clear (`0x140`/`0x160`) |
| `0x8C00_0000` | **Pinmux** | R/W register backing |
| `0x8D00_0000` / `0x8D20_0000` | **AFE / Clock Gen** | R/W register backing |
| `0x8F00_0000` | **System Misc** | R/W register backing (`sys_8f00`) |
| `0x9000_0000` | **USB UDC** | R/W stub |

## Getting Started

**Requirements**

- Rust with the **2024 edition** (Rust 1.85+)
- A desktop session for the `eframe`/`egui` GUI (Linux or Windows)
- Optional on Linux: `kdialog` or `zenity` for native **Browse…** file pickers (manual path entry always works too); on Windows, PowerShell `System.Windows.Forms` dialogs work out of the box
- Optional on Linux: `dosfstools` + `mtools` (`mkfs.vfat`/`mkfs.fat` or `mformat`, `mmd`, `mcopy`) for the SD Image Editor; on Windows, the built-in pure-Rust MBR + FAT32 backend needs no external tools
- Optional for cross-building Windows `.exe` from Linux: `x86_64-w64-mingw32-gcc` and `rustup target add x86_64-pc-windows-gnu`
- Your own firmware dumps / payloads and, optionally, game files

**Build and test (offline):**

```bash
# Run the full test suite — 145 unit & integration tests
cargo test --offline

# Build the optimized release binary ([profile.release]: opt-level 3, thin LTO, 1 codegen unit)
cargo build --offline --release

# Faster optimized dev iteration ([profile.fast]: inherits release, lto = false, 16 codegen units)
cargo build --offline --profile fast

# Cross-compile standalone Windows .exe from Linux (MinGW)
cargo build --offline --release --target x86_64-pc-windows-gnu

# Optional local-only speedup: tune for the host CPU (not portable)
RUSTFLAGS="-C target-cpu=native" cargo build --offline --release
```

Dependencies are `eframe`/`egui` 0.27.2, `image` 0.24.9 (PNG only), `serde`, `serde_json`, and `toml`. This workspace is developed and verified with `--offline`; if your Cargo cache is empty on a fresh clone, run `cargo fetch` once first.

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
chip = "Sc6531e" # or "Sc6531ba" for SC6531BA/DA firmware
# keymap = "mixx" # optional: sc6531e | ipro | mixx | path to .toml/.json
flash_bin = "/path/to/flash.bin"
extra_bins = []
realtime_syst = true
show_body = true
```

- **Atomic persistence & backup:** `profiles.toml` is written atomically via a sibling temp file + `sync_all` + `rename`. If an existing `profiles.toml` fails to parse, it is copied to `profiles.toml.bak.<timestamp>` before falling back to defaults.
- **Profile editor:** add, duplicate, rename, or delete profiles (safely adjusts `active` index); select `chip` (`Sc6531e`/`Sc6531ba`) and optional `keymap`; toggle `realtime_syst` and `show_body`; add/remove dynamic extra bins. Paths preserve spaces while typing and are trimmed and validated (including `keymap` and `extra_bins` slot names) on save/reboot. **Save** persists without rebooting; **Save & Reboot** validates paths, writes TOML, and boots a fresh CPU + bus in the worker. Stage 1 load failures are reported inline with the resolved payload path and load address instead of failing silently.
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

## Custom Keymaps

Keymap profiles are decoupled from `--chip` so any handset matrix can be paired with any firmware dump:

- **Built-in presets:** `sc6531e` (itel it2163), `ipro` (SC6531BA `0x0006_CA88`), and `mixx` (SC6531BA `0x0409_9DCC`).
- **Custom files:** stored as sparse `.toml` or `.json` (`keys` array) or matrix `.json` (`cells` array) in `~/.config/sc6531e-emu/keymaps/`. JSON parsing requires an explicit `keys` or `cells` field.
- **In-app Matrix Editor:** open from the toolbar **Keymap** controls — supports resizing up to `8×8`, press-a-key host binding capture, raw hex `sc_code` editing (with inline parse errors), case-insensitive conflict highlighting, live hardware-key press indicators, built-in preset shadow protection, slug-collision overwrite guards, atomic saves, unsaved-changes confirmation on discard/close, and instant hot-reload onto the running VM (also written through to the active profile so **Reset** preserves live switches).

## CLI Usage

| Flag | Description |
| :--- | :--- |
| *(no args)* | Open the GUI using the active profile from `profiles.toml` |
| `--bin <path>` | GUI override: load a bare-metal payload (`sdboot1.bin`, `fpdoom.bin`, `fpj2me.bin`, …) |
| `--load-addr <hex>` | Payload load address for `--bin` (default `0x1400_0000`) |
| `--entry <hex>` | Entry PC (defaults to `--load-addr` with `--bin`, else `0x0000_0000`) |
| `--flash <path>` | Load a 4 MiB (or first 4 MiB of a 16 MiB mirrored) NOR flash dump; GUI boots Stage 2 directly |
| `--sd <path>` | Attach a FAT32 SD card image to SDIO0 (write-through persistence) |
| `--chip <e\|ba\|da>` | Select chip variant (`Sc6531e` default, or `Sc6531ba` for BA/DA dumps) |
| `--keymap <preset\|path>` | Override keypad matrix (`sc6531e`, `ipro`, `mixx`, slug in `keymaps/`, or file path) |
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

# Stage 2 — cold-boot stock SC6531E flash.bin with live GUI (~20 s to home screen)
./target/release/sc6531e-emu --flash /path/to/flash.bin

# Stage 2 — cold-boot SC6531BA MIXX firmware with decoupled MIXX keymap
./target/release/sc6531e-emu --flash /path/to/flash-MIXX.bin --chip ba --keymap mixx

# Stage 2 — headless recon + framebuffer dump
./target/release/sc6531e-emu \
  --flash /path/to/flash.bin \
  --recon \
  --steps 150000000 \
  --dump-fb /tmp/flash_recon.ppm
```

CLI overrides construct an in-memory profile for that launch and do not overwrite your saved profiles. `--bin sdboot1.bin` needs `--load-addr 0x40004000` on the CLI, whereas a Stage 1 GUI profile applies that address automatically when `sdboot1` is configured — including when launching with only `--sd`, `--chip`, or `--keymap`.

## GUI Controls

**Toolbar (two-band header + subbar):** profile switcher · **Edit Paths…** · **SD Image…** · **Keymap** dropdown / **Edit…** · **Pause/Resume** · **Reset** · **Body: ON/OFF** on the header bands, with **Rotate** · **Layout** · **KeyRot** · **Keys** cleanly grouped in the subbar. The slim monospace status bar below the canvas shows structured live `MIPS · FPS · PC · KEY · profile/CLI` telemetry (with truncation and full hover tooltip) plus inline key hints on wide windows. Keyboard and virtual body matrix keys share a unified edge filter so releasing one source never prematurely drops a key held on the other. The matte-graphite theme uses `#111317` canvas, `#171A20` panels, `#20242C` cards, `#3B82F6` accent, rounded 8/6 px cards and controls, and tinted inline status banners.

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

Open the editor from the toolbar **SD Image…** button or **Edit Profiles & Paths → SD Image Editor…**. It provides an OpenIV-style virtual browse/edit workflow with zero extra Rust dependencies (`dosfstools`/`mtools` on Linux; pure-Rust MBR + FAT32 backend in `src/ui/fat32.rs` on Windows):

- **New Image:** pick a 32 / 64 / 128 MB preset chip or enter a custom 32–2048 MB size and start with an empty staged tree.
- **Open Existing .img…:** pick an MBR-partitioned or superfloppy FAT32 image with the native picker (`kdialog`/`zenity` on Linux, `OpenFileDialog` on Windows). The first 512 bytes are inspected to tell an MBR partition table apart from a raw FAT boot sector; MBR images use the partition's starting LBA (`mcopy -s -i image@@offset` on Linux, or `fat32::extract_fat32_native` on Windows), while superfloppy images read from offset `0`. Extraction is **read-only** into a temporary staging folder, then listed with folder navigation. The source image is not modified.
- **Browse & edit:** card-grouped bar with **Up** + clickable breadcrumb pills in a bounded horizontal strip (deep paths never widen the window), an explorer-style scrolling table (`Name`, `Type`, `Size`, `Origin`, `Actions` with alternating rows, hover highlight, folder/file icons, recursive size/subfolder counts, and `existing` vs `newly staged` badges), and **New Folder**, **Rename**, **Delete** actions. An empty folder or an active drag shows a dashed drop-zone callout, and status/task feedback appears in a tinted banner above the fixed footer (**Close**, **Package**, **Package & Attach to Profile (sd)**).
- **Add content:** **Add Files…** / **Add Folder…** native pickers, or drag & drop files/folders from your file manager into the current folder (subdirectories preserved recursively; a subtle drop-zone highlight appears while hovering files).
- **Choose Save Location:** editable output `.img` path + **Save As…**, defaulting to `~/.local/share/sc6531e-emu/sd.img` on Linux or `%LOCALAPPDATA%\sc6531e-emu\sd.img` on Windows.
- **Package:** runs on a background thread and writes a fresh disk image: a 512-byte MBR at sector 0 with one primary W95 FAT32 LBA partition (type `0x0C`, start LBA `2048`), a FAT32 filesystem formatted only inside partition 1 (`mkfs.vfat`/`mkfs.fat`/`mformat` + `mmd`/`mcopy` on Linux, or streaming pure-Rust `fat32::package_fat32_native` on Windows), and atomic replacement over the output path. The existing `.img` is never touched until you explicitly click Package.
- **Package & Attach to Profile (sd):** same as Package, and adds/updates the active profile's `extra_bins` entry with slot `sd` pointing at the saved `.img`.

On Linux, if `dosfstools` or `mtools` is missing, the editor reports the missing tools inline with install guidance; paths containing `@@` are rejected where reserved by `mtools`, and `mkfs`/`mmd`/`mcopy` pass `--` before positional operands. On both platforms, opening an existing image outside `32..=2048 MB` clears the Save Location to prevent accidental resize/truncation, folder scans reject case-insensitive FAT32 collisions, and closing the window cancels and joins any active background extract/package task before removing its temporary staging directory.

## Testing

```bash
cargo test --offline
cargo build --offline --release
```

| Suite | Tests | Covers |
| :--- | ---: | :--- |
| `lib` (`src/`) | 63 | CPU/cache/VFP helpers, controller/display, atomic profile persistence + corrupt backup, keymap JSON/TOML/delete-guard, GUI input filters (`SlowMenu`), profile deletion/validation, worker boot/reboot/publish, virtual body pointer handling, native dialog byte/dash parsing, SD editor virtual tree/collision/MBR FAT32 `mtools` packaging + pure-Rust `fat32.rs` LFN round-trip and cleanup |
| `armv5te` | 16 | ARMv5TE/Thumb decoding, DSP ops, CP15 MMU/abort semantics, block-cache execution/IRQ/self-mod regression tests |
| `sc6531e_bus` | 65 | Peripherals, LCDC/CAP/`OSD1..3`, dynamic QVGA panel, HW JPEG decode/convert, SFC, SDIO/SDHC/CMD6/Stage 2 IRQ+`R1b`+streaming `File`, `ZIPDEC` short-chunk `0x5A` header, keypad queues/IRQs, chip-variant keymaps, reversible `ADI` chip switching, timers, AON/ADI/DSP handshakes, and Batch 1 safety/cap regressions |
| `single_step` | 1 | Optional SingleStepTests/ARM7TDMI harness (runs when JSON vectors are present, skips otherwise) |

## Project Layout

```text
src/
├── cpu/          ARM926EJ-S core, CP15 MMU, barrel shifter, Thumb, VFPv2 (`vfp.rs`), block cache (`cache.rs`)
├── bus/          SC6531E / SC6531BA memory map + bus wiring
├── periph/       LCDC/GC9106, HW JPEG picture block, SFC, SDIO, keypad, timers, ADI/PMIC, DSP, ZIPDEC…
├── config/       Profile/BootMode/ChipVariant store (`profiles.rs`) + decoupled keymaps (`keymap.rs`)
├── ui/           egui app, matte-graphite theme, keymap matrix editor, SD image editor (`sd_editor.rs`, `fat32.rs`), worker, it2163 shell, dialogs
└── main.rs       CLI parsing, headless/recon runner, GUI startup
tests/            ARMv5TE, bus/peripheral, single-step integration tests
examples/         Keypad/keymap diagnostics
```

See **[DEVLOG.md](DEVLOG.md)** for the chronological hardware bring-up and root-cause notes, and **[AGENTS.md](AGENTS.md)** for engineering guardrails.

## Roadmap

**Working now:** Stage 1 chain-boot + Doom/J2ME/retris (~72 MIPS block cache) · Stage 2 cold boot on SC6531E (itel it2163 interactive home/Menu/Contacts/dialer), SC6531BA iPro (wallpapered home screen + HW JPEG), and SC6531BA MIXX (VFPv2 + 240×320 QVGA boot & password prompt) · decoupled keymap profiles + live matrix editor · hardened profile editor & atomic saves · itel it2163 virtual body with unified keyboard/mouse input · interactive FAT32 SD Image Editor with drag & drop, cancellation, and atomic packaging · crash-safe background worker with live HUD.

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

## Model Credits

Built with a team of models steered by the lead dev:
- **Nemotron 3.5 Super VL-120B**
- **DeepSeek V4.1 Flash 1214**
- **GLM-5.3-Flash**
- **GLM-5.3**
- **Gemini Helium**
- **Gemini 4 Hydrogen**
- **Gemini Neon**

Harnesses used:
- **Opencode 2.4.4**
- **Antigravity 2.38.0**
