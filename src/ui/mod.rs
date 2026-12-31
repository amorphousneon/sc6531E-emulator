//! Desktop UI (`eframe`/`egui`) with persistent boot profiles, a background
//! emulation worker, and a toggleable clickable itel it2163 body.
//!
//! The existing display/input helpers ([`Orientation`], [`KeyFilter`],
//! [`rotate_rgba`], etc.) are preserved for Stage 1/2 parity and tests.

pub mod body;
pub mod dialogs;
#[cfg(any(test, target_os = "windows"))]
mod fat32;
pub mod keymap_editor;
pub mod sd_editor;
pub mod theme;
pub mod worker;

use crate::bus::Sc6531eBus;
use crate::config::{
    BootMode, ChipVariant, KeymapProfile, Profile, ProfileStore, assets_dir,
    discover_custom_keymaps, expand_tilde_path, profiles_path, sc_code,
};
use crate::cpu::Cpu;
use crate::periph::{FB_HEIGHT, FB_WIDTH, Keypad, PanelLayout, key_code, keypad::rc};
use body::{BODY_KEY_CODES, KEY_POWER, ShellOverlay};
use dialogs::DialogResult;
use eframe::egui;
use eframe::egui::{
    Align2, FontFamily, FontId, Layout, Rect, RichText, Rounding, Sense, Stroke, Vec2,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use worker::{
    BootRequest, FramePacket, Machine, WorkerCommand, WorkerStart, spawn_worker,
};

const SLOW_MENU_COOLDOWN: Duration = Duration::from_millis(180);

/// Logical D-pad directions before orientation remapping.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DpadDir {
    Up,
    Down,
    Left,
    Right,
}

/// Display & D-pad rotation mode.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Orientation {
    Deg0,
    Deg90Cw,
    Deg180,
    Deg270Cw,
}

impl Orientation {
    pub const fn quarters(self) -> u8 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90Cw => 1,
            Self::Deg180 => 2,
            Self::Deg270Cw => 3,
        }
    }

    pub const fn from_quarters(q: u8) -> Self {
        match q & 3 {
            0 => Self::Deg0,
            1 => Self::Deg90Cw,
            2 => Self::Deg180,
            _ => Self::Deg270Cw,
        }
    }

    /// Compose two rotations (quarter-turns mod 4).
    pub const fn compose(self, other: Self) -> Self {
        Self::from_quarters(self.quarters() + other.quarters())
    }

    pub const fn next(self) -> Self {
        Self::from_quarters(self.quarters() + 1)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Deg0 => "0°",
            Self::Deg90Cw => "90° CW",
            Self::Deg180 => "180°",
            Self::Deg270Cw => "90° CCW",
        }
    }

    /// Output `(width, height)` in pixels after rotation for a given source `(src_w, src_h)`.
    pub const fn dims_for(self, src_w: usize, src_h: usize) -> (usize, usize) {
        match self {
            Self::Deg0 | Self::Deg180 => (src_w, src_h),
            Self::Deg90Cw | Self::Deg270Cw => (src_h, src_w),
        }
    }

    /// Output `(width, height)` in pixels after rotation for default `128×160`.
    pub const fn dims(self) -> (usize, usize) {
        self.dims_for(FB_WIDTH, FB_HEIGHT)
    }

    /// Remap a host arrow-key direction to the matching itel i2163 matrix code.
    pub const fn remap_dpad(self, dir: DpadDir) -> u8 {
        match (self, dir) {
            (Self::Deg0, DpadDir::Up) => key_code::UP,
            (Self::Deg0, DpadDir::Down) => key_code::DOWN,
            (Self::Deg0, DpadDir::Left) => key_code::LEFT,
            (Self::Deg0, DpadDir::Right) => key_code::RIGHT,

            (Self::Deg90Cw, DpadDir::Up) => key_code::LEFT,
            (Self::Deg90Cw, DpadDir::Right) => key_code::UP,
            (Self::Deg90Cw, DpadDir::Down) => key_code::RIGHT,
            (Self::Deg90Cw, DpadDir::Left) => key_code::DOWN,

            (Self::Deg180, DpadDir::Up) => key_code::DOWN,
            (Self::Deg180, DpadDir::Down) => key_code::UP,
            (Self::Deg180, DpadDir::Left) => key_code::RIGHT,
            (Self::Deg180, DpadDir::Right) => key_code::LEFT,

            (Self::Deg270Cw, DpadDir::Up) => key_code::RIGHT,
            (Self::Deg270Cw, DpadDir::Right) => key_code::DOWN,
            (Self::Deg270Cw, DpadDir::Down) => key_code::LEFT,
            (Self::Deg270Cw, DpadDir::Left) => key_code::UP,
        }
    }
}

