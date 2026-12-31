//! Interactive FAT32 "SD Image Editor" window.
//!
//! Edits happen against an in-memory virtual tree (plus a temporary extraction
//! directory for images opened from disk). Opened images can be MBR-partitioned
//! (FAT partition found via the partition table and addressed with mtools'
//! `image@@offset` syntax) or partitionless superfloppy images. Packaging writes
//! an MBR at sector 0 with one FAT32 LBA partition at LBA 2048 (what `sdboot1`
//! expects), shells out to `dosfstools`/`mtools` on a background thread, and
//! swaps the finished image into place atomically, so an existing `.img` is
//! never touched until the user explicitly clicks **Package**.

use super::dialogs::{self, DialogPathsResult};
use super::theme;
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontFamily, FontId, Layout, Margin, Pos2, Rect,
    RichText, Rounding, Sense, Shape, Stroke, Vec2,
};
use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MIN_IMAGE_MB: u64 = 32;
const MAX_IMAGE_MB: u64 = 2048;
const SECTOR_BYTES: u64 = 512;
/// First partition starts at LBA 2048 (1 MiB), matching `sdboot1`'s expectation.
pub const MBR_PARTITION_START_LBA: u64 = 2048;
pub const MBR_PARTITION_OFFSET: u64 = MBR_PARTITION_START_LBA * SECTOR_BYTES;
const MBR_PARTITION_TYPE_FAT32_LBA: u8 = 0x0C;
const FAT_PARTITION_TYPES: [u8; 6] = [0x01, 0x04, 0x06, 0x0B, 0x0C, 0x0E];

/// Build a 512-byte MBR containing one primary W95 FAT32 LBA (`0x0C`)
/// partition starting at LBA 2048 and spanning the rest of the image.
pub fn build_mbr(total_sectors: u64) -> [u8; 512] {
    let mut mbr = [0u8; 512];
    let start_lba = MBR_PARTITION_START_LBA;
    let sector_count = total_sectors
        .saturating_sub(start_lba)
        .min(u32::MAX as u64) as u32;
    // Disk signature (non-zero) at 0x1B8..0x1BC.
    mbr[0x1B8..0x1BC].copy_from_slice(b"SC65");
    let entry = &mut mbr[0x1BE..0x1CE];
    entry[0] = 0x00;
    // Start CHS for LBA 2048: head 32, sector 33, cylinder 0.
    entry[1..4].copy_from_slice(&[0x20, 0x21, 0x00]);
    entry[4] = MBR_PARTITION_TYPE_FAT32_LBA;
    // End CHS saturated (LBA-only partition entry).
    entry[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    entry[8..12].copy_from_slice(&(start_lba as u32).to_le_bytes());
    entry[12..16].copy_from_slice(&sector_count.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    mbr
}

/// Parse the byte offset of the first FAT partition from a 512-byte boot
/// sector. Returns `None` for a partitionless superfloppy FAT boot sector
/// (or an invalid signature / partition entry).
pub fn mbr_partition_offset(sector: &[u8]) -> Option<u64> {
    if sector.len() < SECTOR_BYTES as usize || sector[510] != 0x55 || sector[511] != 0xAA {
        return None;
    }
    for index in 0..4 {
        let start = 0x1BE + index * 16;
        let entry = &sector[start..start + 16];
        let status = entry[0];
        if status != 0x00 && status != 0x80 {
            continue;
        }
        if !FAT_PARTITION_TYPES.contains(&entry[4]) {
            continue;
        }
        let start_lba = u64::from(u32::from_le_bytes([
            entry[8], entry[9], entry[10], entry[11],
        ]));
        let sector_count = u64::from(u32::from_le_bytes([
            entry[12], entry[13], entry[14], entry[15],
        ]));
        if start_lba == 0 || sector_count == 0 {
            continue;
        }
        return Some(start_lba * SECTOR_BYTES);
    }
    None
}

/// Where a virtual tree entry came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryOrigin {
    /// Extracted from an existing image that was opened.
    Existing,
    /// Added, created, or renamed in the editor and not yet packaged.
    Staged,
}

impl EntryOrigin {
    const fn label(self) -> &'static str {
        match self {
            Self::Existing => "existing",
            Self::Staged => "newly staged",
        }
    }
}

/// One file leaf in the virtual FAT32 tree.
#[derive(Clone, Debug)]
pub struct SdFile {
    pub source: PathBuf,
    pub size: u64,
    pub origin: EntryOrigin,
}

/// A folder in the virtual FAT32 tree.
#[derive(Clone, Debug)]
pub struct SdDir {
    pub origin: EntryOrigin,
    pub dirs: BTreeMap<String, SdDir>,
    pub files: BTreeMap<String, SdFile>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeStats {
    pub dirs: usize,
    pub files: usize,
    pub bytes: u64,
}

impl SdDir {
    pub fn new(origin: EntryOrigin) -> Self {
        Self {
            origin,
            dirs: BTreeMap::new(),
            files: BTreeMap::new(),
        }
    }

    pub fn stats(&self) -> TreeStats {
        let mut totals = TreeStats {
            dirs: self.dirs.len(),
            files: self.files.len(),
            bytes: self.files.values().map(|f| f.size).sum(),
        };
        for sub in self.dirs.values() {
            let child = sub.stats();
            totals.dirs += child.dirs;
            totals.files += child.files;
            totals.bytes += child.bytes;
        }
        totals
    }

    fn resolve_dir(&self, path: &[String]) -> Option<&SdDir> {
        let mut current = self;
        for part in path {
            current = current.dirs.get(part)?;
        }
        Some(current)
    }

    fn resolve_dir_mut(&mut self, path: &[String]) -> Option<&mut SdDir> {
        let mut current = self;
        for part in path {
            current = current.dirs.get_mut(part)?;
        }
        Some(current)
    }

    /// Create a new empty staged folder inside `path`.
    pub fn mkdir(&mut self, path: &[String], name: &str) -> Result<(), String> {
        validate_entry_name(name)?;
        let place = display_path(path);
        let dir = self
            .resolve_dir_mut(path)
            .ok_or_else(|| format!("Folder {place} no longer exists"))?;
        if dir
            .dirs
            .keys()
            .chain(dir.files.keys())
            .any(|key| key.eq_ignore_ascii_case(name))
        {
            return Err(format!("An entry named '{name}' already exists in {place}"));
        }
        dir.dirs
            .insert(name.to_string(), SdDir::new(EntryOrigin::Staged));
        Ok(())
    }

    /// Rename a file or folder inside `path`.
    pub fn rename_entry(
        &mut self,
        path: &[String],
        old_name: &str,
        new_name: &str,
    ) -> Result<(), String> {
        validate_entry_name(new_name)?;
        let place = display_path(path);
        let dir = self
            .resolve_dir_mut(path)
            .ok_or_else(|| format!("Folder {place} no longer exists"))?;
        let conflict = dir
            .dirs
            .keys()
            .chain(dir.files.keys())
            .any(|key| key != old_name && key.eq_ignore_ascii_case(new_name));
        if conflict {
            return Err(format!(
                "An entry named '{new_name}' already exists in {place}"
            ));
        }
        if let Some(value) = dir.dirs.remove(old_name) {
            dir.dirs.insert(new_name.to_string(), value);
            return Ok(());
        }
        if let Some(value) = dir.files.remove(old_name) {
            dir.files.insert(new_name.to_string(), value);
            return Ok(());
        }
        Err(format!("Entry '{old_name}' was not found in {place}"))
    }

    /// Delete a file or a whole folder subtree inside `path`.
    pub fn delete_entry(&mut self, path: &[String], name: &str) -> bool {
        let Some(dir) = self.resolve_dir_mut(path) else {
            return false;
        };
        if dir.dirs.remove(name).is_some() {
            return true;
        }
        dir.files.remove(name).is_some()
    }

    /// Stage an external file or directory into `path`, recursively preserving
    /// folder contents. An entry with the same FAT32 name is replaced.
    pub fn add_external_path(
        &mut self,
        path: &[String],
        source: &Path,
    ) -> Result<AddSummary, String> {
        let symlink_meta = std::fs::symlink_metadata(source)
            .map_err(|e| format!("Cannot read {}: {e}", source.display()))?;
        if symlink_meta.file_type().is_symlink() {
            return Err(format!(
                "Symbolic links are not supported: {}",
                source.display()
            ));
        }
        let name_os = source
            .file_name()
            .ok_or_else(|| format!("{} has no file name", source.display()))?;
        let name = name_os
            .to_str()
            .ok_or_else(|| format!("{} has a non-UTF-8 file name", source.display()))?;
        validate_entry_name(name)?;
        let meta = std::fs::metadata(source)
            .map_err(|e| format!("Cannot read {}: {e}", source.display()))?;

        enum Prepared {
            File(SdFile),
            Dir(SdDir),
        }

        let prepared = if meta.is_dir() {
            Prepared::Dir(scan_dir(source, EntryOrigin::Staged, 0)?)
        } else if meta.is_file() {
            Prepared::File(SdFile {
                source: source.to_path_buf(),
                size: meta.len(),
                origin: EntryOrigin::Staged,
            })
        } else {
            return Err(format!("Unsupported file type: {}", source.display()));
        };

        let place = display_path(path);
        let dir = self
            .resolve_dir_mut(path)
            .ok_or_else(|| format!("Folder {place} no longer exists"))?;
        let replaced = dir
            .dirs
            .keys()
            .chain(dir.files.keys())
            .any(|key| key.eq_ignore_ascii_case(name));
        remove_ci(&mut dir.dirs, name);
        remove_ci(&mut dir.files, name);
        match prepared {
            Prepared::File(file) => {
                dir.files.insert(name.to_string(), file);
                Ok(AddSummary {
                    name: name.to_string(),
                    replaced,
                    files: 1,
                    dirs: 0,
                })
            }
            Prepared::Dir(sub) => {
                let stats = sub.stats();
                dir.dirs.insert(name.to_string(), sub);
                Ok(AddSummary {
                    name: name.to_string(),
                    replaced,
                    files: stats.files,
                    dirs: 1 + stats.dirs,
                })
            }
        }
    }
}

/// Outcome summary for one staged external path.
#[derive(Clone, Debug)]
pub struct AddSummary {
    pub name: String,
    pub replaced: bool,
    pub files: usize,
    pub dirs: usize,
}

fn remove_ci<T>(map: &mut BTreeMap<String, T>, name: &str) -> bool {
    let Some(key) = map
        .keys()
        .find(|key| key.eq_ignore_ascii_case(name))
        .cloned()
    else {
        return false;
    };
    map.remove(&key).is_some()
}

fn scan_dir(path: &Path, origin: EntryOrigin, depth: usize) -> Result<SdDir, String> {
    if depth > 64 {
        return Err(format!("Directory nesting is too deep at {}", path.display()));
    }
    let mut dir = SdDir::new(origin);
    let read_dir = std::fs::read_dir(path)
        .map_err(|e| format!("Cannot read folder {}: {e}", path.display()))?;
    let mut entries = Vec::new();
    for entry in read_dir {
        entries.push(entry.map_err(|e| format!("Cannot read folder {}: {e}", path.display()))?);
    }
    entries.sort_by_key(|entry| entry.file_name());
    let mut seen_ci = HashSet::new();
    for entry in entries {
        let name_os = entry.file_name();
        let name = name_os.to_str().ok_or_else(|| {
            format!(
                "Non-UTF-8 file name in folder {}: {}",
                path.display(),
                entry.path().display()
            )
        })?;
        validate_entry_name(name).map_err(|err| format!("{err} ({})", entry.path().display()))?;
        let key_ci = name.to_ascii_lowercase();
        if !seen_ci.insert(key_ci) {
            return Err(format!(
                "Case-insensitive FAT32 name collision for '{name}' in {}",
                path.display()
            ));
        }
        let file_type = entry
            .file_type()
            .map_err(|e| format!("Cannot inspect {}: {e}", entry.path().display()))?;
        if file_type.is_symlink() {
            return Err(format!(
                "Symbolic links are not supported: {}",
                entry.path().display()
            ));
        }
        if file_type.is_dir() {
            let sub = scan_dir(&entry.path(), origin, depth + 1)?;
            dir.dirs.insert(name.to_string(), sub);
        } else if file_type.is_file() {
            let size = entry
                .metadata()
                .map_err(|e| format!("Cannot inspect {}: {e}", entry.path().display()))?
                .len();
            dir.files.insert(
                name.to_string(),
                SdFile {
                    source: entry.path(),
                    size,
                    origin,
                },
            );
        } else {
            return Err(format!(
                "Unsupported filesystem entry: {}",
                entry.path().display()
            ));
        }
    }
    Ok(dir)
}

/// Validate a name for use as a FAT32 directory entry / mtools argument.
pub fn validate_entry_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Name cannot be empty".to_string());
    }
    if name == "." || name == ".." {
        return Err(format!("Invalid name '{name}'"));
    }
    if name.chars().count() > 255 {
        return Err("Name is too long for FAT32 (max 255 characters)".to_string());
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Err(format!(
            "FAT32 names cannot end with a space or a dot: '{name}'"
        ));
    }
    for ch in name.chars() {
        if ch.is_control()
            || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        {
            return Err(format!(
                "Name contains a character that FAT32/mtools cannot store: '{name}'"
            ));
        }
    }
    Ok(())
}

