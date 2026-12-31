//! Dedicated background emulation worker.
//!
//! The worker owns the ARM926EJ-S CPU and SC6531E bus, receives commands from
//! the UI over `std::sync::mpsc`, and publishes double-buffered `FramePacket`s
//! back through an `Arc<Mutex<FramePacket>>`.

use super::{Orientation, auto_dpad_rotation};
use crate::bus::{Bus, Sc6531eBus, mem_map};
use crate::config::{BootMode, KeymapProfile, Profile, expand_tilde_path};
use crate::cpu::Cpu;
use crate::periph::adi::PMIC_INTC1_BIT;
use crate::periph::{FB_HEIGHT, FB_WIDTH, PanelLayout};
use eframe::egui;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const STEP_CHUNK: usize = 4_096;
const FRAME_BUDGET: Duration = Duration::from_millis(12);
const FRAME_PERIOD: Duration = Duration::from_millis(16);
const HUD_PUBLISH_INTERVAL: Duration = Duration::from_millis(80);

/// Booted emulator machine owned exclusively by the worker thread.
pub struct Machine {
    pub cpu: Cpu,
    pub bus: Sc6531eBus,
    pub realtime_syst: bool,
    pub is_stage2: bool,
    pub profile_name: String,
}

impl Machine {
    pub fn new(
        cpu: Cpu,
        mut bus: Sc6531eBus,
        realtime_syst: bool,
        profile_name: impl Into<String>,
    ) -> Self {
        bus.timer.set_realtime_syst(realtime_syst);
        Self {
            cpu,
            bus,
            realtime_syst,
            is_stage2: false,
            profile_name: profile_name.into(),
        }
    }

    pub fn with_stage2(mut self, is_stage2: bool) -> Self {
        self.is_stage2 = is_stage2;
        self
    }
}

/// Boot a profile with optional CLI overrides for the Stage-1 load address and entry PC.
#[derive(Clone, Debug)]
pub struct BootRequest {
    pub profile: Profile,
    pub load_addr: Option<u32>,
    pub entry: Option<u32>,
}

impl BootRequest {
    pub fn from_profile(profile: Profile) -> Self {
        Self {
            profile,
            load_addr: None,
            entry: None,
        }
    }
}

/// Initial task handed to the worker when it starts.
pub enum WorkerStart {
    Machine(Machine),
    Request(BootRequest),
}

/// Frame + HUD snapshot shared from worker to UI.
#[derive(Clone, Debug)]
pub struct FramePacket {
    /// RGBA8888 framebuffer (`fb_w * fb_h * 4`).
    pub pixels: Vec<u8>,
    pub fb_w: usize,
    pub fb_h: usize,
    pub madctl: u8,
    /// Automatic D-pad orientation derived from `fb_w/fb_h/madctl`.
    pub auto_dpad: Orientation,
    pub mips: f64,
    pub fps: f64,
    pub pc: u32,
    pub key_code: u8,
    pub paused: bool,
    pub halted: bool,
    pub booted: bool,
    pub error: Option<String>,
    pub profile_name: String,
    pub generation: u64,
    /// Incremented on every publish (pixel refresh or metadata heartbeat).
    pub frame_seq: u64,
    /// Incremented only when `pixels`/`fb_w`/`fb_h` were refreshed.
    pub pixel_seq: u64,
}

impl Default for FramePacket {
    fn default() -> Self {
        let mut pixels = vec![0u8; FB_WIDTH * FB_HEIGHT * 4];
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 0xFF;
        }
        Self {
            pixels,
            fb_w: FB_WIDTH,
            fb_h: FB_HEIGHT,
            madctl: 0,
            auto_dpad: Orientation::Deg0,
            mips: 0.0,
            fps: 0.0,
            pc: 0,
            key_code: 0x08,
            paused: false,
            halted: false,
            booted: false,
            error: None,
            profile_name: String::new(),
            generation: 0,
            frame_seq: 0,
            pixel_seq: 0,
        }
    }
}

/// Commands sent from UI to the worker.
#[derive(Clone, Debug)]
pub enum WorkerCommand {
    KeyEvent { code: u8, pressed: bool },
    /// Inject a raw hardware `(col << 4) | row` matrix coordinate directly.
    RawKeyEvent { hw_code: u8, pressed: bool },
    /// Hot-swap the active keypad matrix profile without resetting the VM.
    SetKeymap(KeymapProfile),
    SetPaused(bool),
    Reboot(Profile),
    /// Reboot with explicit load-address/entry overrides (CLI startup flags).
    RebootRequest(BootRequest),
    SetPanelLayout(PanelLayout),
    Shutdown,
}

/// Boot a [`Profile`] using default addresses for its mode.
pub fn boot_profile(profile: &Profile) -> Result<Machine, String> {
    boot_request(&BootRequest::from_profile(profile.clone()))
}

