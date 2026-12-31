//! Persistent configuration for the desktop GUI.

pub mod keymap;
pub mod profiles;

pub use keymap::{
    KNOWN_ACTIONS, KeyAction, KeymapProfile, MAX_MATRIX_DIM, canonical_to_sc_code,
    default_host_key_for_sc_code, default_label_for_sc_code, delete_custom_keymap,
    discover_custom_keymaps, discover_custom_keymaps_in, keymaps_dir, parse_hex_u8, sc_code,
    slugify_keymap_name,
};
pub use profiles::{
    BootMode, ChipVariant, Profile, ProfileStore, assets_dir, config_dir, expand_tilde_path,
    profiles_path,
};