fn display_path(parts: &[String]) -> String {
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

/// Build an mtools internal path such as `::/sub dir/file name.txt`.
fn mtools_path(parts: &[String]) -> String {
    if parts.is_empty() {
        "::/".to_string()
    } else {
        format!("::/{}", parts.join("/"))
    }
}

fn inspect_dir_entries(tree: &SdDir) -> (Vec<Vec<String>>, Vec<(Vec<String>, &SdFile)>) {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    inspect_dir_entries_rec(tree, &mut Vec::new(), &mut dirs, &mut files);
    (dirs, files)
}

fn inspect_dir_entries_rec<'a>(
    dir: &'a SdDir,
    prefix: &mut Vec<String>,
    dirs: &mut Vec<Vec<String>>,
    files: &mut Vec<(Vec<String>, &'a SdFile)>,
) {
    for (name, sub) in &dir.dirs {
        prefix.push(name.clone());
        dirs.push(prefix.clone());
        inspect_dir_entries_rec(sub, prefix, dirs, files);
        prefix.pop();
    }
    for (name, file) in &dir.files {
        prefix.push(name.clone());
        files.push((prefix.clone(), file));
        prefix.pop();
    }
}

/// A pure command specification (kept testable without invoking tools).
#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandSpec {
    program: String,
    args: Vec<OsString>,
}

impl CommandSpec {
    fn new(program: impl Into<String>, args: Vec<OsString>) -> Self {
        Self {
            program: program.into(),
            args,
        }
    }
}

fn os(value: impl AsRef<OsStr>) -> OsString {
    value.as_ref().to_os_string()
}

fn mtools_image_arg(image: &Path, partition_offset: Option<u64>) -> OsString {
    let mut spec = image.as_os_str().to_os_string();
    if let Some(offset) = partition_offset {
        spec.push(format!("@@{offset}"));
    }
    spec
}

fn detect_partition_offset(image: &Path) -> Result<Option<u64>, String> {
    let mut file = std::fs::File::open(image)
        .map_err(|e| format!("Cannot read image {}: {e}", image.display()))?;
    let len = file
        .metadata()
        .map_err(|e| format!("Cannot inspect image {}: {e}", image.display()))?
        .len();
    if len < SECTOR_BYTES {
        return Err(format!(
            "{} is too small to be an SD card image ({len} bytes)",
            image.display()
        ));
    }
    let mut sector = [0u8; SECTOR_BYTES as usize];
    file.read_exact(&mut sector)
        .map_err(|e| format!("Cannot read boot sector of {}: {e}", image.display()))?;
    if let Some(offset) = mbr_partition_offset(&sector) {
        if offset >= len {
            return Err(format!(
                "MBR partition offset {offset} is beyond the end of {} ({len} bytes)",
                image.display()
            ));
        }
        return Ok(Some(offset));
    }
    Ok(None)
}

/// Format a standalone FAT32 volume of exactly `size_bytes`.
fn mkfs_command(program: &str, image: &Path, size_bytes: u64) -> CommandSpec {
    if program == "mformat" {
        let sectors = (size_bytes / SECTOR_BYTES).max(1);
        CommandSpec::new(
            "mformat",
            vec![
                os("-C"),
                os("-F"),
                os("-i"),
                image.as_os_str().to_os_string(),
                os("-T"),
                os(sectors.to_string()),
                os("--"),
                os("::"),
            ],
        )
    } else {
        let kib = (size_bytes / 1024).max(1);
        CommandSpec::new(
            program,
            vec![
                os("-F"),
                os("32"),
                os("-C"),
                os("--"),
                image.as_os_str().to_os_string(),
                os(kib.to_string()),
            ],
        )
    }
}

fn mcopy_extract_command(
    image: &Path,
    partition_offset: Option<u64>,
    extract_dir: &Path,
) -> CommandSpec {
    CommandSpec::new(
        "mcopy",
        vec![
            os("-s"),
            os("-i"),
            mtools_image_arg(image, partition_offset),
            os("--"),
            os("::/"),
            extract_dir.as_os_str().to_os_string(),
        ],
    )
}

fn mmd_command(
    image: &Path,
    partition_offset: Option<u64>,
    dir_parts: &[String],
) -> CommandSpec {
    CommandSpec::new(
        "mmd",
        vec![
            os("-i"),
            mtools_image_arg(image, partition_offset),
            os("--"),
            os(mtools_path(dir_parts)),
        ],
    )
}

fn mcopy_file_command(
    image: &Path,
    partition_offset: Option<u64>,
    source: &Path,
    dest_parts: &[String],
) -> CommandSpec {
    CommandSpec::new(
        "mcopy",
        vec![
            os("-i"),
            mtools_image_arg(image, partition_offset),
            os("--"),
            source.as_os_str().to_os_string(),
            os(mtools_path(dest_parts)),
        ],
    )
}

fn tool_exists(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(program).is_file())
}

fn pick_mkfs_program() -> &'static str {
    if tool_exists("mkfs.vfat") {
        "mkfs.vfat"
    } else if tool_exists("mkfs.fat") {
        "mkfs.fat"
    } else {
        "mformat"
    }
}

fn missing_package_tools() -> Vec<String> {
    let mut missing = Vec::new();
    if !["mkfs.vfat", "mkfs.fat", "mformat"]
        .iter()
        .any(|tool| tool_exists(tool))
    {
        missing.push("mkfs.vfat/mkfs.fat/mformat (dosfstools or mtools)".to_string());
    }
    for tool in ["mmd", "mcopy"] {
        if !tool_exists(tool) {
            missing.push(tool.to_string());
        }
    }
    missing
}

fn package_tools_error(missing: &[String]) -> String {
    format!(
        "Missing required FAT32 packaging tool(s): {}. Install dosfstools and mtools (for example: sudo apt install dosfstools mtools).",
        missing.join(", ")
    )
}

fn mtools_missing_message(tool: &str) -> String {
    format!(
        "Required tool '{tool}' is not installed. Install mtools and dosfstools (for example: sudo apt install dosfstools mtools)."
    )
}

fn execute_spec(spec: &CommandSpec) -> Result<(), String> {
    let output = Command::new(&spec.program)
        .args(&spec.args)
        .output()
        .map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                format!(
                    "Required tool '{}' is not installed. Install dosfstools and mtools (for example: sudo apt install dosfstools mtools).",
                    spec.program
                )
            } else {
                format!("Failed to launch {}: {e}", spec.program)
            }
        })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if !stderr.trim().is_empty() {
        stderr.trim().to_string()
    } else if !stdout.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        format!("exit status {}", output.status)
    };
    Err(format!("{} failed: {detail}", spec.program))
}

fn unique_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn validate_tree_names(dir: &SdDir) -> Result<(), String> {
    for (name, sub) in &dir.dirs {
        validate_entry_name(name)?;
        validate_tree_names(sub)?;
    }
    for name in dir.files.keys() {
        validate_entry_name(name)?;
    }
    Ok(())
}

#[cfg(test)]
fn package_tree(tree: &SdDir, size_mb: u64, dest: &Path) -> Result<u64, String> {
    let cancel = AtomicBool::new(false);
    package_tree_cancellable(tree, size_mb, dest, &cancel)
}

