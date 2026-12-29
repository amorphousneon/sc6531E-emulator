//! Decoupled keypad matrix profiles (`KeymapProfile`).
//!
//! Each profile maps `(row, col)` matrix positions to logical phone key actions
//! (`label`, Spreadtrum virtual `sc_code`, and optional host keyboard key name).
//! The hardware `KPD_KEY_STATUS` (`0x8700_002C`) encoding is always
//! `(col << 4) | row`, matching SC6531E and SC6531BA/DA silicon.

use crate::config::ChipVariant;
use crate::periph::keypad::{key_code, rc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Maximum matrix dimension allowed in the data model and editor.
pub const MAX_MATRIX_DIM: u8 = 8;

/// Standard Spreadtrum/MOCOR virtual key codes stored in firmware matrix tables.
pub mod sc_code {
    pub const CALL: u8 = 0x01;
    pub const UP: u8 = 0x04;
    pub const DOWN: u8 = 0x05;
    pub const LEFT: u8 = 0x06;
    pub const RIGHT: u8 = 0x07;
    pub const LSOFT: u8 = 0x08;
    pub const RSOFT: u8 = 0x09;
    pub const OK: u8 = 0x0D;
    pub const HASH: u8 = 0x23;
    pub const STAR: u8 = 0x2A;
    pub const DIGIT_0: u8 = 0x30;
    pub const DIGIT_1: u8 = 0x31;
    pub const DIGIT_2: u8 = 0x32;
    pub const DIGIT_3: u8 = 0x33;
    pub const DIGIT_4: u8 = 0x34;
    pub const DIGIT_5: u8 = 0x35;
    pub const DIGIT_6: u8 = 0x36;
    pub const DIGIT_7: u8 = 0x37;
    pub const DIGIT_8: u8 = 0x38;
    pub const DIGIT_9: u8 = 0x39;
}

/// Known logical phone actions for editor dropdowns (`(label, sc_code)`).
pub const KNOWN_ACTIONS: &[(&str, u8)] = &[
    ("OK", sc_code::OK),
    ("UP", sc_code::UP),
    ("DOWN", sc_code::DOWN),
    ("LEFT", sc_code::LEFT),
    ("RIGHT", sc_code::RIGHT),
    ("LSOFT", sc_code::LSOFT),
    ("RSOFT", sc_code::RSOFT),
    ("CALL", sc_code::CALL),
    ("0", sc_code::DIGIT_0),
    ("1", sc_code::DIGIT_1),
    ("2", sc_code::DIGIT_2),
    ("3", sc_code::DIGIT_3),
    ("4", sc_code::DIGIT_4),
    ("5", sc_code::DIGIT_5),
    ("6", sc_code::DIGIT_6),
    ("7", sc_code::DIGIT_7),
    ("8", sc_code::DIGIT_8),
    ("9", sc_code::DIGIT_9),
    ("*", sc_code::STAR),
    ("#", sc_code::HASH),
    ("0x1B", 0x1B),
    ("0x1D", 0x1D),
    ("0x70", 0x70),
    ("0x71", 0x71),
    ("0x72", 0x72),
    ("0x73", 0x73),
    ("0x74", 0x74),
    ("0x75", 0x75),
];

/// Default label for a Spreadtrum virtual key code.
pub fn default_label_for_sc_code(code: u8) -> String {
    for &(label, sc) in KNOWN_ACTIONS {
        if sc == code {
            return label.to_string();
        }
    }
    format!("0x{code:02X}")
}

/// Default host keyboard key name for a Spreadtrum virtual key code.
pub fn default_host_key_for_sc_code(code: u8) -> Option<&'static str> {
    match code {
        sc_code::UP => Some("ArrowUp"),
        sc_code::DOWN => Some("ArrowDown"),
        sc_code::LEFT => Some("ArrowLeft"),
        sc_code::RIGHT => Some("ArrowRight"),
        sc_code::OK => Some("Enter"),
        sc_code::LSOFT => Some("Z"),
        sc_code::RSOFT => Some("X"),
        sc_code::CALL => Some("C"),
        sc_code::DIGIT_0 => Some("0"),
        sc_code::DIGIT_1 => Some("1"),
        sc_code::DIGIT_2 => Some("2"),
        sc_code::DIGIT_3 => Some("3"),
        sc_code::DIGIT_4 => Some("4"),
        sc_code::DIGIT_5 => Some("5"),
        sc_code::DIGIT_6 => Some("6"),
        sc_code::DIGIT_7 => Some("7"),
        sc_code::DIGIT_8 => Some("8"),
        sc_code::DIGIT_9 => Some("9"),
        sc_code::STAR => Some("Minus"),
        sc_code::HASH => Some("Equals"),
        _ => None,
    }
}

