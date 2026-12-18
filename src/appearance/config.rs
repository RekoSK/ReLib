use super::palette::{parse_hex_color, Palette};
use super::themes::{self, Theme};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const CONFIG_FILENAME: &str = "reko.json";
pub const THEMES_DIRNAME: &str = "themes";
pub const DEFAULT_TRANSLUCENCY: u8 = 70;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverflowLayout {
    #[default]
    Box,
    #[serde(alias = "ring")]
    Rings,
}

fn is_default_scale(v: &f64) -> bool {
    (*v - 1.0).abs() < 1e-6
}

fn default_none() -> Option<String> {
    None
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AppearanceConfig {
    pub overflow_layout: OverflowLayout,
    pub animations: bool,
    pub animation_3d: bool,
    pub translucency: u8,
    pub blur: bool,
    pub high_contrast: bool,
    #[serde(skip_serializing_if = "is_default_scale")]
    pub scale: f64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub font: String,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            overflow_layout: OverflowLayout::default(),
            animations: true,
            animation_3d: true,
            translucency: DEFAULT_TRANSLUCENCY,
            blur: true,
            high_contrast: false,
            scale: 1.0,
            font: String::new(),
        }
    }
}

impl AppearanceConfig {
    pub fn validate(&mut self) {
        self.translucency = self.translucency.min(100);
        if !self.scale.is_finite() {
            self.scale = 1.0;
        }
        self.scale = self.scale.clamp(0.6, 2.0);
    }
}

impl<'de> Deserialize<'de> for AppearanceConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum PctOrBool {
            Bool(bool),
            Int(i64),
            Float(f64),
        }

        impl PctOrBool {
            fn into_blur_enabled(self) -> bool {
                match self {
                    Self::Bool(enabled) => enabled,
                    Self::Int(v) => v > 0,
                    // Preserve the on/off result of legacy percentage rounding.
                    Self::Float(f) => !f.is_finite() || f.round() > 0.0,
                }
            }

            fn into_translucency_pct(self) -> u8 {
                match self {
                    Self::Bool(true) => DEFAULT_TRANSLUCENCY,
                    Self::Bool(false) => 0,
                    Self::Int(v) => v.clamp(0, 100) as u8,
                    Self::Float(f) if f.is_finite() => f.round().clamp(0.0, 100.0) as u8,
                    Self::Float(_) => DEFAULT_TRANSLUCENCY,
                }
            }
        }

        #[derive(Deserialize)]
        #[serde(untagged)]
        enum LoadingAnimRaw {
            Bool(bool),
            Str(String),
        }

        impl LoadingAnimRaw {
            fn into_3d(self) -> bool {
                match self {
                    Self::Bool(b) => b,
                    Self::Str(s) => !matches!(
                        s.trim().to_ascii_lowercase().as_str(),
                        "2d" | "two_d" | "false" | "off"
                    ),
                }
            }
        }

        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Raw {
            #[serde(alias = "layout")]
            overflow_layout: Option<OverflowLayout>,
            animations: Option<bool>,
            reduced_motion: Option<bool>,
            #[serde(
                alias = "3d_animation",
                alias = "three_d_animation",
                alias = "loading_3d",
                alias = "loading_animation"
            )]
            animation_3d: Option<LoadingAnimRaw>,
            #[serde(alias = "translucent", alias = "transparency")]
            translucency: Option<PctOrBool>,
            blur: Option<PctOrBool>,
            material: Option<String>,
            high_contrast: Option<bool>,
            scale: Option<f64>,
            font: Option<String>,
        }

        let raw = Raw::deserialize(deserializer)?;
        let def = Self::default();
        let mat_lower = raw.material.as_deref().map(str::to_ascii_lowercase);
        let animations = match (raw.animations, raw.reduced_motion) {
            (Some(a), _) => a,
            (None, Some(rm)) => !rm,
            (None, None) => def.animations,
        };
        let animation_3d = raw
            .animation_3d
            .map_or(def.animation_3d, LoadingAnimRaw::into_3d);
        let translucency = match raw.translucency {
            Some(v) => v.into_translucency_pct(),
            None if mat_lower.as_deref() == Some("solid") => 0,
            None => def.translucency,
        };
        let blur = match raw.blur {
            Some(v) => v.into_blur_enabled(),
            None if mat_lower.as_deref() == Some("translucent") => false,
            None => def.blur,
        };
        let mut cfg = Self {
            overflow_layout: raw.overflow_layout.unwrap_or(def.overflow_layout),
            animations,
            animation_3d,
            translucency,
            blur,
            high_contrast: raw.high_contrast.unwrap_or(def.high_contrast),
            scale: raw.scale.unwrap_or(def.scale),
            font: raw.font.unwrap_or(def.font),
        };
        cfg.validate();
        Ok(cfg)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorsConfig {
    #[serde(default = "default_none", skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    pub ring: RingColors,
    pub capsule: CapsuleColors,
    pub text: TextColors,
    pub accents: AccentColors,
}