/// Rotate a `src_w × src_h` RGBA8888 buffer into `dst`, returning `(out_w, out_h)`.
pub fn rotate_rgba_dims(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst: &mut Vec<u8>,
    orientation: Orientation,
) -> (usize, usize) {
    let (out_w, out_h) = orientation.dims_for(src_w, src_h);
    dst.resize(out_w * out_h * 4, 0);

    match orientation {
        Orientation::Deg0 => {
            dst.copy_from_slice(&src[..src_w * src_h * 4]);
        }
        Orientation::Deg90Cw => {
            for y in 0..src_h {
                for x in 0..src_w {
                    let dx = src_h - 1 - y;
                    let dy = x;
                    let si = (y * src_w + x) * 4;
                    let di = (dy * out_w + dx) * 4;
                    dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
        }
        Orientation::Deg180 => {
            for y in 0..src_h {
                for x in 0..src_w {
                    let dx = src_w - 1 - x;
                    let dy = src_h - 1 - y;
                    let si = (y * src_w + x) * 4;
                    let di = (dy * out_w + dx) * 4;
                    dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
        }
        Orientation::Deg270Cw => {
            for y in 0..src_h {
                for x in 0..src_w {
                    let dx = y;
                    let dy = src_w - 1 - x;
                    let si = (y * src_w + x) * 4;
                    let di = (dy * out_w + dx) * 4;
                    dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
        }
    }
    (out_w, out_h)
}

/// Rotate a `FB_WIDTH × FB_HEIGHT` (`128×160`) RGBA8888 buffer into `dst`.
pub fn rotate_rgba(src: &[u8], dst: &mut Vec<u8>, orientation: Orientation) -> (usize, usize) {
    rotate_rgba_dims(src, FB_WIDTH, FB_HEIGHT, dst, orientation)
}

/// D-pad rotation mode (independent override or automatic matching landscape/MADCTL).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KeyRotation {
    Auto,
    Fixed(Orientation),
}

impl KeyRotation {
    pub const fn next(self) -> Self {
        match self {
            Self::Auto => Self::Fixed(Orientation::Deg0),
            Self::Fixed(Orientation::Deg0) => Self::Fixed(Orientation::Deg90Cw),
            Self::Fixed(Orientation::Deg90Cw) => Self::Fixed(Orientation::Deg180),
            Self::Fixed(Orientation::Deg180) => Self::Fixed(Orientation::Deg270Cw),
            Self::Fixed(Orientation::Deg270Cw) => Self::Auto,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Fixed(o) => o.label(),
        }
    }
}

/// Determine the automatic D-pad rotation for the active panel geometry & `MADCTL`.
///
/// - Portrait (`fb_w <= fb_h`): `0°`.
/// - Landscape (`fb_w > fb_h`):
///   - `MADCTL` `MV|MY` (`0xA0`, without `MX`, i.e. `fpdoom --rotate 1`): `90° CW`.
///   - Default / `MADCTL` `MV|MX` (`0x60`, i.e. `fpdoom --rotate 3`): `90° CCW`.
pub const fn auto_dpad_rotation(fb_w: usize, fb_h: usize, madctl: u8) -> Orientation {
    if fb_w <= fb_h {
        Orientation::Deg0
    } else if (madctl & 0xE0) == 0xA0 {
        Orientation::Deg90Cw
    } else {
        Orientation::Deg270Cw
    }
}

/// Compute the effective D-pad orientation from screen rotation, override, and panel state.
pub const fn effective_dpad_orientation(
    screen_rot: Orientation,
    key_rot: KeyRotation,
    fb_w: usize,
    fb_h: usize,
    madctl: u8,
) -> Orientation {
    match key_rot {
        KeyRotation::Auto => screen_rot.compose(auto_dpad_rotation(fb_w, fb_h, madctl)),
        KeyRotation::Fixed(o) => o,
    }
}

/// Keypad input sensitivity mode.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KeySensitivity {
    Normal,
    SlowMenu,
    TapOnly,
}

impl KeySensitivity {
    pub const fn next(self) -> Self {
        match self {
            Self::Normal => Self::SlowMenu,
            Self::SlowMenu => Self::TapOnly,
            Self::TapOnly => Self::Normal,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::SlowMenu => "Slow (Menu)",
            Self::TapOnly => "Tap Only",
        }
    }
}

/// Edge-filtering wrapper translating host key states into SC6531E keypad events.
#[derive(Clone, Debug, Default)]
pub struct KeyFilter {
    prev_down: HashMap<u8, bool>,
    emitted_down: HashMap<u8, bool>,
    last_press: HashMap<u8, Instant>,
}

impl KeyFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Shape one raw host key state into an optional press/release transition.
    ///
    /// Returns `Some(pressed)` when a keypad edge should be emitted. Used both
    /// by the direct `Keypad` helper (`update`) and by the GUI worker bridge so
    /// keyboard and virtual buttons share identical sensitivity semantics.
    pub fn shape_event(
        &mut self,
        code: u8,
        down: bool,
        mode: KeySensitivity,
        now: Instant,
    ) -> Option<bool> {
        let was_down = self.prev_down.get(&code).copied().unwrap_or(false);
        self.prev_down.insert(code, down);

        match mode {
            KeySensitivity::Normal => {
                // Only emit on real transitions (ignores OS auto-repeat events).
                if down != was_down {
                    self.emitted_down.insert(code, down);
                    Some(down)
                } else {
                    None
                }
            }
            KeySensitivity::SlowMenu => {
                if down && !was_down {
                    let allowed = self
                        .last_press
                        .get(&code)
                        .is_none_or(|t| now.duration_since(*t) >= SLOW_MENU_COOLDOWN);
                    if allowed {
                        self.last_press.insert(code, now);
                        self.emitted_down.insert(code, true);
                        Some(true)
                    } else {
                        self.emitted_down.insert(code, false);
                        None
                    }
                } else if !down && was_down {
                    if self.emitted_down.remove(&code).unwrap_or(false) {
                        Some(false)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            KeySensitivity::TapOnly => {
                if down && !was_down {
                    // Single clean press + release edge per physical key-down.
                    Some(true)
                } else {
                    None
                }
            }
        }
    }

    pub fn update(
        &mut self,
        keypad: &mut Keypad,
        code: u8,
        down: bool,
        mode: KeySensitivity,
        now: Instant,
    ) {
        if mode == KeySensitivity::TapOnly {
            if self.shape_event(code, down, mode, now) == Some(true) {
                keypad.set_key(code, true);
                keypad.set_key(code, false);
            }
        } else if let Some(pressed) = self.shape_event(code, down, mode, now) {
            keypad.set_key(code, pressed);
        }
    }

    /// Clear tracked host key edges without touching a `Keypad`.
    pub fn clear(&mut self) {
        self.prev_down.clear();
        self.emitted_down.clear();
        self.last_press.clear();
    }

    /// Release all tracked keys (e.g. when changing rotation or sensitivity).
    pub fn reset(&mut self, keypad: &mut Keypad) {
        self.clear();
        keypad.clear();
    }
}

fn blank_opaque_rgba(w: usize, h: usize) -> Vec<u8> {
    let mut v = vec![0u8; w * h * 4];
    for px in v.chunks_exact_mut(4) {
        px[3] = 0xFF;
    }
    v
}

fn dpad_sc_for_dir(dir: DpadDir) -> u8 {
    match dir {
        DpadDir::Up => sc_code::UP,
        DpadDir::Down => sc_code::DOWN,
        DpadDir::Left => sc_code::LEFT,
        DpadDir::Right => sc_code::RIGHT,
    }
}

fn rotate_dpad_dir(orient: Orientation, dir: DpadDir) -> DpadDir {
    match (orient, dir) {
        (Orientation::Deg0, d) => d,
        (Orientation::Deg90Cw, DpadDir::Up) => DpadDir::Left,
        (Orientation::Deg90Cw, DpadDir::Right) => DpadDir::Up,
        (Orientation::Deg90Cw, DpadDir::Down) => DpadDir::Right,
        (Orientation::Deg90Cw, DpadDir::Left) => DpadDir::Down,
        (Orientation::Deg180, DpadDir::Up) => DpadDir::Down,
        (Orientation::Deg180, DpadDir::Down) => DpadDir::Up,
        (Orientation::Deg180, DpadDir::Left) => DpadDir::Right,
        (Orientation::Deg180, DpadDir::Right) => DpadDir::Left,
        (Orientation::Deg270Cw, DpadDir::Up) => DpadDir::Right,
        (Orientation::Deg270Cw, DpadDir::Right) => DpadDir::Down,
        (Orientation::Deg270Cw, DpadDir::Down) => DpadDir::Left,
        (Orientation::Deg270Cw, DpadDir::Left) => DpadDir::Up,
    }
}

fn sc_code_to_canonical(sc: u8) -> Option<u8> {
    match sc {
        sc_code::LSOFT => Some(key_code::LSOFT),
        sc_code::RSOFT => Some(key_code::RSOFT),
        sc_code::CALL => Some(key_code::DIAL),
        sc_code::UP => Some(key_code::UP),
        sc_code::DOWN => Some(key_code::DOWN),
        sc_code::LEFT => Some(key_code::LEFT),
        sc_code::RIGHT => Some(key_code::RIGHT),
        sc_code::OK => Some(key_code::CENTER),
        sc_code::DIGIT_0 => Some(key_code::DIGIT_0),
        sc_code::DIGIT_1 => Some(key_code::DIGIT_1),
        sc_code::DIGIT_2 => Some(key_code::DIGIT_2),
        sc_code::DIGIT_3 => Some(key_code::DIGIT_3),
        sc_code::DIGIT_4 => Some(key_code::DIGIT_4),
        sc_code::DIGIT_5 => Some(key_code::DIGIT_5),
        sc_code::DIGIT_6 => Some(key_code::DIGIT_6),
        sc_code::DIGIT_7 => Some(key_code::DIGIT_7),
        sc_code::DIGIT_8 => Some(key_code::DIGIT_8),
        sc_code::DIGIT_9 => Some(key_code::DIGIT_9),
        sc_code::STAR => Some(key_code::STAR),
        sc_code::HASH => Some(key_code::HASH),
        _ => None,
    }
}

fn arrow_dir_for_key(key: egui::Key) -> Option<DpadDir> {
    match key {
        egui::Key::ArrowUp => Some(DpadDir::Up),
        egui::Key::ArrowDown => Some(DpadDir::Down),
        egui::Key::ArrowLeft => Some(DpadDir::Left),
        egui::Key::ArrowRight => Some(DpadDir::Right),
        _ => None,
    }
}

/// Resolve the active `(host_key -> (hw_code, optional canonical body highlight))`
/// bindings from a [`KeymapProfile`], preserving D-pad orientation rotation for
/// default arrow bindings and `Backspace -> KEY_POWER` when unbound.
fn active_keyboard_bindings(
    keymap: &KeymapProfile,
    dpad_orient: Orientation,
) -> (Vec<(egui::Key, u8, Option<u8>)>, bool) {
    let mut out = Vec::new();
    let mut claims_backspace = false;
    for (r, row) in keymap.cells.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            let Some(action) = cell else { continue };
            let Some(name) = action.host_key.as_deref() else { continue };
            let Some(key) = keymap_editor::parse_host_key(name) else { continue };
            if key == egui::Key::Backspace {
                claims_backspace = true;
            }
            // Apply automatic / F2 / F4 D-pad rotation when an arrow key is bound
            // to a standard D-pad direction.
            if let Some(dir) = arrow_dir_for_key(key)
                && let Some(sc) = action.sc_code
                && sc == dpad_sc_for_dir(dir)
            {
                let rot_dir = rotate_dpad_dir(dpad_orient, dir);
                let rot_sc = dpad_sc_for_dir(rot_dir);
                if let Some(hw) = keymap.lookup_by_sc_code(rot_sc) {
                    out.push((key, hw, sc_code_to_canonical(rot_sc)));
                    continue;
                }
            }
            let hw = rc(r as u8, c as u8);
            let canonical = action.sc_code.and_then(sc_code_to_canonical);
            out.push((key, hw, canonical));
        }
    }
    (out, claims_backspace)
}

#[allow(dead_code)]
fn keyboard_bindings(dpad_orient: Orientation) -> [(egui::Key, u8); 21] {
    [
        (egui::Key::ArrowUp, dpad_orient.remap_dpad(DpadDir::Up)),
        (egui::Key::ArrowDown, dpad_orient.remap_dpad(DpadDir::Down)),
        (egui::Key::ArrowLeft, dpad_orient.remap_dpad(DpadDir::Left)),
        (egui::Key::ArrowRight, dpad_orient.remap_dpad(DpadDir::Right)),
        (egui::Key::Enter, key_code::CENTER),
        (egui::Key::Z, key_code::LSOFT),
        (egui::Key::X, key_code::RSOFT),
        (egui::Key::C, key_code::DIAL),
        (egui::Key::Backspace, KEY_POWER),
        (egui::Key::Num0, key_code::DIGIT_0),
        (egui::Key::Num1, key_code::DIGIT_1),
        (egui::Key::Num2, key_code::DIGIT_2),
        (egui::Key::Num3, key_code::DIGIT_3),
        (egui::Key::Num4, key_code::DIGIT_4),
        (egui::Key::Num5, key_code::DIGIT_5),
        (egui::Key::Num6, key_code::DIGIT_6),
        (egui::Key::Num7, key_code::DIGIT_7),
        (egui::Key::Num8, key_code::DIGIT_8),
        (egui::Key::Num9, key_code::DIGIT_9),
        (egui::Key::Minus, key_code::STAR),
        (egui::Key::Equals, key_code::HASH),
    ]
}

fn check_readable_file(label: &str, path: &Path) -> Result<(), String> {
    let resolved = expand_tilde_path(path);
    let meta = std::fs::metadata(&resolved)
        .map_err(|e| format!("{label} {} is missing/unreadable: {e}", resolved.display()))?;
    if !meta.is_file() {
        return Err(format!("{label} {} is not a file", resolved.display()));
    }
    std::fs::File::open(&resolved)
        .map(|_| ())
        .map_err(|e| format!("{label} {} is unreadable: {e}", resolved.display()))
}

fn is_valid_extra_slot(name: &str) -> bool {
    let key = name.trim().to_ascii_lowercase();
    if matches!(
        key.as_str(),
        "" | "sd"
            | "sd_image"
            | "sdio"
            | "sdcard"
            | "nv"
            | "psram"
            | "psram_alias"
            | "psram_preset"
            | "preset"
            | "psram_phys"
            | "psram_base"
            | "sram"
            | "flash"
            | "nor"
    ) {
        return true;
    }
    key.strip_prefix("0x")
        .is_some_and(|hex| !hex.is_empty() && u32::from_str_radix(hex, 16).is_ok())
}

fn validate_profile_paths(profile: &Profile) -> Result<(), String> {
    if let Some(spec) = profile.keymap.as_deref()
        && !spec.trim().is_empty()
    {
        KeymapProfile::resolve_spec(spec, profile.chip)
            .map_err(|e| format!("keymap: {e}"))?;
    }
    match profile.mode {
        BootMode::Stage1BareMetal => {
            if profile.sdboot1.is_none() && profile.fpmenu_or_fpdoom.is_none() {
                return Err(
                    "Stage 1 needs sdboot1 or a direct fpmenu/fpdoom payload configured"
                        .to_string(),
                );
            }
            if let Some(p) = &profile.sdboot1 {
                check_readable_file("sdboot1", p)?;
            }
            if let Some(p) = &profile.fpmenu_or_fpdoom {
                check_readable_file("fpmenu/fpdoom", p)?;
            }
            if let Some(p) = &profile.flash_bin {
                check_readable_file("flash_bin", p)?;
            }
        }
        BootMode::Stage2Mocor => {
            match &profile.flash_bin {
                Some(p) => check_readable_file("flash_bin", p)?,
                None => return Err("Stage 2 (MOCOR) needs flash_bin configured".to_string()),
            }
        }
    }
    for (name, path) in &profile.extra_bins {
        if !path.as_os_str().is_empty() {
            if !is_valid_extra_slot(name) {
                return Err(format!(
                    "Unknown extra bin slot '{name}' (use sd, psram, sram, nv, flash, or 0xADDR)"
                ));
            }
            check_readable_file(&format!("extra bin '{name}'"), path)?;
        }
    }
    Ok(())
}

fn set_profile_sd_slot(profile: &mut Profile, path: &Path) {
    if let Some((_, slot_path)) = profile.extra_bins.iter_mut().find(|(name, _)| {
        matches!(
            name.trim().to_ascii_lowercase().as_str(),
            "sd" | "sd_image" | "sdio" | "sdcard"
        )
    }) {
        *slot_path = path.to_path_buf();
    } else {
        profile.extra_bins.push(("sd".to_string(), path.to_path_buf()));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathSlot {
    Sdboot1,
    Fpmenu,
    Flash,
    Extra(usize),
}

struct PendingDialog {
    rx: Receiver<DialogResult>,
    profile: usize,
    slot: PathSlot,
}

enum PendingStart {
    Machine(Machine),
    Request(BootRequest),
}

impl PendingStart {
    fn into_worker_start(self) -> WorkerStart {
        match self {
            Self::Machine(m) => WorkerStart::Machine(m),
            Self::Request(r) => WorkerStart::Request(r),
        }
    }
}

/// Optional CLI boot override (`--bin` / `--flash` / `--load-addr` / `--entry`).
#[derive(Clone, Debug)]
pub struct CliBoot {
    pub profile: Profile,
    pub load_addr: u32,
    pub entry: Option<u32>,
}

/// Startup configuration for the desktop GUI.
pub struct GuiStartup {
    pub store: ProfileStore,
    pub store_path: PathBuf,
    pub cli_override: Option<CliBoot>,
    pub initial_machine: Option<Machine>,
    pub notice: Option<String>,
}

pub struct EmulatorApp {
    // Persistence + profiles
    store: ProfileStore,
    store_path: PathBuf,
    cli_profile: Option<Profile>,
    cli_active: bool,
    notice: Option<String>,

    // Profile editor state
    show_editor: bool,
    draft_store: ProfileStore,
    /// Original index in `self.store.profiles` for each `draft_store.profiles` row.
    editor_store_indices: Vec<Option<usize>>,
    editor_selected: usize,
    editor_error: Option<String>,
    pending_dialog: Option<PendingDialog>,

    // Optional interactive FAT32 SD image editor window
    sd_editor: Option<sd_editor::SdEditor>,

    // Decoupled keymap state + custom keymap editor window
    active_keymap: KeymapProfile,
    active_keymap_spec: Option<String>,
    active_keymap_path: Option<PathBuf>,
    custom_keymaps: Vec<(PathBuf, KeymapProfile)>,
    keymap_editor: Option<keymap_editor::KeymapEditor>,
    raw_key_filter: KeyFilter,
    prev_raw_hw_down: Vec<u8>,

    // Worker bridge
    cli_load_addr: Option<u32>,
    cli_entry: Option<u32>,
    worker_tx: Option<Sender<WorkerCommand>>,
    worker_handle: Option<JoinHandle<()>>,
    shared_frame: Arc<Mutex<FramePacket>>,
    pending_start: Option<PendingStart>,
    pending_reboot: Option<(u64, KeymapProfile, Option<String>, Option<PathBuf>)>,
    last_generation: u64,
    worker_spawn_error: Option<String>,

    // Cached frame / texture
    texture: Option<egui::TextureHandle>,
    texture_dirty: bool,
    src_rgba: Vec<u8>,
    rot_rgba: Vec<u8>,
    frame_fb_w: usize,
    frame_fb_h: usize,
    frame_madctl: u8,
    last_pixel_seq: u64,
    last_frame_dims: (usize, usize),
    last_rotated_orientation: Orientation,
    last_tex_dims: (usize, usize),
    frame_error: Option<String>,
    frame_profile_name: String,
    display_mips: f64,
    display_fps: f64,
    hud_pc: u32,
    hud_key: u8,

    // UI state
    paused: bool,
    orientation: Orientation,
    layout: PanelLayout,
    key_rot: KeyRotation,
    last_dpad_orient: Orientation,
    sensitivity: KeySensitivity,
    key_filter: KeyFilter,
    virtual_down: Vec<u8>,
    body_pressed_now: Vec<u8>,
    overlay: ShellOverlay,
    overlay_error: Option<String>,
    last_focused: bool,
    theme_applied: bool,
}

impl EmulatorApp {
    pub fn new(cpu: Cpu, bus: Sc6531eBus) -> Self {
        Self::with_syst_mode(cpu, bus, true)
    }

    pub fn with_syst_mode(cpu: Cpu, mut bus: Sc6531eBus, realtime_syst: bool) -> Self {
        bus.timer.set_realtime_syst(realtime_syst);
        let machine = Machine::new(cpu, bus, realtime_syst, "Direct");
        let store = ProfileStore::default();
        Self::from_startup(GuiStartup {
            store,
            store_path: profiles_path(),
            cli_override: None,
            initial_machine: Some(machine),
            notice: None,
        })
    }

    pub fn from_startup(startup: GuiStartup) -> Self {
        let GuiStartup {
            mut store,
            store_path,
            cli_override,
            initial_machine,
            notice,
        } = startup;
        store.clamp_active();
        let cli_profile = cli_override.as_ref().map(|c| c.profile.clone());
        let cli_load_addr = cli_override.as_ref().map(|c| c.load_addr);
        let cli_entry = cli_override.as_ref().and_then(|c| c.entry);
        let cli_active = cli_override.is_some();

        let initial_profile = cli_override
            .as_ref()
            .map(|c| &c.profile)
            .or_else(|| store.active_profile());
        let initial_chip = initial_profile
            .map(|p| p.chip)
            .unwrap_or(ChipVariant::Sc6531e);
        let active_keymap_spec = initial_profile.and_then(|p| p.keymap.clone());
        let (active_keymap, active_keymap_path) =
            resolve_active_keymap(active_keymap_spec.as_deref(), initial_chip);
        let custom_keymaps = discover_custom_keymaps();

        let pending_start = if let Some(machine) = initial_machine {
            PendingStart::Machine(machine)
        } else if let Some(cli) = cli_override {
            PendingStart::Request(BootRequest {
                profile: cli.profile,
                load_addr: Some(cli.load_addr),
                entry: cli.entry,
            })
        } else if let Some(profile) = store.active_profile().cloned() {
            PendingStart::Request(BootRequest::from_profile(profile))
        } else {
            PendingStart::Request(BootRequest::from_profile(Profile::default_stage2()))
        };

        let draft_store = store.clone();
        let editor_store_indices = (0..store.profiles.len()).map(Some).collect();
        let editor_selected = store.active;
        Self {
            store,
            store_path,
            cli_profile,
            cli_active,
            notice,
            show_editor: false,
            draft_store,
            editor_store_indices,
            editor_selected,
            editor_error: None,
            pending_dialog: None,
            sd_editor: None,
            active_keymap,
            active_keymap_spec,
            active_keymap_path,
            custom_keymaps,
            keymap_editor: None,
            raw_key_filter: KeyFilter::new(),
            prev_raw_hw_down: Vec::new(),
            cli_load_addr,
            cli_entry,
            worker_tx: None,
            worker_handle: None,
            shared_frame: Arc::new(Mutex::new(FramePacket::default())),
            pending_start: Some(pending_start),
            pending_reboot: None,
            last_generation: 0,
            worker_spawn_error: None,
            texture: None,
            texture_dirty: true,
            src_rgba: blank_opaque_rgba(FB_WIDTH, FB_HEIGHT),
            rot_rgba: blank_opaque_rgba(FB_WIDTH, FB_HEIGHT),
            last_pixel_seq: u64::MAX,
            last_frame_dims: (FB_WIDTH, FB_HEIGHT),
            last_rotated_orientation: Orientation::Deg0,
            last_tex_dims: (FB_WIDTH, FB_HEIGHT),
            frame_fb_w: FB_WIDTH,
            frame_fb_h: FB_HEIGHT,
            frame_madctl: 0,
            frame_error: None,
            frame_profile_name: String::new(),
            display_mips: 0.0,
            display_fps: 0.0,
            hud_pc: 0,
            hud_key: 0x08,
            paused: false,
            orientation: Orientation::Deg0,
            layout: PanelLayout::Auto,
            key_rot: KeyRotation::Auto,
            last_dpad_orient: Orientation::Deg0,
            sensitivity: KeySensitivity::Normal,
            key_filter: KeyFilter::new(),
            virtual_down: Vec::new(),
            body_pressed_now: Vec::new(),
            overlay: ShellOverlay::new(),
            overlay_error: None,
            last_focused: true,
            theme_applied: false,
        }
    }

    fn ensure_worker(&mut self, ctx: &egui::Context) {
        if self.worker_tx.is_some()
            || self.worker_handle.is_some()
            || self.worker_spawn_error.is_some()
        {
            return;
        }
        let Some(start) = self.pending_start.take() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        match spawn_worker(
            ctx.clone(),
            rx,
            self.shared_frame.clone(),
            start.into_worker_start(),
        ) {
            Ok(handle) => {
                self.worker_tx = Some(tx);
                self.worker_handle = Some(handle);
            }
            Err(e) => {
                self.worker_spawn_error = Some(format!("Failed to spawn emulation worker: {e}"));
            }
        }
    }

    fn send_cmd(&self, cmd: WorkerCommand) {
        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(cmd);
        }
    }

    fn save_store(&mut self) {
        self.store.clamp_active();
        if let Err(e) = self.store.save(&self.store_path) {
            self.notice = Some(format!("Could not save profiles: {e}"));
        }
    }

    fn active_display_name(&self) -> String {
        if self.cli_active
            && let Some(p) = &self.cli_profile
        {
            return p.name.clone();
        }
        self.store
            .active_profile()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "(no profile)".to_string())
    }

    fn current_show_body(&self) -> bool {
        if self.cli_active {
            return self
                .cli_profile
                .as_ref()
                .is_some_and(|p| p.show_body);
        }
        self.store
            .active_profile()
            .is_some_and(|p| p.show_body)
    }

    fn switch_profile(&mut self, idx: usize) {
        if idx >= self.store.profiles.len() {
            return;
        }
        if !self.cli_active && self.store.active == idx {
            return;
        }
        self.cli_active = false;
        self.store.active = idx;
        self.save_store();
        if let Some(profile) = self.store.profiles.get(idx).cloned() {
            self.reboot_with(profile);
        }
    }

    fn toggle_show_body(&mut self) {
        let new_show = !self.current_show_body();
        if self.cli_active {
            let mut cli_mode = None;
            if let Some(cli) = &mut self.cli_profile {
                cli.show_body = new_show;
                cli_mode = Some(cli.mode);
            }
            // Persist the toggle to the saved profile with the same boot mode
            // that supplied the CLI override's initial state (prefer active).
            let match_idx = cli_mode.and_then(|mode| {
                if self
                    .store
                    .profiles
                    .get(self.store.active)
                    .is_some_and(|p| p.mode == mode)
                {
                    Some(self.store.active)
                } else {
                    self.store.profiles.iter().position(|p| p.mode == mode)
                }
            });
            if let Some(idx) = match_idx
                && let Some(profile) = self.store.profiles.get_mut(idx)
            {
                profile.show_body = new_show;
                self.save_store();
            }
        } else {
            let idx = self.store.active.min(self.store.profiles.len().saturating_sub(1));
            if let Some(p) = self.store.profiles.get_mut(idx) {
                p.show_body = new_show;
                self.save_store();
            }
        }
    }

    fn toggle_pause(&mut self) {
        self.paused = !self.paused;
        self.send_cmd(WorkerCommand::SetPaused(self.paused));
    }

    fn release_all_inputs(&mut self) {
        for &code in BODY_KEY_CODES {
            self.send_cmd(WorkerCommand::KeyEvent {
                code,
                pressed: false,
            });
        }
        for &hw_code in &self.prev_raw_hw_down {
            self.send_cmd(WorkerCommand::RawKeyEvent {
                hw_code,
                pressed: false,
            });
        }
        self.key_filter.clear();
        self.raw_key_filter.clear();
        self.prev_raw_hw_down.clear();
        self.virtual_down.clear();
    }

    fn shutdown_worker(&mut self) {
        if let Some(tx) = self.worker_tx.take() {
            let _ = tx.send(WorkerCommand::Shutdown);
        }
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }

    fn apply_keymap_live(
        &mut self,
        keymap: KeymapProfile,
        spec: Option<String>,
        path: Option<PathBuf>,
    ) {
        self.release_all_inputs();
        self.active_keymap = keymap.clone();
        self.active_keymap_spec = spec.clone();
        self.active_keymap_path = path;
        if self.cli_active {
            if let Some(p) = &mut self.cli_profile {
                p.keymap = spec;
            }
        } else if let Some(p) = self.store.profiles.get_mut(self.store.active) {
            p.keymap = spec;
            if let Err(err) = self.store.save(&self.store_path) {
                self.notice = Some(format!("Keymap switched live, but failed to save profiles.toml: {err}"));
            }
        }
        self.send_cmd(WorkerCommand::SetKeymap(keymap));
    }

    fn open_keymap_editor(&mut self) {
        if self.keymap_editor.is_none() {
            self.keymap_editor = Some(keymap_editor::KeymapEditor::new(
                self.active_keymap.clone(),
                self.active_keymap_path.clone(),
            ));
        }
    }

    fn refresh_custom_keymaps(&mut self) {
        self.custom_keymaps = discover_custom_keymaps();
    }

    fn current_chip(&self) -> ChipVariant {
        if self.cli_active
            && let Some(p) = &self.cli_profile
        {
            return p.chip;
        }
        self.store
            .active_profile()
            .map(|p| p.chip)
            .unwrap_or(ChipVariant::Sc6531e)
    }

    fn reboot_with_request(&mut self, req: BootRequest) {
        self.release_all_inputs();
        self.body_pressed_now.clear();
        self.overlay_error = None;
        let (km, km_path) =
            resolve_active_keymap(req.profile.keymap.as_deref(), req.profile.chip);
        self.pending_reboot = Some((
            self.last_generation,
            km,
            req.profile.keymap.clone(),
            km_path,
        ));
        self.send_cmd(WorkerCommand::RebootRequest(req));
        // Re-apply the toolbar panel layout override to the fresh bus.
        if self.layout != PanelLayout::Auto {
            self.send_cmd(WorkerCommand::SetPanelLayout(self.layout));
        }
    }

    fn reboot_with(&mut self, profile: Profile) {
        self.reboot_with_request(BootRequest::from_profile(profile));
    }

    fn reboot_active(&mut self) {
        if self.cli_active {
            if let Some(profile) = self.cli_profile.clone() {
                let req = BootRequest {
                    profile,
                    load_addr: self.cli_load_addr,
                    entry: self.cli_entry,
                };
                self.reboot_with_request(req);
                return;
            }
        }
        if let Some(profile) = self.store.active_profile().cloned() {
            self.reboot_with(profile);
        }
    }

    fn cycle_orientation(&mut self) {
        self.orientation = self.orientation.next();
        self.release_all_inputs();
    }

    fn cycle_layout(&mut self) {
        self.layout = self.layout.next();
        self.send_cmd(WorkerCommand::SetPanelLayout(self.layout));
    }

    fn cycle_key_rot(&mut self) {
        self.key_rot = self.key_rot.next();
        self.release_all_inputs();
    }

    fn cycle_sensitivity(&mut self) {
        self.sensitivity = self.sensitivity.next();
        self.release_all_inputs();
    }

    fn open_profile_editor(&mut self) {
        self.draft_store = self.store.clone();
        self.editor_store_indices = (0..self.store.profiles.len()).map(Some).collect();
        self.editor_selected = self
            .store
            .active
            .min(self.draft_store.profiles.len().saturating_sub(1));
        self.editor_error = None;
        self.show_editor = true;
    }

    fn open_sd_editor(&mut self) {
        if self.sd_editor.is_none() {
            self.sd_editor = Some(sd_editor::SdEditor::new());
        }
    }

    fn attach_sd_to_profile(&mut self, path: &Path) -> Result<String, String> {
        if self.show_editor {
            let idx = self
                .editor_selected
                .min(self.draft_store.profiles.len().saturating_sub(1));
            let Some(draft) = self.draft_store.profiles.get_mut(idx) else {
                return Err("No profile selected in the profile editor".to_string());
            };
            set_profile_sd_slot(draft, path);
            let name = draft.name.clone();
            let orig_idx = self.editor_store_indices.get(idx).copied().flatten();
            if orig_idx == Some(self.store.active)
                && let Some(store_idx) = orig_idx
                && let Some(saved) = self.store.profiles.get_mut(store_idx)
            {
                set_profile_sd_slot(saved, path);
                if let Err(err) = self.store.save(&self.store_path) {
                    return Err(format!(
                        "updated profile '{name}' in the editor, but could not save profiles.toml: {err}"
                    ));
                }
                Ok(format!("attached to active profile '{name}' (sd slot)"))
            } else {
                Ok(format!(
                    "attached to profile '{name}' (sd slot; click Save in Edit Profiles & Paths to persist)"
                ))
            }
        } else if self.cli_active
            && let Some(cli_profile) = self.cli_profile.as_mut()
        {
            set_profile_sd_slot(cli_profile, path);
            let name = cli_profile.name.clone();
            Ok(format!("attached to running CLI profile '{name}' (sd slot)"))
        } else {
            if self.store.profiles.is_empty() {
                return Err("No profile is available to attach the SD image".to_string());
            }
            let idx = self.store.active.min(self.store.profiles.len() - 1);
            let name = {
                let profile = &mut self.store.profiles[idx];
                set_profile_sd_slot(profile, path);
                profile.name.clone()
            };
            self.store.save(&self.store_path).map_err(|err| {
                format!("could not save profiles.toml after updating '{name}': {err}")
            })?;
            Ok(format!("attached to active profile '{name}' (sd slot)"))
        }
    }

    fn show_keymap_editor(&mut self, ctx: &egui::Context) {
        let Some(mut editor) = self.keymap_editor.take() else {
            return;
        };
        let result = editor.show(ctx, self.hud_key);
        if result.refresh_custom_list {
            self.refresh_custom_keymaps();
        }
        if let Some((km, path)) = result.apply_live {
            let spec = path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned());
            self.apply_keymap_live(km, spec, path);
        } else if let Some(deleted) = result.deleted_path
            && self.active_keymap_path.as_deref() == Some(deleted.as_path())
        {
            let chip = self.current_chip();
            self.apply_keymap_live(KeymapProfile::default_for_chip(chip), None, None);
        }
        if !result.close {
            self.keymap_editor = Some(editor);
        }
    }

    fn show_sd_editor(&mut self, ctx: &egui::Context) {
        let Some(mut editor) = self.sd_editor.take() else {
            return;
        };
        let result = editor.show(ctx);
        if let Some(path) = result.attach_path {
            match self.attach_sd_to_profile(&path) {
                Ok(msg) => editor.set_success(format!(
                    "Packaged FAT32 image {} and {msg}.",
                    path.display()
                )),
                Err(err) => editor.set_error(format!(
                    "Packaged FAT32 image {} but could not attach it: {err}",
                    path.display()
                )),
            }
        }
        if !result.close {
            self.sd_editor = Some(editor);
        }
    }

    fn start_dialog(&mut self, ctx: &egui::Context, profile_idx: usize, slot: PathSlot) {
        if self.pending_dialog.is_some() {
            self.editor_error = Some("A file dialog is already open".to_string());
            return;
        }
        let start_path = match self.draft_store.profiles.get(profile_idx) {
            Some(p) => match slot {
                PathSlot::Sdboot1 => p.sdboot1.clone(),
                PathSlot::Fpmenu => p.fpmenu_or_fpdoom.clone(),
                PathSlot::Flash => p.flash_bin.clone(),
                PathSlot::Extra(i) => p.extra_bins.get(i).map(|(_, path)| path.clone()),
            },
            None => None,
        };
        let start_dir =
            start_path.and_then(|p| expand_tilde_path(&p).parent().map(Path::to_path_buf));
        let rx = dialogs::pick_bin_file_async(ctx.clone(), start_dir);
        self.pending_dialog = Some(PendingDialog {
            rx,
            profile: profile_idx,
            slot,
        });
    }

    fn poll_dialog(&mut self, ctx: &egui::Context) {
        let outcome = if let Some(pending) = &self.pending_dialog {
            match pending.rx.try_recv() {
                Ok(res) => Some(Ok(res)),
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(80));
                    None
                }
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
            }
        } else {
            None
        };
        match outcome {
            Some(Ok(res)) => {
                let Some(pending) = self.pending_dialog.take() else {
                    return;
                };
                if let Some(err) = res.error {
                    self.editor_error = Some(err);
                } else if let Some(path) = res.path {
                    self.editor_error = None;
                    if let Some(profile) = self.draft_store.profiles.get_mut(pending.profile) {
                        match pending.slot {
                            PathSlot::Sdboot1 => profile.sdboot1 = Some(path),
                            PathSlot::Fpmenu => profile.fpmenu_or_fpdoom = Some(path),
                            PathSlot::Flash => profile.flash_bin = Some(path),
                            PathSlot::Extra(i) => {
                                if let Some((_, slot_path)) = profile.extra_bins.get_mut(i) {
                                    *slot_path = path;
                                }
                            }
                        }
                    }
                }
            }
            Some(Err(())) => {
                self.pending_dialog = None;
                self.editor_error = Some("File dialog thread ended unexpectedly".to_string());
            }
            None => {}
        }
    }

    fn persist_draft(&mut self, set_selected_active: bool) -> bool {
        let mut candidate = self.draft_store.clone();
        for p in &mut candidate.profiles {
            if let Some(path) = &mut p.sdboot1 {
                let t = path.to_string_lossy().trim().to_string();
                *path = PathBuf::from(t);
            }
            if let Some(path) = &mut p.fpmenu_or_fpdoom {
                let t = path.to_string_lossy().trim().to_string();
                *path = PathBuf::from(t);
            }
            if let Some(path) = &mut p.flash_bin {
                let t = path.to_string_lossy().trim().to_string();
                *path = PathBuf::from(t);
            }
            for (name, path) in &mut p.extra_bins {
                *name = name.trim().to_string();
                let t = path.to_string_lossy().trim().to_string();
                *path = PathBuf::from(t);
            }
        }
        candidate.clamp_active();
        if set_selected_active {
            if candidate.profiles.is_empty() {
                self.editor_error = Some("At least one profile is required".to_string());
                return false;
            }
            candidate.active = self.editor_selected.min(candidate.profiles.len() - 1);
        }
        match candidate.save(&self.store_path) {
            Ok(()) => {
                self.draft_store = candidate.clone();
                self.store = candidate;
                self.store.clamp_active();
                self.editor_store_indices = (0..self.store.profiles.len()).map(Some).collect();
                self.editor_error = None;
                self.notice = None;
                true
            }
            Err(e) => {
                self.editor_error = Some(format!("Failed to save profiles: {e}"));
                false
            }
        }
    }

    fn consume_frame(&mut self) {
        let (
            generation,
            pixel_seq,
            fb_w,
            fb_h,
            madctl,
            mips,
            fps,
            pc,
            key_code_now,
            error,
            profile_name,
            pixels,
        ) = {
            let g = self.shared_frame.lock().unwrap_or_else(|e| e.into_inner());
            let valid = g.fb_w > 0 && g.fb_h > 0 && g.pixels.len() == g.fb_w * g.fb_h * 4;
            let pixels = if g.pixel_seq != self.last_pixel_seq && valid {
                Some(g.pixels.clone())
            } else {
                None
            };
            (
                g.generation,
                g.pixel_seq,
                g.fb_w,
                g.fb_h,
                g.madctl,
                g.mips,
                g.fps,
                g.pc,
                g.key_code,
                g.error.clone(),
                g.profile_name.clone(),
                pixels,
            )
        };

        if generation != self.last_generation {
            self.last_generation = generation;
            if let Some((base_gen, km, spec, path)) = self.pending_reboot.take()
                && generation != base_gen
            {
                self.active_keymap = km;
                self.active_keymap_spec = spec;
                self.active_keymap_path = path;
                self.paused = false;
                self.last_dpad_orient = Orientation::Deg0;
            }
        } else if error.is_some()
            && self.pending_reboot.is_some()
        {
            // Reboot failed: keep running VM's active keymap/pause/orientation untouched.
            self.pending_reboot = None;
        }

        if let Some(pixels) = pixels {
            self.src_rgba = pixels;
            self.last_pixel_seq = pixel_seq;
            let valid = fb_w > 0 && fb_h > 0 && self.src_rgba.len() == fb_w * fb_h * 4;
            if valid {
                self.last_frame_dims = (fb_w, fb_h);
                self.texture_dirty = true;
            }
        }
        if fb_w > 0 && fb_h > 0 {
            self.frame_fb_w = fb_w;
            self.frame_fb_h = fb_h;
        }
        self.frame_madctl = madctl;
        self.display_mips = mips;
        self.display_fps = fps;
        self.hud_pc = pc;
        self.hud_key = key_code_now;
        self.frame_error = error;
        self.frame_profile_name = profile_name;
        if self.frame_error.is_none()
            && self.worker_handle.as_ref().is_some_and(|h| h.is_finished())
        {
            self.frame_error = Some("Emulation worker thread stopped unexpectedly".to_string());
        }
    }

    fn refresh_texture(&mut self, ctx: &egui::Context) -> egui::TextureId {
        let (src_w, src_h) = self.last_frame_dims;
        let need_src_fix = src_w == 0
            || src_h == 0
            || self.src_rgba.len() != src_w * src_h * 4;
        if need_src_fix {
            self.src_rgba = blank_opaque_rgba(FB_WIDTH, FB_HEIGHT);
            self.last_frame_dims = (FB_WIDTH, FB_HEIGHT);
            self.texture_dirty = true;
        }
        let (src_w, src_h) = self.last_frame_dims;
        let need_upload = self.texture.is_none()
            || self.texture_dirty
            || self.last_rotated_orientation != self.orientation;
        if need_upload {
            let (out_w, out_h) = rotate_rgba_dims(
                &self.src_rgba,
                src_w,
                src_h,
                &mut self.rot_rgba,
                self.orientation,
            );
            let img = egui::ColorImage::from_rgba_unmultiplied(
                [out_w, out_h],
                &self.rot_rgba[..out_w * out_h * 4],
            );
            self.last_tex_dims = (out_w, out_h);
            self.last_rotated_orientation = self.orientation;
            self.texture_dirty = false;
            if let Some(tex) = &mut self.texture {
                tex.set(img, egui::TextureOptions::NEAREST);
            } else {
                self.texture = Some(ctx.load_texture(
                    "gc9106_fb",
                    img,
                    egui::TextureOptions::NEAREST,
                ));
            }
        }
        self.texture
            .as_ref()
            .map(|t| t.id())
            .expect("texture initialized above")
    }

    fn poll_input(
        &mut self,
        keyboard_raw_down: &[u8],
        power_down: bool,
        virtual_now: &[u8],
    ) {
        let now = Instant::now();
        let mode = self.sensitivity;

        // 1. Unified matrix key state: merge physical keyboard raw codes with
        // mapped virtual body buttons so releasing one source never prematurely
        // releases a matrix coordinate still held by the other.
        let mut combined_raw_down: Vec<u8> = keyboard_raw_down.to_vec();
        for &code in virtual_now {
            if code == KEY_POWER {
                continue;
            }
            let hw = if crate::config::canonical_to_sc_code(code).is_some() {
                match self.active_keymap.map_canonical_key(code) {
                    Some(mapped) => mapped,
                    None => continue,
                }
            } else {
                crate::periph::keypad::map_key_for_chip(self.current_chip(), code)
            };
            if !combined_raw_down.contains(&hw) {
                combined_raw_down.push(hw);
            }
        }

        let mut all_raw_codes: Vec<u8> = self.prev_raw_hw_down.clone();
        for &hw in &combined_raw_down {
            if !all_raw_codes.contains(&hw) {
                all_raw_codes.push(hw);
            }
        }
        let mut next_raw_down = Vec::new();
        for &hw_code in &all_raw_codes {
            let down = combined_raw_down.contains(&hw_code);
            if down {
                next_raw_down.push(hw_code);
            }
            if let Some(pressed) = self.raw_key_filter.shape_event(hw_code, down, mode, now) {
                if mode == KeySensitivity::TapOnly && pressed {
                    self.send_cmd(WorkerCommand::RawKeyEvent {
                        hw_code,
                        pressed: true,
                    });
                    self.send_cmd(WorkerCommand::RawKeyEvent {
                        hw_code,
                        pressed: false,
                    });
                } else {
                    self.send_cmd(WorkerCommand::RawKeyEvent { hw_code, pressed });
                }
            }
        }
        self.prev_raw_hw_down = next_raw_down;

        // 2. Power key (routed separately to PMIC PBINT on the worker).
        let pwr_held = power_down || virtual_now.contains(&KEY_POWER);
        if let Some(pressed) = self.key_filter.shape_event(KEY_POWER, pwr_held, mode, now) {
            if mode == KeySensitivity::TapOnly && pressed {
                self.send_cmd(WorkerCommand::KeyEvent {
                    code: KEY_POWER,
                    pressed: true,
                });
                self.send_cmd(WorkerCommand::KeyEvent {
                    code: KEY_POWER,
                    pressed: false,
                });
            } else {
                self.send_cmd(WorkerCommand::KeyEvent {
                    code: KEY_POWER,
                    pressed,
                });
            }
        }
    }

    fn show_profile_editor(&mut self, ctx: &egui::Context) {
        if !self.show_editor {
            return;
        }
        let mut open = self.show_editor;
        let mut close_window = false;
        let mut selected = self
            .editor_selected
            .min(self.draft_store.profiles.len().saturating_sub(1));
        let mut action_save = false;
        let mut action_save_reboot = false;
        let mut open_sd_editor = false;
        let mut dialog_request: Option<(usize, PathSlot)> = None;
        let mut remove_extra: Option<(usize, usize)> = None;
        let config_display = self.store_path.display().to_string();
        let overlay_hint = assets_dir().join("itel_it2163_shell.png");
        let dialog_open = self.pending_dialog.is_some();
        let editor_error = self.editor_error.clone();
        let frame_error = self.frame_error.clone();
        let notice = self.notice.clone();
        let custom_keymaps_snapshot = self.custom_keymaps.clone();
        let has_banner = dialog_open
            || editor_error.is_some()
            || frame_error.is_some()
            || notice.is_some();

        egui::Window::new("Edit Profiles & Paths")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([820.0, 620.0])
            .min_size([720.0, 500.0])
            .show(ctx, |ui| {
                let draft = &mut self.draft_store;
                if draft.profiles.is_empty() {
                    draft.profiles.push(Profile::default_stage1());
                }
                selected = selected.min(draft.profiles.len() - 1);

                let footer_h = if has_banner { 168.0 } else { 108.0 };
                let footer_gap = 8.0;
                let body_h =
                    (ui.available_height() - footer_h - footer_gap).max(180.0);

                ui.horizontal_top(|ui| {
                    // Left sidebar: profile list with compact S1/S2 badges and
                    // grouped Add/Duplicate plus a separate danger Delete.
                    ui.vertical(|ui| {
                        ui.set_width(184.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new("PROFILES")
                                    .size(11.0)
                                    .color(theme::MUTED)
                                    .strong(),
                            )
                            .selectable(false),
                        );
                        let list_h = (body_h - 154.0).max(64.0);
                        egui::ScrollArea::vertical()
                            .id_source("profile_editor_sidebar")
                            .max_height(list_h)
                            .min_scrolled_height(list_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 4.0;
                                for (idx, p) in draft.profiles.iter().enumerate() {
                                    if profile_list_row(
                                        ui,
                                        &p.name,
                                        p.mode,
                                        idx == selected,
                                    ) {
                                        selected = idx;
                                    }
                                }
                            });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!dialog_open, egui::Button::new("Add"))
                                .clicked()
                            {
                                let mut p = Profile::default_stage2();
                                p.name = format!("New Profile {}", draft.profiles.len() + 1);
                                draft.profiles.push(p);
                                self.editor_store_indices.push(None);
                                selected = draft.profiles.len() - 1;
                            }
                            if ui
                                .add_enabled(!dialog_open, egui::Button::new("Duplicate"))
                                .clicked()
                                && let Some(src) = draft.profiles.get(selected).cloned()
                            {
                                let mut copy = src;
                                copy.name = format!("{} Copy", copy.name);
                                draft.profiles.push(copy);
                                self.editor_store_indices.push(None);
                                selected = draft.profiles.len() - 1;
                            }
                        });
                        ui.add_space(2.0);
                        let can_delete = draft.profiles.len() > 1 && !dialog_open;
                        let delete_clicked = ui
                            .add_enabled_ui(can_delete, |ui| {
                                theme::danger_button(ui, "Delete")
                            })
                            .inner
                            .clicked();
                        if delete_clicked {
                            delete_profile_at(draft, selected);
                            if selected < self.editor_store_indices.len() {
                                self.editor_store_indices.remove(selected);
                            }
                            selected = selected.min(draft.profiles.len() - 1);
                        }
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Click a profile to select it.\nRename with the Name field.",
                                )
                                .small()
                                .color(theme::MUTED),
                            )
                            .wrap(true)
                            .selectable(false),
                        );
                    });

                    // Hairline column divider.
                    let (divider, _) =
                        ui.allocate_exact_size(Vec2::new(1.0, body_h), Sense::hover());
                    ui.painter().vline(
                        divider.center().x,
                        divider.y_range(),
                        Stroke::new(1.0_f32, theme::BORDER),
                    );
                    ui.add_space(4.0);

                    // Right pane: separately scrollable cards.
                    let right_w = ui.available_width().max(240.0);
                    ui.vertical(|ui| {
                        ui.set_width(right_w);
                        egui::ScrollArea::vertical()
                            .id_source("profile_editor_scroll")
                            .max_height(body_h)
                            .min_scrolled_height(body_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                let selected_now = selected;
                                if let Some(profile) =
                                    draft.profiles.get_mut(selected_now)
                                {
                                    theme::section_card(ui, "Profile", |ui| {
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new("Name")
                                                        .color(theme::MUTED),
                                                )
                                                .selectable(false),
                                            );
                                            let field_w = ui.available_width().max(120.0);
                                            let resp = ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut profile.name,
                                                )
                                                .desired_width(field_w)
                                                .hint_text("Profile name"),
                                            );
                                            if !profile.name.is_empty() {
                                                let _ = resp.on_hover_text(&profile.name);
                                            }
                                        });
                                        ui.add_space(2.0);
                                        ui.horizontal_wrapped(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new("Boot mode")
                                                        .color(theme::MUTED),
                                                )
                                                .selectable(false),
                                            );
                                            if theme::pill_toggle(
                                                ui,
                                                "Stage 1 · Bare Metal",
                                                profile.mode == BootMode::Stage1BareMetal,
                                            )
                                            .clicked()
                                            {
                                                profile.mode = BootMode::Stage1BareMetal;
                                            }
                                            if theme::pill_toggle(
                                                ui,
                                                "Stage 2 · MOCOR",
                                                profile.mode == BootMode::Stage2Mocor,
                                            )
                                            .clicked()
                                            {
                                                profile.mode = BootMode::Stage2Mocor;
                                            }
                                        });
                                    });

                                    ui.add_space(8.0);
                                    theme::section_card(
                                        ui,
                                        "Binary Paths (read-only)",
                                        |ui| {
                                            if opt_path_row(
                                                ui,
                                                "sdboot1",
                                                &mut profile.sdboot1,
                                            ) {
                                                dialog_request =
                                                    Some((selected_now, PathSlot::Sdboot1));
                                            }
                                            ui.add_space(2.0);
                                            if opt_path_row(
                                                ui,
                                                "fpmenu / fpdoom",
                                                &mut profile.fpmenu_or_fpdoom,
                                            ) {
                                                dialog_request =
                                                    Some((selected_now, PathSlot::Fpmenu));
                                            }
                                            ui.add_space(2.0);
                                            if opt_path_row(
                                                ui,
                                                "flash_bin",
                                                &mut profile.flash_bin,
                                            ) {
                                                dialog_request =
                                                    Some((selected_now, PathSlot::Flash));
                                            }
                                        },
                                    );

                                    ui.add_space(8.0);
                                    theme::section_card(ui, "Extra Bins", |ui| {
                                        ui.horizontal(|ui| {
                                            if ui
                                                .add_enabled(
                                                    !dialog_open,
                                                    egui::Button::new("+ Add Extra Bin"),
                                                )
                                                .clicked()
                                            {
                                                profile.extra_bins.push((
                                                    "psram".to_string(),
                                                    PathBuf::new(),
                                                ));
                                            }
                                            ui.with_layout(
                                                Layout::right_to_left(
                                                    egui::Align::Center,
                                                ),
                                                |ui| {
                                                    if ui
                                                        .add_enabled(
                                                            !dialog_open,
                                                            egui::Button::new(
                                                                "SD Image Editor…",
                                                            ),
                                                        )
                                                        .on_hover_text(
                                                            "Create/edit a FAT32 SD image and attach it as extra bin slot sd",
                                                        )
                                                        .clicked()
                                                    {
                                                        open_sd_editor = true;
                                                    }
                                                },
                                            );
                                        });
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(
                                                    "Valid slots: sd, psram, sram, nv, flash, or hex 0xADDR",
                                                )
                                                .small()
                                                .color(theme::MUTED),
                                            )
                                            .wrap(true)
                                            .selectable(false),
                                        );
                                        if profile.extra_bins.is_empty() {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(
                                                        "No extra bins configured.",
                                                    )
                                                    .small()
                                                    .color(theme::MUTED),
                                                )
                                                .selectable(false),
                                            );
                                        }
                                        for (i, (slot_name, slot_path)) in
                                            profile.extra_bins.iter_mut().enumerate()
                                        {
                                            ui.add_space(4.0);
                                            let (browse, remove) =
                                                extra_bin_row(ui, slot_name, slot_path);
                                            if browse {
                                                dialog_request = Some((
                                                    selected_now,
                                                    PathSlot::Extra(i),
                                                ));
                                            }
                                            if remove && !dialog_open {
                                                remove_extra = Some((selected_now, i));
                                            }
                                        }
                                    });

                                    ui.add_space(8.0);
                                    theme::section_card(ui, "Options", |ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(10.0, 8.0);
                                        ui.horizontal(|ui| {
                                            ui.checkbox(
                                                &mut profile.realtime_syst,
                                                "Realtime SYST (wall-clock 1 kHz)",
                                            );
                                            ui.add_space(12.0);
                                            ui.checkbox(&mut profile.show_body, "Show phone body");
                                        });
                                        ui.separator();
                                        egui::Grid::new("profile_options_grid")
                                            .num_columns(2)
                                            .spacing([14.0, 8.0])
                                            .show(ui, |ui| {
                                                ui.label(RichText::new("Chip").color(theme::MUTED));
                                                ui.horizontal(|ui| {
                                                    ui.radio_value(
                                                        &mut profile.chip,
                                                        ChipVariant::Sc6531e,
                                                        "SC6531E",
                                                    );
                                                    ui.radio_value(
                                                        &mut profile.chip,
                                                        ChipVariant::Sc6531ba,
                                                        "SC6531BA / DA",
                                                    );
                                                });
                                                ui.end_row();

                                                ui.label(RichText::new("Keymap").color(theme::MUTED));
                                                let selected_text = profile
                                                    .keymap
                                                    .as_deref()
                                                    .and_then(|spec| {
                                                        KeymapProfile::by_preset_name(spec)
                                                            .map(|p| p.name)
                                                            .or_else(|| {
                                                                Path::new(spec)
                                                                    .file_stem()
                                                                    .map(|s| s.to_string_lossy().into_owned())
                                                            })
                                                    })
                                                    .unwrap_or_else(|| "Auto (chip default)".to_string());
                                                egui::ComboBox::from_id_source("profile_keymap_select")
                                                    .selected_text(selected_text)
                                                    .width(230.0)
                                                    .show_ui(ui, |ui| {
                                                        if ui
                                                            .selectable_label(
                                                                profile.keymap.is_none(),
                                                                "Auto (chip default)",
                                                            )
                                                            .clicked()
                                                        {
                                                            profile.keymap = None;
                                                        }
                                                        ui.separator();
                                                        for (id, preset) in KeymapProfile::built_in_presets() {
                                                            let sel = profile
                                                                .keymap
                                                                .as_deref()
                                                                .is_some_and(|s| s.eq_ignore_ascii_case(id));
                                                            if ui
                                                                .selectable_label(sel, &preset.name)
                                                                .clicked()
                                                            {
                                                                profile.keymap = Some(id.to_string());
                                                            }
                                                        }
                                                        if !custom_keymaps_snapshot.is_empty() {
                                                            ui.separator();
                                                            for (path, km) in &custom_keymaps_snapshot {
                                                                let ps = path.to_string_lossy().into_owned();
                                                                let sel = profile.keymap.as_deref() == Some(ps.as_str());
                                                                if ui.selectable_label(sel, &km.name).clicked() {
                                                                    profile.keymap = Some(ps);
                                                                }
                                                            }
                                                        }
                                                    });
                                                ui.end_row();
                                            });
                                    });
                                }
                            });
                    });
                });

                if let Some((prof_idx, extra_idx)) = remove_extra
                    && let Some(p) = draft.profiles.get_mut(prof_idx)
                    && extra_idx < p.extra_bins.len()
                {
                    p.extra_bins.remove(extra_idx);
                }

                // Fixed footer outside the scrolling detail pane.
                ui.add_space(footer_gap);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), footer_h),
                    Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.separator();
                        let _ = ui
                            .add(
                                egui::Label::new(
                                    RichText::new(format!("Config file: {config_display}"))
                                        .small()
                                        .color(theme::MUTED),
                                )
                                .truncate(true)
                                .selectable(false),
                            )
                            .on_hover_text(config_display.clone());
                        let overlay_text = format!(
                            "Optional shell PNG overlay: {}",
                            overlay_hint.display()
                        );
                        let _ = ui
                            .add(
                                egui::Label::new(
                                    RichText::new(&overlay_text)
                                        .small()
                                        .color(theme::MUTED),
                                )
                                .truncate(true)
                                .selectable(false),
                            )
                            .on_hover_text(overlay_text);
                        if dialog_open {
                            let _ = theme::info_banner(
                                ui,
                                "Waiting for native file dialog…",
                            );
                        }
                        if let Some(err) = &editor_error {
                            let _ = theme::error_banner(ui, err);
                        } else if let Some(err) = &frame_error {
                            let _ = theme::error_banner(ui, &format!("Boot error: {err}"));
                        } else if let Some(msg) = &notice {
                            let _ = theme::warning_banner(ui, msg);
                        }
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            if ui.button("Close").clicked() {
                                close_window = true;
                            }
                            ui.with_layout(
                                Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled_ui(!dialog_open, |ui| {
                                            theme::primary_button(ui, "Save & Reboot")
                                        })
                                        .inner
                                        .clicked()
                                    {
                                        action_save_reboot = true;
                                    }
                                    if ui
                                        .add_enabled(
                                            !dialog_open,
                                            egui::Button::new("Save"),
                                        )
                                        .clicked()
                                    {
                                        action_save = true;
                                    }
                                },
                            );
                        });
                    },
                );
            });

        self.editor_selected = selected;
        self.show_editor = open && !close_window;

        if open_sd_editor {
            self.open_sd_editor();
        }
        if let Some((prof_idx, slot)) = dialog_request {
            self.start_dialog(ctx, prof_idx, slot);
        }
        if action_save {
            self.persist_draft(false);
        }
        if action_save_reboot {
            self.draft_store.clamp_active();
            if self.draft_store.profiles.is_empty() {
                self.editor_error = Some("At least one profile is required".to_string());
            } else {
                self.editor_selected = self
                    .editor_selected
                    .min(self.draft_store.profiles.len() - 1);
                let profile = self.draft_store.profiles[self.editor_selected].clone();
                match validate_profile_paths(&profile) {
                    Ok(()) => {
                        if self.persist_draft(true) {
                            self.show_editor = false;
                            self.cli_active = false;
                            self.reboot_with(profile);
                        }
                    }
                    Err(err) => {
                        self.editor_error = Some(err);
                    }
                }
            }
        }
    }
}