/// Convert a canonical SC6531E `key_code::*` matrix byte into a Spreadtrum
/// logical virtual `sc_code`.
pub const fn canonical_to_sc_code(code: u8) -> Option<u8> {
    match code {
        key_code::LSOFT => Some(sc_code::LSOFT),
        key_code::RSOFT => Some(sc_code::RSOFT),
        key_code::DIAL => Some(sc_code::CALL),
        key_code::UP => Some(sc_code::UP),
        key_code::DOWN => Some(sc_code::DOWN),
        key_code::LEFT => Some(sc_code::LEFT),
        key_code::RIGHT => Some(sc_code::RIGHT),
        key_code::CENTER => Some(sc_code::OK),
        key_code::DIGIT_0 => Some(sc_code::DIGIT_0),
        key_code::DIGIT_1 => Some(sc_code::DIGIT_1),
        key_code::DIGIT_2 => Some(sc_code::DIGIT_2),
        key_code::DIGIT_3 => Some(sc_code::DIGIT_3),
        key_code::DIGIT_4 => Some(sc_code::DIGIT_4),
        key_code::DIGIT_5 => Some(sc_code::DIGIT_5),
        key_code::DIGIT_6 => Some(sc_code::DIGIT_6),
        key_code::DIGIT_7 => Some(sc_code::DIGIT_7),
        key_code::DIGIT_8 => Some(sc_code::DIGIT_8),
        key_code::DIGIT_9 => Some(sc_code::DIGIT_9),
        key_code::STAR => Some(sc_code::STAR),
        key_code::HASH => Some(sc_code::HASH),
        _ => None,
    }
}

/// Action assigned to one `(row, col)` matrix intersection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyAction {
    pub label: String,
    #[serde(default)]
    pub sc_code: Option<u8>,
    #[serde(default)]
    pub host_key: Option<String>,
}

impl KeyAction {
    /// Construct a cell action populated with default label and host key binding.
    pub fn from_sc_code(code: u8) -> Self {
        Self {
            label: default_label_for_sc_code(code),
            sc_code: Some(code),
            host_key: default_host_key_for_sc_code(code).map(str::to_string),
        }
    }
}

/// Serializable keypad matrix profile independent of `--chip`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapProfile {
    pub name: String,
    pub rows: u8,
    pub cols: u8,
    /// `cells[row][col]` in row-major order.
    pub cells: Vec<Vec<Option<KeyAction>>>,
}

impl KeymapProfile {
    /// Create an empty `rows × cols` matrix profile (clamped to `1..=8`).
    pub fn empty(name: impl Into<String>, rows: u8, cols: u8) -> Self {
        let rows = rows.clamp(1, MAX_MATRIX_DIM);
        let cols = cols.clamp(1, MAX_MATRIX_DIM);
        let cells = vec![vec![None; cols as usize]; rows as usize];
        Self {
            name: name.into(),
            rows,
            cols,
            cells,
        }
    }

    fn from_sc_rows(name: impl Into<String>, rows: u8, cols: u8, data: &[&[Option<u8>]]) -> Self {
        let mut km = Self::empty(name, rows, cols);
        for (r, row_slice) in data.iter().enumerate() {
            if r >= km.rows as usize {
                break;
            }
            for (c, cell) in row_slice.iter().enumerate() {
                if c >= km.cols as usize {
                    break;
                }
                km.cells[r][c] = cell.map(KeyAction::from_sc_code);
            }
        }
        km
    }

