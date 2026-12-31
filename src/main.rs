use sc6531e_emu::bus::{AccessType, Bus, Sc6531eBus, mem_map};
use sc6531e_emu::config::{BootMode, ChipVariant, KeymapProfile, Profile, ProfileStore, profiles_path};
use sc6531e_emu::cpu::Cpu;
use sc6531e_emu::ui::{CliBoot, GuiStartup};
use std::collections::HashMap;
use std::path::PathBuf;
use std::{env, fs, process};

struct CliArgs {
    bin: Option<PathBuf>,
    load_addr: u32,
    load_addr_explicit: bool,
    entry: u32,
    entry_explicit: bool,
    flash: Option<PathBuf>,
    sd: Option<PathBuf>,
    headless: bool,
    recon: bool,
    steps: u64,
    stop_pc: Option<u32>,
    dump_fb: Option<PathBuf>,
    verbose: bool,
    chip: Option<ChipVariant>,
    keymap: Option<String>,
}

fn parse_hex_u32(s: &str) -> Result<u32, String> {
    let trimmed = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    u32::from_str_radix(trimmed, 16).map_err(|e| format!("invalid hex value '{s}': {e}"))
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = env::args().skip(1);
    let mut bin: Option<PathBuf> = None;
    let mut load_addr: u32 = mem_map::PSRAM_ALIAS_BASE;
    let mut load_addr_explicit = false;
    let mut entry: Option<u32> = None;
    let mut flash: Option<PathBuf> = None;
    let mut sd: Option<PathBuf> = None;
    let mut headless = false;
    let mut recon = false;
    let mut steps: u64 = 100_000;
    let mut stop_pc: Option<u32> = None;
    let mut dump_fb: Option<PathBuf> = None;
    let mut verbose = false;
    let mut chip: Option<ChipVariant> = None;
    let mut keymap: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bin" => {
                bin = Some(PathBuf::from(
                    args.next().ok_or("missing path after --bin")?,
                ));
            }
            "--load-addr" => {
                load_addr = parse_hex_u32(&args.next().ok_or("missing hex after --load-addr")?)?;
                load_addr_explicit = true;
            }
            "--entry" => {
                entry = Some(parse_hex_u32(
                    &args.next().ok_or("missing hex after --entry")?,
                )?);
            }
            "--flash" => {
                flash = Some(PathBuf::from(
                    args.next().ok_or("missing path after --flash")?,
                ));
            }
            "--sd" => {
                sd = Some(PathBuf::from(
                    args.next().ok_or("missing path after --sd")?,
                ));
            }
            "--chip" => {
                let c = args.next().ok_or("missing chip after --chip")?;
                chip = Some(match c.to_ascii_lowercase().as_str() {
                    "e" | "6531e" | "sc6531e" => ChipVariant::Sc6531e,
                    "ba" | "da" | "6531ba" | "6531da" | "sc6531ba" | "sc6531da" => ChipVariant::Sc6531ba,
                    _ => return Err(format!("unknown --chip value '{c}' (expected e|ba|da)")),
                });
            }
            "--keymap" => {
                let k = args.next().ok_or("missing preset or path after --keymap")?;
                keymap = Some(k);
            }
            "--headless" => headless = true,
            "--recon" => {
                headless = true;
                recon = true;
            }
            "--steps" => {
                let s = args.next().ok_or("missing count after --steps")?;
                steps = s
                    .parse::<u64>()
                    .map_err(|e| format!("invalid --steps value '{s}': {e}"))?;
            }
            "--stop-pc" => {
                stop_pc = Some(parse_hex_u32(
                    &args.next().ok_or("missing hex after --stop-pc")?,
                )?);
            }
            "--dump-fb" => {
                dump_fb = Some(PathBuf::from(
                    args.next().ok_or("missing path after --dump-fb")?,
                ));
            }
            "--verbose" => verbose = true,
            "--help" | "-h" => {
                eprintln!(
                    "Usage: sc6531e-emu [options]\n\
                     \n\
                     Desktop GUI (no --bin/--flash): loads ~/.config/sc6531e-emu/profiles.toml\n\
                     CLI overrides: [--bin <path>] [--load-addr 0x14000000] [--entry <hex>]\n\
                     \x20              [--flash <path>] [--sd <path>] [--chip e|ba|da]\n\
                     \x20              [--keymap <sc6531e|ipro|mixx|path>]\n\
                     Headless:      --headless|--recon [--bin <path>|--flash <path>] --steps <N>\n\
                     \x20              [--stop-pc <hex>] [--dump-fb <out.ppm>] [--verbose]"
                );
                process::exit(0);
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
    }

    let has_payload = bin.is_some() || flash.is_some();
    if headless && !has_payload {
        return Err(
            "--headless/--recon requires --bin <path> or --flash <path> (try --help)".to_string(),
        );
    }
    if let Some(spec) = keymap.as_deref() {
        KeymapProfile::resolve_spec(spec, chip.unwrap_or(ChipVariant::Sc6531e))?;
    }
    let entry_explicit = entry.is_some();
    let default_entry = if bin.is_some() { load_addr } else { mem_map::NOR_BASE };
    Ok(CliArgs {
        bin,
        load_addr,
        load_addr_explicit,
        entry: entry.unwrap_or(default_entry),
        entry_explicit,
        flash,
        sd,
        headless,
        recon,
        steps,
        stop_pc,
        dump_fb,
        verbose,
        chip,
        keymap,
    })
}

