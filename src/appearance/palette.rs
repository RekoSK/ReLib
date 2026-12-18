pub type Rgb = (f64, f64, f64);

#[inline]
pub fn lerp_rgb(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    (
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

#[inline]
const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[inline]
const fn hex_byte(hi: u8, lo: u8) -> Option<u8> {
    let (Some(h), Some(l)) = (hex_nibble(hi), hex_nibble(lo)) else {
        return None;
    };
    Some((h << 4) | l)
}

#[inline]
const fn rgb_u8(r: u8, g: u8, b: u8) -> Rgb {
    (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0)
}

#[inline]
pub fn parse_hex_rgb_u8(value: &str) -> Option<(u8, u8, u8)> {
    let trimmed = value.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed).as_bytes();
    match *hex {
        [r1, r0, g1, g0, b1, b0] => {
            Some((hex_byte(r1, r0)?, hex_byte(g1, g0)?, hex_byte(b1, b0)?))
        }
        [r1, r0, g1, g0, b1, b0, a1, a0] => {
            let _ = hex_byte(a1, a0)?;
            Some((hex_byte(r1, r0)?, hex_byte(g1, g0)?, hex_byte(b1, b0)?))
        }
        [r, g, b] => Some((
            hex_nibble(r)? * 17,
            hex_nibble(g)? * 17,
            hex_nibble(b)? * 17,
        )),
        _ => None,
    }
}

pub fn format_hex_rgb(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

#[inline]
pub fn parse_hex_color(value: &str, field: &str) -> Result<Rgb, String> {
    let Some((r, g, b)) = parse_hex_rgb_u8(value) else {
        return Err(format!(
            "Invalid color {value:?} for {field}: expected #RRGGBB or #RGB."
        ));
    };
    Ok(rgb_u8(r, g, b))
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

const DEFAULT_PALETTE: Palette = Palette {
    ring_top: rgb_u8(0x42, 0x26, 0x14),
    ring_mid: rgb_u8(0x26, 0x16, 0x0d),
    ring_bottom: rgb_u8(0x2e, 0x1a, 0x0f),
    rim_top: rgb_u8(0xff, 0xd1, 0x9e),
    rim_bottom: rgb_u8(0xf5, 0x94, 0x47),
    divider: rgb_u8(0xff, 0xd6, 0xad),
    shadow: rgb_u8(0x03, 0x01, 0x00),
    capsule_top: rgb_u8(0x36, 0x21, 0x14),
    capsule_bottom: rgb_u8(0x21, 0x13, 0x0d),
    capsule_border: rgb_u8(0xff, 0xd1, 0xa8),
    text_primary: rgb_u8(0xff, 0xf7, 0xf0),
    text_capsule: rgb_u8(0xff, 0xf5, 0xeb),
    text_suggestion: rgb_u8(0xd7, 0xb9, 0xa4),
    text_shadow: rgb_u8(0x09, 0x04, 0x02),
    accent_files: rgb_u8(0xff, 0x9e, 0x47),
    accent_apps: rgb_u8(0xff, 0xc7, 0x5c),
    accent_windows: rgb_u8(0xff, 0x7a, 0x57),
    accent_wifi: rgb_u8(0x5c, 0xd6, 0xb3),
    accent_bluetooth: rgb_u8(0x6b, 0xa8, 0xff),
    accent_notifications: rgb_u8(0xb8, 0x9c, 0xff),
    accent_clipboard: rgb_u8(0xfa, 0xad, 0x8a),
    accent_custom: rgb_u8(0xff, 0xb8, 0x6b),
    accent_action: rgb_u8(0xfa, 0x8f, 0x5c),
};

impl Default for Palette {
    #[inline]
    fn default() -> Self {
        DEFAULT_PALETTE
    }
}

impl Palette {
    #[inline]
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