    /// Built-in SC6531E (itel i2163) 5×5 matrix extracted from `psram_04000000.bin + 0x5429C`.
    pub fn preset_sc6531e() -> Self {
        Self::from_sc_rows(
            "SC6531E (i2163)",
            5,
            5,
            &[
                &[
                    Some(sc_code::LSOFT),
                    Some(sc_code::UP),
                    Some(sc_code::RSOFT),
                    Some(sc_code::DIGIT_1),
                    Some(sc_code::DIGIT_2),
                ],
                &[
                    Some(sc_code::LEFT),
                    Some(sc_code::OK),
                    Some(sc_code::RIGHT),
                    Some(sc_code::DIGIT_3),
                    Some(sc_code::DIGIT_4),
                ],
                &[
                    None,
                    Some(sc_code::DOWN),
                    None,
                    Some(sc_code::DIGIT_5),
                    Some(sc_code::DIGIT_6),
                ],
                &[
                    Some(sc_code::CALL),
                    Some(sc_code::DIGIT_7),
                    Some(sc_code::DIGIT_8),
                    Some(sc_code::DIGIT_9),
                    Some(sc_code::STAR),
                ],
                &[Some(sc_code::DIGIT_0), Some(sc_code::HASH)],
            ],
        )
    }

    /// Built-in iPro SC6531BA 5×8 matrix extracted from `ipro_with_nv.bin` at `0x0006_CA88`.
    pub fn preset_ipro() -> Self {
        Self::from_sc_rows(
            "iPro (SC6531BA)",
            5,
            8,
            &[
                &[
                    Some(sc_code::OK),
                    Some(sc_code::UP),
                    Some(sc_code::LSOFT),
                    Some(0x1D),
                    Some(sc_code::RSOFT),
                ],
                &[
                    Some(sc_code::DOWN),
                    Some(sc_code::LEFT),
                    Some(0x1B),
                    Some(sc_code::CALL),
                    Some(sc_code::RIGHT),
                ],
                &[
                    Some(sc_code::STAR),
                    Some(sc_code::DIGIT_7),
                    Some(sc_code::DIGIT_4),
                    Some(sc_code::DIGIT_1),
                ],
                &[
                    Some(sc_code::DIGIT_0),
                    Some(sc_code::DIGIT_8),
                    Some(sc_code::DIGIT_5),
                    Some(sc_code::DIGIT_2),
                ],
                &[
                    Some(sc_code::HASH),
                    Some(sc_code::DIGIT_9),
                    Some(sc_code::DIGIT_6),
                    Some(sc_code::DIGIT_3),
                ],
            ],
        )
    }

    /// Built-in MIXX SC6531BA 5×8 matrix extracted from `flash-16MiB.bin` at `0x0409_9DCC`.
    pub fn preset_mixx() -> Self {
        Self::from_sc_rows(
            "MIXX (SC6531BA)",
            5,
            8,
            &[
                &[
                    Some(sc_code::OK),
                    Some(sc_code::LEFT),
                    Some(sc_code::RIGHT),
                    Some(sc_code::DIGIT_7),
                    Some(sc_code::DIGIT_8),
                    Some(sc_code::DIGIT_9),
                ],
                &[
                    Some(sc_code::UP),
                    Some(0x70),
                    Some(sc_code::RSOFT),
                    Some(sc_code::STAR),
                    Some(sc_code::DIGIT_0),
                    Some(sc_code::HASH),
                ],
                &[
                    Some(sc_code::CALL),
                    Some(sc_code::LSOFT),
                    Some(sc_code::DOWN),
                    Some(sc_code::DIGIT_4),
                    Some(sc_code::DIGIT_5),
                    Some(sc_code::DIGIT_6),
                ],
                &[
                    None,
                    None,
                    Some(0x71),
                    Some(sc_code::DIGIT_1),
                    Some(sc_code::DIGIT_2),
                    Some(sc_code::DIGIT_3),
                ],
                &[Some(0x75), Some(0x73), Some(0x74), Some(0x72)],
            ],
        )
    }

    /// List all built-in presets with their stable CLI/config identifiers.
    pub fn built_in_presets() -> Vec<(&'static str, Self)> {
        vec![
            ("sc6531e", Self::preset_sc6531e()),
            ("ipro", Self::preset_ipro()),
            ("mixx", Self::preset_mixx()),
        ]
    }