fn apply_sd_override(profile: &mut Profile, sd: Option<&PathBuf>) {
    let Some(sd) = sd else {
        return;
    };
    if let Some((_, slot)) = profile.extra_bins.iter_mut().find(|(name, _)| {
        matches!(
            name.trim().to_ascii_lowercase().as_str(),
            "sd" | "sd_image" | "sdio" | "sdcard"
        )
    }) {
        *slot = sd.clone();
    } else {
        profile.extra_bins.push(("sd".to_string(), sd.clone()));
    }
}

fn default_profile_load_addr(profile: &Profile) -> u32 {
    match profile.mode {
        BootMode::Stage1BareMetal => {
            if profile.sdboot1.is_some() {
                mem_map::NOR_FDL1_BASE
            } else {
                mem_map::PSRAM_ALIAS_BASE
            }
        }
        BootMode::Stage2Mocor => mem_map::NOR_BASE,
    }
}

fn build_gui_startup(args: &CliArgs) -> GuiStartup {
    let store_path = profiles_path();
    let (store, notice) = ProfileStore::load_or_init(&store_path);
    let cli_override = if args.bin.is_some() || args.flash.is_some() {
        let mut profile = if let Some(bin) = &args.bin {
            let mut p = Profile::default_stage1();
            p.name = format!(
                "CLI: {}",
                bin.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "bin".to_string())
            );
            // Keep the legacy `--bin` semantics: load this payload directly at
            // `--load-addr` / `--entry` (e.g. sdboot1.bin or fpdoom.bin).
            p.fpmenu_or_fpdoom = Some(bin.clone());
            p.flash_bin = args.flash.clone();
            p
        } else {
            let mut p = Profile::default_stage2();
            let flash = args.flash.as_ref().expect("flash path checked above");
            p.name = format!(
                "CLI: {}",
                flash
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "flash".to_string())
            );
            p.flash_bin = Some(flash.clone());
            p
        };
        if let Some(saved) = store
            .active_profile()
            .filter(|p| p.mode == profile.mode)
            .or_else(|| store.profiles.iter().find(|p| p.mode == profile.mode))
        {
            profile.show_body = saved.show_body;
        }
        profile.chip = args.chip.unwrap_or(ChipVariant::Sc6531e);
        if args.keymap.is_some() {
            profile.keymap = args.keymap.clone();
        }
        apply_sd_override(&mut profile, args.sd.as_ref());
        Some(CliBoot {
            profile,
            load_addr: args.load_addr,
            entry: Some(args.entry),
        })
    } else if (args.sd.is_some() || args.chip.is_some() || args.keymap.is_some())
        && let Some(saved) = store.active_profile().cloned()
    {
        // `--sd`/`--chip`/`--keymap` without `--bin`/`--flash`: keep the active
        // profile's default load/entry address unless explicitly overridden.
        let mut profile = saved;
        if let Some(c) = args.chip {
            profile.chip = c;
        }
        if args.keymap.is_some() {
            profile.keymap = args.keymap.clone();
        }
        apply_sd_override(&mut profile, args.sd.as_ref());
        let load_addr = if args.load_addr_explicit {
            args.load_addr
        } else {
            default_profile_load_addr(&profile)
        };
        let entry = if args.entry_explicit {
            args.entry
        } else {
            load_addr
        };
        Some(CliBoot {
            profile,
            load_addr,
            entry: Some(entry),
        })
    } else {
        None
    };
    GuiStartup {
        store,
        store_path,
        cli_override,
        initial_machine: None,
        notice,
    }
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("error: {msg}");
            process::exit(1);
        }
    };

    if !args.headless {
        let startup = build_gui_startup(&args);
        if let Err(e) = sc6531e_emu::ui::run_startup(startup) {
            eprintln!("UI error: {e}");
            process::exit(1);
        }
        return;
    }

    let mut bus = Sc6531eBus::new();
    let chip = args.chip.unwrap_or(ChipVariant::Sc6531e);
    bus.set_chip(chip);
    if let Some(spec) = args.keymap.as_deref() {
        let km = KeymapProfile::resolve_spec(spec, chip).unwrap_or_else(|e| {
            eprintln!("error: {e}");
            process::exit(1);
        });
        bus.set_keymap(km);
    }

    if let Some(flash_path) = &args.flash {
        let data = fs::read(flash_path).unwrap_or_else(|e| {
            eprintln!("error reading --flash {}: {e}", flash_path.display());
            process::exit(1);
        });
        bus.load_flash(&data);
    }

    if let Some(sd_path) = &args.sd {
        if let Err(e) = bus.sdio.load_image_file(sd_path) {
            eprintln!("error reading --sd {}: {e}", sd_path.display());
            process::exit(1);
        }
    }

    if let Some(bin_path) = &args.bin {
        let payload = fs::read(bin_path).unwrap_or_else(|e| {
            eprintln!("error reading --bin {}: {e}", bin_path.display());
            process::exit(1);
        });
        if let Err(e) = bus.load_bytes(args.load_addr, &payload) {
            eprintln!("error loading payload: {e}");
            process::exit(1);
        }
        // Stage 1 payloads (sdboot1 / fpmenu) treat PBINT (EIC bit 1) as a modifier
        // that routes keypad lookups into an empty +0x90 table.
        bus.adi.set_power_key(false);
    }

    let mut cpu = Cpu::new();
    cpu.reset(args.entry, mem_map::SRAM_RESET_SP);

    if args.headless {
        let mut executed = 0u64;
        let mut pc_counts: HashMap<u32, u64> = HashMap::new();
        let mut cp15_ops: HashMap<(bool, u8, u8, u8, u8), (u32, u64)> = HashMap::new();
        let mut exc_hits: HashMap<(u32, u32), u64> = HashMap::new();
        if args.verbose {
            bus.print_unhandled = true;
            bus.sdio.log_unhandled = true;
            bus.debug_log = true;
        }
        for _ in 0..args.steps {
            let pc = cpu.pc();
            if let Some(target) = args.stop_pc
                && pc == target
            {
                println!(
                    "Hit --stop-pc 0x{target:08X} at step={executed}: \
                     LR=0x{:08X} SP=0x{:08X} r0=0x{:08X} r1=0x{:08X} r2=0x{:08X} r3=0x{:08X} \
                     CPSR=0x{:08X} T={}",
                    cpu.lr(),
                    cpu.sp(),
                    cpu.reg(0),
                    cpu.reg(1),
                    cpu.reg(2),
                    cpu.reg(3),
                    cpu.cpsr.raw(),
                    cpu.cpsr.t() as u8
                );
                break;
            }
            if args.recon {
                *pc_counts.entry(pc).or_insert(0) += 1;
                if executed > 0
                    && matches!(
                        pc,
                        0x04 | 0x08 | 0x0C | 0x10 | 0x18 | 0x1C
                            | 0xFFFF_0004 | 0xFFFF_0008 | 0xFFFF_000C
                            | 0xFFFF_0010 | 0xFFFF_0018 | 0xFFFF_001C
                    )
                {
                    *exc_hits.entry((pc, cpu.lr())).or_insert(0) += 1;
                }
                if !cpu.cpsr.t() {
                    let fetch_pa = cpu
                        .cp15
                        .translate_va(&mut bus, pc & !3, AccessType::Fetch, cpu.mode().is_privileged());
                    if let Ok(pa) = fetch_pa {
                        let instr = bus.read32(pa);
                        if (instr & 0x0F00_0F10) == 0x0E00_0F10 {
                            let is_mrc = (instr & (1 << 20)) != 0;
                            let op1 = ((instr >> 21) & 0x7) as u8;
                            let crn = ((instr >> 16) & 0xF) as u8;
                            let rd = ((instr >> 12) & 0xF) as usize;
                            let op2 = ((instr >> 5) & 0x7) as u8;
                            let crm = (instr & 0xF) as u8;
                            let val = if is_mrc {
                                cpu.cp15.read(op1, crn, crm, op2)
                            } else {
                                cpu.reg(rd)
                            };
                            let entry = cp15_ops
                                .entry((is_mrc, op1, crn, crm, op2))
                                .or_insert((val, 0));
                            entry.0 = val;
                            entry.1 += 1;
                        }
                    }
                }
            }
            bus.current_pc = pc;
            let cyc = cpu.step(&mut bus);
            bus.tick_deferred(cyc);
            // ARM926EJ-S WFI (MCR p15, 0, rX, c7, c0, 4) wakes on any unmasked INTC IRQ/FIQ
            // regardless of CPSR.I/F (TRM §2.3.7; ThreadX enters WFI at 0x4000_014C with I=1).
            if cpu.cp15.take_wfi() {
                bus.flush_pending_ticks();
                if args.bin.is_none() && bus.timer.syst_cycles_per_ms != 208_000 {
                    // Lock Stage 2 SYST_VALUE (1 kHz) to real 208 MHz clock ratio once RTOS idles.
                    bus.timer.syst_cycles_per_ms = 208_000;
                }
                if !bus.irq_pending() && !bus.fiq_pending() {
                    let skip = bus.idle_skip_cycles();
                    bus.tick(skip);
                    cpu.cycles = cpu.cycles.wrapping_add(skip as u64);
                }
            }
            executed += 1;
            if cpu.halted {
                break;
            }
        }
        bus.flush_pending_ticks();
        println!(
            "Headless done: steps={executed} cycles={} PC=0x{:08X} CPSR=0x{:08X} T={} MMU={} V={} zip_decodes={} unhandled_mmio={}",
            cpu.cycles,
            cpu.pc(),
            cpu.cpsr.raw(),
            cpu.cpsr.t() as u8,
            cpu.cp15.mmu_enabled() as u8,
            cpu.cp15.high_vectors() as u8,
            bus.zip.decode_count,
            bus.unhandled_count(),
        );
        if args.recon {
            println!("=== CP15 accesses ({} unique) ===", cp15_ops.len());
            let mut cp_list: Vec<_> = cp15_ops.into_iter().collect();
            cp_list.sort_by_key(|&((is_mrc, op1, crn, crm, op2), _)| (crn, crm, op1, op2, is_mrc));
            for ((is_mrc, op1, crn, crm, op2), (val, cnt)) in cp_list {
                let op = if is_mrc { "MRC" } else { "MCR" };
                println!("  {op} p15, {op1}, rX, c{crn}, c{crm}, {op2}  last_val=0x{val:08X} (x{cnt})");
            }
            println!("=== Unhandled MMIO ({} unique) ===", bus.unhandled_log.len());
            for line in bus.unhandled_log.iter().take(200) {
                println!("  {line}");
            }
            if bus.unhandled_log.len() > 200 {
                println!("  ... ({} more omitted)", bus.unhandled_log.len() - 200);
            }
            println!("=== Exception vector hits ({} unique) ===", exc_hits.len());
            for ((vec, lr), cnt) in &exc_hits {
                println!("  vec=0x{vec:08X} LR=0x{lr:08X} (x{cnt})");
            }
            println!("=== Top 12 hottest PCs ===");
            let mut hot: Vec<_> = pc_counts.into_iter().collect();
            hot.sort_by_key(|&(_, c)| std::cmp::Reverse(c));
            for (pc, cnt) in hot.into_iter().take(12) {
                println!("  PC=0x{pc:08X} (x{cnt})");
            }
        }
        if let Some(out) = &args.dump_fb {
            if let Err(e) = bus.display.gc9106.write_ppm(out) {
                eprintln!("error writing framebuffer {}: {e}", out.display());
                process::exit(1);
            }
            println!("Saved framebuffer to {}", out.display());
        }
    }
}