fn package_tree_cancellable(
    tree: &SdDir,
    size_mb: u64,
    dest: &Path,
    cancel: &AtomicBool,
) -> Result<u64, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Packaging cancelled.".to_string());
    }
    if size_mb < MIN_IMAGE_MB || size_mb > MAX_IMAGE_MB {
        return Err(format!(
            "Image size must be between {MIN_IMAGE_MB} and {MAX_IMAGE_MB} MB"
        ));
    }
    #[cfg(target_os = "windows")]
    {
        validate_tree_names(tree)?;
        let (_dirs, files) = inspect_dir_entries(tree);
        for (parts, file) in &files {
            let meta = std::fs::metadata(&file.source).map_err(|e| {
                format!(
                    "Source file {} (for {}) is missing or unreadable: {e}",
                    file.source.display(),
                    mtools_path(parts)
                )
            })?;
            if !meta.is_file() {
                return Err(format!(
                    "Source path {} (for {}) is not a regular file",
                    file.source.display(),
                    mtools_path(parts)
                ));
            }
        }
        if dest.file_name().is_none() {
            return Err("Output path needs a file name".to_string());
        }
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create output folder {}: {e}", parent.display()))?;
        let file_name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sd.img".to_string());
        let tmp = parent.join(format!(
            ".{file_name}.tmp-{}-{}",
            std::process::id(),
            unique_nanos()
        ));
        let _ = std::fs::remove_file(&tmp);
        let res = super::fat32::package_fat32_native(tree, size_mb, &tmp, cancel).and_then(|sz| {
            if cancel.load(Ordering::Relaxed) {
                return Err("Packaging cancelled.".to_string());
            }
            if dest.exists() {
                let _ = std::fs::remove_file(dest);
            }
            std::fs::rename(&tmp, dest).map_err(|e| {
                format!(
                    "Could not replace {} from {}: {e}",
                    dest.display(),
                    tmp.display()
                )
            })?;
            Ok(sz)
        });
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        return res;
    }

    #[cfg(not(target_os = "windows"))]
    {

    if dest.to_string_lossy().contains("@@") {
        return Err("Output path cannot contain '@@' (reserved by mtools syntax)".to_string());
    }
    let missing = missing_package_tools();
    if !missing.is_empty() {
        return Err(package_tools_error(&missing));
    }
    validate_tree_names(tree)?;

    let (dirs, files) = inspect_dir_entries(tree);
    for (parts, file) in &files {
        let meta = std::fs::metadata(&file.source).map_err(|e| {
            format!(
                "Source file {} (for {}) is missing or unreadable: {e}",
                file.source.display(),
                mtools_path(parts)
            )
        })?;
        if !meta.is_file() {
            return Err(format!(
                "Source path {} (for {}) is not a regular file",
                file.source.display(),
                mtools_path(parts)
            ));
        }
    }
    if dest.file_name().is_none() {
        return Err("Output path needs a file name".to_string());
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("Cannot create output folder {}: {e}", parent.display()))?;
    let file_name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sd.img".to_string());
    let tmp = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        unique_nanos()
    ));
    let part_tmp = parent.join(format!(
        ".{file_name}.part-{}-{}",
        std::process::id(),
        unique_nanos()
    ));
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_file(&part_tmp);

    let total_bytes = size_mb.saturating_mul(1024 * 1024);
    let total_sectors = total_bytes / SECTOR_BYTES;
    let part_bytes = total_bytes - MBR_PARTITION_OFFSET;

    let result = (|| -> Result<(), String> {
        let mkfs_program = pick_mkfs_program();
        execute_spec(&mkfs_command(mkfs_program, &part_tmp, part_bytes))?;
        let part_len = std::fs::metadata(&part_tmp)
            .map_err(|e| format!("Cannot inspect formatted partition {}: {e}", part_tmp.display()))?
            .len();
        if part_len != part_bytes {
            return Err(format!(
                "Formatted partition {} has {} bytes, expected {part_bytes}",
                part_tmp.display(),
                part_len
            ));
        }

        // Assemble a proper MBR disk image: MBR at sector 0, FAT32 partition at 1 MiB.
        let mbr = build_mbr(total_sectors);
        let mut disk = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| format!("Cannot create temporary disk image {}: {e}", tmp.display()))?;
        disk.set_len(total_bytes)
            .map_err(|e| format!("Cannot size temporary disk image {}: {e}", tmp.display()))?;
        disk.seek(SeekFrom::Start(0))
            .map_err(|e| format!("Cannot seek temporary disk image {}: {e}", tmp.display()))?;
        disk.write_all(&mbr)
            .map_err(|e| format!("Cannot write MBR to {}: {e}", tmp.display()))?;
        disk.seek(SeekFrom::Start(MBR_PARTITION_OFFSET))
            .map_err(|e| format!("Cannot seek partition area of {}: {e}", tmp.display()))?;
        let mut part = std::fs::File::open(&part_tmp)
            .map_err(|e| format!("Cannot read formatted partition {}: {e}", part_tmp.display()))?;
        let copied = std::io::copy(&mut part, &mut disk)
            .map_err(|e| format!("Cannot write partition to {}: {e}", tmp.display()))?;
        if copied != part_bytes {
            return Err(format!(
                "Wrote {copied} partition bytes to {}, expected {part_bytes}",
                tmp.display()
            ));
        }
        disk.flush()
            .map_err(|e| format!("Cannot flush temporary disk image {}: {e}", tmp.display()))?;
        drop(part);
        drop(disk);
        let _ = std::fs::remove_file(&part_tmp);

        let partition_offset = Some(MBR_PARTITION_OFFSET);
        for parts in &dirs {
            if cancel.load(Ordering::Relaxed) {
                return Err("Packaging cancelled.".to_string());
            }
            execute_spec(&mmd_command(&tmp, partition_offset, parts))?;
        }
        for (parts, file) in &files {
            if cancel.load(Ordering::Relaxed) {
                return Err("Packaging cancelled.".to_string());
            }
            execute_spec(&mcopy_file_command(&tmp, partition_offset, &file.source, parts))?;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("Packaging cancelled.".to_string());
        }
        std::fs::rename(&tmp, dest).map_err(|e| {
            format!(
                "Could not atomically replace {} from {}: {e}",
                dest.display(),
                tmp.display()
            )
        })?;
        Ok(())
    })();

    let _ = std::fs::remove_file(&part_tmp);
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    let size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    Ok(size)
    }
}

fn extract_image_tree(
    image: &Path,
    partition_offset: Option<u64>,
    extract_dir: &Path,
) -> Result<SdDir, String> {
    #[cfg(target_os = "windows")]
    {
        super::fat32::extract_fat32_native(image, partition_offset, extract_dir)?;
        return scan_dir(extract_dir, EntryOrigin::Existing, 0);
    }
    #[cfg(not(target_os = "windows"))]
    {
        if partition_offset.is_some() && image.to_string_lossy().contains("@@") {
            return Err(format!(
                "Cannot open MBR image whose path contains '@@' (reserved by mtools): {}",
                image.display()
            ));
        }
        if !tool_exists("mcopy") {
            return Err(mtools_missing_message("mcopy"));
        }
        std::fs::File::open(image)
            .map_err(|e| format!("Cannot read image {}: {e}", image.display()))?;
        execute_spec(&mcopy_extract_command(image, partition_offset, extract_dir))?;
        scan_dir(extract_dir, EntryOrigin::Existing, 0)
    }
}

fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MIB {
        format!("{:.1} KiB", b / KIB)
    } else if b < GIB {
        format!("{:.1} MiB", b / MIB)
    } else {
        format!("{:.2} GiB", b / GIB)
    }
}

fn default_save_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(appdata) = std::env::var_os("LOCALAPPDATA")
        && !appdata.is_empty()
    {
        return PathBuf::from(appdata).join("sc6531e-emu").join("sd.img");
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return base.join("sc6531e-emu").join("sd.img");
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("sc6531e-emu")
            .join("sd.img");
    }
    PathBuf::from("sd.img")
}

fn expand_user_path(text: &str) -> PathBuf {
    let trimmed = text.trim();
    if trimmed == "~" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(trimmed));
    }
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

fn ensure_img_extension(mut path: PathBuf) -> PathBuf {
    if path.extension().is_none() {
        path.set_extension("img");
    }
    path
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusKind {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug)]
struct StatusMessage {
    text: String,
    kind: StatusKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SdDialogKind {
    OpenImage,
    SaveAs,
    AddFiles,
    AddFolder,
}

struct PendingSdDialog {
    kind: SdDialogKind,
    rx: Receiver<DialogPathsResult>,
}

enum SdTaskResult {
    Opened {
        tree: SdDir,
        extract_dir: PathBuf,
        source: PathBuf,
        size_mb: u64,
    },
    Packaged {
        path: PathBuf,
        attach: bool,
        size_bytes: u64,
    },
    Failed(String),
}

struct SdTask {
    label: String,
    rx: Receiver<SdTaskResult>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

/// What the main app should do after drawing the editor window.
#[derive(Clone, Debug, Default)]
pub struct SdEditorUiResult {
    pub attach_path: Option<PathBuf>,
    pub close: bool,
}

enum ListedEntry {
    Dir {
        name: String,
        size: u64,
        files: usize,
        dirs: usize,
        origin: EntryOrigin,
    },
    File {
        name: String,
        size: u64,
        origin: EntryOrigin,
    },
}

/// State for one open SD Image Editor window (owns its temporary workspace).
pub struct SdEditor {
    tree: SdDir,
    current_dir: Vec<String>,
    new_folder_name: String,
    rename_target: Option<String>,
    rename_text: String,
    rename_needs_focus: bool,
    image_size_mb: u64,
    open_image_path: Option<PathBuf>,
    save_path_text: String,
    status: Option<StatusMessage>,
    task: Option<SdTask>,
    pending_dialog: Option<PendingSdDialog>,
    work_dir: PathBuf,
    current_extract_dir: Option<PathBuf>,
    extract_nonce: u64,
}

impl SdEditor {
    pub fn new() -> Self {
        let mut editor = Self {
            tree: SdDir::new(EntryOrigin::Existing),
            current_dir: Vec::new(),
            new_folder_name: String::new(),
            rename_target: None,
            rename_text: String::new(),
            rename_needs_focus: false,
            image_size_mb: 32,
            open_image_path: None,
            save_path_text: default_save_path().display().to_string(),
            status: None,
            task: None,
            pending_dialog: None,
            work_dir: PathBuf::new(),
            current_extract_dir: None,
            extract_nonce: 0,
        };
        match editor.ensure_work_dir() {
            Ok(_) => {
                editor.set_info(format!(
                    "New empty {} MB FAT32 image. Add files/folders, set a Save Location, then Package.",
                    editor.image_size_mb
                ));
            }
            Err(err) => editor.set_error(err),
        }
        editor
    }

    pub fn set_success(&mut self, text: impl Into<String>) {
        self.status = Some(StatusMessage {
            text: text.into(),
            kind: StatusKind::Success,
        });
    }

    pub fn set_error(&mut self, text: impl Into<String>) {
        self.status = Some(StatusMessage {
            text: text.into(),
            kind: StatusKind::Error,
        });
    }

    pub fn set_info(&mut self, text: impl Into<String>) {
        self.status = Some(StatusMessage {
            text: text.into(),
            kind: StatusKind::Info,
        });
    }

    fn ensure_work_dir(&mut self) -> Result<PathBuf, String> {
        if self.work_dir.as_os_str().is_empty() {
            let dir = std::env::temp_dir().join(format!(
                "sc6531e-sd-editor-{}-{}",
                std::process::id(),
                unique_nanos()
            ));
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("Cannot create SD staging folder {}: {e}", dir.display()))?;
            self.work_dir = dir;
        } else if !self.work_dir.exists() {
            std::fs::create_dir_all(&self.work_dir).map_err(|e| {
                format!(
                    "Cannot recreate SD staging folder {}: {e}",
                    self.work_dir.display()
                )
            })?;
        }
        Ok(self.work_dir.clone())
    }

    fn remove_current_extract(&mut self) {
        if let Some(old) = self.current_extract_dir.take()
            && old != self.work_dir
            && old.exists()
        {
            let _ = std::fs::remove_dir_all(old);
        }
    }

    fn current_rows(&self) -> Vec<ListedEntry> {
        let Some(dir) = self.tree.resolve_dir(&self.current_dir) else {
            return Vec::new();
        };
        let mut rows = Vec::with_capacity(dir.dirs.len() + dir.files.len());
        for (name, sub) in &dir.dirs {
            let stats = sub.stats();
            rows.push(ListedEntry::Dir {
                name: name.clone(),
                size: stats.bytes,
                files: stats.files,
                dirs: stats.dirs,
                origin: sub.origin,
            });
        }
        for (name, file) in &dir.files {
            rows.push(ListedEntry::File {
                name: name.clone(),
                size: file.size,
                origin: file.origin,
            });
        }
        rows
    }

    fn source_start_dir(&self) -> Option<PathBuf> {
        self.open_image_path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(|| {
                expand_user_path(&self.save_path_text)
                    .parent()
                    .map(Path::to_path_buf)
            })
    }

    fn add_external_paths(&mut self, paths: &[PathBuf]) {
        let dir = self.current_dir.clone();
        let mut added = 0usize;
        let mut replaced = 0usize;
        let mut files = 0usize;
        let mut dirs = 0usize;
        let mut errors = Vec::new();
        for path in paths {
            match self.tree.add_external_path(&dir, path) {
                Ok(summary) => {
                    added += 1;
                    if summary.replaced {
                        replaced += 1;
                    }
                    files += summary.files;
                    dirs += summary.dirs;
                }
                Err(err) => errors.push(err),
            }
        }
        let place = format!("SD:{}", display_path(&dir));
        if errors.is_empty() {
            let replaced_note = if replaced > 0 {
                format!(" ({replaced} replaced)")
            } else {
                String::new()
            };
            self.set_success(format!(
                "Staged {added} item(s) into {place}: {files} file(s), {dirs} folder(s){replaced_note}."
            ));
        } else if added == 0 {
            self.set_error(errors.join(" | "));
        } else {
            self.set_info(format!(
                "Staged {added} item(s) into {place}; {} failed: {}",
                errors.len(),
                errors.join(" | ")
            ));
        }
    }

    fn new_image(&mut self) {
        self.remove_current_extract();
        self.tree = SdDir::new(EntryOrigin::Existing);
        self.current_dir.clear();
        self.rename_target = None;
        self.rename_text.clear();
        self.new_folder_name.clear();
        self.open_image_path = None;
        self.save_path_text = default_save_path().display().to_string();
        self.set_info(format!(
            "Started a new empty {} MB FAT32 image tree. Add files/folders, set a Save Location, then Package.",
            self.image_size_mb
        ));
    }