    /// Look up a built-in preset by identifier (case-insensitive).
    pub fn by_preset_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "sc6531e" | "i2163" | "itel" | "e" => Some(Self::preset_sc6531e()),
            "ipro" | "sc6531ba" | "ba" | "da" => Some(Self::preset_ipro()),
            "mixx" => Some(Self::preset_mixx()),
            _ => None,
        }
    }

    /// Sensible default preset for the selected chip variant.
    pub fn default_for_chip(chip: ChipVariant) -> Self {
        match chip {
            ChipVariant::Sc6531e => Self::preset_sc6531e(),
            ChipVariant::Sc6531ba => Self::preset_ipro(),
        }
    }

    /// Default preset identifier for a chip variant.
    pub const fn default_preset_id_for_chip(chip: ChipVariant) -> &'static str {
        match chip {
            ChipVariant::Sc6531e => "sc6531e",
            ChipVariant::Sc6531ba => "ipro",
        }
    }

    /// Resolve a CLI/profile `--keymap` specifier: built-in preset name, explicit
    /// file path (with `~/` expansion), or bare filename inside `keymaps_dir()`.
    pub fn resolve_spec(spec: &str, chip: ChipVariant) -> Result<Self, String> {
        Self::resolve_spec_with_path(spec, chip).map(|(km, _)| km)
    }

    /// Resolve a keymap specifier and also return its source file path when loaded
    /// from disk (`None` for built-in presets).
    pub fn resolve_spec_with_path(
        spec: &str,
        _chip: ChipVariant,
    ) -> Result<(Self, Option<PathBuf>), String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err("empty keymap specifier".to_string());
        }
        if let Some(preset) = Self::by_preset_name(trimmed) {
            return Ok((preset, None));
        }
        let expanded = crate::config::expand_tilde_path(Path::new(trimmed));
        if expanded.is_file() {
            return Self::load_from_file(&expanded).map(|km| (km, Some(expanded)));
        }
        let in_dir = keymaps_dir().join(trimmed);
        if in_dir.is_file() {
            return Self::load_from_file(&in_dir).map(|km| (km, Some(in_dir)));
        }
        for ext in ["toml", "json"] {
            let candidate = keymaps_dir().join(format!("{trimmed}.{ext}"));
            if candidate.is_file() {
                return Self::load_from_file(&candidate).map(|km| (km, Some(candidate)));
            }
        }
        Err(format!(
            "unknown keymap '{trimmed}' (expected sc6531e|ipro|mixx or path to .json/.toml file)"
        ))
    }

    /// Ensure `cells` matches `(rows, cols)` exactly (used after deserialization).
    pub fn normalize(&mut self) {
        self.rows = self.rows.clamp(1, MAX_MATRIX_DIM);
        self.cols = self.cols.clamp(1, MAX_MATRIX_DIM);
        self.cells
            .resize_with(self.rows as usize, || vec![None; self.cols as usize]);
        for row in &mut self.cells {
            row.resize(self.cols as usize, None);
        }
    }

    /// Resize matrix dimensions (clamped to `1..=8`), preserving overlapping cells.
    pub fn resize(&mut self, rows: u8, cols: u8) {
        self.rows = rows.clamp(1, MAX_MATRIX_DIM);
        self.cols = cols.clamp(1, MAX_MATRIX_DIM);
        self.normalize();
    }

    /// Read a matrix cell.
    pub fn get(&self, row: u8, col: u8) -> Option<&KeyAction> {
        self.cells
            .get(row as usize)
            .and_then(|r| r.get(col as usize))
            .and_then(|c| c.as_ref())
    }

    /// Mutable access to a matrix cell slot.
    pub fn get_mut(&mut self, row: u8, col: u8) -> Option<&mut Option<KeyAction>> {
        self.cells
            .get_mut(row as usize)
            .and_then(|r| r.get_mut(col as usize))
    }

    /// Replace a matrix cell value.
    pub fn set(&mut self, row: u8, col: u8, action: Option<KeyAction>) {
        if let Some(slot) = self.get_mut(row, col) {
            *slot = action;
        }
    }

    /// Lookup the hardware `(col << 4) | row` matrix byte for a Spreadtrum `sc_code`.
    pub fn lookup_by_sc_code(&self, code: u8) -> Option<u8> {
        for (r, row) in self.cells.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                if let Some(action) = cell
                    && action.sc_code == Some(code)
                {
                    return Some(rc(r as u8, c as u8));
                }
            }
        }
        None
    }

    /// Lookup `(row, col, hw_code)` for a host keyboard key name (case-insensitive).
    pub fn lookup_by_host_key(&self, key_name: &str) -> Option<(u8, u8, u8)> {
        let target = key_name.trim();
        if target.is_empty() {
            return None;
        }
        for (r, row) in self.cells.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                if let Some(action) = cell
                    && let Some(bound) = action.host_key.as_deref()
                    && bound.eq_ignore_ascii_case(target)
                {
                    return Some((r as u8, c as u8, rc(r as u8, c as u8)));
                }
            }
        }
        None
    }

    /// Map a canonical SC6531E `key_code::*` byte (e.g. from the on-screen phone body)
    /// to this keymap's physical `(col << 4) | row` matrix coordinate.
    pub fn map_canonical_key(&self, canonical_code: u8) -> Option<u8> {
        let sc = canonical_to_sc_code(canonical_code)?;
        self.lookup_by_sc_code(sc)
    }

    /// Return all cells bound to each conflicting host key (`len > 1`).
    /// Keys are normalized to lowercase so `"z"` and `"Z"` are caught as conflicts.
    pub fn host_key_conflicts(&self) -> HashMap<String, Vec<(u8, u8)>> {
        let mut by_key: HashMap<String, Vec<(u8, u8)>> = HashMap::new();
        for (r, row) in self.cells.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                if let Some(action) = cell
                    && let Some(bound) = action.host_key.as_deref()
                {
                    let norm = bound.trim().to_ascii_lowercase();
                    if !norm.is_empty() {
                        by_key.entry(norm).or_default().push((r as u8, c as u8));
                    }
                }
            }
        }
        by_key.retain(|_, coords| coords.len() > 1);
        by_key
    }

    /// Decode a hardware `KPD_KEY_STATUS` byte back to `(row, col)` if it refers
    /// to an in-bounds cell in this keymap (returns `None` for `0x08` empty sentinel).
    pub fn cell_for_hw_code(&self, hw_code: u8) -> Option<(u8, u8)> {
        if (hw_code & 0x88) != 0 {
            return None;
        }
        let row = hw_code & 0x07;
        let col = (hw_code >> 4) & 0x07;
        if row < self.rows && col < self.cols {
            Some((row, col))
        } else {
            None
        }
    }

    /// Load a keymap from a `.json` or `.toml` file.
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read keymap {}: {e}", path.display()))?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let mut km = match ext.as_deref() {
            Some("json") => parse_keymap_json(&text)
                .map_err(|e| format!("invalid JSON keymap {}: {e}", path.display()))?,
            Some("toml") => parse_keymap_toml(&text)
                .map_err(|e| format!("invalid TOML keymap {}: {e}", path.display()))?,
            _ => parse_keymap_json(&text)
                .or_else(|_| parse_keymap_toml(&text))
                .map_err(|e| format!("invalid keymap {}: {e}", path.display()))?,
        };
        if km.name.trim().is_empty() {
            km.name = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Custom".to_string());
        }
        km.normalize();
        Ok(km)
    }

    /// Save this keymap atomically to a `.json` or `.toml` file (format chosen by extension; defaults to TOML).
    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        use std::io::Write;
        use std::time::{SystemTime, UNIX_EPOCH};

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let file = KeymapFile::from_profile(self);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let text = match ext.as_deref() {
            Some("json") => serde_json::to_string_pretty(&file)
                .map_err(|e| format!("cannot serialize JSON keymap: {e}"))?,
            _ => toml::to_string_pretty(&file)
                .map_err(|e| format!("cannot serialize TOML keymap: {e}"))?,
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("keymap.toml");
        let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{nanos}", std::process::id()));
        let write_res = std::fs::File::create(&tmp).and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.sync_all()
        });
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("cannot write keymap {}: {e}", tmp.display()));
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("cannot replace keymap {}: {e}", path.display()));
        }
        Ok(())
    }
}