fn profile_list_row(
    ui: &mut egui::Ui,
    name: &str,
    mode: BootMode,
    selected: bool,
) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());
    let fill = if selected {
        egui::Color32::from_rgba_unmultiplied(0x3B, 0x82, 0xF6, 0x30)
    } else if response.hovered() {
        theme::HOVER
    } else {
        egui::Color32::TRANSPARENT
    };
    let stroke = if selected {
        Stroke::new(1.0_f32, theme::PRIMARY)
    } else {
        Stroke::new(0.0_f32, egui::Color32::TRANSPARENT)
    };
    let (tag, badge_fg, badge_bg) = match mode {
        BootMode::Stage1BareMetal => ("S1", theme::BADGE_INFO_FG, theme::BADGE_INFO_BG),
        BootMode::Stage2Mocor => ("S2", theme::BADGE_OK_FG, theme::BADGE_OK_BG),
    };
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect(rect, Rounding::same(6.0), fill, stroke);
    let badge_rect = Rect::from_min_size(
        rect.min + Vec2::new(7.0, (rect.height() - 18.0) * 0.5),
        Vec2::new(28.0, 18.0),
    );
    painter.rect_filled(badge_rect, Rounding::same(4.0), badge_bg);
    painter.text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        tag,
        FontId::new(10.0, FontFamily::Proportional),
        badge_fg,
    );
    let text_color = if selected {
        theme::TEXT
    } else {
        egui::Color32::from_rgb(0xC9, 0xD0, 0xDC)
    };
    painter.text(
        egui::pos2(badge_rect.max.x + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        name,
        FontId::new(13.0, FontFamily::Proportional),
        text_color,
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let response = response.on_hover_text(name);
    response.clicked()
}

fn file_status_badge(ui: &mut egui::Ui, path: Option<&Path>) {
    let Some(path) = path else {
        let resp = theme::badge(
            ui,
            "not set",
            theme::BADGE_NEUTRAL_FG,
            theme::BADGE_NEUTRAL_BG,
        );
        let _ = resp.on_hover_text("No path configured");
        return;
    };
    let resolved = expand_tilde_path(path);
    match std::fs::metadata(&resolved) {
        Ok(meta) if meta.is_file() => {
            if std::fs::File::open(&resolved).is_ok() {
                let resp = theme::badge(
                    ui,
                    "ok",
                    theme::BADGE_OK_FG,
                    theme::BADGE_OK_BG,
                );
                let _ = resp.on_hover_text(format!("Readable: {}", resolved.display()));
            } else {
                let resp = theme::badge(
                    ui,
                    "unreadable",
                    theme::BADGE_ERROR_FG,
                    theme::BADGE_ERROR_BG,
                );
                let _ = resp.on_hover_text(format!("Not readable: {}", resolved.display()));
            }
        }
        Ok(_) => {
            let resp = theme::badge(
                ui,
                "not a file",
                theme::BADGE_ERROR_FG,
                theme::BADGE_ERROR_BG,
            );
            let _ = resp.on_hover_text(format!("Not a regular file: {}", resolved.display()));
        }
        Err(err) => {
            let resp = theme::badge(
                ui,
                "missing",
                theme::BADGE_ERROR_FG,
                theme::BADGE_ERROR_BG,
            );
            let _ =
                resp.on_hover_text(format!("Missing/unreadable: {} ({err})", resolved.display()));
        }
    }
}

fn opt_path_row(ui: &mut egui::Ui, label: &str, value: &mut Option<PathBuf>) -> bool {
    let mut browse = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.allocate_ui_with_layout(
            Vec2::new(180.0, 26.0),
            Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.allocate_ui_with_layout(
                    Vec2::new(96.0, 22.0),
                    Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let _ = ui
                            .add(
                                egui::Label::new(
                                    RichText::new(label).color(theme::TEXT),
                                )
                                .truncate(true)
                                .selectable(false),
                            )
                            .on_hover_text(label);
                    },
                );
                file_status_badge(ui, value.as_deref());
            },
        );
        let mut text = value
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let field_w = (ui.available_width() - 134.0).max(100.0);
        let resp = ui.add(
            egui::TextEdit::singleline(&mut text)
                .desired_width(field_w)
                .hint_text("/path/to/file.bin"),
        );
        if resp.changed() {
            *value = if text.is_empty() {
                None
            } else {
                Some(PathBuf::from(&text))
            };
        }
        if let Some(p) = value.as_ref() {
            let _ = resp.on_hover_text(p.display().to_string());
        } else if !text.is_empty() {
            let _ = resp.on_hover_text(text);
        }
        let can_clear = value.is_some();
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(can_clear, egui::Button::new("Clear"))
                .clicked()
            {
                *value = None;
            }
            if ui.button("Browse…").clicked() {
                browse = true;
            }
        });
    });
    browse
}