    fn apply_opened(
        &mut self,
        tree: SdDir,
        extract_dir: PathBuf,
        source: PathBuf,
        size_mb: u64,
    ) {
        let old = self.current_extract_dir.replace(extract_dir);
        self.tree = tree;
        self.current_dir.clear();
        self.rename_target = None;
        self.rename_text.clear();
        self.rename_needs_focus = false;
        self.new_folder_name.clear();
        self.open_image_path = Some(source.clone());
        let out_of_range = !(MIN_IMAGE_MB..=MAX_IMAGE_MB).contains(&size_mb);
        self.image_size_mb = size_mb.clamp(MIN_IMAGE_MB, MAX_IMAGE_MB);
        if out_of_range {
            // Avoid silently truncating/resizing an existing image outside 32..=2048 MB.
            self.save_path_text.clear();
        } else {
            self.save_path_text = source.display().to_string();
        }
        if let Some(old) = old
            && old != self.work_dir
            && old.exists()
        {
            let _ = std::fs::remove_dir_all(old);
        }
        let stats = self.tree.stats();
        if out_of_range {
            self.set_error(format!(
                "Opened {} ({size_mb} MB, {} folders, {} files). Size is outside {MIN_IMAGE_MB}..={MAX_IMAGE_MB} MB, so Save Location was cleared to prevent accidental resize/truncation.",
                source.display(),
                stats.dirs,
                stats.files
            ));
        } else {
            self.set_success(format!(
                "Opened {} ({} folders, {} files). Output location set to the opened image; click Package to write changes.",
                source.display(),
                stats.dirs,
                stats.files
            ));
        }
    }