/// Boot a [`BootRequest`] strictly read-only from disk.
pub fn boot_request(req: &BootRequest) -> Result<Machine, String> {
    let profile = &req.profile;
    let mut bus = Sc6531eBus::new();
    bus.set_chip(profile.chip);
    if let Some(spec) = profile.keymap.as_deref()
        && !spec.trim().is_empty()
    {
        let km = KeymapProfile::resolve_spec(spec, profile.chip)?;
        bus.set_keymap(km);
    }
    match profile.mode {
        BootMode::Stage1BareMetal => {
            if let Some(flash) = &profile.flash_bin {
                let data = read_readonly(flash)?;
                bus.load_flash(&data);
            }
            load_extras(&mut bus, &profile.extra_bins)?;

            // Validate an optional second-stage payload so missing/unreadable
            // files are reported even when sdboot1 chain-boots fpmenu from SD.
            if profile.sdboot1.is_some()
                && let Some(second) = &profile.fpmenu_or_fpdoom
            {
                let second = expand_tilde_path(second);
                std::fs::File::open(&second).map_err(|e| {
                    format!("Cannot open {} (read-only): {e}", second.display())
                })?;
            }
            // sdboot1 is an SRAM FDL1 payload linked for 0x4000_4000 (matching
            // `--bin sdboot1.bin --load-addr 0x40004000`); direct fpmenu/fpdoom
            // payloads keep the legacy PSRAM alias default.
            let (primary, default_load_addr) = match (&profile.sdboot1, &profile.fpmenu_or_fpdoom) {
                (Some(p), _) => (p, mem_map::NOR_FDL1_BASE),
                (None, Some(p)) => (p, mem_map::PSRAM_ALIAS_BASE),
                (None, None) => {
                    return Err(
                        "Stage 1: no boot payload configured (choose sdboot1 or fpmenu/fpdoom in Edit Paths)"
                            .to_string(),
                    );
                }
            };
            let payload = read_readonly(primary)?;
            let load_addr = req.load_addr.unwrap_or(default_load_addr);
            bus.load_bytes(load_addr, &payload).map_err(|e| {
                format!(
                    "Stage 1 loading {} at 0x{load_addr:08X}: {e}",
                    expand_tilde_path(primary).display()
                )
            })?;
            // Stage 1 payloads treat PBINT as a modifier that routes keypad
            // lookups into an empty table; start with it released.
            bus.adi.set_power_key(false);
            let mut cpu = Cpu::new();
            cpu.reset(req.entry.unwrap_or(load_addr), mem_map::SRAM_RESET_SP);
            Ok(Machine::new(cpu, bus, profile.realtime_syst, profile.name.clone()))
        }
        BootMode::Stage2Mocor => {
            let flash = profile
                .flash_bin
                .as_ref()
                .ok_or_else(|| "Stage 2 (MOCOR): flash_bin path is not set".to_string())?;
            let data = read_readonly(flash)?;
            bus.load_flash(&data);
            load_extras(&mut bus, &profile.extra_bins)?;
            let mut cpu = Cpu::new();
            cpu.reset(req.entry.unwrap_or(mem_map::NOR_BASE), mem_map::SRAM_RESET_SP);
            Ok(Machine::new(cpu, bus, profile.realtime_syst, profile.name.clone())
                .with_stage2(true))
        }
    }
}

fn read_readonly(path: &Path) -> Result<Vec<u8>, String> {
    let resolved = expand_tilde_path(path);
    std::fs::read(&resolved)
        .map_err(|e| format!("Cannot read {} (read-only): {e}", resolved.display()))
}