fn extra_bin_row(ui: &mut egui::Ui, name: &mut String, path: &mut PathBuf) -> (bool, bool) {
    let mut browse = false;
    let mut remove = false;
    theme::nested_card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.horizontal(|ui| {
            ui.add(
                egui::Label::new(RichText::new("Slot").small().color(theme::MUTED))
                    .selectable(false),
            );
            ui.add(
                egui::TextEdit::singleline(name)
                    .desired_width(120.0)
                    .hint_text("psram"),
            );
            if path.as_os_str().is_empty() {
                file_status_badge(ui, None);
            } else {
                file_status_badge(ui, Some(path.as_path()));
            }
        });
        ui.horizontal(|ui| {
            let mut text = if path.as_os_str().is_empty() {
                String::new()
            } else {
                path.to_string_lossy().into_owned()
            };
            let field_w = (ui.available_width() - 222.0).max(100.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut text)
                    .desired_width(field_w)
                    .hint_text("/path/to/extra.bin"),
            );
            if resp.changed() {
                *path = if text.is_empty() {
                    PathBuf::new()
                } else {
                    PathBuf::from(&text)
                };
            }
            if !path.as_os_str().is_empty() {
                let _ = resp.on_hover_text(path.display().to_string());
            } else if !text.is_empty() {
                let _ = resp.on_hover_text(text);
            }
            let can_clear = !path.as_os_str().is_empty();
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                let remove_resp = ui
                    .scope(|ui| {
                        ui.spacing_mut().button_padding = Vec2::new(8.0, 2.0);
                        theme::danger_small_button(ui, "Remove")
                    })
                    .inner;
                if remove_resp.clicked() {
                    remove = true;
                }
                if ui
                    .add_enabled(can_clear, egui::Button::new("Clear"))
                    .clicked()
                {
                    path.clear();
                }
                if ui.button("Browse…").clicked() {
                    browse = true;
                }
            });
        });
    });
    (browse, remove)
}

