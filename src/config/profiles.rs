//! Boot profiles persisted to `~/.config/sc6531e-emu/profiles.toml`.
//!
//! Paths are read strictly read-only at boot time (`std::fs::read` /
//! `Sdio::load_image_file`). A profile never writes to a firmware dump.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Chip variant targeted by a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ChipVariant {
    #[default]
    Sc6531e,
    Sc6531ba,
}

/// Boot path for a profile.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootMode {
    /// `sdboot1` + `fpmenu`/`fpdoom` + optional flash/assets.
    Stage1BareMetal,
    /// Stock `flash.bin` (+ optional NV / PSRAM preset / SD image).
    Stage2Mocor,
}

impl BootMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stage1BareMetal => "Stage 1: Bare Metal",
            Self::Stage2Mocor => "Stage 2: MOCOR",
        }
    }
}

/// One bootable emulator configuration.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub mode: BootMode,
    pub sdboot1: Option<PathBuf>,
    pub fpmenu_or_fpdoom: Option<PathBuf>,
    pub flash_bin: Option<PathBuf>,
    /// Free-form named extras: `sd` (SDIO image), `psram`, `sram`, `nv`, `0xADDR`.
    pub extra_bins: Vec<(String, PathBuf)>,
    pub realtime_syst: bool,
    pub show_body: bool,
    #[serde(default)]
    pub chip: ChipVariant,
    /// Optional keymap preset id (`sc6531e`, `ipro`, `mixx`) or custom file path.
    /// `None` uses the default preset for `chip`.
    #[serde(default)]
    pub keymap: Option<String>,
}

impl Profile {
    /// Default Stage 1 profile: editable bare-metal chain-boot paths.
    pub fn default_stage1() -> Self {
        Self {
            name: "Stage 1: fpdoom".to_string(),
            mode: BootMode::Stage1BareMetal,
            sdboot1: None,
            fpmenu_or_fpdoom: None,
            flash_bin: None,
            extra_bins: Vec::new(),
            realtime_syst: true,
            show_body: true,
            chip: ChipVariant::Sc6531e,
            keymap: None,
        }
    }

    /// Default Stage 2 profile: stock MOCOR firmware with realtime SYST.
    pub fn default_stage2() -> Self {
        Self {
            name: "Stage 2: MOCOR".to_string(),
            mode: BootMode::Stage2Mocor,
            sdboot1: None,
            fpmenu_or_fpdoom: None,
            flash_bin: None,
            extra_bins: Vec::new(),
            realtime_syst: true,
            show_body: true,
            chip: ChipVariant::Sc6531e,
            keymap: None,
        }
    }
}

/// Persisted profile list plus the active profile index.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ProfileStore {
    #[serde(default)]
    pub active: usize,
    pub profiles: Vec<Profile>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self {
            active: 0,
            profiles: vec![Profile::default_stage1(), Profile::default_stage2()],
        }
    }
}

impl ProfileStore {
    /// Load and validate a `profiles.toml` file.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut store: Self =
            toml::from_str(&text).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
        if store.profiles.is_empty() {
            return Err(format!("{} contains no profiles", path.display()));
        }
        if store.active >= store.profiles.len() {
            store.active = 0;
        }
        Ok(store)
    }

    /// Persist profiles atomically via a sibling temporary file and rename.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        use std::io::Write;
        use std::time::{SystemTime, UNIX_EPOCH};

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| format!("cannot serialize profiles: {e}"))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("profiles.toml");
        let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{nanos}", std::process::id()));
        let write_res = std::fs::File::create(&tmp).and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.sync_all()
        });
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("cannot write {}: {e}", tmp.display()));
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("cannot replace {}: {e}", path.display()));
        }
        Ok(())
    }

    /// Back up a corrupt `profiles.toml` before falling back to defaults.
    fn backup_corrupt_file(path: &Path) -> Option<PathBuf> {
        use std::time::{SystemTime, UNIX_EPOCH};

        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("profiles.toml");
        let backup = path.with_file_name(format!("{file_name}.bak.{secs}"));
        std::fs::copy(path, &backup).ok().map(|_| backup)
    }

    /// Load `path`, creating the two default profiles on first run.
    ///
    /// Returns `(store, warning)` where `warning` is a non-fatal message to
    /// surface inline in the UI (e.g. a corrupt file was backed up and fell back to defaults).
    pub fn load_or_init(path: &Path) -> (Self, Option<String>) {
        match Self::load(path) {
            Ok(store) => (store, None),
            Err(err) => {
                if path.exists() {
                    let store = Self::default();
                    let msg = match Self::backup_corrupt_file(path) {
                        Some(bak) => {
                            format!("{err}; backed up to {} and using default profiles", bak.display())
                        }
                        None => format!("{err}; using default profiles"),
                    };
                    (store, Some(msg))
                } else {
                    let store = Self::default();
                    let warning = store
                        .save(path)
                        .err()
                        .map(|e| format!("Could not create default profiles: {e}"));
                    (store, warning)
                }
            }
        }
    }

    /// Active profile, clamping `active` defensively.
    pub fn active_profile(&self) -> Option<&Profile> {
        self.profiles.get(self.active).or_else(|| self.profiles.first())
    }

    /// Ensure an active index is valid (useful after edits/deletes).
    pub fn clamp_active(&mut self) {
        if self.profiles.is_empty() {
            self.active = 0;
        } else if self.active >= self.profiles.len() {
            self.active = self.profiles.len() - 1;
        }
    }
}