impl Default for ColorsConfig {
    fn default() -> Self {
        Self {
            theme: Some("default".into()),
            ring: RingColors::default(),
            capsule: CapsuleColors::default(),
            text: TextColors::default(),
            accents: AccentColors::default(),
        }
    }
}

impl ColorsConfig {
    pub fn same_palette(&self, other: &Self) -> bool {
        self.ring == other.ring
            && self.capsule == other.capsule
            && self.text == other.text
            && self.accents == other.accents
    }

    pub fn overlay_partial_json(&mut self, obj: &serde_json::Map<String, serde_json::Value>) {
        let apply_str = |section: &serde_json::Map<String, serde_json::Value>,
                         key: &str,
                         target: &mut String| {
            if let Some(val) = section.get(key).and_then(serde_json::Value::as_str) {
                *target = val.to_owned();
            }
        };
        if let Some(ring) = obj.get("ring").and_then(serde_json::Value::as_object) {
            apply_str(ring, "top", &mut self.ring.top);
            apply_str(ring, "mid", &mut self.ring.mid);
            apply_str(ring, "bottom", &mut self.ring.bottom);
            apply_str(ring, "rim_top", &mut self.ring.rim_top);
            apply_str(ring, "rim_bottom", &mut self.ring.rim_bottom);
            apply_str(ring, "divider", &mut self.ring.divider);
            apply_str(ring, "shadow", &mut self.ring.shadow);
        }
        if let Some(capsule) = obj.get("capsule").and_then(serde_json::Value::as_object) {
            apply_str(capsule, "top", &mut self.capsule.top);
            apply_str(capsule, "bottom", &mut self.capsule.bottom);
            apply_str(capsule, "border", &mut self.capsule.border);
        }
        if let Some(text) = obj.get("text").and_then(serde_json::Value::as_object) {
            apply_str(text, "primary", &mut self.text.primary);
            apply_str(text, "capsule", &mut self.text.capsule);
            apply_str(text, "suggestion", &mut self.text.suggestion);
            apply_str(text, "shadow", &mut self.text.shadow);
        }
        if let Some(accents) = obj.get("accents").and_then(serde_json::Value::as_object) {
            apply_str(accents, "files", &mut self.accents.files);
            apply_str(accents, "apps", &mut self.accents.apps);
            apply_str(accents, "windows", &mut self.accents.windows);
            apply_str(accents, "wifi", &mut self.accents.wifi);
            apply_str(accents, "bluetooth", &mut self.accents.bluetooth);
            apply_str(accents, "notifications", &mut self.accents.notifications);
            apply_str(accents, "clipboard", &mut self.accents.clipboard);
            apply_str(accents, "custom", &mut self.accents.custom);
            apply_str(accents, "action", &mut self.accents.action);
        }
    }