fn load_extras(bus: &mut Sc6531eBus, extras: &[(String, std::path::PathBuf)]) -> Result<(), String> {
    for (name, path) in extras {
        if path.as_os_str().is_empty() {
            continue;
        }
        let key = name.trim().to_ascii_lowercase();
        let resolved = expand_tilde_path(path);
        let is_img = resolved
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("img"));
        if matches!(key.as_str(), "sd" | "sd_image" | "sdio" | "sdcard") || (key.is_empty() && is_img) {
            bus.sdio
                .load_image_file(&resolved)
                .map_err(|e| format!("SD image {}: {e}", resolved.display()))?;
            continue;
        }
        if key == "nv" {
            // Optional NV asset: verify readability strictly read-only. The
            // emulator's NV/flash storage remains the in-memory NOR image.
            std::fs::File::open(&resolved)
                .map_err(|e| format!("Cannot open NV file {}: {e}", resolved.display()))?;
            continue;
        }
        let data = read_readonly(&resolved)?;
        match key.as_str() {
            "" | "psram" | "psram_alias" | "psram_preset" | "preset" => {
                bus.load_bytes(mem_map::PSRAM_ALIAS_BASE, &data)
                    .map_err(|e| format!("{}: {e}", resolved.display()))?;
            }
            "psram_phys" | "psram_base" => {
                bus.load_bytes(mem_map::PSRAM_BASE, &data)
                    .map_err(|e| format!("{}: {e}", resolved.display()))?;
            }
            "sram" => {
                bus.load_bytes(mem_map::SRAM_BASE, &data)
                    .map_err(|e| format!("{}: {e}", resolved.display()))?;
            }
            "flash" | "nor" => bus.load_flash(&data),
            other => {
                if let Some(addr) = other
                    .strip_prefix("0x")
                    .and_then(|s| u32::from_str_radix(s, 16).ok())
                {
                    bus.load_bytes(addr, &data)
                        .map_err(|e| format!("{}: {e}", resolved.display()))?;
                } else {
                    return Err(format!(
                        "Unknown extra bin slot '{name}' for {} (use sd, psram, sram, nv, flash, or 0xADDR)",
                        resolved.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Spawn the dedicated emulation worker thread.
///
/// Wraps execution in `catch_unwind` so panics surface cleanly in
/// `shared.error` instead of leaving the UI stuck on `"Running"`.
pub fn spawn_worker(
    ctx: egui::Context,
    rx: Receiver<WorkerCommand>,
    shared: Arc<Mutex<FramePacket>>,
    start: WorkerStart,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("sc6531e-emu-worker".to_string())
        .spawn(move || {
            let shared_panic = Arc::clone(&shared);
            let ctx_panic = ctx.clone();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let mut worker = Worker::new(ctx, rx, shared);
                worker.run(start);
            }));
            if let Err(payload) = res {
                let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic".to_string()
                };
                if let Ok(mut g) = shared_panic.lock() {
                    g.error = Some(format!("Emulation worker panicked: {msg}"));
                    g.halted = true;
                    g.mips = 0.0;
                    g.fps = 0.0;
                    g.frame_seq = g.frame_seq.wrapping_add(1);
                }
                ctx_panic.request_repaint();
            }
        })
}

struct Worker {
    ctx: egui::Context,
    rx: Receiver<WorkerCommand>,
    shared: Arc<Mutex<FramePacket>>,
    machine: Option<Machine>,
    paused: bool,
    error: Option<String>,
    profile_name: String,
    back: FramePacket,
    src_rgba: Vec<u8>,
    stat_steps: u64,
    stat_frames: u32,
    display_mips: f64,
    display_fps: f64,
    last_stat_time: Instant,
    last_publish: Instant,
    generation: u64,
    dirty: bool,
    force_pixels: bool,
}

impl Worker {
    fn new(ctx: egui::Context, rx: Receiver<WorkerCommand>, shared: Arc<Mutex<FramePacket>>) -> Self {
        Self {
            ctx,
            rx,
            shared,
            machine: None,
            paused: false,
            error: None,
            profile_name: String::new(),
            back: FramePacket::default(),
            src_rgba: vec![0u8; FB_WIDTH * FB_HEIGHT * 4],
            stat_steps: 0,
            stat_frames: 0,
            display_mips: 0.0,
            display_fps: 0.0,
            last_stat_time: Instant::now(),
            last_publish: Instant::now(),
            generation: 0,
            dirty: true,
            force_pixels: true,
        }
    }

    fn run(&mut self, start: WorkerStart) {
        match start {
            WorkerStart::Machine(machine) => {
                self.profile_name = machine.profile_name.clone();
                self.machine = Some(machine);
                self.generation = self.generation.wrapping_add(1);
                self.dirty = true;
                self.force_pixels = true;
            }
            WorkerStart::Request(req) => {
                self.try_boot(&req);
            }
        }

        loop {
            let mut shutdown = false;
            loop {
                match self.rx.try_recv() {
                    Ok(cmd) => {
                        if self.handle_command(cmd) {
                            shutdown = true;
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        shutdown = true;
                        break;
                    }
                }
            }
            if shutdown {
                break;
            }
            if self.dirty {
                let refresh = self.force_pixels;
                self.publish(refresh);
                self.last_publish = Instant::now();
                self.dirty = false;
                self.force_pixels = false;
            }

            let running = !self.paused
                && self
                    .machine
                    .as_ref()
                    .is_some_and(|m| !m.cpu.halted);
            if !running {
                match self.rx.recv() {
                    Ok(cmd) => {
                        if self.handle_command(cmd) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
                continue;
            }

            let frame_start = Instant::now();
            let mut refreshed = false;
            let mut steps: u64 = 0;
            let mut frames: u32 = 0;
            let mut frame_skip_left: u32 = 3_328_000; // ~16 ms @ 208 MHz
            {
                let machine = match self.machine.as_mut() {
                    Some(m) => m,
                    None => continue,
                };
                let realtime = machine.realtime_syst;
                'frame: while frame_start.elapsed() < FRAME_BUDGET && !machine.cpu.halted {
                    if realtime {
                        machine.bus.flush_pending_ticks();
                        machine.bus.timer.sync_realtime();
                    }
                    let mut chunk_steps = 0usize;
                    while chunk_steps < STEP_CHUNK {
                        machine.bus.current_pc = machine.cpu.pc();
                        let (executed, cyc) = machine.cpu.step_block(&mut machine.bus);
                        machine.bus.tick_deferred(cyc);
                        chunk_steps += executed.max(1) as usize;
                        steps += executed as u64;
                        if machine.cpu.cp15.take_wfi() {
                            machine.bus.flush_pending_ticks();
                            if machine.is_stage2
                                && !realtime
                                && machine.bus.timer.syst_cycles_per_ms != 208_000
                            {
                                machine.bus.timer.syst_cycles_per_ms = 208_000;
                            }
                            if !machine.bus.irq_pending() && !machine.bus.fiq_pending() {
                                let skip = machine.bus.idle_skip_cycles().min(frame_skip_left);
                                machine.bus.tick(skip);
                                machine.cpu.cycles = machine.cpu.cycles.wrapping_add(skip as u64);
                                frame_skip_left = frame_skip_left.saturating_sub(skip);
                                if frame_skip_left == 0 {
                                    break 'frame;
                                }
                                break;
                            }
                        }
                        if machine.cpu.halted {
                            break 'frame;
                        }
                    }
                    if machine.bus.display.refreshed {
                        machine.bus.display.refreshed = false;
                        frames += 1;
                        refreshed = true;
                        break 'frame;
                    }
                }
                machine.bus.flush_pending_ticks();
            }

            self.stat_steps += steps;
            self.stat_frames += frames;
            let elapsed = self.last_stat_time.elapsed().as_secs_f64();
            let mut stats_updated = false;
            if elapsed >= 0.5 {
                self.display_mips = (self.stat_steps as f64) / elapsed / 1_000_000.0;
                self.display_fps = (self.stat_frames as f64) / elapsed;
                self.stat_steps = 0;
                self.stat_frames = 0;
                self.last_stat_time = Instant::now();
                stats_updated = true;
            }

            if refreshed {
                self.publish(true);
                self.last_publish = Instant::now();
                self.dirty = false;
                self.force_pixels = false;
            } else if stats_updated || self.dirty || self.last_publish.elapsed() >= HUD_PUBLISH_INTERVAL {
                let refresh = self.force_pixels;
                self.publish(refresh);
                self.last_publish = Instant::now();
                self.dirty = false;
                self.force_pixels = false;
            }

            // Pace slices to ~60 Hz while staying responsive to UI commands.
            let target = frame_start + FRAME_PERIOD;
            loop {
                let Some(rem) = target.checked_duration_since(Instant::now()) else {
                    break;
                };
                match self.rx.recv_timeout(rem) {
                    Ok(cmd) => {
                        if self.handle_command(cmd) {
                            shutdown = true;
                            break;
                        }
                        loop {
                            match self.rx.try_recv() {
                                Ok(cmd) => {
                                    if self.handle_command(cmd) {
                                        shutdown = true;
                                        break;
                                    }
                                }
                                Err(TryRecvError::Empty) => break,
                                Err(TryRecvError::Disconnected) => {
                                    shutdown = true;
                                    break;
                                }
                            }
                        }
                        if shutdown || self.dirty {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => {
                        shutdown = true;
                        break;
                    }
                }
            }
            if shutdown {
                break;
            }
        }
    }

    fn handle_command(&mut self, cmd: WorkerCommand) -> bool {
        match cmd {
            WorkerCommand::KeyEvent { code, pressed } => {
                if let Some(machine) = self.machine.as_mut() {
                    if code == super::KEY_POWER {
                        machine.bus.adi.set_power_key(pressed);
                        machine.bus.intc1.set_irq(PMIC_INTC1_BIT, machine.bus.adi.irq_asserted());
                    } else {
                        machine.bus.set_key(code, pressed);
                    }
                    self.dirty = true;
                }
            }
            WorkerCommand::RawKeyEvent { hw_code, pressed } => {
                if let Some(machine) = self.machine.as_mut() {
                    machine.bus.set_raw_key(hw_code, pressed);
                    self.dirty = true;
                }
            }
            WorkerCommand::SetKeymap(keymap) => {
                if let Some(machine) = self.machine.as_mut() {
                    machine.bus.keypad.clear();
                    machine.bus.sync_keypad_irq();
                    machine.bus.set_keymap(keymap);
                    self.dirty = true;
                }
            }
            WorkerCommand::SetPaused(paused) => {
                self.paused = paused;
                if let Some(machine) = self.machine.as_mut() {
                    machine.bus.timer.set_realtime_paused(paused);
                }
                self.dirty = true;
            }
            WorkerCommand::Reboot(profile) => {
                self.try_boot(&BootRequest::from_profile(profile));
            }
            WorkerCommand::RebootRequest(req) => {
                self.try_boot(&req);
            }
            WorkerCommand::SetPanelLayout(layout) => {
                if let Some(machine) = self.machine.as_mut() {
                    machine.bus.set_panel_layout(layout);
                    self.dirty = true;
                    self.force_pixels = true;
                }
            }
            WorkerCommand::Shutdown => return true,
        }
        false
    }

    fn reset_runtime_state(&mut self) {
        self.paused = false;
        self.stat_steps = 0;
        self.stat_frames = 0;
        self.display_mips = 0.0;
        self.display_fps = 0.0;
        self.last_stat_time = Instant::now();
    }

    fn try_boot(&mut self, req: &BootRequest) -> bool {
        match boot_request(req) {
            Ok(machine) => {
                self.profile_name = machine.profile_name.clone();
                self.machine = Some(machine);
                self.error = None;
                self.reset_runtime_state();
                self.generation = self.generation.wrapping_add(1);
                self.dirty = true;
                self.force_pixels = true;
                true
            }
            Err(err) => {
                if self.machine.is_none() {
                    self.profile_name = req.profile.name.clone();
                }
                self.error = Some(err);
                self.dirty = true;
                self.force_pixels = false;
                false
            }
        }
    }

    fn fill_metadata(&mut self) {
        if let Some(machine) = self.machine.as_mut() {
            let gc = &machine.bus.display.gc9106;
            self.back.madctl = gc.madctl;
            self.back.auto_dpad = auto_dpad_rotation(gc.fb_width, gc.fb_height, gc.madctl);
            self.back.mips = self.display_mips;
            self.back.fps = self.display_fps;
            self.back.pc = machine.cpu.pc();
            self.back.key_code = machine.bus.keypad.current_code();
            self.back.paused = self.paused;
            self.back.halted = machine.cpu.halted;
            self.back.booted = true;
        } else {
            self.back.fb_w = FB_WIDTH;
            self.back.fb_h = FB_HEIGHT;
            self.back.madctl = 0;
            self.back.auto_dpad = Orientation::Deg0;
            self.back.mips = 0.0;
            self.back.fps = 0.0;
            self.back.pc = 0;
            self.back.key_code = 0x08;
            self.back.paused = self.paused;
            self.back.halted = false;
            self.back.booted = false;
        }
        self.back.error = self.error.clone();
        self.back.profile_name = self.profile_name.clone();
        self.back.generation = self.generation;
    }

    fn publish(&mut self, refresh_pixels: bool) {
        if refresh_pixels {
            if let Some(machine) = self.machine.as_mut() {
                let (w, h) = machine.bus.display.gc9106.to_rgba8(&mut self.src_rgba);
                self.back.pixels.clear();
                self.back.pixels.extend_from_slice(&self.src_rgba);
                self.back.fb_w = w;
                self.back.fb_h = h;
            } else {
                self.back.pixels.clear();
                self.back.pixels.resize(FB_WIDTH * FB_HEIGHT * 4, 0);
                for px in self.back.pixels.chunks_exact_mut(4) {
                    px[3] = 0xFF;
                }
                self.back.fb_w = FB_WIDTH;
                self.back.fb_h = FB_HEIGHT;
            }
        }
        self.fill_metadata();

        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let next_frame = guard.frame_seq.wrapping_add(1);
        if refresh_pixels {
            let next_pixel = guard.pixel_seq.wrapping_add(1);
            // Double-buffer swap: the old front becomes the worker's next back buffer.
            std::mem::swap(&mut *guard, &mut self.back);
            guard.frame_seq = next_frame;
            guard.pixel_seq = next_pixel;
        } else {
            // Metadata-only heartbeat: keep the front's latest pixel buffer and
            // pixel_seq intact so consumers never observe a stale back buffer.
            guard.madctl = self.back.madctl;
            guard.auto_dpad = self.back.auto_dpad;
            guard.mips = self.back.mips;
            guard.fps = self.back.fps;
            guard.pc = self.back.pc;
            guard.key_code = self.back.key_code;
            guard.paused = self.back.paused;
            guard.halted = self.back.halted;
            guard.booted = self.back.booted;
            guard.error = self.back.error.clone();
            guard.profile_name = self.back.profile_name.clone();
            guard.generation = self.back.generation;
            guard.frame_seq = next_frame;
        }
        drop(guard);
        self.ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProfileStore;
    use crate::periph::key_code;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "sc6531e_worker_test_{}_{}_{}",
            std::process::id(),
            nanos,
            name
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn boot_profile_loads_readonly_and_sets_entries() {
        let dir = temp_dir("boot");
        let sdboot = dir.join("sdboot1.bin");
        let flash = dir.join("flash.bin");
        let nop = 0xE1A0_0000u32.to_le_bytes();
        std::fs::write(&sdboot, nop).unwrap();
        std::fs::write(&flash, [0xAAu8, 0x55, 0x12, 0x34]).unwrap();

        let mut p1 = Profile::default_stage1();
        p1.sdboot1 = Some(sdboot.clone());
        p1.flash_bin = Some(flash.clone());
        let m1 = boot_profile(&p1).expect("stage1 boot");
        // sdboot1 is FDL1 linked for internal SRAM 0x4000_4000.
        assert_eq!(m1.cpu.pc(), mem_map::NOR_FDL1_BASE);
        let off = (mem_map::NOR_FDL1_BASE - mem_map::SRAM_BASE) as usize;
        assert_eq!(&m1.bus.sram[off..off + 4], &nop);
        assert_eq!(&m1.bus.nor[..4], &[0xAA, 0x55, 0x12, 0x34]);

        // Direct fpmenu/fpdoom payloads without sdboot1 keep the PSRAM-alias
        // default.
        let mut direct = Profile::default_stage1();
        direct.fpmenu_or_fpdoom = Some(sdboot.clone());
        let md = boot_profile(&direct).expect("direct stage1 boot");
        assert_eq!(md.cpu.pc(), mem_map::PSRAM_ALIAS_BASE);
        assert_eq!(&md.bus.psram[..4], &nop);

        let mut p2 = Profile::default_stage2();
        p2.flash_bin = Some(flash.clone());
        let m2 = boot_profile(&p2).expect("stage2 boot");
        assert_eq!(m2.cpu.pc(), mem_map::NOR_BASE);
        assert_eq!(&m2.bus.nor[..4], &[0xAAu8, 0x55, 0x12, 0x34]);
        assert_eq!(m2.bus.chip, crate::config::ChipVariant::Sc6531e);
        assert_eq!(m2.bus.adi.chip, crate::config::ChipVariant::Sc6531e);
        p2.chip = crate::config::ChipVariant::Sc6531ba;
        let m2_ba = boot_profile(&p2).expect("stage2 ba boot");
        assert_eq!(m2_ba.bus.chip, crate::config::ChipVariant::Sc6531ba);
        assert_eq!(m2_ba.bus.adi.chip, crate::config::ChipVariant::Sc6531ba);
        assert_eq!(m1.bus.chip, crate::config::ChipVariant::Sc6531e);
        assert_eq!(m1.bus.adi.chip, crate::config::ChipVariant::Sc6531e);

        // Strictly read-only: files on disk are unchanged.
        assert_eq!(std::fs::read(&sdboot).unwrap(), nop);
        assert_eq!(std::fs::read(&flash).unwrap(), [0xAAu8, 0x55, 0x12, 0x34]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn toml_string(path: &Path) -> String {
        toml::Value::String(path.to_string_lossy().into_owned()).to_string()
    }

    #[test]
    fn stage1_profile_toml_matches_cli_boot_config() {
        // Use the real user paths when available; otherwise synthesize tiny
        // fixtures with the exact same Stage 1 profile layout.
        let real_sdboot = PathBuf::from("/home/amorphn/Downloads/prebuilt/sdboot1.bin");
        let real_fpmenu = PathBuf::from(
            "/home/amorphn/.gemini/antigravity/scratch/fpj2me-unified-fpdoomod/fpdoom/release/sdcard/fpbin/fpmain.bin",
        );
        let real_flash = PathBuf::from("/home/amorphn/original_firmware_backup/flash.bin");
        let real_sd = PathBuf::from("/home/amorphn/.local/share/sc6531e-emu/sd2.img");
        let mut cleanup_dir: Option<PathBuf> = None;
        let (sdboot1, fpmenu, flash, sd) = if [&real_sdboot, &real_fpmenu, &real_flash, &real_sd]
            .iter()
            .all(|p| p.is_file())
        {
            (real_sdboot, real_fpmenu, real_flash, real_sd)
        } else {
            let dir = temp_dir("stage1_equiv");
            let sdboot1 = dir.join("sdboot1.bin");
            let fpmenu = dir.join("fpmain.bin");
            let flash = dir.join("flash.bin");
            let sd = dir.join("sd2.img");
            std::fs::write(&sdboot1, [0x11u8, 0x22, 0x33, 0x44]).unwrap();
            std::fs::write(&fpmenu, [0x55u8, 0x66, 0x77, 0x88]).unwrap();
            std::fs::write(&flash, [0xAAu8, 0xBB, 0xCC, 0xDD]).unwrap();
            std::fs::write(&sd, [0x01u8, 0x02, 0x03, 0x04]).unwrap();
            cleanup_dir = Some(dir.clone());
            (sdboot1, fpmenu, flash, sd)
        };

        let toml_path = temp_dir("stage1_equiv_toml").join("profiles.toml");
        let toml_text = format!(
            "active = 0\n\n[[profiles]]\n\
             name = \"Stage 1: fpdoom\"\n\
             mode = \"Stage1BareMetal\"\n\
             sdboot1 = {}\n\
             fpmenu_or_fpdoom = {}\n\
             flash_bin = {}\n\
             extra_bins = [[\"sd\", {}]]\n\
             realtime_syst = true\n\
             show_body = true\n",
            toml_string(&sdboot1),
            toml_string(&fpmenu),
            toml_string(&flash),
            toml_string(&sd),
        );
        std::fs::write(&toml_path, toml_text).unwrap();
        let store = ProfileStore::load(&toml_path).expect("parse profiles.toml");
        let profile = store.profiles[0].clone();

        // CLI path: `--bin sdboot1.bin --load-addr 0x40004000 --flash ... --sd ...`
        let mut cli_profile = Profile::default_stage1();
        cli_profile.name = "CLI: sdboot1.bin".to_string();
        cli_profile.fpmenu_or_fpdoom = Some(sdboot1.clone());
        cli_profile.flash_bin = Some(flash.clone());
        cli_profile.extra_bins.push(("sd".to_string(), sd.clone()));
        let cli_req = BootRequest {
            profile: cli_profile,
            load_addr: Some(0x4000_4000),
            entry: Some(0x4000_4000),
        };

        let m_profile = boot_request(&BootRequest::from_profile(profile)).expect("profile boot");
        let m_cli = boot_request(&cli_req).expect("cli boot");

        // Same load address, entry PC, and SRAM payload.
        assert_eq!(m_profile.cpu.pc(), mem_map::NOR_FDL1_BASE);
        assert_eq!(m_profile.cpu.pc(), m_cli.cpu.pc());
        assert_eq!(m_profile.realtime_syst, m_cli.realtime_syst);
        let sram_off = (mem_map::NOR_FDL1_BASE - mem_map::SRAM_BASE) as usize;
        let payload = std::fs::read(&sdboot1).unwrap();
        let end = sram_off + payload.len();
        assert_eq!(&m_profile.bus.sram[sram_off..end], payload.as_slice());
        assert_eq!(&m_cli.bus.sram[sram_off..end], payload.as_slice());
        assert_eq!(m_profile.bus.sram, m_cli.bus.sram);

        // Same flash attachment (NOR contents).
        let flash_bytes = std::fs::read(&flash).unwrap();
        let n = flash_bytes.len().min(mem_map::NOR_SIZE);
        assert_eq!(&m_profile.bus.nor[..n], &flash_bytes[..n]);
        assert_eq!(m_profile.bus.nor, m_cli.bus.nor);

        // Same SD attachment (slot `sd` vs `--sd`, backing path + image bytes).
        let expected_sd = expand_tilde_path(&sd);
        assert!(m_profile.bus.sdio.has_card());
        assert_eq!(
            m_profile.bus.sdio.backing_path.as_deref(),
            Some(expected_sd.as_path())
        );
        assert_eq!(m_profile.bus.sdio.backing_path, m_cli.bus.sdio.backing_path);
        assert_eq!(m_profile.bus.sdio.image, m_cli.bus.sdio.image);

        if let Some(dir) = cleanup_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        let _ = std::fs::remove_dir_all(toml_path.parent().unwrap());
    }

    #[test]
    fn stage1_sdboot1_boots_with_or_without_fpmenu_reference() {
        let dir = temp_dir("stage1_fpmenu");
        let sdboot = dir.join("sdboot1.bin");
        let fpmenu = dir.join("fpmain.bin");
        let sd = dir.join("sd.img");
        let payload = [0xDEu8, 0xAD, 0xBE, 0xEF];
        std::fs::write(&sdboot, payload).unwrap();
        std::fs::write(&fpmenu, [1u8, 2, 3, 4]).unwrap();
        std::fs::write(&sd, [5u8, 6, 7, 8]).unwrap();

        for second in [None, Some(fpmenu.clone())] {
            let mut profile = Profile::default_stage1();
            profile.sdboot1 = Some(sdboot.clone());
            profile.fpmenu_or_fpdoom = second;
            profile
                .extra_bins
                .push(("sd".to_string(), sd.clone()));
            let machine = boot_profile(&profile).expect("stage1 boot");
            assert_eq!(machine.cpu.pc(), mem_map::NOR_FDL1_BASE);
            let off = (mem_map::NOR_FDL1_BASE - mem_map::SRAM_BASE) as usize;
            assert_eq!(&machine.bus.sram[off..off + payload.len()], &payload);
            assert!(machine.bus.sdio.has_card());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_publishes_stage1_boot_failure() {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(FramePacket::default()));
        let mut profile = Profile::default_stage1();
        profile.sdboot1 = Some(PathBuf::from("/definitely/missing/sdboot1.bin"));
        let handle = spawn_worker(
            egui::Context::default(),
            rx,
            shared.clone(),
            WorkerStart::Request(BootRequest::from_profile(profile)),
        )
        .expect("spawn");
        let start = Instant::now();
        let mut seen_error = None;
        while start.elapsed() < Duration::from_secs(2) {
            let g = shared.lock().unwrap();
            if let Some(err) = &g.error {
                seen_error = Some(err.clone());
                break;
            }
            drop(g);
            std::thread::sleep(Duration::from_millis(5));
        }
        tx.send(WorkerCommand::Shutdown).unwrap();
        handle.join().expect("join");
        let err = seen_error.expect("Stage 1 boot failure must reach FramePacket.error");
        assert!(err.contains("sdboot1") || err.contains("read-only"), "{err}");
        {
            let g = shared.lock().unwrap();
            assert!(!g.booted);
        }
    }

    fn boot_err(profile: &Profile) -> String {
        match boot_profile(profile) {
            Ok(_) => panic!("expected boot error"),
            Err(err) => err,
        }
    }

    #[test]
    fn missing_boot_paths_return_errors() {
        let mut p1 = Profile::default_stage1();
        assert!(boot_err(&p1).contains("no boot payload"));
        p1.sdboot1 = Some(PathBuf::from("/definitely/missing/sdboot1.bin"));
        assert!(boot_err(&p1).contains("read-only"));

        let p2 = Profile::default_stage2();
        assert!(boot_err(&p2).contains("not set"));
    }

    #[test]
    fn worker_reboots_and_handles_key_events() {
        let dir = temp_dir("worker");
        let sdboot = dir.join("sdboot1.bin");
        let flash = dir.join("flash.bin");
        let nops: Vec<u8> = std::iter::repeat_n(0xE1A0_0000u32.to_le_bytes(), 8)
            .flatten()
            .collect();
        std::fs::write(&sdboot, &nops).unwrap();
        std::fs::write(&flash, vec![0u8; 64]).unwrap();

        let mut p1 = Profile::default_stage1();
        p1.name = "T1".into();
        p1.sdboot1 = Some(sdboot.clone());
        let mut p2 = Profile::default_stage2();
        p2.name = "T2".into();
        p2.flash_bin = Some(flash.clone());

        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(FramePacket::default()));
        let handle = spawn_worker(
            egui::Context::default(),
            rx,
            shared.clone(),
            WorkerStart::Request(BootRequest::from_profile(p1)),
        )
        .expect("spawn");

        let wait_for = |pred: &dyn Fn(&FramePacket) -> bool| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(2) {
                {
                    let g = shared.lock().unwrap();
                    if pred(&g) {
                        return true;
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        };

        assert!(wait_for(&|p| p.booted && p.profile_name == "T1"));
        tx.send(WorkerCommand::KeyEvent {
            code: key_code::CENTER,
            pressed: true,
        })
        .unwrap();
        assert!(wait_for(&|p| p.key_code == key_code::CENTER));
        tx.send(WorkerCommand::SetPaused(true)).unwrap();
        assert!(wait_for(&|p| p.paused));
        tx.send(WorkerCommand::Reboot(p2)).unwrap();
        assert!(wait_for(&|p| p.booted && p.profile_name == "T2" && !p.paused));
        tx.send(WorkerCommand::Shutdown).unwrap();
        handle.join().expect("worker join");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_publish_keeps_latest_pixels_and_auto_rotation() {
        let (_tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(FramePacket::default()));
        let mut worker = Worker::new(egui::Context::default(), rx, shared.clone());
        let mut machine = Machine::new(Cpu::new(), Sc6531eBus::new(), false, "meta");
        machine.bus.display.gc9106.fb_width = FB_HEIGHT;
        machine.bus.display.gc9106.fb_height = FB_WIDTH;
        machine.bus.display.gc9106.madctl = 0x60;
        machine.bus.display.gc9106.framebuffer[0] = 0xF800;
        worker.profile_name = "meta".to_string();
        worker.machine = Some(machine);

        worker.publish(true);
        let (pixels0, dims0, pixel_seq0, frame_seq0, auto0) = {
            let g = shared.lock().unwrap();
            (
                g.pixels.clone(),
                (g.fb_w, g.fb_h),
                g.pixel_seq,
                g.frame_seq,
                g.auto_dpad,
            )
        };
        assert_eq!(dims0, (FB_HEIGHT, FB_WIDTH));
        assert_eq!(&pixels0[..4], &[0xFF, 0, 0, 0xFF]);
        assert_eq!(pixel_seq0, 1);
        assert_eq!(auto0, Orientation::Deg270Cw);

        // Metadata-only publishes must not swap in the stale back buffer.
        worker.publish(false);
        worker.publish(false);
        {
            let g = shared.lock().unwrap();
            assert_eq!(g.pixels, pixels0);
            assert_eq!((g.fb_w, g.fb_h), dims0);
            assert_eq!(g.pixel_seq, pixel_seq0);
            assert_eq!(g.frame_seq, frame_seq0 + 2);
            assert_eq!(g.madctl, 0x60);
            assert_eq!(g.auto_dpad, Orientation::Deg270Cw);
            assert_eq!(g.profile_name, "meta");
        }

        // A subsequent pixel refresh updates the framebuffer and pixel_seq.
        worker
            .machine
            .as_mut()
            .unwrap()
            .bus
            .display
            .gc9106
            .framebuffer[0] = 0x07E0;
        worker.publish(true);
        {
            let g = shared.lock().unwrap();
            assert_eq!(&g.pixels[..4], &[0, 0xFF, 0, 0xFF]);
            assert_eq!(g.pixel_seq, pixel_seq0 + 1);
            assert_eq!(g.frame_seq, frame_seq0 + 3);
            assert_eq!((g.fb_w, g.fb_h), dims0);
        }
    }
}
