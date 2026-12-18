//! Shared `reko.json` appearance configuration, built-in and local theme parsing,
//! color palette resolution, frosted-glass opacity math, and optional live config watching.

pub mod config;
pub mod material;
pub mod palette;
pub mod themes;

#[cfg(feature = "config-watch")]
pub mod watch;

pub use config::{
    is_full_color_dump, write_atomic, AccentColors, AppearanceConfig, CapsuleColors, ColorsConfig,
    ConfigStore, OverflowLayout, RekoConfig, RingColors, TextColors, CONFIG_FILENAME,
    DEFAULT_TRANSLUCENCY, THEMES_DIRNAME,
};
pub use material::Material;
pub use palette::{
    format_hex_rgb, lerp_rgb, parse_hex_color, parse_hex_rgb_u8, Palette, Rgb,
};
pub use themes::{
    builtin_themes, builtin_themes_slice, display_name_from_id, find_builtin, find_builtin_ref,
    normalize_theme_key, parse_theme_json, sanitize_theme_id, validate_theme_id, Theme,
};

#[cfg(feature = "config-watch")]
pub use watch::ConfigWatcher;