/// Sparse TOML/JSON file format (avoids `Option::None` inside TOML arrays).
#[derive(Clone, Debug, Serialize, Deserialize)]
struct KeymapFile {
    name: String,
    rows: u8,
    cols: u8,
    #[serde(default)]
    keys: Vec<KeymapFileEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct KeymapFileEntry {
    row: u8,
    col: u8,
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sc_code: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_key: Option<String>,
}

impl KeymapFile {
    fn from_profile(km: &KeymapProfile) -> Self {
        let mut keys = Vec::new();
        for (r, row) in km.cells.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                if let Some(action) = cell {
                    keys.push(KeymapFileEntry {
                        row: r as u8,
                        col: c as u8,
                        label: action.label.clone(),
                        sc_code: action.sc_code,
                        host_key: action.host_key.clone(),
                    });
                }
            }
        }
        Self {
            name: km.name.clone(),
            rows: km.rows,
            cols: km.cols,
            keys,
        }
    }

    fn into_profile(self) -> KeymapProfile {
        let mut km = KeymapProfile::empty(self.name, self.rows, self.cols);
        for entry in self.keys {
            km.set(
                entry.row,
                entry.col,
                Some(KeyAction {
                    label: entry.label,
                    sc_code: entry.sc_code,
                    host_key: entry.host_key,
                }),
            );
        }
        km
    }
}