/// `$XDG_CONFIG_HOME/sc6531e-emu` or `$HOME/.config/sc6531e-emu`.
pub fn config_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return base.join("sc6531e-emu");
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(".config").join("sc6531e-emu");
    }
    PathBuf::from(".config").join("sc6531e-emu")
}

/// `~/.config/sc6531e-emu/profiles.toml`.
pub fn profiles_path() -> PathBuf {
    config_dir().join("profiles.toml")
}

/// `~/.config/sc6531e-emu/assets` (optional external shell PNG artwork).
pub fn assets_dir() -> PathBuf {
    config_dir().join("assets")
}

/// Expand a leading `~/` (or bare `~`) against `$HOME` for profile paths.
///
/// Profiles are often hand-edited with shell-style paths; boot and validation
/// must resolve those to the same path the shell would pass to CLI flags.
pub fn expand_tilde_path(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if text == "~" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| path.to_path_buf());
    }
    if let Some(rest) = text.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_file(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "sc6531e_profile_test_{}_{}_{}",
            std::process::id(),
            nanos,
            name
        ))
    }

    #[test]
    fn default_profiles_match_spec() {
        let store = ProfileStore::default();
        assert_eq!(store.profiles.len(), 2);
        assert_eq!(store.profiles[0].name, "Stage 1: fpdoom");
        assert_eq!(store.profiles[0].mode, BootMode::Stage1BareMetal);
        assert_eq!(store.profiles[1].name, "Stage 2: MOCOR");
        assert_eq!(store.profiles[1].mode, BootMode::Stage2Mocor);
        assert!(store.profiles[1].realtime_syst);
    }

    #[test]
    fn roundtrip_with_extra_bins() {
        let path = temp_file("profiles.toml");
        let mut store = ProfileStore {
            active: 1,
            ..ProfileStore::default()
        };
        store.profiles[0].sdboot1 = Some(PathBuf::from("/tmp/sdboot1.bin"));
        store.profiles[0].extra_bins.push((
            "sd".to_string(),
            PathBuf::from("/tmp/fpdoom_sd.img"),
        ));
        store.profiles[1].flash_bin = Some(PathBuf::from("/tmp/flash.bin"));
        store.profiles[1].show_body = false;
        store.save(&path).expect("save");
        let loaded = ProfileStore::load(&path).expect("load");
        assert_eq!(loaded, store);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn legacy_profile_without_chip_defaults_to_sc6531e() {
        let store: ProfileStore = toml::from_str(
            "[[profiles]]\n\
             name = \"Legacy\"\n\
             mode = \"Stage2Mocor\"\n\
             extra_bins = []\n\
             realtime_syst = true\n\
             show_body = true\n",
        )
        .expect("parse legacy profile");
        assert_eq!(store.profiles[0].chip, ChipVariant::Sc6531e);

        let mut roundtrip = store;
        roundtrip.profiles[0].chip = ChipVariant::Sc6531ba;
        let text = toml::to_string_pretty(&roundtrip).expect("serialize");
        let parsed: ProfileStore = toml::from_str(&text).expect("parse serialized");
        assert_eq!(parsed.profiles[0].chip, ChipVariant::Sc6531ba);
    }

    #[test]
    fn load_or_init_creates_defaults_once() {
        let path = temp_file("init/profiles.toml");
        let (store, warning) = ProfileStore::load_or_init(&path);
        assert!(warning.is_none());
        assert!(path.exists());
        assert_eq!(store, ProfileStore::default());
        let (reloaded, warning) = ProfileStore::load_or_init(&path);
        assert!(warning.is_none());
        assert_eq!(reloaded, store);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn leading_tilde_profile_paths_expand_with_home() {
        if let Some(home) = std::env::var_os("HOME") {
            assert_eq!(expand_tilde_path(Path::new("~")), PathBuf::from(&home));
            assert_eq!(
                expand_tilde_path(Path::new("~/.local/share/sc6531e-emu/sd2.img")),
                PathBuf::from(&home).join(".local/share/sc6531e-emu/sd2.img")
            );
        }
        assert_eq!(
            expand_tilde_path(Path::new("/tmp/sdboot1.bin")),
            PathBuf::from("/tmp/sdboot1.bin")
        );
        assert_eq!(
            expand_tilde_path(Path::new("relative/fp.bin")),
            PathBuf::from("relative/fp.bin")
        );
    }

    #[test]
    fn corrupt_profiles_toml_is_backed_up_and_save_is_atomic() {
        let dir = temp_file("backup_dir");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("profiles.toml");
        std::fs::write(&path, "not valid = [ toml").unwrap();

        let (store, warning) = ProfileStore::load_or_init(&path);
        assert_eq!(store, ProfileStore::default());
        assert!(
            warning.as_deref().is_some_and(|w| w.contains("backed up")),
            "expected backup warning, got {warning:?}"
        );
        let has_backup = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("profiles.toml.bak."));
        assert!(has_backup, "expected profiles.toml.bak.* backup file");

        store.save(&path).expect("atomic save");
        let has_tmp = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."));
        assert!(!has_tmp, "atomic save must not leave temp files");
        assert_eq!(ProfileStore::load(&path).unwrap(), store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