impl eframe::App for EmulatorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.theme_applied {
            theme::apply(ctx);
            self.theme_applied = true;
        }
        self.ensure_worker(ctx);
        self.poll_dialog(ctx);
        self.consume_frame();

        // Release stuck keys if the window loses focus.
        let focused = ctx.input(|i| i.focused);
        if self.last_focused && !focused {
            self.release_all_inputs();
        }
        self.last_focused = focused;

        // Existing global keyboard shortcuts (disabled while editing paths or keymaps).
        let editor_open =
            self.show_editor || self.sd_editor.is_some() || self.keymap_editor.is_some();
        let (rotate_pressed, layout_pressed, key_rot_pressed) = if editor_open {
            (false, false, false)
        } else {
            ctx.input(|inp| {
                (
                    inp.key_pressed(egui::Key::F2),
                    inp.key_pressed(egui::Key::F3),
                    inp.key_pressed(egui::Key::F4),
                )
            })
        };
        if rotate_pressed {
            self.cycle_orientation();
        }
        if layout_pressed {
            self.cycle_layout();
        }
        if key_rot_pressed {
            self.cycle_key_rot();
        }

        // Top toolbar (two wrapping rows) with profile/profile actions on the
        // left and an accented body toggle pinned to the right.
        let mut toggle_pause = false;
        let mut do_reset = false;
        let mut toggle_body = false;
        let mut open_editor = false;
        let mut open_sd_editor = false;
        let mut open_keymap_editor = false;
        let mut switch_keymap: Option<(KeymapProfile, Option<String>, Option<PathBuf>)> = None;
        let mut cycle_rot_btn = false;
        let mut cycle_layout_btn = false;
        let mut cycle_key_rot_btn = false;
        let mut cycle_sens_btn = false;
        let mut switch_to: Option<usize> = None;

        let selected_label = self.active_display_name();
        let combo_label = if selected_label.chars().count() > 28 {
            let mut s: String = selected_label.chars().take(27).collect();
            s.push('…');
            s
        } else {
            selected_label.clone()
        };
        let show_body = self.current_show_body();
        let paused_label = if self.paused { "Resume" } else { "Pause" };
        let mode_label = self.layout.label();
        let fb_w = self.frame_fb_w;
        let fb_h = self.frame_fb_h;

        // Two clean, non-overlapping header bands:
        // 1) Primary bar: Profile selector + Paths/SD on left; Pause/Reset + Body toggle on right.
        // 2) Utility sub-strip: Keymap picker + Edit Keys on left; Display/Input pills on right.
        let main_bar_frame = egui::Frame::none()
            .fill(theme::PANEL)
            .inner_margin(egui::Margin::symmetric(16.0, 9.0))
            .stroke(Stroke::new(1.0_f32, theme::BORDER));

        egui::TopBottomPanel::top("controls")
            .frame(main_bar_frame)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                ui.horizontal(|ui| {
                    // Left group: Profile + quick tools.
                    theme::group_label(ui, "PROFILE");
                    egui::ComboBox::from_id_source("profile_switcher")
                        .selected_text(RichText::new(combo_label.as_str()).color(theme::TEXT))
                        .width(210.0)
                        .show_ui(ui, |ui| {
                            let active_idx = self.store.active;
                            for (idx, p) in self.store.profiles.iter().enumerate() {
                                let label = format!("{} ({})", p.name, p.mode.label());
                                if ui
                                    .selectable_label(
                                        idx == active_idx && !self.cli_active,
                                        label,
                                    )
                                    .clicked()
                                {
                                    switch_to = Some(idx);
                                }
                            }
                        });
                    if ui
                        .button("Paths…")
                        .on_hover_text("Edit boot profiles and binary paths")
                        .clicked()
                    {
                        open_editor = true;
                    }
                    if ui
                        .button("SD Image…")
                        .on_hover_text("Create or edit a FAT32 SD card image")
                        .clicked()
                    {
                        open_sd_editor = true;
                    }

                    // Right group: playback + Body toggle pinned cleanly.
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let body_label = if show_body { "Body: ON" } else { "Body: OFF" };
                        if theme::accent_toggle_button(ui, body_label, show_body)
                            .on_hover_text("Show or hide the clickable phone body")
                            .clicked()
                        {
                            toggle_body = true;
                        }
                        ui.separator();
                        if ui
                            .button("Reset")
                            .on_hover_text("Reboot the active profile")
                            .clicked()
                        {
                            do_reset = true;
                        }
                        if ui.button(paused_label).clicked() {
                            toggle_pause = true;
                        }
                    });
                });
            });

        let subbar_frame = egui::Frame::none()
            .fill(theme::SUBBAR)
            .inner_margin(egui::Margin::symmetric(16.0, 7.0))
            .stroke(Stroke::new(1.0_f32, theme::BORDER));

        egui::TopBottomPanel::top("utility_bar")
            .frame(subbar_frame)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                let km_label = if self.active_keymap.name.chars().count() > 22 {
                    let mut s: String = self.active_keymap.name.chars().take(21).collect();
                    s.push('…');
                    s
                } else {
                    self.active_keymap.name.clone()
                };
                ui.horizontal_wrapped(|ui| {
                    // Input / Keymap group.
                    theme::group_label(ui, "KEYMAP");
                    egui::ComboBox::from_id_source("keymap_switcher")
                        .selected_text(RichText::new(km_label).color(theme::TEXT))
                        .width(168.0)
                        .show_ui(ui, |ui| {
                            for (id, preset) in KeymapProfile::built_in_presets() {
                                let is_active = self.active_keymap_path.is_none()
                                    && self.active_keymap.name == preset.name;
                                if ui.selectable_label(is_active, &preset.name).clicked() {
                                    switch_keymap = Some((preset, Some(id.to_string()), None));
                                }
                            }
                            if !self.custom_keymaps.is_empty() {
                                ui.separator();
                                for (path, km) in &self.custom_keymaps {
                                    let is_active = self.active_keymap_path.as_deref()
                                        == Some(path.as_path());
                                    if ui.selectable_label(is_active, &km.name).clicked() {
                                        switch_keymap = Some((
                                            km.clone(),
                                            Some(path.to_string_lossy().into_owned()),
                                            Some(path.clone()),
                                        ));
                                    }
                                }
                            }
                            ui.separator();
                            if ui.selectable_label(false, "Edit / New Custom…").clicked() {
                                open_keymap_editor = true;
                            }
                        });
                    if ui
                        .add(egui::Button::new("Edit Keys…").small().min_size(Vec2::new(0.0, 26.0)))
                        .on_hover_text("Open custom keymap matrix editor (live hot-reload)")
                        .clicked()
                    {
                        open_keymap_editor = true;
                    }

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);

                    // Display & input mode pills.
                    theme::group_label(ui, "VIEW");
                    if theme::pill_toggle(
                        ui,
                        format!("Rotate: {}", self.orientation.label()),
                        self.orientation != Orientation::Deg0,
                    )
                    .on_hover_text("Rotate display (F2)")
                    .clicked()
                    {
                        cycle_rot_btn = true;
                    }
                    if theme::pill_toggle(
                        ui,
                        format!("{mode_label} · {fb_w}×{fb_h}"),
                        self.layout != PanelLayout::Auto,
                    )
                    .on_hover_text("Panel layout override (F3)")
                    .clicked()
                    {
                        cycle_layout_btn = true;
                    }
                    if theme::pill_toggle(
                        ui,
                        format!(
                            "D-Pad: {}",
                            if self.key_rot == KeyRotation::Auto {
                                format!("Auto ({})", self.last_dpad_orient.label())
                            } else {
                                self.key_rot.label().to_string()
                            }
                        ),
                        self.key_rot != KeyRotation::Auto,
                    )
                    .on_hover_text("D-pad rotation (F4)")
                    .clicked()
                    {
                        cycle_key_rot_btn = true;
                    }
                    if theme::pill_toggle(
                        ui,
                        format!("Keys: {}", self.sensitivity.label()),
                        self.sensitivity != KeySensitivity::Normal,
                    )
                    .on_hover_text("Keypad input sensitivity mode")
                    .clicked()
                    {
                        cycle_sens_btn = true;
                    }
                });
            });

        if let Some(idx) = switch_to {
            self.switch_profile(idx);
        }
        if open_editor {
            self.open_profile_editor();
        }
        if let Some((km, spec, path)) = switch_keymap {
            self.apply_keymap_live(km, spec, path);
        }
        if open_keymap_editor {
            self.open_keymap_editor();
        }
        if open_sd_editor {
            self.open_sd_editor();
        }
        if toggle_pause {
            self.toggle_pause();
        }
        if cycle_rot_btn {
            self.cycle_orientation();
        }
        if cycle_layout_btn {
            self.cycle_layout();
        }
        if cycle_key_rot_btn {
            self.cycle_key_rot();
        }
        if cycle_sens_btn {
            self.cycle_sensitivity();
        }
        if toggle_body {
            self.toggle_show_body();
        }
        if do_reset {
            self.reboot_active();
        }

        // Effective D-pad orientation for keyboard remapping / body highlight.
        let dpad_orient = effective_dpad_orientation(
            self.orientation,
            self.key_rot,
            self.frame_fb_w,
            self.frame_fb_h,
            self.frame_madctl,
        );
        if dpad_orient != self.last_dpad_orient {
            self.release_all_inputs();
            self.last_dpad_orient = dpad_orient;
        }

        // Keyboard states feed raw matrix coords directly from the active KeymapProfile,
        // while preserving D-pad rotation for arrow keys and Backspace -> Power when unbound.
        let keyboard_enabled = !editor_open && !ctx.wants_keyboard_input() && focused;
        let mut keyboard_raw_down: Vec<u8> = Vec::new();
        let mut active_codes: Vec<u8> = Vec::new();
        let mut power_down = false;
        if keyboard_enabled {
            let (bindings, claims_backspace) =
                active_keyboard_bindings(&self.active_keymap, dpad_orient);
            ctx.input(|inp| {
                for (key, hw, canonical) in bindings {
                    if inp.key_down(key) {
                        if !keyboard_raw_down.contains(&hw) {
                            keyboard_raw_down.push(hw);
                        }
                        if let Some(code) = canonical
                            && !active_codes.contains(&code)
                        {
                            active_codes.push(code);
                        }
                    }
                }
                if !claims_backspace && inp.key_down(egui::Key::Backspace) {
                    power_down = true;
                    active_codes.push(KEY_POWER);
                }
            });
        }

        // Refresh texture when a new worker frame arrived or orientation changed.
        let show_body_now = self.current_show_body();
        let tex_id = self.refresh_texture(ctx);
        let out_dims = self.last_tex_dims;
        let source_dims = self.last_frame_dims;
        let lcd_aspect = if show_body_now {
            // `show_body` counter-rotates the uploaded texture via mesh UVs so
            // the LCD stays upright inside the rotated phone body; fit it using
            // the original framebuffer aspect ratio.
            source_dims.0 as f32 / source_dims.1.max(1) as f32
        } else {
            out_dims.0 as f32 / out_dims.1.max(1) as f32
        };

        // Clean segmented telemetry status bar with run-state dot and spaced metrics.
        let status_frame = egui::Frame::none()
            .fill(theme::SUBBAR)
            .inner_margin(egui::Margin::symmetric(16.0, 6.0))
            .stroke(Stroke::new(1.0_f32, theme::BORDER));
        let profile_tag = if self.cli_active { "CLI" } else { "PROFILE" };
        let profile_part = if self.frame_profile_name.is_empty() {
            selected_label.clone()
        } else {
            self.frame_profile_name.clone()
        };
        let telemetry = format!(
            "{:.1} MIPS · {:.0} FPS · PC 0x{:08X} · KEY 0x{:02X} · {profile_part}",
            self.display_mips, self.display_fps, self.hud_pc, self.hud_key
        );
        let (state_color, state_label) = if self.paused {
            (theme::WARNING, "Paused")
        } else if self.frame_error.is_some() || self.worker_spawn_error.is_some() {
            (theme::DANGER, "Error")
        } else {
            (theme::SUCCESS, "Running")
        };
        let compact_hints = "F2 Rot  ·  F3 Layout  ·  F4 D-Pad  ·  Arrows  ·  Z/X Soft";
        let full_hints = "F2 Rotate · F3 Layout · F4 D-Pad\nArrows D-pad · Enter OK · Z/X Soft Left/Right\nC Dial · Backspace End/Power · 0-9 Digits · - Star · = Hash";
        let status_panel = egui::TopBottomPanel::bottom("status")
            .frame(status_frame)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(12.0, 0.0);
                ui.spacing_mut().interact_size.y = 18.0;
                ui.horizontal(|ui| {
                    // Run-state dot + label.
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 3.5, state_color);
                    ui.add_space(-6.0);
                    ui.add(
                        egui::Label::new(RichText::new(state_label).size(10.5).color(state_color).strong())
                            .selectable(false)
                            .wrap(false),
                    );
                    ui.separator();
                    theme::status_metric(ui, "SPEED", &format!("{:.1} MIPS", self.display_mips));
                    theme::status_metric(ui, "FPS", &format!("{:.0}", self.display_fps));
                    theme::status_metric(ui, "PC", &format!("0x{:08X}", self.hud_pc));
                    theme::status_metric(ui, "KEY", &format!("0x{:02X}", self.hud_key));
                    ui.separator();
                    theme::status_metric(ui, profile_tag, &profile_part);

                    if ui.available_width() >= 280.0 {
                        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(compact_hints)
                                        .monospace()
                                        .size(10.0)
                                        .color(egui::Color32::from_rgb(0x6D, 0x77, 0x87)),
                                )
                                .selectable(false)
                                .wrap(false),
                            );
                        });
                    }
                });
            });
        let _ = status_panel
            .response
            .on_hover_text(format!("{telemetry}\n\n{full_hints}"));

        let error_banner = self
            .worker_spawn_error
            .clone()
            .or_else(|| self.frame_error.clone());
        let notice_banner = self.notice.clone();
        let overlay_error = self.overlay_error.clone();
        let prev_overlay_error = overlay_error.clone();

        let mut body_pressed_now = Vec::new();
        let mut body_clicked_now = Vec::new();
        let mut new_overlay_error: Option<String> = None;
        let body_orientation = self.orientation;
        let overlay = &mut self.overlay;
        let canvas_frame = egui::Frame::none()
            .fill(theme::CANVAS)
            .inner_margin(egui::Margin::same(16.0));
        egui::CentralPanel::default()
            .frame(canvas_frame)
            .show(ctx, |ui| {
                let mut banner_shown = false;
                if let Some(msg) = &notice_banner {
                    let _ = theme::warning_banner(ui, msg);
                    banner_shown = true;
                }
                if let Some(msg) = &error_banner {
                    let _ = theme::error_banner(ui, msg);
                    banner_shown = true;
                }
                if let Some(msg) = &overlay_error {
                    let _ = theme::warning_banner(ui, msg);
                    banner_shown = true;
                }
                if banner_shown {
                    ui.add_space(8.0);
                }

                if show_body_now {
                    let out = body::show_body(
                        ui,
                        tex_id,
                        lcd_aspect,
                        overlay,
                        &active_codes,
                        body_orientation,
                    );
                    // Suppress virtual key input while an editor is open so
                    // clicks on the editor background never leak to buttons.
                    if !editor_open {
                        body_pressed_now = out.pressed;
                        body_clicked_now = out.clicked;
                        if out.overlay_error.is_some() {
                            new_overlay_error = out.overlay_error;
                        }
                    }
                } else {
                    let avail = ui.available_rect_before_wrap();
                    let pad = 20.0_f32;
                    let aw = (avail.width() - pad * 2.0).max(16.0);
                    let ah = (avail.height() - pad * 2.0).max(16.0);
                    let aspect = lcd_aspect.max(0.01);
                    let mut w = aw;
                    let mut h = w / aspect;
                    if h > ah {
                        h = ah;
                        w = h * aspect;
                    }
                    let rect = Rect::from_center_size(
                        avail.center(),
                        egui::vec2(w.max(1.0), h.max(1.0)),
                    );
                    let painter = ui.painter_at(avail);
                    let bezel = rect.expand(5.0);
                    painter.rect_filled(
                        bezel.translate(egui::vec2(0.0, 4.0)),
                        Rounding::same(12.0),
                        egui::Color32::from_black_alpha(110),
                    );
                    painter.rect_filled(bezel, Rounding::same(9.0), theme::CARD);
                    painter.rect_stroke(
                        bezel,
                        Rounding::same(9.0),
                        Stroke::new(1.0_f32, theme::BORDER),
                    );
                    painter.rect_filled(rect, Rounding::same(3.0), egui::Color32::BLACK);
                    painter.image(
                        tex_id,
                        rect,
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                }
            });

        if show_body_now {
            self.body_pressed_now = body_pressed_now;
            if let Some(err) = new_overlay_error {
                self.overlay_error = Some(err);
            } else if !editor_open {
                self.overlay_error = self.overlay.error().map(str::to_owned);
            }
        } else {
            self.body_pressed_now.clear();
            self.overlay_error = None;
        }
        if self.overlay_error != prev_overlay_error {
            ctx.request_repaint();
        }

        // Process combined keyboard + virtual pointer input through KeyFilter.
        // A complete click that began and ended within one frame shows up in
        // `clicked` without ever being held; synthesize a one-frame press for
        // it, while multi-frame clicks stay edge-driven by `pressed`.
        let virtual_now =
            merge_virtual_down(&self.body_pressed_now, &body_clicked_now, &self.virtual_down);
        self.virtual_down = virtual_now.clone();
        self.poll_input(&keyboard_raw_down, power_down, &virtual_now);

        // Profile, keymap, and SD image editors (drawn last so they float above panels).
        self.show_profile_editor(ctx);
        self.show_keymap_editor(ctx);
        self.show_sd_editor(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown_worker();
    }
}