fn parse_keymap_json(text: &str) -> Result<KeymapProfile, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("invalid JSON keymap: {e}"))?;
    let Some(obj) = value.as_object() else {
        return Err("invalid JSON keymap: expected a JSON object".to_string());
    };
    if obj.contains_key("keys") {
        serde_json::from_value::<KeymapFile>(value)
            .map(KeymapFile::into_profile)
            .map_err(|e| format!("invalid sparse keymap JSON: {e}"))
    } else if obj.contains_key("cells") {
        serde_json::from_value::<KeymapProfile>(value)
            .map_err(|e| format!("invalid matrix keymap JSON: {e}"))
    } else {
        Err("invalid JSON keymap: missing required 'keys' or 'cells' field".to_string())
    }
}

fn parse_keymap_toml(text: &str) -> Result<KeymapProfile, String> {
    toml::from_str::<KeymapFile>(text)
        .map(KeymapFile::into_profile)
        .map_err(|e| e.to_string())
}

/// `~/.config/sc6531e-emu/keymaps`.
pub fn keymaps_dir() -> PathBuf {
    crate::config::config_dir().join("keymaps")
}

/// Build a safe filename stem from a keymap display name.
pub fn slugify_keymap_name(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "custom-keymap".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Discover valid custom `.toml`/`.json` keymaps inside `keymaps_dir()`.
pub fn discover_custom_keymaps() -> Vec<(PathBuf, KeymapProfile)> {
    discover_custom_keymaps_in(&keymaps_dir())
}

/// Discover valid custom `.toml`/`.json` keymaps inside a given directory.
pub fn discover_custom_keymaps_in(dir: &Path) -> Vec<(PathBuf, KeymapProfile)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if !matches!(ext.as_deref(), Some("json") | Some("toml")) {
            continue;
        }
        if let Ok(km) = KeymapProfile::load_from_file(&path) {
            found.push((path, km));
        }
    }
    found.sort_by(|a, b| a.1.name.to_ascii_lowercase().cmp(&b.1.name.to_ascii_lowercase()));
    found
}

/// Delete a custom `.toml`/`.json` keymap file stored inside `dir`.
pub fn delete_custom_keymap_in(path: &Path, dir: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!("keymap file does not exist: {}", path.display()));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    if !matches!(ext.as_deref(), Some("json") | Some("toml")) {
        return Err(format!(
            "refusing to delete non-keymap file (expected .toml/.json): {}",
            path.display()
        ));
    }
    let canon_dir = std::fs::canonicalize(dir)
        .map_err(|e| format!("cannot resolve keymaps directory {}: {e}", dir.display()))?;
    let canon_path = std::fs::canonicalize(path)
        .map_err(|e| format!("cannot resolve keymap path {}: {e}", path.display()))?;
    if !canon_path.starts_with(&canon_dir) {
        return Err(format!(
            "refusing to delete keymap outside {}: {}",
            canon_dir.display(),
            path.display()
        ));
    }
    std::fs::remove_file(&canon_path)
        .map_err(|e| format!("cannot delete keymap {}: {e}", canon_path.display()))
}

