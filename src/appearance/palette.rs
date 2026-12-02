use super::config::ColorsConfig;

pub type Rgb = (f64, f64, f64);

pub fn lerp_rgb(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    (
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

pub fn parse_hex_rgb_u8(value: &str) -> Option<(u8, u8, u8)> {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    let (r, g, b) = match hex.len() {
        6 | 8 => {
            if hex.len() == 8 && u8::from_str_radix(&hex[6..8], 16).is_err() {
                return None;
            }
            (
                u8::from_str_radix(&hex[0..2], 16).ok()?,
                u8::from_str_radix(&hex[2..4], 16).ok()?,
                u8::from_str_radix(&hex[4..6], 16).ok()?,
            )
        }
        3 => {
            let expand = |s: &str| u8::from_str_radix(s, 16).ok().map(|n| n * 17);
            (
                expand(&hex[0..1])?,
                expand(&hex[1..2])?,
                expand(&hex[2..3])?,
            )
        }
        _ => return None,
    };
    Some((r, g, b))
}

pub fn format_hex_rgb(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

pub fn parse_hex_color(value: &str, field: &str) -> Result<Rgb, String> {
    let Some((r, g, b)) = parse_hex_rgb_u8(value) else {
        return Err(format!(
            "Invalid color {value:?} for {field}: expected #RRGGBB or #RGB."
        ));
    };
    Ok((
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
    ))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub ring_top: Rgb,
    pub ring_mid: Rgb,
    pub ring_bottom: Rgb,
    pub rim_top: Rgb,
    pub rim_bottom: Rgb,
    pub divider: Rgb,
    pub shadow: Rgb,
    pub capsule_top: Rgb,
    pub capsule_bottom: Rgb,
    pub capsule_border: Rgb,
    pub text_primary: Rgb,
    pub text_capsule: Rgb,
    pub text_suggestion: Rgb,
    pub text_shadow: Rgb,
    pub accent_files: Rgb,
    pub accent_apps: Rgb,
    pub accent_windows: Rgb,
    pub accent_wifi: Rgb,
    pub accent_bluetooth: Rgb,
    pub accent_notifications: Rgb,
    pub accent_clipboard: Rgb,
    pub accent_custom: Rgb,
    pub accent_action: Rgb,
}

impl Default for Palette {
    fn default() -> Self {
        ColorsConfig::default()
            .to_palette()
            .expect("default ColorsConfig palette is valid")
    }
}

impl Palette {
    pub fn ring_fill(&self) -> Rgb {
        lerp_rgb(
            lerp_rgb(self.ring_top, self.ring_bottom, 0.5),
            self.ring_mid,
            0.5,
        )
    }

    pub fn rim_stroke(&self) -> Rgb {
        lerp_rgb(self.rim_top, self.rim_bottom, 0.45)
    }

    pub fn capsule_fill(&self) -> Rgb {
        lerp_rgb(
            self.ring_fill(),
            lerp_rgb(self.capsule_top, self.capsule_bottom, 0.5),
            0.5,
        )
    }

    pub fn recessed_fill(&self) -> Rgb {
        lerp_rgb(self.capsule_bottom, self.capsule_top, 0.35)
    }

    pub fn capsule_rim(&self) -> Rgb {
        lerp_rgb(self.capsule_border, self.rim_stroke(), 0.35)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_hex_colors() {
        assert_eq!(parse_hex_rgb_u8("#ff8040"), Some((255, 128, 64)));
        assert_eq!(parse_hex_rgb_u8("#f84"), Some((255, 136, 68)));
        assert_eq!(parse_hex_rgb_u8("#112233aa"), Some((0x11, 0x22, 0x33)));
        assert_eq!(parse_hex_rgb_u8("00ff00"), Some((0, 255, 0)));
        assert_eq!(parse_hex_rgb_u8("#112233zz"), None);
        assert_eq!(parse_hex_rgb_u8("not-a-hex"), None);
        assert_eq!(format_hex_rgb(0x42, 0x26, 0x14), "#422614");

        let rgb = parse_hex_color("#ffffff", "test").unwrap();
        assert_eq!(rgb, (1.0, 1.0, 1.0));
        assert!(parse_hex_color("nope", "colors.ring.top").is_err());
    }

    #[test]
    fn lerp_rgb_clamps_factor_and_palette_helpers_stay_in_unit_range() {
        assert_eq!(lerp_rgb((0.0, 0.5, 1.0), (1.0, 0.5, 0.0), -1.0), (0.0, 0.5, 1.0));
        assert_eq!(lerp_rgb((0.0, 0.5, 1.0), (1.0, 0.5, 0.0), 2.0), (1.0, 0.5, 0.0));
        assert_eq!(lerp_rgb((0.0, 0.0, 0.0), (1.0, 0.5, 0.25), 0.5), (0.5, 0.25, 0.125));

        let palette = Palette::default();
        for (r, g, b) in [
            palette.ring_fill(),
            palette.rim_stroke(),
            palette.capsule_fill(),
            palette.recessed_fill(),
            palette.capsule_rim(),
        ] {
            assert!((0.0..=1.0).contains(&r));
            assert!((0.0..=1.0).contains(&g));
            assert!((0.0..=1.0).contains(&b));
        }
    }
}