impl Drop for EmulatorApp {
    fn drop(&mut self) {
        self.shutdown_worker();
    }
}

fn delete_profile_at(store: &mut ProfileStore, idx: usize) {
    if idx >= store.profiles.len() || store.profiles.len() <= 1 {
        return;
    }
    store.profiles.remove(idx);
    if idx < store.active {
        store.active -= 1;
    } else if store.active >= store.profiles.len() {
        store.active = store.profiles.len() - 1;
    }
}

fn resolve_active_keymap(
    spec: Option<&str>,
    chip: ChipVariant,
) -> (KeymapProfile, Option<PathBuf>) {
    let Some(spec) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return (KeymapProfile::default_for_chip(chip), None);
    };
    KeymapProfile::resolve_spec_with_path(spec, chip)
        .unwrap_or_else(|_| (KeymapProfile::default_for_chip(chip), None))
}

/// Merge held virtual buttons with same-frame complete clicks.
///
/// A multi-frame click reports `clicked` on its release frame (after the code
/// was already held previously), so it is ignored there; a press+release that
/// completed inside one frame was never held and is synthesized for one frame.
fn merge_virtual_down(held: &[u8], clicked: &[u8], prev: &[u8]) -> Vec<u8> {
    let mut out = held.to_vec();
    for &code in clicked {
        if !prev.contains(&code) && !out.contains(&code) {
            out.push(code);
        }
    }
    out
}