/// Delete a custom `.toml`/`.json` keymap file from [`keymaps_dir`].
pub fn delete_custom_keymap(path: &Path) -> Result<(), String> {
    delete_custom_keymap_in(path, &keymaps_dir())
}

/// Parse an optional hex byte string (e.g. `"0x70"`, `"70"`, `"0X0d"`).
pub fn parse_hex_u8(s: &str) -> Result<u8, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("empty hex value".to_string());
    }
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u8::from_str_radix(hex, 16).map_err(|e| format!("invalid hex byte '{trimmed}': {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "sc6531e_keymap_test_{}_{}_{}",
            std::process::id(),
            nanos,
            name
        ))
    }

    #[test]
    fn preset_mixx_matches_firmware_table_04099dcc() {
        let mixx = KeymapProfile::preset_mixx();
        assert_eq!(mixx.rows, 5);
        assert_eq!(mixx.cols, 8);

        // Exact table at 0x0409_9DCC in flash-16MiB.bin:
        // row0: OK, LEFT, RIGHT, 7, 8, 9
        // row1: UP, 0x70, RSOFT, *, 0, #
        // row2: CALL, LSOFT, DOWN, 4, 5, 6
        // row3: none, none, 0x71, 1, 2, 3
        // row4: 0x75, 0x73, 0x74, 0x72
        let expected: &[(u8, u8, u8)] = &[
            // (sc_code, row, col)
            (sc_code::OK, 0, 0),
            (sc_code::LEFT, 0, 1),
            (sc_code::RIGHT, 0, 2),
            (sc_code::DIGIT_7, 0, 3),
            (sc_code::DIGIT_8, 0, 4),
            (sc_code::DIGIT_9, 0, 5),
            (sc_code::UP, 1, 0),
            (0x70, 1, 1),
            (sc_code::RSOFT, 1, 2),
            (sc_code::STAR, 1, 3),
            (sc_code::DIGIT_0, 1, 4),
            (sc_code::HASH, 1, 5),
            (sc_code::CALL, 2, 0),
            (sc_code::LSOFT, 2, 1),
            (sc_code::DOWN, 2, 2),
            (sc_code::DIGIT_4, 2, 3),
            (sc_code::DIGIT_5, 2, 4),
            (sc_code::DIGIT_6, 2, 5),
            (0x71, 3, 2),
            (sc_code::DIGIT_1, 3, 3),
            (sc_code::DIGIT_2, 3, 4),
            (sc_code::DIGIT_3, 3, 5),
            (0x75, 4, 0),
            (0x73, 4, 1),
            (0x74, 4, 2),
            (0x72, 4, 3),
        ];

        for &(sc, row, col) in expected {
            assert_eq!(
                mixx.lookup_by_sc_code(sc),
                Some(rc(row, col)),
                "sc=0x{sc:02X} expected ({row}, {col})"
            );
            assert_eq!(mixx.get(row, col).and_then(|a| a.sc_code), Some(sc));
        }

        assert!(mixx.get(3, 0).is_none());
        assert!(mixx.get(3, 1).is_none());
        assert!(mixx.get(4, 4).is_none());
        assert!(mixx.host_key_conflicts().is_empty());
    }

    #[test]
    fn preset_sc6531e_is_identity_for_canonical_keys() {
        let e = KeymapProfile::preset_sc6531e();
        let all = [
            key_code::LSOFT,
            key_code::RSOFT,
            key_code::DIAL,
            key_code::UP,
            key_code::DOWN,
            key_code::LEFT,
            key_code::RIGHT,
            key_code::CENTER,
            key_code::DIGIT_0,
            key_code::DIGIT_1,
            key_code::DIGIT_2,
            key_code::DIGIT_3,
            key_code::DIGIT_4,
            key_code::DIGIT_5,
            key_code::DIGIT_6,
            key_code::DIGIT_7,
            key_code::DIGIT_8,
            key_code::DIGIT_9,
            key_code::STAR,
            key_code::HASH,
        ];
        for code in all {
            assert_eq!(e.map_canonical_key(code), Some(code), "code=0x{code:02X}");
        }
        assert!(e.host_key_conflicts().is_empty());
    }

    #[test]
    fn json_and_toml_roundtrip_and_discovery() {
        let dir = temp_path("dir");
        std::fs::create_dir_all(&dir).unwrap();
        let mut km = KeymapProfile::preset_mixx();
        km.name = "My Custom MIXX".to_string();
        km.set(
            1,
            1,
            Some(KeyAction {
                label: "CAM".to_string(),
                sc_code: Some(0x70),
                host_key: Some("Q".to_string()),
            }),
        );

        let json_path = dir.join("custom.json");
        let toml_path = dir.join("custom.toml");
        km.save_to_file(&json_path).expect("save json");
        km.save_to_file(&toml_path).expect("save toml");

        let from_json = KeymapProfile::load_from_file(&json_path).expect("load json");
        let from_toml = KeymapProfile::load_from_file(&toml_path).expect("load toml");
        assert_eq!(from_json, km);
        assert_eq!(from_toml, km);
        assert_eq!(from_json.lookup_by_host_key("q"), Some((1, 1, rc(1, 1))));

        let found = discover_custom_keymaps_in(&dir);
        assert_eq!(found.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_key_conflict_detection_is_case_insensitive() {
        let mut km = KeymapProfile::empty("Conflict Test", 2, 2);
        km.set(
            0,
            0,
            Some(KeyAction {
                label: "A".to_string(),
                sc_code: Some(0x31),
                host_key: Some("Q".to_string()),
            }),
        );
        km.set(
            1,
            1,
            Some(KeyAction {
                label: "B".to_string(),
                sc_code: Some(0x32),
                host_key: Some("q".to_string()),
            }),
        );
        let conflicts = km.host_key_conflicts();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts.get("q"), Some(&vec![(0, 0), (1, 1)]));
    }

    #[test]
    fn cell_for_hw_code_ignores_empty_sentinel() {
        let km = KeymapProfile::preset_mixx();
        assert_eq!(km.cell_for_hw_code(0x08), None);
        assert_eq!(km.cell_for_hw_code(rc(0, 0)), Some((0, 0)));
        assert_eq!(km.cell_for_hw_code(rc(4, 3)), Some((4, 3)));
        assert_eq!(km.cell_for_hw_code(rc(5, 0)), None);
    }

    #[test]
    fn delete_custom_keymap_rejects_outside_dir_and_wrong_ext() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("sc6531e_km_del_{nonce}"));
        let dir = root.join("keymaps");
        std::fs::create_dir_all(&dir).unwrap();

        let outside = root.join("outside.toml");
        KeymapProfile::preset_mixx().save_to_file(&outside).unwrap();
        assert!(delete_custom_keymap_in(&outside, &dir).is_err());
        assert!(outside.is_file(), "outside file must not be deleted");

        let wrong_ext = dir.join("notes.txt");
        std::fs::write(&wrong_ext, "keep me").unwrap();
        assert!(delete_custom_keymap_in(&wrong_ext, &dir).is_err());
        assert!(wrong_ext.is_file(), "non-keymap file must not be deleted");

        let inside = dir.join("custom.json");
        KeymapProfile::preset_mixx().save_to_file(&inside).unwrap();
        delete_custom_keymap_in(&inside, &dir).expect("delete valid custom keymap");
        assert!(!inside.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_keymap_json_requires_explicit_schema() {
        let sparse = r#"{"name":"S","rows":2,"cols":2,"keys":[{"row":0,"col":0,"label":"OK"}]}"#;
        let km_s = parse_keymap_json(sparse).expect("parse sparse keys JSON");
        assert_eq!(km_s.get(0, 0).map(|a| a.label.as_str()), Some("OK"));

        let matrix = serde_json::to_string(&KeymapProfile::empty("M", 2, 2)).unwrap();
        assert!(parse_keymap_json(&matrix).is_ok(), "parse matrix cells JSON");

        let bogus = r#"{"name":"Bad","rows":2,"cols":2}"#;
        assert!(
            parse_keymap_json(bogus).is_err(),
            "object missing both 'keys' and 'cells' must be rejected"
        );
    }
}