    fn start_open_image(&mut self, ctx: &egui::Context, image: PathBuf) {
        if self.task.is_some() {
            return;
        }
        match std::fs::metadata(&image) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                self.set_error(format!("{} is not a regular file.", image.display()));
                return;
            }
            Err(err) => {
                self.set_error(format!("Cannot read {}: {err}", image.display()));
                return;
            }
        }
        if !tool_exists("mcopy") {
            self.set_error(mtools_missing_message("mcopy"));
            return;
        }
        let partition_offset = match detect_partition_offset(&image) {
            Ok(offset) => offset,
            Err(err) => {
                self.set_error(err);
                return;
            }
        };
        let layout = match partition_offset {
            Some(offset) => format!(
                "MBR partition 1 at LBA {} (byte offset {offset})",
                offset / SECTOR_BYTES
            ),
            None => "superfloppy (no MBR partition table)".to_string(),
        };
        let base = match self.ensure_work_dir() {
            Ok(base) => base,
            Err(err) => {
                self.set_error(err);
                return;
            }
        };
        self.extract_nonce += 1;
        let extract_dir = base.join(format!("extract_{}", self.extract_nonce));
        if let Err(err) = std::fs::create_dir_all(&extract_dir) {
            self.set_error(format!(
                "Cannot create extraction folder {}: {err}",
                extract_dir.display()
            ));
            return;
        }
        let size_mb = std::fs::metadata(&image)
            .map(|m| m.len().div_ceil(1024 * 1024).max(1))
            .unwrap_or(MIN_IMAGE_MB);
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        let task_dir = extract_dir.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        self.set_info(format!(
            "Extracting {} via mcopy (read-only, {layout})…",
            image.display()
        ));
        let handle = std::thread::spawn(move || {
            let result = match extract_image_tree(&image, partition_offset, &task_dir) {
                Ok(_tree) if cancel_worker.load(Ordering::Relaxed) => {
                    let _ = std::fs::remove_dir_all(&task_dir);
                    SdTaskResult::Failed("Extraction cancelled.".to_string())
                }
                Ok(tree) => SdTaskResult::Opened {
                    tree,
                    extract_dir: task_dir,
                    source: image,
                    size_mb,
                },
                Err(err) => {
                    let _ = std::fs::remove_dir_all(&task_dir);
                    SdTaskResult::Failed(err)
                }
            };
            let _ = tx.send(result);
            repaint_ctx.request_repaint();
        });
        self.task = Some(SdTask {
            label: "Extracting image contents…".to_string(),
            rx,
            cancel,
            handle: Some(handle),
        });
    }

    fn start_package(&mut self, ctx: &egui::Context, attach: bool) {
        if self.task.is_some() {
            return;
        }
        let raw = self.save_path_text.trim();
        if raw.is_empty() {
            self.set_error("Choose an output .img Save Location before packaging.");
            return;
        }
        let dest = expand_user_path(raw);
        if dest.is_dir() {
            self.set_error(format!(
                "Output path {} is a directory; choose a file name.",
                dest.display()
            ));
            return;
        }
        if dest.file_name().is_none() {
            self.set_error("Output path needs a file name (for example sd.img).");
            return;
        }
        let missing = missing_package_tools();
        if !missing.is_empty() {
            self.set_error(package_tools_error(&missing));
            return;
        }
        if dest.to_string_lossy().contains("@@") {
            self.set_error("Output path cannot contain '@@' (reserved by mtools syntax).");
            return;
        }
        self.save_path_text = dest.display().to_string();
        let tree = self.tree.clone();
        let size_mb = self.image_size_mb;
        let out_path = dest.clone();
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        self.set_info(format!(
            "Packaging {} MB FAT32 image to {} (existing output untouched until atomic replace)…",
            size_mb,
            dest.display()
        ));
        let handle = std::thread::spawn(move || {
            let result = match package_tree_cancellable(&tree, size_mb, &out_path, &cancel_worker) {
                Ok(size_bytes) => SdTaskResult::Packaged {
                    path: out_path,
                    attach,
                    size_bytes,
                },
                Err(err) => SdTaskResult::Failed(err),
            };
            let _ = tx.send(result);
            repaint_ctx.request_repaint();
        });
        self.task = Some(SdTask {
            label: "Packaging FAT32 image…".to_string(),
            rx,
            cancel,
            handle: Some(handle),
        });
    }

    fn poll_task(&mut self, ctx: &egui::Context) -> Option<PathBuf> {
        let Some(task) = self.task.as_ref() else {
            return None;
        };
        let result = match task.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(30));
                return None;
            }
            Err(TryRecvError::Disconnected) => {
                self.task = None;
                self.set_error("Background task ended unexpectedly before returning a result.");
                return None;
            }
        };
        self.task = None;
        match result {
            SdTaskResult::Opened {
                tree,
                extract_dir,
                source,
                size_mb,
            } => {
                self.apply_opened(tree, extract_dir, source, size_mb);
                None
            }
            SdTaskResult::Packaged {
                path,
                attach,
                size_bytes,
            } => {
                let message = format!(
                    "Packaged FAT32 image {} ({}).",
                    path.display(),
                    format_size(size_bytes)
                );
                if attach {
                    self.set_info(format!("{message} Attaching to profile…"));
                    Some(path)
                } else {
                    self.set_success(message);
                    None
                }
            }
            SdTaskResult::Failed(err) => {
                self.set_error(err);
                None
            }
        }
    }

    fn poll_dialog(&mut self, ctx: &egui::Context) {
        let Some(kind) = self.pending_dialog.as_ref().map(|p| p.kind) else {
            return;
        };
        let outcome = match self.pending_dialog.as_ref().expect("checked above").rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(80));
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.pending_dialog = None;
                self.set_error("File dialog thread ended unexpectedly.");
                return;
            }
        };
        self.pending_dialog = None;
        if let Some(err) = outcome.error {
            self.set_error(err);
            return;
        }
        if outcome.paths.is_empty() {
            return;
        }
        match kind {
            SdDialogKind::OpenImage => {
                let path = outcome.paths[0].clone();
                self.start_open_image(ctx, path);
            }
            SdDialogKind::SaveAs => {
                let path = ensure_img_extension(outcome.paths[0].clone());
                self.save_path_text = path.display().to_string();
                self.set_success(format!(
                    "Save location set to {} (nothing is written until Package).",
                    path.display()
                ));
            }
            SdDialogKind::AddFiles => {
                self.add_external_paths(&outcome.paths);
            }
            SdDialogKind::AddFolder => {
                let path = outcome.paths[0].clone();
                self.add_external_paths(std::slice::from_ref(&path));
            }
        }
    }

    fn handle_drops(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        if self.task.is_some() || self.pending_dialog.is_some() {
            self.set_info(
                "Please wait for the current dialog/background task to finish before dropping files.",
            );
            return;
        }
        let mut paths = Vec::new();
        let mut unsupported = 0usize;
        for file in dropped {
            if let Some(path) = file.path {
                paths.push(path);
            } else {
                unsupported += 1;
            }
        }
        if paths.is_empty() {
            if unsupported > 0 {
                self.set_error(
                    "Dropped items had no filesystem path (only local files/folders are supported).",
                );
            }
            return;
        }
        self.add_external_paths(&paths);
        if unsupported > 0 {
            self.set_info(format!(
                "{} dropped item(s) were ignored (no local filesystem path).",
                unsupported
            ));
        }
    }

    /// Draw the window for this frame and poll background work/pickers.
    pub fn show(&mut self, ctx: &egui::Context) -> SdEditorUiResult {
        self.handle_drops(ctx);
        let attach_path = self.poll_task(ctx);
        self.poll_dialog(ctx);

        let mut open = true;
        let mut close_clicked = false;
        egui::Window::new("SD Image Editor — FAT32")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(SD_WINDOW_DEFAULT_SIZE)
            .min_size(SD_WINDOW_MIN_SIZE)
            .show(ctx, |ui| {
                close_clicked = self.ui_contents(ctx, ui);
            });
        SdEditorUiResult {
            attach_path,
            close: !open || close_clicked,
        }
    }

    fn ui_contents(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) -> bool {
        let busy = self.task.is_some() || self.pending_dialog.is_some();
        let mut new_image_clicked = false;
        let mut open_image_dialog = false;
        let mut save_as_dialog = false;
        let mut add_files_dialog = false;
        let mut add_folder_dialog = false;
        let mut package_clicked = false;
        let mut package_attach_clicked = false;
        let mut create_folder_clicked = false;
        let mut enter_dir: Option<String> = None;
        let mut rename_start: Option<String> = None;
        let mut rename_commit: Option<String> = None;
        let mut rename_cancel = false;
        let mut delete_name: Option<String> = None;
        let mut nav_target: Option<Vec<String>> = None;
        let mut go_up = false;
        let mut close_clicked = false;

        // Compact control metrics for dense, card-grouped content.
        ui.spacing_mut().interact_size.y = 26.0;
        ui.spacing_mut().button_padding = Vec2::new(10.0, 4.0);
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);

        let status = self.status.clone();
        let task_label = self.task.as_ref().map(|task| task.label.clone());
        let pending_dialog = self.pending_dialog.is_some();

        // Status banner + footer are pinned at the bottom of the window.
        egui::TopBottomPanel::bottom("sd_editor_bottom")
            .frame(
                egui::Frame::none()
                    .fill(theme::PANEL)
                    .inner_margin(Margin {
                        left: 0.0,
                        right: 0.0,
                        top: 6.0,
                        bottom: 0.0,
                    }),
            )
            .show_inside(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                let mut above_footer = false;
                if let Some(status) = &status {
                    match status.kind {
                        StatusKind::Info => {
                            let _ = theme::info_banner(ui, &status.text);
                        }
                        StatusKind::Success => {
                            let _ = theme::success_banner(ui, &status.text);
                        }
                        StatusKind::Error => {
                            let _ = theme::error_banner(ui, &status.text);
                        }
                    }
                    above_footer = true;
                }
                if let Some(label) = &task_label {
                    if above_footer {
                        ui.add_space(4.0);
                    }
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add(
                            egui::Label::new(RichText::new(label).color(theme::TEXT))
                                .wrap(true)
                                .selectable(false),
                        );
                    });
                    above_footer = true;
                } else if pending_dialog {
                    if above_footer {
                        ui.add_space(4.0);
                    }
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add(
                            egui::Label::new(
                                RichText::new("Waiting for native file dialog…")
                                    .color(theme::TEXT),
                            )
                            .selectable(false),
                        );
                    });
                    above_footer = true;
                }
                if above_footer {
                    ui.add_space(4.0);
                }
                ui.separator();
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                    if ui.button("Close").clicked() {
                        close_clicked = true;
                    }
                    ui.add(
                        egui::Label::new(
                            RichText::new("Staged edits apply on Package.")
                                .small()
                                .color(theme::MUTED),
                        )
                        .wrap(false)
                        .selectable(false),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().button_padding = Vec2::new(12.0, 5.0);
                        if ui
                            .add_enabled_ui(!busy, |ui| {
                                theme::primary_button(ui, "Package & Attach to Profile (sd)")
                            })
                            .inner
                            .clicked()
                        {
                            package_attach_clicked = true;
                        }
                        if ui
                            .add_enabled(!busy, egui::Button::new("Package").wrap(false))
                            .clicked()
                        {
                            package_clicked = true;
                        }
                    });
                });
            });

        // ------------------------------------------------------------------
        // Image bar card: size presets, clearly labeled custom size (MB),
        // New Image + Open Existing grouped together.
        // ------------------------------------------------------------------
        theme::section_card(ui, "", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                ui.add(
                    egui::Label::new(RichText::new("Size:").color(theme::MUTED))
                        .selectable(false),
                );
                for preset in [32u64, 64, 128] {
                    if theme::pill_toggle(
                        ui,
                        format!("{preset} MB"),
                        self.image_size_mb == preset,
                    )
                    .clicked()
                    {
                        self.image_size_mb = preset;
                    }
                }
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(RichText::new("Custom:").color(theme::MUTED))
                        .selectable(false),
                );
                ui.add(
                    egui::DragValue::new(&mut self.image_size_mb)
                        .clamp_range(MIN_IMAGE_MB..=MAX_IMAGE_MB)
                        .speed(1.0)
                        .suffix(" MB"),
                );
                ui.add_space(4.0);
                if ui
                    .add_enabled(!busy, egui::Button::new("New Image").wrap(false))
                    .clicked()
                {
                    new_image_clicked = true;
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Open Existing .img…").wrap(false),
                    )
                    .clicked()
                {
                    open_image_dialog = true;
                }
            });
        });

        // ------------------------------------------------------------------
        // Output card: full-width Output .img field + right-aligned Save As.
        // ------------------------------------------------------------------
        ui.add_space(6.0);
        let open_source = self.open_image_path.clone();
        theme::section_card(ui, "Output", |ui| {
            // Compute the row budget once from the card's inner width. Reserve
            // explicit label/button columns and the TextEdit frame margin so no
            // available-width feedback can ratchet the window wider each frame.
            let card_w = ui.available_width();
            const OUTPUT_LABEL_W: f32 = 82.0;
            const SAVE_AS_W: f32 = 92.0;
            const TEXT_EDIT_MARGIN_X: f32 = 8.0;
            const OUTPUT_ROW_H: f32 = 26.0;
            let spacing_x = ui.spacing().item_spacing.x;
            let field_inner_w = (card_w
                - OUTPUT_LABEL_W
                - SAVE_AS_W
                - spacing_x * 2.0
                - TEXT_EDIT_MARGIN_X)
                .max(72.0);
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(OUTPUT_LABEL_W, OUTPUT_ROW_H),
                    Layout::left_to_right(Align::Center).with_main_justify(true),
                    |ui| {
                        ui.add(
                            egui::Label::new(RichText::new("Output .img").color(theme::MUTED))
                                .selectable(false),
                        );
                    },
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.save_path_text)
                        .desired_width(field_inner_w)
                        .margin(Margin::symmetric(4.0, 2.0))
                        .hint_text("~/.local/share/sc6531e-emu/sd.img"),
                );
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Save As…")
                            .wrap(false)
                            .min_size(Vec2::new(SAVE_AS_W, 0.0)),
                    )
                    .clicked()
                {
                    save_as_dialog = true;
                }
            });
            if let Some(source) = &open_source {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let _ = theme::badge(
                        ui,
                        "read-only source",
                        theme::BADGE_INFO_FG,
                        theme::BADGE_INFO_BG,
                    );
                    let text = source.display().to_string();
                    let _ = ui
                        .add(
                            egui::Label::new(
                                RichText::new(text.as_str())
                                    .small()
                                    .color(theme::MUTED),
                            )
                            .truncate(true)
                            .selectable(false),
                        )
                        .on_hover_text(text);
                });
            }
        });

        // ------------------------------------------------------------------
        // Browser toolbar: Up + clickable breadcrumbs + right-aligned counts,
        // then grouped add actions and inline New Folder.
        // ------------------------------------------------------------------
        ui.add_space(6.0);
        let stats = self.tree.stats();
        let current_dir = self.current_dir.clone();
        let current_label = format!("SD:{}", display_path(&current_dir));
        theme::section_card(ui, "", |ui| {
            // Pin the summary to the right and give breadcrumbs the remaining
            // width in a horizontal scroll strip. This keeps deep paths from
            // forcing the resizable window wider while every pill stays
            // reachable (and the newest segment is visible by default).
            let summary = format!(
                "{} folders · {} files · {} total",
                stats.dirs,
                stats.files,
                format_size(stats.bytes)
            );
            let small_font = egui::TextStyle::Small.resolve(ui.style());
            let summary_w = ui
                .fonts(|fonts| {
                    fonts
                        .layout_no_wrap(summary.clone(), small_font, theme::MUTED)
                        .size()
                        .x
                })
                .ceil()
                + 2.0;
            const NAV_ROW_H: f32 = 26.0;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if ui
                    .add_enabled(
                        !busy && !current_dir.is_empty(),
                        egui::Button::new("Up").wrap(false),
                    )
                    .clicked()
                {
                    go_up = true;
                }
                let gap = ui.spacing().item_spacing.x;
                let nav_w = (ui.available_width() - summary_w - gap).max(80.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(nav_w, NAV_ROW_H),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        egui::ScrollArea::horizontal()
                            .id_source("sd_editor_breadcrumb_scroll")
                            .max_width(nav_w)
                            .min_scrolled_width(nav_w)
                            .auto_shrink([false, false])
                            .stick_to_right(true)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if theme::pill_toggle(
                                        ui,
                                        "SD:/",
                                        current_dir.is_empty(),
                                    )
                                    .clicked()
                                    {
                                        nav_target = Some(Vec::new());
                                    }
                                    let mut clicked_path: Option<Vec<String>> = None;
                                    for (idx, part) in current_dir.iter().enumerate() {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new("›").color(theme::MUTED),
                                            )
                                            .selectable(false),
                                        );
                                        if theme::pill_toggle(
                                            ui,
                                            part.as_str(),
                                            idx + 1 == current_dir.len(),
                                        )
                                        .clicked()
                                        {
                                            clicked_path =
                                                Some(current_dir[..=idx].to_vec());
                                        }
                                    }
                                    if let Some(path) = clicked_path {
                                        nav_target = Some(path);
                                    }
                                });
                            });
                    },
                );
                ui.allocate_ui_with_layout(
                    Vec2::new(summary_w, NAV_ROW_H),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(summary.as_str())
                                    .small()
                                    .color(theme::MUTED),
                            )
                            .truncate(true)
                            .selectable(false),
                        );
                    },
                );
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                if ui
                    .add_enabled(!busy, egui::Button::new("Add Files…").wrap(false))
                    .clicked()
                {
                    add_files_dialog = true;
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Add Folder…").wrap(false))
                    .clicked()
                {
                    add_folder_dialog = true;
                }
                ui.add_space(4.0);
                let resp = ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut self.new_folder_name)
                        .desired_width(170.0)
                        .hint_text("new folder name"),
                );
                let enter = resp.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    && !busy
                    && !self.new_folder_name.trim().is_empty();
                if ui
                    .add_enabled(
                        !busy && !self.new_folder_name.trim().is_empty(),
                        egui::Button::new("New Folder").wrap(false),
                    )
                    .clicked()
                    || enter
                {
                    create_folder_clicked = true;
                }
            });
        });

        // ------------------------------------------------------------------
        // File table / drop zone (flexible height, explorer framing).
        // ------------------------------------------------------------------
        ui.add_space(6.0);
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let rows = self.current_rows();
        let table_h = ui.available_height().max(220.0);
        let table_fill = if hovering {
            Color32::from_rgba_unmultiplied(0x3B, 0x82, 0xF6, 0x1C)
        } else {
            theme::INPUT_BG
        };
        let table_stroke = if hovering {
            Stroke::new(1.2_f32, theme::PRIMARY_HOVER)
        } else {
            Stroke::new(1.0_f32, theme::BORDER)
        };
        egui::Frame::none()
            .fill(table_fill)
            .stroke(table_stroke)
            .rounding(Rounding::same(8.0))
            .inner_margin(Margin::same(0.0))
            .show(ui, |ui| {
                let outer_w = ui.available_width();
                let min_h = (table_h - 2.0).max(200.0);
                ui.set_min_size(Vec2::new(outer_w, min_h));
                if hovering || rows.is_empty() {
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(outer_w, min_h), Sense::hover());
                    paint_drop_callout(ui, rect, hovering, &current_label);
                } else {
                    let content_w = (outer_w - LISTING_SCROLLBAR_RESERVE_W)
                        .max(ROW_PAD_X * 2.0
                            + COL_KIND_W
                            + COL_SIZE_W
                            + COL_ORIGIN_W
                            + COL_ACTIONS_W
                            + COL_GAP * 4.0
                            + 120.0);
                    let cols = TableCols::compute(content_w);
                    paint_table_header(ui, content_w, cols);
                    let scroll_h = (min_h - TABLE_HEADER_H).max(120.0);
                    egui::ScrollArea::vertical()
                        .id_source("sd_editor_listing")
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .max_height(scroll_h)
                        .min_scrolled_height(scroll_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            for (row_idx, row) in rows.into_iter().enumerate() {
                                let (is_dir, name, size, origin, detail) = match row {
                                    ListedEntry::Dir {
                                        name,
                                        size,
                                        files,
                                        dirs,
                                        origin,
                                    } => (
                                        true,
                                        name,
                                        size,
                                        origin,
                                        format!("{files} files · {dirs} folders"),
                                    ),
                                    ListedEntry::File { name, size, origin } => {
                                        (false, name, size, origin, String::new())
                                    }
                                };
                                let editing =
                                    self.rename_target.as_deref() == Some(name.as_str());
                                let row_h = 30.0_f32;
                                let (rect, _) = ui.allocate_exact_size(
                                    Vec2::new(content_w, row_h),
                                    Sense::hover(),
                                );
                                let hovered = ui.rect_contains_pointer(rect);
                                let bg = if hovered {
                                    theme::HOVER
                                } else if row_idx % 2 == 1 {
                                    theme::ROW_ALT
                                } else {
                                    Color32::TRANSPARENT
                                };
                                if bg != Color32::TRANSPARENT {
                                    ui.painter().rect_filled(rect, Rounding::ZERO, bg);
                                }
                                ui.painter().hline(
                                    rect.x_range(),
                                    rect.bottom() - 0.5,
                                    Stroke::new(1.0_f32, Color32::from_rgb(0x1E, 0x23, 0x2C)),
                                );
                                let inner = Rect::from_min_max(
                                    Pos2::new(rect.min.x + ROW_PAD_X, rect.min.y),
                                    Pos2::new(rect.max.x - ROW_PAD_X, rect.max.y),
                                );
                                let mut row_ui = ui.child_ui_with_id_source(
                                    inner,
                                    Layout::left_to_right(Align::Center),
                                    ("sd_row", row_idx),
                                );
                                row_ui.spacing_mut().item_spacing = Vec2::new(COL_GAP, 0.0);
                                row_ui.allocate_ui_with_layout(
                                    Vec2::new(cols.name, row_h - 2.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        const ROW_ICON_W: f32 = 14.0;
                                        const ROW_ICON_GAP: f32 = 5.0;
                                        const TEXT_EDIT_MARGIN_X: f32 = 8.0;
                                        ui.spacing_mut().item_spacing.x = ROW_ICON_GAP;
                                        paint_entry_icon(ui, is_dir);
                                        if editing {
                                            let rename_w = (cols.name
                                                - ROW_ICON_W
                                                - ROW_ICON_GAP
                                                - TEXT_EDIT_MARGIN_X)
                                                .max(52.0);
                                            let resp = ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut self.rename_text,
                                                )
                                                .desired_width(rename_w)
                                                .margin(Margin::symmetric(4.0, 2.0))
                                                .hint_text("new name"),
                                            );
                                            if self.rename_needs_focus {
                                                resp.request_focus();
                                                self.rename_needs_focus = false;
                                            }
                                        } else if is_dir {
                                            let label = ui
                                                .add(
                                                    egui::Label::new(
                                                        RichText::new(name.as_str())
                                                            .color(theme::TEXT),
                                                    )
                                                    .sense(Sense::click())
                                                    .truncate(true),
                                                )
                                                .on_hover_cursor(CursorIcon::PointingHand)
                                                .on_hover_text(format!(
                                                    "Open folder · {detail}"
                                                ));
                                            if label.clicked() {
                                                enter_dir = Some(name.clone());
                                            }
                                        } else {
                                            let resp = ui.add(
                                                egui::Label::new(
                                                    RichText::new(name.as_str())
                                                        .color(theme::TEXT),
                                                )
                                                .truncate(true)
                                                .selectable(false),
                                            );
                                            if !detail.is_empty() {
                                                let _ = resp.on_hover_text(&detail);
                                            } else {
                                                let _ = resp.on_hover_text(&name);
                                            }
                                        }
                                    },
                                );
                                row_ui.allocate_ui_with_layout(
                                    Vec2::new(cols.kind, row_h - 2.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(if is_dir {
                                                    "Folder"
                                                } else {
                                                    "File"
                                                })
                                                .small()
                                                .color(theme::MUTED),
                                            )
                                            .selectable(false),
                                        );
                                    },
                                );
                                row_ui.allocate_ui_with_layout(
                                    Vec2::new(cols.size, row_h - 2.0),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format_size(size))
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(theme::TEXT),
                                            )
                                            .selectable(false),
                                        );
                                    },
                                );
                                row_ui.allocate_ui_with_layout(
                                    Vec2::new(cols.origin, row_h - 2.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        let (fg, bg) = match origin {
                                            EntryOrigin::Existing => (
                                                theme::BADGE_NEUTRAL_FG,
                                                theme::BADGE_NEUTRAL_BG,
                                            ),
                                            EntryOrigin::Staged => (
                                                theme::BADGE_INFO_FG,
                                                theme::BADGE_INFO_BG,
                                            ),
                                        };
                                        let _ = theme::badge(ui, origin.label(), fg, bg);
                                    },
                                );
                                row_ui.allocate_ui_with_layout(
                                    Vec2::new(cols.actions, row_h - 2.0),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        ui.spacing_mut().button_padding = Vec2::new(7.0, 2.0);
                                        if editing {
                                            if ui
                                                .add(
                                                    egui::Button::new("OK")
                                                        .small()
                                                        .wrap(false),
                                                )
                                                .clicked()
                                            {
                                                rename_commit = Some(name.clone());
                                            }
                                            if ui
                                                .add(
                                                    egui::Button::new("Cancel")
                                                        .small()
                                                        .wrap(false),
                                                )
                                                .clicked()
                                            {
                                                rename_cancel = true;
                                            }
                                        } else {
                                            let del_resp = ui.add_enabled_ui(!busy, |ui| {
                                                theme::danger_small_button(ui, "Delete")
                                            });
                                            if del_resp.inner.clicked() {
                                                delete_name = Some(name.clone());
                                            }
                                            if ui
                                                .add_enabled(
                                                    !busy,
                                                    egui::Button::new("Rename")
                                                        .small()
                                                        .wrap(false),
                                                )
                                                .clicked()
                                            {
                                                rename_start = Some(name.clone());
                                            }
                                        }
                                    },
                                );
                            }
                        });
                }
            });

        if let Some(path) = nav_target {
            self.current_dir = path;
            self.rename_target = None;
            self.rename_text.clear();
        }
        if go_up {
            self.current_dir.pop();
            self.rename_target = None;
            self.rename_text.clear();
        }
        if let Some(name) = enter_dir {
            self.current_dir.push(name);
            self.rename_target = None;
            self.rename_text.clear();
        }
        if new_image_clicked && !busy {
            self.new_image();
        }
        if open_image_dialog && !busy && self.pending_dialog.is_none() {
            let rx = dialogs::pick_image_file_async(ctx.clone(), self.source_start_dir());
            self.pending_dialog = Some(PendingSdDialog {
                kind: SdDialogKind::OpenImage,
                rx,
            });
            self.set_info("Waiting for .img file picker…");
        }
        if save_as_dialog && !busy && self.pending_dialog.is_none() {
            let current = expand_user_path(&self.save_path_text);
            let start_dir = current.parent().map(Path::to_path_buf);
            let suggested_name = current
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or("sd.img")
                .to_string();
            let rx = dialogs::pick_save_image_async(ctx.clone(), start_dir, suggested_name);
            self.pending_dialog = Some(PendingSdDialog {
                kind: SdDialogKind::SaveAs,
                rx,
            });
            self.set_info("Waiting for .img save dialog…");
        }
        if add_files_dialog && !busy && self.pending_dialog.is_none() {
            let rx = dialogs::pick_files_async(ctx.clone(), self.source_start_dir());
            self.pending_dialog = Some(PendingSdDialog {
                kind: SdDialogKind::AddFiles,
                rx,
            });
            self.set_info("Waiting for file picker…");
        }
        if add_folder_dialog && !busy && self.pending_dialog.is_none() {
            let rx = dialogs::pick_directory_async(
                ctx.clone(),
                self.source_start_dir(),
                "Choose folder to add to SD image",
            );
            self.pending_dialog = Some(PendingSdDialog {
                kind: SdDialogKind::AddFolder,
                rx,
            });
            self.set_info("Waiting for folder picker…");
        }
        if create_folder_clicked && !busy {
            let name = self.new_folder_name.trim().to_string();
            let dir = self.current_dir.clone();
            match self.tree.mkdir(&dir, &name) {
                Ok(()) => {
                    self.new_folder_name.clear();
                    self.set_success(format!(
                        "Created folder '{name}' in SD:{}.",
                        display_path(&dir)
                    ));
                }
                Err(err) => self.set_error(err),
            }
        }
        if let Some(new_name) = rename_start {
            self.rename_text = new_name.clone();
            self.rename_target = Some(new_name);
            self.rename_needs_focus = true;
        }
        if rename_cancel
            || ui.input(|i| i.key_pressed(egui::Key::Escape))
                && self.rename_target.is_some()
        {
            self.rename_target = None;
            self.rename_text.clear();
            self.rename_needs_focus = false;
        }
        if rename_commit.is_none()
            && !create_folder_clicked
            && self.rename_target.is_some()
            && ui.input(|i| i.key_pressed(egui::Key::Enter))
        {
            rename_commit = self.rename_target.clone();
        }
        if rename_commit.is_some()
            && let Some(new_name) = self.rename_target.clone()
        {
            let new_text = self.rename_text.trim().to_string();
            let dir = self.current_dir.clone();
            match self.tree.rename_entry(&dir, &new_name, &new_text) {
                Ok(()) => {
                    self.rename_target = None;
                    self.rename_text.clear();
                    self.set_success(format!("Renamed '{new_name}' to '{new_text}'."));
                }
                Err(err) => self.set_error(err),
            }
        }
        if let Some(name) = delete_name {
            let dir = self.current_dir.clone();
            if self.tree.delete_entry(&dir, &name) {
                if self.rename_target.as_deref() == Some(name.as_str()) {
                    self.rename_target = None;
                    self.rename_text.clear();
                }
                self.set_success(format!(
                    "Deleted '{name}' from SD:{} (staged until Package).",
                    display_path(&dir)
                ));
            } else {
                self.set_error(format!("'{name}' was not found in the current folder."));
            }
        }
        if package_clicked && !busy {
            self.start_package(ctx, false);
        }
        if package_attach_clicked && !busy {
            self.start_package(ctx, true);
        }
        close_clicked
    }
}