    pub fn to_palette(&self) -> Result<Palette, String> {
        Ok(Palette {
            ring_top: parse_hex_color(&self.ring.top, "colors.ring.top")?,
            ring_mid: parse_hex_color(&self.ring.mid, "colors.ring.mid")?,
            ring_bottom: parse_hex_color(&self.ring.bottom, "colors.ring.bottom")?,
            rim_top: parse_hex_color(&self.ring.rim_top, "colors.ring.rim_top")?,
            rim_bottom: parse_hex_color(&self.ring.rim_bottom, "colors.ring.rim_bottom")?,
            divider: parse_hex_color(&self.ring.divider, "colors.ring.divider")?,
            shadow: parse_hex_color(&self.ring.shadow, "colors.ring.shadow")?,
            capsule_top: parse_hex_color(&self.capsule.top, "colors.capsule.top")?,
            capsule_bottom: parse_hex_color(&self.capsule.bottom, "colors.capsule.bottom")?,
            capsule_border: parse_hex_color(&self.capsule.border, "colors.capsule.border")?,
            text_primary: parse_hex_color(&self.text.primary, "colors.text.primary")?,
            text_capsule: parse_hex_color(&self.text.capsule, "colors.text.capsule")?,
            text_suggestion: parse_hex_color(&self.text.suggestion, "colors.text.suggestion")?,
            text_shadow: parse_hex_color(&self.text.shadow, "colors.text.shadow")?,
            accent_files: parse_hex_color(&self.accents.files, "colors.accents.files")?,
            accent_apps: parse_hex_color(&self.accents.apps, "colors.accents.apps")?,
            accent_windows: parse_hex_color(&self.accents.windows, "colors.accents.windows")?,
            accent_wifi: parse_hex_color(&self.accents.wifi, "colors.accents.wifi")?,
            accent_bluetooth: parse_hex_color(
                &self.accents.bluetooth,
                "colors.accents.bluetooth",
            )?,
            accent_notifications: parse_hex_color(
                &self.accents.notifications,
                "colors.accents.notifications",
            )?,
            accent_clipboard: parse_hex_color(
                &self.accents.clipboard,
                "colors.accents.clipboard",
            )?,
            accent_custom: parse_hex_color(&self.accents.custom, "colors.accents.custom")?,
            accent_action: parse_hex_color(&self.accents.action, "colors.accents.action")?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RingColors {
    pub top: String,
    pub mid: String,
    pub bottom: String,
    pub rim_top: String,
    pub rim_bottom: String,
    pub divider: String,
    pub shadow: String,
}

impl Default for RingColors {
    fn default() -> Self {
        Self {
            top: "#422614".into(),
            mid: "#26160d".into(),
            bottom: "#2e1a0f".into(),
            rim_top: "#ffd19e".into(),
            rim_bottom: "#f59447".into(),
            divider: "#ffd6ad".into(),
            shadow: "#030100".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapsuleColors {
    pub top: String,
    pub bottom: String,
    pub border: String,
}

impl Default for CapsuleColors {
    fn default() -> Self {
        Self {
            top: "#362114".into(),
            bottom: "#21130d".into(),
            border: "#ffd1a8".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextColors {
    pub primary: String,
    pub capsule: String,
    pub suggestion: String,
    pub shadow: String,
}

impl Default for TextColors {
    fn default() -> Self {
        Self {
            primary: "#fff7f0".into(),
            capsule: "#fff5eb".into(),
            suggestion: "#d7b9a4".into(),
            shadow: "#090402".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccentColors {
    pub files: String,
    pub apps: String,
    pub windows: String,
    pub wifi: String,
    pub bluetooth: String,
    pub notifications: String,
    pub clipboard: String,
    pub custom: String,
    pub action: String,
}

impl Default for AccentColors {
    fn default() -> Self {
        Self {
            files: "#ff9e47".into(),
            apps: "#ffc75c".into(),
            windows: "#ff7a57".into(),
            wifi: "#5cd6b3".into(),
            bluetooth: "#6ba8ff".into(),
            notifications: "#b89cff".into(),
            clipboard: "#faad8a".into(),
            custom: "#ffb86b".into(),
            action: "#fa8f5c".into(),
        }
    }
}

/// Shared visual and motion configuration inherited from `reko.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RekoConfig {
    #[serde(default)]
    pub appearance: AppearanceConfig,
    #[serde(default)]
    pub colors: ColorsConfig,
}

/// Full ReCircles-compatible default `reko.json` written only when creating a
/// brand-new config file so JAMeWi, JANODI, ReIsland, and ReCircles share an identical schema.
#[derive(Serialize)]
struct DefaultRekoFile {
    main_menu: Vec<DefaultMenuEntry>,
    appearance: AppearanceConfig,
    colors: ColorsConfig,
    keybinds: DefaultKeybinds,
    files: DefaultFiles,
    apps: DefaultApps,
}

#[derive(Serialize)]
struct DefaultMenuEntry {
    name: &'static str,
}

#[derive(Serialize)]
struct DefaultKeybinds {
    back: [&'static str; 1],
    home: [&'static str; 1],
    activate: [&'static str; 2],
    secondary_activate: [&'static str; 2],
    open_current_folder: [&'static str; 2],
    next: [&'static str; 2],
    previous: [&'static str; 2],
    page_next: [&'static str; 1],
    page_previous: [&'static str; 1],
    accept_completion: [&'static str; 2],
    undo_completion: [&'static str; 2],
    clear_query: [&'static str; 1],
    help: [&'static str; 2],
    file_copy: [&'static str; 1],
    file_cut: [&'static str; 1],
    file_paste: [&'static str; 1],
    file_select_all: [&'static str; 1],
    file_clear_selection: [&'static str; 1],
    file_mark_delete: [&'static str; 1],
    file_delete: [&'static str; 1],
    rename: [&'static str; 1],
    float_window: [&'static str; 1],
    number_shortcuts: bool,
}

#[derive(Serialize)]
struct DefaultFiles {
    sort: &'static str,
    last_opened: u8,
}

#[derive(Serialize)]
struct DefaultApps {
    last_opened: u8,
}

impl Default for DefaultRekoFile {
    fn default() -> Self {
        Self {
            main_menu: [
                "files",
                "apps",
                "windows",
                "wifi",
                "bluetooth",
                "notifications",
                "clipboard",
                "settings",
            ]
            .into_iter()
            .map(|name| DefaultMenuEntry { name })
            .collect(),
            appearance: AppearanceConfig::default(),
            colors: ColorsConfig::default(),
            keybinds: DefaultKeybinds {
                back: ["Escape"],
                home: ["Shift+Escape"],
                activate: ["Return", "KP_Enter"],
                secondary_activate: ["Shift+Return", "Shift+KP_Enter"],
                open_current_folder: ["Alt+Return", "Alt+KP_Enter"],
                next: ["Down", "Tab"],
                previous: ["Up", "Shift+Tab"],
                page_next: ["Page_Down"],
                page_previous: ["Page_Up"],
                accept_completion: ["Right", "KP_Right"],
                undo_completion: ["Left", "KP_Left"],
                clear_query: ["Ctrl+u"],
                help: ["F1", "question"],
                file_copy: ["Ctrl+c"],
                file_cut: ["Ctrl+x"],
                file_paste: ["Ctrl+v"],
                file_select_all: ["Ctrl+a"],
                file_clear_selection: ["Ctrl+q"],
                file_mark_delete: ["Ctrl+Delete"],
                file_delete: ["Delete"],
                rename: ["Ctrl+r"],
                float_window: ["Ctrl+w"],
                number_shortcuts: true,
            },
            files: DefaultFiles {
                sort: "modified_newest",
                last_opened: 3,
            },
            apps: DefaultApps { last_opened: 3 },
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConfigStore {
    dir: PathBuf,
}

fn colors_map_types_valid(obj: &serde_json::Map<String, serde_json::Value>) -> bool {
    if let Some(theme) = obj.get("theme")
        && !theme.is_null()
        && !theme.is_string()
    {
        return false;
    }
    let section_ok = |section: &str, keys: &[&str]| match obj.get(section) {
        None => true,
        Some(val) => val.as_object().is_some_and(|m| {
            keys.iter()
                .all(|k| m.get(*k).is_none_or(serde_json::Value::is_string))
        }),
    };
    section_ok(
        "ring",
        &[
            "top",
            "mid",
            "bottom",
            "rim_top",
            "rim_bottom",
            "divider",
            "shadow",
        ],
    ) && section_ok("capsule", &["top", "bottom", "border"])
        && section_ok("text", &["primary", "capsule", "suggestion", "shadow"])
        && section_ok(
            "accents",
            &[
                "files",
                "apps",
                "windows",
                "wifi",
                "bluetooth",
                "notifications",
                "clipboard",
                "custom",
                "action",
            ],
        )
}

impl ConfigStore {
    /// Locate the shared `reko` configuration directory:
    /// `RECIRCLES_CONFIG_DIR` -> `$XDG_CONFIG_HOME/reko` -> `$HOME/.config/reko`.
    pub fn open() -> Result<Self, String> {
        if let Some(override_dir) = env::var_os("RECIRCLES_CONFIG_DIR")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
        {
            return Ok(Self { dir: override_dir });
        }
        let base = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
            .ok_or_else(|| {
                "Set HOME or XDG_CONFIG_HOME for reko.json configuration.".to_string()
            })?;
        Ok(Self {
            dir: base.join("reko"),
        })
    }

    pub fn from_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.join(CONFIG_FILENAME)
    }

    pub fn themes_dir(&self) -> PathBuf {
        self.dir.join(THEMES_DIRNAME)
    }

    pub fn theme_path(&self, id: &str) -> PathBuf {
        self.themes_dir().join(format!("{id}.json"))
    }

    /// Resolve a named theme (from `colors.theme` or top-level `"theme"` in `raw_value`)
    /// and apply any partial color overrides from `raw_value["colors"]`.
    pub fn resolve_colors(&self, raw_value: &serde_json::Value, colors: &mut ColorsConfig) {
        let top_theme = raw_value.get("theme").and_then(serde_json::Value::as_str);
        let raw_colors = raw_value
            .get("colors")
            .and_then(serde_json::Value::as_object);
        self.resolve_colors_parts(top_theme, raw_colors, colors);
    }

    /// Resolve a named theme from `colors.theme` or `top_theme` and apply partial color
    /// overrides from `raw_colors` without cloning a full `serde_json::Value` tree.
    pub fn resolve_colors_parts(
        &self,
        top_theme: Option<&str>,
        raw_colors: Option<&serde_json::Map<String, serde_json::Value>>,
        colors: &mut ColorsConfig,
    ) {
        let has_colors_theme = raw_colors
            .and_then(|c| c.get("theme"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());

        if !has_colors_theme {
            if let Some(top_theme) = top_theme {
                if !top_theme.trim().is_empty() {
                    colors.theme = Some(top_theme.trim().to_owned());
                }
            }
        }

        if let Some(theme_name) = colors.theme.clone() {
            let trimmed = theme_name.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("custom") {
                colors.theme = None;
            } else if let Some(theme) = self.find_theme(trimmed) {
                let mut resolved = theme.colors;
                resolved.theme = Some(theme.id);
                if let Some(raw_colors) = raw_colors {
                    if !is_full_color_dump(raw_colors) {
                        resolved.overlay_partial_json(raw_colors);
                    }
                }
                *colors = resolved;
            }
        }
    }

    /// Load `reko.json`, creating a ReCircles-compatible default file when missing,
    /// and resolve both [`RekoConfig`] and its validated [`Palette`].
    pub fn load_config(&self) -> Result<(RekoConfig, Palette), String> {
        #[derive(Deserialize)]
        struct RekoConfigRaw {
            #[serde(default)]
            appearance: AppearanceConfig,
            #[serde(default)]
            theme: Option<serde_json::Value>,
            #[serde(default)]
            colors: Option<serde_json::Value>,
        }

        let path = self.config_path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                self.write_default_config()?;
                let _ = fs::create_dir_all(self.themes_dir());
                let default = RekoConfig::default();
                let palette = default.colors.to_palette()?;
                return Ok((default, palette));
            }
            Err(err) => {
                return Err(format!("Could not read {}: {err}", path.display()));
            }
        };

        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let raw: RekoConfigRaw = serde_json::from_str(text)
            .map_err(|err| format!("Invalid config in {}: {err}", path.display()))?;
        let top_theme = raw.theme.as_ref().and_then(serde_json::Value::as_str);
        let raw_colors = raw.colors.as_ref().and_then(serde_json::Value::as_object);
        let candidate_theme = raw_colors
            .and_then(|c| c.get("theme"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| top_theme.map(str::trim).filter(|s| !s.is_empty()))
            .or_else(|| raw.colors.is_none().then_some("default"));

        if let Some(theme_name) = candidate_theme.filter(|s| !s.eq_ignore_ascii_case("custom")) {
            let can_fast_override = match raw.colors.as_ref() {
                None => true,
                Some(_) => raw_colors.is_some_and(colors_map_types_valid),
            };
            if can_fast_override && let Some(theme) = self.find_theme(theme_name) {
                let is_builtin_default = theme.builtin && theme.id == "default";
                let mut resolved = theme.colors;
                resolved.theme = Some(theme.id);
                let overlaid = if let Some(map) = raw_colors
                    && !is_full_color_dump(map)
                {
                    resolved.overlay_partial_json(map);
                    true
                } else {
                    false
                };
                let palette = if is_builtin_default && !overlaid {
                    Palette::default()
                } else {
                    resolved.to_palette()?
                };
                return Ok((
                    RekoConfig {
                        appearance: raw.appearance,
                        colors: resolved,
                    },
                    palette,
                ));
            }
        }

        let mut colors = match raw.colors.as_ref() {
            Some(colors_val) => ColorsConfig::deserialize(colors_val)
                .map_err(|err| format!("Invalid config in {}: {err}", path.display()))?,
            None => ColorsConfig::default(),
        };
        self.resolve_colors_parts(top_theme, raw_colors, &mut colors);

        let config = RekoConfig {
            appearance: raw.appearance,
            colors,
        };
        let palette = config.colors.to_palette()?;
        Ok((config, palette))
    }

    pub fn write_default_config(&self) -> Result<(), String> {
        let mut json = serde_json::to_string_pretty(&DefaultRekoFile::default())
            .map_err(|err| format!("Could not serialize default config: {err}"))?;
        json.push('\n');
        write_atomic(&self.dir, &self.config_path(), json.as_bytes())
    }

    fn load_theme_file(&self, id: &str) -> Option<Theme> {
        themes::validate_theme_id(id).ok()?;
        let raw = fs::read_to_string(self.theme_path(id)).ok()?;
        themes::parse_theme_json(id, &raw).ok()
    }

    fn list_local_themes(&self) -> Vec<Theme> {
        let Ok(entries) = fs::read_dir(self.themes_dir()) else {
            return Vec::new();
        };
        let mut local: Vec<Theme> = Vec::new();
        for entry in entries.flatten() {
            let file_name_os = entry.file_name();
            let Some(file_name) = file_name_os.to_str() else {
                continue;
            };
            if file_name.starts_with('.') {
                continue;
            }
            let Some(stem) = file_name.strip_suffix(".json") else {
                continue;
            };
            if themes::validate_theme_id(stem).is_err() {
                continue;
            }
            let path = entry.path();
            let is_file = entry
                .file_type()
                .map_or_else(|_| path.is_file(), |ft| ft.is_file() || (ft.is_symlink() && path.is_file()));
            if !is_file {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(theme) = themes::parse_theme_json(stem, &raw) {
                local.push(theme);
            }
        }
        local.sort_by(|a, b| {
            a.name
                .bytes()
                .map(|b| b.to_ascii_lowercase())
                .cmp(b.name.bytes().map(|b| b.to_ascii_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        local
    }

    pub fn list_themes(&self) -> Vec<Theme> {
        let mut list = themes::builtin_themes();
        let local_all = self.list_local_themes();
        if local_all.is_empty() {
            return list;
        }
        let mut extra: Vec<Theme> = Vec::new();
        for theme in local_all {
            if let Some(existing) = list
                .iter_mut()
                .find(|t| t.id.eq_ignore_ascii_case(&theme.id))
            {
                *existing = theme;
            } else {
                extra.push(theme);
            }
        }
        list.extend(extra);
        list
    }

    pub fn find_theme(&self, query: &str) -> Option<Theme> {
        let trimmed = query.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("custom") {
            return None;
        }
        if let Some(found) = self.load_theme_file(trimmed) {
            return Some(found);
        }
        let key = themes::normalize_theme_key(trimmed);
        if key.is_empty() || key == "custom" {
            return None;
        }
        if key != trimmed
            && let Some(found) = self.load_theme_file(&key)
        {
            return Some(found);
        }
        if let Some(builtin) = themes::find_builtin_ref(trimmed) {
            if builtin.id != trimmed
                && builtin.id != key
                && let Some(override_theme) = self.load_theme_file(&builtin.id)
            {
                return Some(override_theme);
            }
            return Some(builtin.clone());
        }
        let local = self.list_local_themes();
        if let Some(found) = local
            .iter()
            .find(|t| themes::eq_normalized_theme_key(&t.id, trimmed))
        {
            return Some(found.clone());
        }
        if let Some(found) = local
            .into_iter()
            .find(|t| themes::eq_normalized_theme_key(&t.name, trimmed))
        {
            return Some(found);
        }
        None
    }

    pub fn active_theme(&self, colors: &ColorsConfig) -> Option<Theme> {
        if let Some(name) = colors
            .theme
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("custom"))
        {
            if let Some(found) = self.find_theme(name) {
                if colors.same_palette(&found.colors) {
                    return Some(found);
                }
            }
        }
        if colors.theme.is_none() {
            return self
                .list_themes()
                .into_iter()
                .find(|t| colors.same_palette(&t.colors));
        }
        None
    }
}

/// Returns `true` when `obj` appears to be a full serialized `ColorsConfig` snapshot
/// (as written by ReCircles on save) rather than a hand-written partial theme override.
pub fn is_full_color_dump(obj: &serde_json::Map<String, serde_json::Value>) -> bool {
    let has_keys = |section: &str, keys: &[&str]| {
        obj.get(section)
            .and_then(serde_json::Value::as_object)
            .is_some_and(|m| keys.iter().all(|k| m.contains_key(*k)))
    };
    has_keys(
        "ring",
        &[
            "top",
            "mid",
            "bottom",
            "rim_top",
            "rim_bottom",
            "divider",
            "shadow",
        ],
    ) && has_keys("capsule", &["top", "bottom", "border"])
        && has_keys("text", &["primary", "capsule", "suggestion", "shadow"])
        && has_keys(
            "accents",
            &[
                "files",
                "apps",
                "windows",
                "wifi",
                "bluetooth",
                "custom",
                "action",
            ],
        )
}

pub fn write_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|err| format!("Could not create {}: {err}", dir.display()))?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("reko.tmp");
    let pending = dir.join(format!(".{file_name}.pending.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&pending)
        .map_err(|err| format!("Could not write {}: {err}", target.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|err| {
            let _ = fs::remove_file(&pending);
            format!("Could not write {}: {err}", target.display())
        })?;
    drop(file);
    fs::rename(&pending, target).map_err(|err| {
        let _ = fs::remove_file(&pending);
        format!("Could not save {}: {err}", target.display())
    })?;
    if let Ok(dir_handle) = File::open(dir) {
        let _ = dir_handle.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_store(label: &str) -> (PathBuf, ConfigStore) {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "reko-lib-config-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        (dir.clone(), ConfigStore::from_dir(dir))
    }

    #[test]
    fn default_palette_const_matches_default_config() {
        assert_eq!(
            Palette::default(),
            ColorsConfig::default().to_palette().unwrap()
        );
    }

    #[test]
    fn reads_boolean_legacy_numeric_and_alias_appearance_settings() {
        for (value, enabled) in [
            ("true", true),
            ("false", false),
            ("0", false),
            ("5", true),
            ("20", true),
            ("0.4", false),
            ("0.5", true),
        ] {
            let config: AppearanceConfig =
                serde_json::from_str(&format!(r#"{{"blur":{value}}}"#)).unwrap();
            assert_eq!(config.blur, enabled, "blur setting {value}");
        }

        let legacy: AppearanceConfig = serde_json::from_str(
            r#"{
                "layout": "ring",
                "reduced_motion": true,
                "loading_animation": "2d",
                "translucent": false,
                "material": "translucent",
                "scale": 5.0
            }"#,
        )
        .unwrap();
        assert_eq!(legacy.overflow_layout, OverflowLayout::Rings);
        assert!(!legacy.animations);
        assert!(!legacy.animation_3d);
        assert_eq!(legacy.translucency, 0);
        assert!(!legacy.blur);
        assert!((legacy.scale - 2.0).abs() < 1e-6);

        let solid: AppearanceConfig =
            serde_json::from_str(r#"{"material":"solid"}"#).unwrap();
        assert_eq!(solid.translucency, 0);
        assert!(solid.blur);
    }

    #[test]
    fn creates_default_reko_json_when_missing_and_preserves_recircles_fields() {
        let (dir, store) = temp_store("create");
        assert!(!store.config_path().exists());

        let (cfg, palette) = store.load_config().unwrap();
        assert!(store.config_path().is_file());
        assert!(store.themes_dir().is_dir());
        assert_eq!(cfg, RekoConfig::default());
        assert_eq!(palette, Palette::default());

        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.config_path()).unwrap()).unwrap();
        assert!(raw.get("main_menu").unwrap().is_array());
        assert!(raw.get("keybinds").unwrap().is_object());
        assert_eq!(raw["appearance"]["translucency"], DEFAULT_TRANSLUCENCY);
        assert_eq!(raw["appearance"]["blur"], true);
        assert_eq!(raw["colors"]["theme"], "default");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn inherits_named_and_local_themes_partial_overlays_and_active_theme() {
        let (dir, store) = temp_store("inherit");
        let _ = store.load_config().unwrap();

        fs::write(
            store.themes_dir().join("matcha.json"),
            r##"{
                "name": "Matcha",
                "ring": { "top": "#d8f5df", "mid": "#c2ebc9", "bottom": "#b0e0ba" },
                "accents": { "action": "#1b8047", "notifications": "#5533aa" }
            }"##,
        )
        .unwrap();

        fs::write(
            store.config_path(),
            r##"{
                "appearance": {
                    "animations": false,
                    "translucency": 82,
                    "blur": 35,
                    "scale": 1.25,
                    "font": "Inter"
                },
                "colors": {
                    "theme": "matcha",
                    "accents": { "windows": "#dd3322" }
                }
            }"##,
        )
        .unwrap();

        let (cfg, palette) = store.load_config().unwrap();
        assert!(!cfg.appearance.animations);
        assert_eq!(cfg.appearance.translucency, 82);
        assert!(cfg.appearance.blur);
        assert!((cfg.appearance.scale - 1.25).abs() < 1e-6);
        assert_eq!(cfg.appearance.font, "Inter");
        assert_eq!(cfg.colors.theme.as_deref(), Some("matcha"));
        assert_eq!(cfg.colors.ring.top, "#d8f5df");
        assert_eq!(cfg.colors.accents.action, "#1b8047");
        assert_eq!(cfg.colors.accents.notifications, "#5533aa");
        assert_eq!(cfg.colors.accents.windows, "#dd3322");
        assert_eq!(
            palette.accent_action,
            parse_hex_color("#1b8047", "test").unwrap()
        );
        // Modified palette differs from the base matcha theme, so active_theme is None.
        assert!(store.active_theme(&cfg.colors).is_none());

        // Exact theme match reports the active theme.
        let matcha = store.find_theme("matcha").unwrap();
        assert_eq!(store.active_theme(&matcha.colors).unwrap().id, "matcha");

        // Top-level "theme" fallback works when colors.theme is omitted.
        fs::write(store.config_path(), r#"{"theme":"Midnight Blue"}"#).unwrap();
        let (mid_cfg, _) = store.load_config().unwrap();
        assert_eq!(mid_cfg.colors.theme.as_deref(), Some("midnight"));
        assert_eq!(store.active_theme(&mid_cfg.colors).unwrap().id, "midnight");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn load_config_skips_themes_dir_creation_when_config_exists() {
        let (dir, store) = temp_store("no_mkdir");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            store.config_path(),
            "\u{feff}{\"theme\":123,\"appearance\":{\"scale\":1.5},\"colors\":{\"theme\":\"forest\"}}",
        )
        .unwrap();
        assert!(!store.themes_dir().exists());

        let (cfg, _) = store.load_config().unwrap();
        assert!(!store.themes_dir().exists());
        assert_eq!(cfg.colors.theme.as_deref(), Some("forest"));
        assert!((cfg.appearance.scale - 1.5).abs() < 1e-6);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn find_theme_supports_direct_lookup_builtin_override_and_display_name_fallback() {
        let (dir, store) = temp_store("find_theme");
        fs::create_dir_all(store.themes_dir()).unwrap();
        fs::write(
            store.themes_dir().join("default.json"),
            r##"{"name":"Custom Default","ring":{"top":"#112233"}}"##,
        )
        .unwrap();
        fs::write(
            store.themes_dir().join("custom_05.json"),
            r##"{"name":"Matcha Mint","ring":{"top":"#224433"}}"##,
        )
        .unwrap();

        assert!(store.find_theme("").is_none());
        assert!(store.find_theme("custom").is_none());
        assert_eq!(store.find_theme("custom_05").unwrap().name, "Matcha Mint");
        assert_eq!(store.find_theme("custom-05").unwrap().id, "custom_05");
        assert_eq!(store.find_theme("Matcha Mint").unwrap().id, "custom_05");

        // Built-in alias must respect local override default.json.
        let over = store.find_theme("amber").unwrap();
        assert_eq!(over.id, "default");
        assert_eq!(over.colors.ring.top, "#112233");
        assert!(!over.builtin);

        // Built-in without local override resolves directly.
        let mid = store.find_theme("Midnight Blue").unwrap();
        assert_eq!(mid.id, "midnight");
        assert!(mid.builtin);

        assert!(store.find_theme("missing_theme").is_none());

        let _ = fs::remove_dir_all(dir);
    }
}