/// Run the upgraded GUI with persistent profiles and optional CLI override.
pub fn run_startup(startup: GuiStartup) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1060.0, 840.0])
            .with_min_inner_size([840.0, 580.0])
            .with_title("sc6531e-emu"),
        ..Default::default()
    };
    eframe::run_native(
        "sc6531e-emu",
        options,
        Box::new(move |_cc| Box::new(EmulatorApp::from_startup(startup))),
    )
}

/// Backwards-compatible entry point taking a pre-built CPU/bus.
pub fn run(cpu: Cpu, bus: Sc6531eBus, realtime_syst: bool) -> eframe::Result<()> {
    let mut bus = bus;
    bus.timer.set_realtime_syst(realtime_syst);
    let machine = Machine::new(cpu, bus, realtime_syst, "Direct");
    run_startup(GuiStartup {
        store: ProfileStore::default(),
        store_path: profiles_path(),
        cli_override: None,
        initial_machine: Some(machine),
        notice: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sd_attach_updates_or_adds_sd_slot() {
        let mut profile = Profile::default_stage2();
        profile
            .extra_bins
            .push(("sdio".to_string(), PathBuf::from("/old.img")));
        set_profile_sd_slot(&mut profile, Path::new("/new.img"));
        assert_eq!(
            profile.extra_bins,
            vec![("sdio".to_string(), PathBuf::from("/new.img"))]
        );

        let mut fresh = Profile::default_stage2();
        set_profile_sd_slot(&mut fresh, Path::new("/fresh.img"));
        assert_eq!(
            fresh.extra_bins,
            vec![("sd".to_string(), PathBuf::from("/fresh.img"))]
        );
    }

    #[test]
    fn merge_virtual_down_handles_same_frame_clicks_without_double_press() {
        // Complete click inside one frame (never held previously): synthesize.
        assert_eq!(
            merge_virtual_down(&[], &[key_code::DIGIT_5], &[]),
            vec![key_code::DIGIT_5]
        );
        // Normal release frame of a multi-frame click: already held previously.
        assert!(merge_virtual_down(&[], &[key_code::DIGIT_5], &[key_code::DIGIT_5]).is_empty());
        // While held, never add duplicates.
        assert_eq!(
            merge_virtual_down(
                &[key_code::DIGIT_5],
                &[key_code::DIGIT_5],
                &[]
            ),
            vec![key_code::DIGIT_5]
        );
    }

    #[test]
    fn active_keyboard_bindings_rotates_arrows_and_respects_backspace_claim() {
        let mut mixx = KeymapProfile::preset_mixx();
        let (bindings, claims_bs) = active_keyboard_bindings(&mixx, Orientation::Deg0);
        assert!(!claims_bs);
        assert!(bindings.iter().any(|&(k, hw, _)| k == egui::Key::Num7 && hw == rc(0, 3)));
        assert!(bindings.iter().any(|&(k, hw, _)| k == egui::Key::ArrowUp && hw == rc(1, 0)));

        let (rot, _) = active_keyboard_bindings(&mixx, Orientation::Deg90Cw);
        // 90° CW: Host Up -> Left (MIXX row 0, col 1).
        assert!(rot.iter().any(|&(k, hw, _)| k == egui::Key::ArrowUp && hw == rc(0, 1)));

        // Explicitly binding Backspace overrides KEY_POWER default.
        if let Some(Some(rsoft)) = mixx.get_mut(1, 2) {
            rsoft.host_key = Some("Backspace".to_string());
        }
        let (bindings2, claims_bs2) = active_keyboard_bindings(&mixx, Orientation::Deg0);
        assert!(claims_bs2);
        assert!(bindings2.iter().any(|&(k, hw, _)| k == egui::Key::Backspace && hw == rc(1, 2)));
    }

    #[test]
    fn delete_profile_at_adjusts_active_index() {
        let mut store = ProfileStore {
            active: 2,
            profiles: vec![
                Profile::default_stage1(),
                Profile::default_stage2(),
                Profile {
                    name: "Third".to_string(),
                    ..Profile::default_stage2()
                },
            ],
        };
        delete_profile_at(&mut store, 0);
        assert_eq!(store.active, 1, "active index shifts down when earlier profile removed");
        assert_eq!(store.profiles[store.active].name, "Third");

        delete_profile_at(&mut store, 1);
        assert_eq!(store.active, 0, "active index clamps when last active profile removed");
    }

    #[test]
    fn slow_menu_suppressed_press_emits_no_release() {
        let mut filter = KeyFilter::new();
        let t0 = Instant::now();
        assert_eq!(
            filter.shape_event(0x11, true, KeySensitivity::SlowMenu, t0),
            Some(true)
        );
        assert_eq!(
            filter.shape_event(0x11, false, KeySensitivity::SlowMenu, t0 + Duration::from_millis(10)),
            Some(false)
        );
        // Second press within cooldown is suppressed, so its release must also be suppressed.
        assert_eq!(
            filter.shape_event(0x11, true, KeySensitivity::SlowMenu, t0 + Duration::from_millis(20)),
            None
        );
        assert_eq!(
            filter.shape_event(0x11, false, KeySensitivity::SlowMenu, t0 + Duration::from_millis(30)),
            None
        );
    }

    #[test]
    fn validate_profile_paths_checks_keymap_and_extra_slot() {
        let tmp = std::env::temp_dir().join(format!(
            "sc6531e_validate_test_{}.bin",
            std::process::id()
        ));
        std::fs::write(&tmp, b"ok").unwrap();
        let mut p = Profile::default_stage2();
        p.flash_bin = Some(tmp.clone());
        p.keymap = Some("does-not-exist-keymap-xyz".to_string());
        assert!(validate_profile_paths(&p).is_err());

        p.keymap = Some("mixx".to_string());
        p.extra_bins.push(("bogus_slot".to_string(), tmp.clone()));
        assert!(validate_profile_paths(&p).is_err());

        p.extra_bins[0].0 = "0x04000000".to_string();
        assert!(validate_profile_paths(&p).is_ok());
        let _ = std::fs::remove_file(&tmp);
    }
}