const SD_WINDOW_DEFAULT_SIZE: [f32; 2] = [760.0, 540.0];
const SD_WINDOW_MIN_SIZE: [f32; 2] = [660.0, 480.0];
const TABLE_HEADER_H: f32 = 26.0;
const LISTING_SCROLLBAR_RESERVE_W: f32 = 10.0;
const ROW_PAD_X: f32 = 8.0;
const COL_GAP: f32 = 8.0;
const COL_KIND_W: f32 = 54.0;
const COL_SIZE_W: f32 = 72.0;
const COL_ORIGIN_W: f32 = 92.0;
const COL_ACTIONS_W: f32 = 136.0;

#[derive(Clone, Copy)]
struct TableCols {
    name: f32,
    kind: f32,
    size: f32,
    origin: f32,
    actions: f32,
}

impl TableCols {
    fn compute(width: f32) -> Self {
        let fixed = ROW_PAD_X * 2.0
            + COL_KIND_W
            + COL_SIZE_W
            + COL_ORIGIN_W
            + COL_ACTIONS_W
            + COL_GAP * 4.0;
        Self {
            name: (width - fixed).max(120.0),
            kind: COL_KIND_W,
            size: COL_SIZE_W,
            origin: COL_ORIGIN_W,
            actions: COL_ACTIONS_W,
        }
    }
}

fn paint_table_header(ui: &mut egui::Ui, width: f32, cols: TableCols) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(width, TABLE_HEADER_H), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        Rounding {
            nw: 8.0,
            ne: 8.0,
            sw: 0.0,
            se: 0.0,
        },
        theme::CARD,
    );
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0_f32, theme::BORDER),
    );
    let inner = rect.shrink2(Vec2::new(ROW_PAD_X, 0.0));
    let mut row_ui = ui.child_ui_with_id_source(
        inner,
        Layout::left_to_right(Align::Center),
        "sd_table_header",
    );
    row_ui.spacing_mut().item_spacing = Vec2::new(COL_GAP, 0.0);
    let header = |ui: &mut egui::Ui, text: &str| {
        ui.add(
            egui::Label::new(
                RichText::new(text)
                    .size(10.5)
                    .color(theme::MUTED)
                    .strong(),
            )
            .selectable(false),
        );
    };
    row_ui.allocate_ui_with_layout(
        Vec2::new(cols.name, TABLE_HEADER_H - 2.0),
        Layout::left_to_right(Align::Center),
        |ui| header(ui, "Name"),
    );
    row_ui.allocate_ui_with_layout(
        Vec2::new(cols.kind, TABLE_HEADER_H - 2.0),
        Layout::left_to_right(Align::Center),
        |ui| header(ui, "Type"),
    );
    row_ui.allocate_ui_with_layout(
        Vec2::new(cols.size, TABLE_HEADER_H - 2.0),
        Layout::right_to_left(Align::Center),
        |ui| header(ui, "Size"),
    );
    row_ui.allocate_ui_with_layout(
        Vec2::new(cols.origin, TABLE_HEADER_H - 2.0),
        Layout::left_to_right(Align::Center),
        |ui| header(ui, "Origin"),
    );
    row_ui.allocate_ui_with_layout(
        Vec2::new(cols.actions, TABLE_HEADER_H - 2.0),
        Layout::right_to_left(Align::Center),
        |ui| header(ui, "Actions"),
    );
}

fn paint_entry_icon(ui: &mut egui::Ui, is_dir: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(14.0, 16.0), Sense::hover());
    let painter = ui.painter();
    if is_dir {
        let tab = Rect::from_min_size(rect.min + Vec2::new(0.5, 2.5), Vec2::new(5.5, 3.0));
        let body = Rect::from_min_size(rect.min + Vec2::new(0.5, 4.5), Vec2::new(13.0, 9.5));
        painter.rect_filled(tab, Rounding::same(1.0), Color32::from_rgb(0x8C, 0x75, 0x3F));
        painter.rect_filled(
            body,
            Rounding::same(2.0),
            Color32::from_rgb(0xC6, 0xA3, 0x5C),
        );
        painter.rect_stroke(
            body,
            Rounding::same(2.0),
            Stroke::new(0.9_f32, Color32::from_rgb(0xE2, 0xC4, 0x7E)),
        );
    } else {
        let page = Rect::from_min_size(rect.min + Vec2::new(2.0, 1.5), Vec2::new(10.0, 13.0));
        painter.rect_filled(
            page,
            Rounding::same(2.0),
            Color32::from_rgb(0x35, 0x3C, 0x49),
        );
        painter.rect_stroke(
            page,
            Rounding::same(2.0),
            Stroke::new(0.9_f32, Color32::from_rgb(0x6C, 0x77, 0x8A)),
        );
        let line = Stroke::new(0.8_f32, Color32::from_rgb(0x8E, 0x98, 0xA8));
        painter.hline(page.x_range().shrink(2.0), page.top() + 5.0, line);
        painter.hline(page.x_range().shrink(2.0), page.top() + 8.0, line);
    }
}

fn paint_drop_callout(ui: &egui::Ui, rect: Rect, hovering: bool, current_label: &str) {
    let painter = ui.painter_at(rect);
    let inset = rect.shrink(12.0);
    let border_color = if hovering {
        theme::PRIMARY_HOVER
    } else {
        theme::BORDER_HOVER
    };
    let path = [
        inset.left_top(),
        inset.right_top(),
        inset.right_bottom(),
        inset.left_bottom(),
        inset.left_top(),
    ];
    painter.extend(Shape::dashed_line(
        &path,
        Stroke::new(1.3_f32, border_color),
        7.0,
        5.0,
    ));

    let center = inset.center();
    let icon_center = center + Vec2::new(0.0, -30.0);
    let accent = if hovering {
        theme::PRIMARY_HOVER
    } else {
        theme::PRIMARY
    };
    painter.circle_filled(
        icon_center,
        20.0,
        Color32::from_rgba_unmultiplied(
            0x3B,
            0x82,
            0xF6,
            if hovering { 0x36 } else { 0x1C },
        ),
    );
    painter.circle_stroke(icon_center, 20.0, Stroke::new(1.0_f32, accent));
    let arrow = Stroke::new(2.0_f32, accent);
    painter.line_segment(
        [
            icon_center + Vec2::new(0.0, 7.0),
            icon_center + Vec2::new(0.0, -7.0),
        ],
        arrow,
    );
    painter.line_segment(
        [
            icon_center + Vec2::new(-4.5, -2.5),
            icon_center + Vec2::new(0.0, -7.0),
        ],
        arrow,
    );
    painter.line_segment(
        [
            icon_center + Vec2::new(4.5, -2.5),
            icon_center + Vec2::new(0.0, -7.0),
        ],
        arrow,
    );

    let (title, subtitle) = if hovering {
        (
            "Drop files or folders here".to_string(),
            format!("Add them to {current_label}"),
        )
    } else {
        (
            "This folder is empty".to_string(),
            "Drop files/folders here, or use Add Files… / Add Folder…".to_string(),
        )
    };
    painter.text(
        center + Vec2::new(0.0, 6.0),
        Align2::CENTER_CENTER,
        title,
        FontId::new(14.0, FontFamily::Proportional),
        theme::TEXT,
    );
    painter.text(
        center + Vec2::new(0.0, 27.0),
        Align2::CENTER_CENTER,
        subtitle,
        FontId::new(11.5, FontFamily::Proportional),
        theme::MUTED,
    );
}

impl Default for SdEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SdEditor {
    fn drop(&mut self) {
        if let Some(mut task) = self.task.take() {
            task.cancel.store(true, Ordering::Relaxed);
            if let Some(handle) = task.handle.take() {
                let _ = handle.join();
            }
        }
        if !self.work_dir.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.work_dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static TEMP_COUNTER: Cell<u64> = const { Cell::new(0) };
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = TEMP_COUNTER.with(|c| {
                let value = c.get();
                c.set(value + 1);
                value
            });
            let path = std::env::temp_dir().join(format!(
                "sc6531e_sd_test_{}_{}_{}_{}",
                std::process::id(),
                unique_nanos(),
                label,
                n
            ));
            std::fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn vec_os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn virtual_tree_mkdir_add_rename_delete_and_origins() {
        let tmp = TempDir::new("tree");
        let file = tmp.path.join("hello.txt");
        std::fs::write(&file, b"hello").unwrap();
        let folder = tmp.path.join("bundle");
        std::fs::create_dir_all(folder.join("nested")).unwrap();
        std::fs::create_dir_all(folder.join("empty")).unwrap();
        std::fs::write(folder.join("nested").join("world.bin"), [1u8, 2, 3, 4]).unwrap();

        let mut tree = SdDir::new(EntryOrigin::Existing);
        tree.mkdir(&[], "docs").unwrap();
        assert!(tree.mkdir(&[], "DOCS").is_err());
        assert!(tree.mkdir(&[], "bad/name").is_err());
        assert_eq!(tree.dirs["docs"].origin, EntryOrigin::Staged);

        let summary = tree.add_external_path(&[], &file).unwrap();
        assert_eq!(summary.name, "hello.txt");
        assert!(!summary.replaced);
        assert_eq!(tree.files["hello.txt"].size, 5);
        assert_eq!(tree.files["hello.txt"].origin, EntryOrigin::Staged);
        assert_eq!(tree.files["hello.txt"].source, file);

        let summary = tree.add_external_path(&["docs".to_string()], &folder).unwrap();
        assert_eq!(summary.files, 1);
        assert_eq!(summary.dirs, 3);
        let nested_file = &tree.dirs["docs"].dirs["bundle"].dirs["nested"].files["world.bin"];
        assert_eq!(nested_file.size, 4);
        assert_eq!(nested_file.origin, EntryOrigin::Staged);
        assert!(tree.dirs["docs"].dirs["bundle"].dirs.contains_key("empty"));
        assert_eq!(tree.resolve_dir(&["docs".into(), "bundle".into()]).unwrap().files.len(), 0);

        // Generated names preserve the staged origin across rename.
        tree.mkdir(&["docs".to_string()], "old").unwrap();
        tree.rename_entry(&["docs".to_string()], "old", "new").unwrap();
        assert!(tree.dirs["docs"].dirs.contains_key("new"));
        assert!(!tree.dirs["docs"].dirs.contains_key("old"));
        assert_eq!(tree.dirs["docs"].dirs["new"].origin, EntryOrigin::Staged);

        // Rename existing file and verify conflicts (case-insensitive) are rejected.
        tree.files.get_mut("hello.txt").unwrap().origin = EntryOrigin::Existing;
        tree.rename_entry(&[], "hello.txt", "renamed.txt").unwrap();
        assert_eq!(tree.files["renamed.txt"].origin, EntryOrigin::Existing);
        assert!(tree.rename_entry(&[], "renamed.txt", "DOCS").is_err());
        assert!(tree.rename_entry(&[], "missing", "x").is_err());

        // FAT32 names are case-insensitive, so a conflicting mkdir is rejected.
        assert!(tree.mkdir(&[], "Docs").is_err());
        assert!(!tree.dirs.contains_key("Docs"));
        assert!(tree.dirs.contains_key("docs"));

        // Deleting a folder removes its whole subtree.
        assert!(tree.delete_entry(&[], "docs"));
        assert!(!tree.dirs.contains_key("docs"));
        assert!(tree.delete_entry(&[], "renamed.txt"));
        assert!(tree.files.is_empty());

        let stats = tree.stats();
        assert_eq!(stats, TreeStats { dirs: 0, files: 0, bytes: 0 });
    }

    #[test]
    fn scan_dir_rejects_case_insensitive_collision() {
        let dir = std::env::temp_dir().join(format!(
            "sc6531e_sd_ci_{}_{}",
            std::process::id(),
            unique_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("File.txt"), "a").unwrap();
        std::fs::write(dir.join("file.txt"), "b").unwrap();
        let err = scan_dir(&dir, EntryOrigin::Staged, 0).unwrap_err();
        assert!(err.contains("Case-insensitive"), "unexpected error: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_fat32_entry_names() {
        for valid in ["a.txt", "folder name", "mixed-CASE.bin", "数据.txt", "a+b,c;=[]"] {
            assert!(validate_entry_name(valid).is_ok(), "{valid} should be valid");
        }
        for invalid in [
            "",
            ".",
            "..",
            "bad/name",
            "bad\\name",
            "bad:name",
            "bad*name",
            "bad?name",
            "bad\"name",
            "bad<name",
            "bad>name",
            "bad|name",
            "trailing.",
            "trailing ",
            "line\nbreak",
        ] {
            assert!(validate_entry_name(invalid).is_err(), "{invalid:?} should be invalid");
        }
        let long = "a".repeat(256);
        assert!(validate_entry_name(&long).is_err());
    }

    #[test]
    fn mtools_commands_preserve_spaces_and_paths() {
        assert_eq!(mtools_path(&[]), "::/");
        assert_eq!(mtools_path(&["sub dir".to_string()]), "::/sub dir");
        assert_eq!(
            mtools_path(&["sub dir".to_string(), "file name.txt".to_string()]),
            "::/sub dir/file name.txt"
        );

        let image = Path::new("/tmp/sd card.img");
        let size_bytes = 32 * 1024 * 1024;
        let mkfs = mkfs_command("mkfs.vfat", image, size_bytes);
        assert_eq!(mkfs.program, "mkfs.vfat");
        assert_eq!(
            mkfs.args,
            vec_os(&["-F", "32", "-C", "--", "/tmp/sd card.img", "32768"])
        );

        let mformat = mkfs_command("mformat", image, 64 * 1024 * 1024);
        assert_eq!(mformat.program, "mformat");
        assert_eq!(
            mformat.args,
            vec_os(&["-C", "-F", "-i", "/tmp/sd card.img", "-T", "131072", "--", "::"])
        );

        let extract =
            mcopy_extract_command(image, None, Path::new("/tmp/extract dir"));
        assert_eq!(extract.program, "mcopy");
        assert_eq!(
            extract.args,
            vec_os(&["-s", "-i", "/tmp/sd card.img", "--", "::/", "/tmp/extract dir"])
        );
        let extract_mbr = mcopy_extract_command(
            image,
            Some(MBR_PARTITION_OFFSET),
            Path::new("/tmp/extract dir"),
        );
        assert_eq!(
            extract_mbr.args,
            vec_os(&[
                "-s",
                "-i",
                "/tmp/sd card.img@@1048576",
                "--",
                "::/",
                "/tmp/extract dir",
            ])
        );

        let dir_parts = vec!["sub dir".to_string(), "deep".to_string()];
        let mmd = mmd_command(image, Some(MBR_PARTITION_OFFSET), &dir_parts);
        assert_eq!(mmd.program, "mmd");
        assert_eq!(
            mmd.args,
            vec_os(&["-i", "/tmp/sd card.img@@1048576", "--", "::/sub dir/deep"])
        );
        let mmd_super = mmd_command(image, None, &dir_parts);
        assert_eq!(
            mmd_super.args,
            vec_os(&["-i", "/tmp/sd card.img", "--", "::/sub dir/deep"])
        );

        let source = Path::new("/tmp/source dir/hello world.txt");
        let dest_parts = vec!["sub dir".to_string(), "hello world.txt".to_string()];
        let copy = mcopy_file_command(image, None, source, &dest_parts);
        assert_eq!(copy.program, "mcopy");
        assert_eq!(
            copy.args,
            vec_os(&[
                "-i",
                "/tmp/sd card.img",
                "--",
                "/tmp/source dir/hello world.txt",
                "::/sub dir/hello world.txt",
            ])
        );
        let copy_mbr =
            mcopy_file_command(image, Some(MBR_PARTITION_OFFSET), source, &dest_parts);
        assert_eq!(
            copy_mbr.args,
            vec_os(&[
                "-i",
                "/tmp/sd card.img@@1048576",
                "--",
                "/tmp/source dir/hello world.txt",
                "::/sub dir/hello world.txt",
            ])
        );
    }

    #[test]
    fn mbr_creation_parse_and_superfloppy_detection() {
        let total_sectors = 32 * 1024 * 1024 / 512;
        let mbr = build_mbr(total_sectors);
        assert_eq!(&mbr[510..512], &[0x55, 0xAA]);
        let entry = &mbr[0x1BE..0x1CE];
        assert_eq!(entry[0], 0x00);
        assert_eq!(entry[4], 0x0C);
        assert_eq!(
            u32::from_le_bytes(entry[8..12].try_into().unwrap()),
            MBR_PARTITION_START_LBA as u32
        );
        assert_eq!(
            u32::from_le_bytes(entry[12..16].try_into().unwrap()),
            (total_sectors - MBR_PARTITION_START_LBA) as u32
        );
        assert!(mbr[0x1CE..0x1FE].iter().all(|&b| b == 0));
        assert_eq!(mbr_partition_offset(&mbr), Some(2048 * 512));
        assert_eq!(mbr_partition_offset(&mbr), Some(MBR_PARTITION_OFFSET));

        // A raw FAT32 boot sector also ends in 0x55AA but has no partition table.
        let mut fat_boot = [0u8; 512];
        fat_boot[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
        fat_boot[3..11].copy_from_slice(b"mkfs.fat");
        fat_boot[11..13].copy_from_slice(&512u16.to_le_bytes());
        fat_boot[13] = 8;
        fat_boot[510] = 0x55;
        fat_boot[511] = 0xAA;
        assert_eq!(mbr_partition_offset(&fat_boot), None);

        // Invalid signature, non-FAT type, and zero start/count do not count.
        let mut bad_sig = mbr;
        bad_sig[511] = 0;
        assert_eq!(mbr_partition_offset(&bad_sig), None);
        let mut non_fat = mbr;
        non_fat[0x1BE + 4] = 0x83;
        assert_eq!(mbr_partition_offset(&non_fat), None);
        let mut zero_start = mbr;
        zero_start[0x1BE + 8..0x1BE + 12].fill(0);
        assert_eq!(mbr_partition_offset(&zero_start), None);
        let mut zero_count = mbr;
        zero_count[0x1BE + 12..0x1BE + 16].fill(0);
        assert_eq!(mbr_partition_offset(&zero_count), None);
    }

    #[test]
    fn directory_inspection_is_preorder_and_sorted() {
        let mut tree = SdDir::new(EntryOrigin::Existing);
        tree.mkdir(&[], "b").unwrap();
        tree.mkdir(&[], "a").unwrap();
        tree.mkdir(&["b".to_string()], "nested").unwrap();
        tree.files.insert(
            "z.txt".to_string(),
            SdFile {
                source: PathBuf::from("/tmp/z"),
                size: 1,
                origin: EntryOrigin::Staged,
            },
        );
        let (dirs, files) = inspect_dir_entries(&tree);
        assert_eq!(
            dirs,
            vec![
                vec!["a".to_string()],
                vec!["b".to_string()],
                vec!["b".to_string(), "nested".to_string()],
            ]
        );
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, vec!["z.txt".to_string()]);
        assert!(!package_tools_error(&["mcopy".to_string()]).is_empty());
        assert!(package_tools_error(&["mcopy".to_string()]).contains("dosfstools"));
    }

    #[test]
    fn dropping_editor_cleans_staging_work_directory() {
        let work_dir = {
            let editor = SdEditor::new();
            assert!(editor.work_dir.is_dir());
            editor.work_dir.clone()
        };
        assert!(!work_dir.exists());
    }

    #[test]
    fn package_roundtrip_is_atomic_when_tools_available() {
        if !missing_package_tools().is_empty() || !tool_exists("mcopy") {
            // Skip cleanly on hosts without dosfstools/mtools installed.
            return;
        }
        let tmp = TempDir::new("package");
        let src_file = tmp.path.join("hello world.txt");
        std::fs::write(&src_file, b"hello fat32").unwrap();
        let src_dir = tmp.path.join("bundle");
        std::fs::create_dir_all(src_dir.join("nested")).unwrap();
        std::fs::create_dir_all(src_dir.join("empty")).unwrap();
        std::fs::write(src_dir.join("nested").join("data.bin"), [9u8, 8, 7]).unwrap();

        let mut tree = SdDir::new(EntryOrigin::Existing);
        tree.mkdir(&[], "docs").unwrap();
        tree.add_external_path(&[], &src_file).unwrap();
        tree.add_external_path(&["docs".to_string()], &src_dir).unwrap();

        let out = tmp.path.join("out sd.img");
        let size = package_tree(&tree, 32, &out).unwrap();
        assert_eq!(size, 32 * 1024 * 1024);
        assert_eq!(std::fs::metadata(&out).unwrap().len(), 32 * 1024 * 1024);

        // Output must be an MBR disk with one FAT32 LBA partition at LBA 2048.
        let offset = detect_partition_offset(&out).unwrap();
        assert_eq!(offset, Some(2048 * 512));
        assert_eq!(offset, Some(MBR_PARTITION_OFFSET));
        let mut header = [0u8; 512];
        {
            let mut f = std::fs::File::open(&out).unwrap();
            f.read_exact(&mut header).unwrap();
        }
        assert_eq!(&header[510..512], &[0x55, 0xAA]);
        assert_eq!(header[0x1BE + 4], 0x0C);
        assert_eq!(
            u32::from_le_bytes(header[0x1BE + 8..0x1BE + 12].try_into().unwrap()),
            2048
        );
        assert_eq!(
            u32::from_le_bytes(header[0x1BE + 12..0x1BE + 16].try_into().unwrap()),
            (32 * 1024 * 1024 / 512) - 2048
        );

        let extract_dir = tmp.path.join("extract");
        std::fs::create_dir_all(&extract_dir).unwrap();
        let extracted = extract_image_tree(&out, offset, &extract_dir).unwrap();
        let stats = extracted.stats();
        assert_eq!(stats.files, 2);
        // docs, bundle, nested, empty
        assert_eq!(stats.dirs, 4);
        assert_eq!(extracted.files["hello world.txt"].origin, EntryOrigin::Existing);
        assert_eq!(extracted.files["hello world.txt"].size, 11);
        assert_eq!(
            std::fs::read(&extracted.files["hello world.txt"].source).unwrap(),
            b"hello fat32"
        );
        assert!(extracted.dirs["docs"].dirs["bundle"].dirs.contains_key("empty"));

        // Failed packaging must leave an existing destination untouched and temp file gone.
        std::fs::write(&out, b"KEEP").unwrap();
        let mut broken = tree.clone();
        broken.files.get_mut("hello world.txt").unwrap().source =
            tmp.path.join("does-not-exist.txt");
        let err = package_tree(&broken, 32, &out).unwrap_err();
        assert!(err.contains("missing") || err.contains("unreadable"), "{err}");
        assert_eq!(std::fs::read(&out).unwrap(), b"KEEP");

        // Successful repackage atomically replaces the destination.
        package_tree(&tree, 32, &out).unwrap();
        assert_eq!(std::fs::metadata(&out).unwrap().len(), 32 * 1024 * 1024);
        let leftover_tmp: Vec<_> = std::fs::read_dir(&tmp.path)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| {
                name.starts_with(".out sd.img.tmp-") || name.starts_with(".out sd.img.part-")
            })
            .collect();
        assert!(leftover_tmp.is_empty(), "stale temp files: {leftover_tmp:?}");
    }

    #[test]
    fn sd_editor_window_width_stays_stable() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut editor = SdEditor::new();
        editor.tree.files.insert(
            "readme.txt".to_string(),
            SdFile {
                source: PathBuf::from("/tmp/readme.txt"),
                size: 4096,
                origin: EntryOrigin::Staged,
            },
        );
        editor.tree.mkdir(&[], "Documents").unwrap();
        editor.rename_target = Some("readme.txt".to_string());
        editor.rename_text = "readme.txt".to_string();

        // A long nested path stresses the breadcrumb toolbar with many pills.
        let deep_parts: Vec<String> = (0..8)
            .map(|i| format!("Long folder name segment {i}"))
            .collect();
        let mut path: Vec<String> = Vec::new();
        for part in &deep_parts {
            editor.tree.mkdir(&path, part).unwrap();
            path.push(part.clone());
        }
        editor
            .tree
            .resolve_dir_mut(&path)
            .unwrap()
            .files
            .insert(
                "an extremely long file name that should truncate inside its name column.txt"
                    .to_string(),
                SdFile {
                    source: PathBuf::from("/tmp/long.txt"),
                    size: 123456,
                    origin: EntryOrigin::Existing,
                },
            );

        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 900.0));
        let mut settled_width: Option<f32> = None;
        // 360 frames at 60 FPS is six seconds of continuous layout.
        for frame in 0..360 {
            if frame == 120 {
                editor.current_dir = path.clone();
                editor.rename_target = None;
                editor.rename_text.clear();
            }
            if frame == 240 {
                editor.set_error(
                    "A deliberately long error message checks that wrapped status banners never feed their width back into the modal window layout.",
                );
            }
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut window_rect = Rect::NOTHING;
            let _ = ctx.run(input, |ctx| {
                let mut open = true;
                let resp = egui::Window::new("SD Image Editor — FAT32")
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(true)
                    .default_size(SD_WINDOW_DEFAULT_SIZE)
                    .min_size(SD_WINDOW_MIN_SIZE)
                    .show(ctx, |ui| {
                        editor.ui_contents(ctx, ui);
                    });
                if let Some(resp) = resp {
                    window_rect = resp.response.rect;
                }
            });
            if frame >= 2 {
                assert!(window_rect.width() > 0.0, "window not laid out on frame {frame}");
                match settled_width {
                    Some(expected) => assert!(
                        (window_rect.width() - expected).abs() < 0.01,
                        "window width drifted on frame {frame}: {expected} -> {}",
                        window_rect.width()
                    ),
                    None => settled_width = Some(window_rect.width()),
                }
            }
        }
    }
}
