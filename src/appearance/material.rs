use super::config::{AppearanceConfig, DEFAULT_TRANSLUCENCY};

/// Shared frosted/translucent glass material model driven by `reko.json`.
#[derive(Clone, Copy, Eq, PartialEq, Hash, Debug)]
pub struct Material {
    /// `0` = solid opaque, `100` = pure clear glass.
    pub translucency: u8,
    /// `true` when Wayland `ext_background_effect_v1` compositor blur is enabled and available.
    pub compositor_blur: bool,
    pub high_contrast: bool,
}

impl Material {
    pub fn new(
        translucency: u8,
        blur: bool,
        blur_available: bool,
        high_contrast: bool,
        solid: bool,
    ) -> Self {
        if solid || high_contrast || translucency == 0 {
            Self {
                translucency: 0,
                compositor_blur: false,
                high_contrast,
            }
        } else {
            Self {
                translucency: translucency.min(100),
                compositor_blur: blur && blur_available,
                high_contrast: false,
            }
        }
    }

    pub fn from_appearance(appearance: &AppearanceConfig, blur_available: bool) -> Self {
        Self::new(
            appearance.translucency,
            appearance.blur,
            blur_available,
            appearance.high_contrast,
            false,
        )
    }

    pub const fn frosted() -> Self {
        Self {
            translucency: DEFAULT_TRANSLUCENCY,
            compositor_blur: true,
            high_contrast: false,
        }
    }

    pub const fn translucent() -> Self {
        Self {
            translucency: DEFAULT_TRANSLUCENCY,
            compositor_blur: false,
            high_contrast: false,
        }
    }

    pub const fn solid() -> Self {
        Self {
            translucency: 0,
            compositor_blur: false,
            high_contrast: false,
        }
    }

    pub fn is_solid(self) -> bool {
        self.high_contrast || self.translucency == 0
    }

    pub fn uses_compositor_blur(self) -> bool {
        self.compositor_blur && !self.is_solid()
    }

    pub fn translucency_f(self) -> f64 {
        f64::from(self.translucency.min(100)) / 100.0
    }

    /// Continuous glass tint opacity: `1.0` at `0%` translucency (solid),
    /// exact classic `frosted` / `translucent` target alpha at `60%` translucency (`base = 0.40`),
    /// and `0.0` at `100%` translucency (pure clear glass).
    pub fn opacity(self, frosted: f64, translucent: f64) -> f64 {
        if self.is_solid() {
            return 1.0;
        }
        let target = if self.uses_compositor_blur() {
            frosted
        } else {
            translucent
        };
        let base = (1.0 - self.translucency_f()).clamp(0.0, 1.0);
        if base <= 0.40 {
            target * (base / 0.40)
        } else {
            target + (1.0 - target) * ((base - 0.40) / 0.60)
        }
    }

    /// Standard glass panel opacity used by Dynamic Island shells and expanded ReCircles boxes.
    pub fn panel_opacity(self) -> f64 {
        self.opacity(0.75, 0.88)
    }

    /// Compact pill glass opacity.
    pub fn pill_opacity(self) -> f64 {
        self.opacity(0.595 * 0.96, 0.70 * 0.96)
    }

    /// Continuous glass opacity for ReCircles ring and floating capsules.
    pub fn ring_opacity(self, weight: f64) -> f64 {
        let frosted = (0.595 * weight).clamp(0.0, 1.0);
        let translucent = (0.70 * weight).clamp(0.0, 1.0);
        self.opacity(frosted, translucent)
    }

    /// Interpolated glass opacity for panels morphing from ring (`morph_t = 0.0`)
    /// to box (`morph_t = 1.0`).
    #[inline]
    pub fn morphed_panel_opacity(self, morph_t: f64, ring_weight: f64, panel_weight: f64) -> f64 {
        let t = morph_t.clamp(0.0, 1.0);
        let ring_f = (0.595 * ring_weight).clamp(0.0, 1.0);
        let ring_tr = (0.70 * ring_weight).clamp(0.0, 1.0);
        let box_f = (0.75 * panel_weight).clamp(0.0, 1.0);
        let box_tr = (0.88 * panel_weight).clamp(0.0, 1.0);
        let frosted = ring_f + (box_f - ring_f) * t;
        let translucent = ring_tr + (box_tr - ring_tr) * t;
        self.opacity(frosted, translucent)
    }

    /// Recessed interactive controls keep a soft glass floor even at `100%` translucency.
    #[inline]
    pub fn control_opacity(self, floor: f64, ceiling: f64) -> f64 {
        if self.is_solid() {
            return ceiling;
        }
        let base = (1.0 - self.translucency_f()).clamp(0.0, 1.0);
        floor + (ceiling - floor) * base
    }

    /// Heavier material opacity for 3D side walls and help overlays.
    #[inline]
    pub fn heavy_opacity(self, floor: f64) -> f64 {
        if self.is_solid() {
            return 1.0;
        }
        let base = (1.0 - self.translucency_f()).clamp(0.0, 1.0);
        let s = base.sqrt();
        floor + (1.0 - floor) * (s * s.sqrt())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_compositor_blur_uses_full_frosted_tint() {
        let frosted = Material {
            translucency: 60,
            compositor_blur: true,
            high_contrast: false,
        };
        let translucent = Material {
            translucency: 60,
            compositor_blur: false,
            high_contrast: false,
        };
        assert!((frosted.opacity(0.75, 0.88) - 0.75).abs() < 1e-6);
        assert!((translucent.opacity(0.75, 0.88) - 0.88).abs() < 1e-6);
        assert!((frosted.panel_opacity() - 0.75).abs() < 1e-6);
        assert!((frosted.morphed_panel_opacity(1.0, 1.0, 1.0) - frosted.panel_opacity()).abs() < 1e-6);
        assert!((frosted.ring_opacity(1.0) - 0.595).abs() < 1e-6);
        assert!((translucent.ring_opacity(1.0) - 0.70).abs() < 1e-6);
    }

    #[test]
    fn opacity_spans_solid_and_clear_endpoints() {
        let solid = Material::solid();
        assert!(solid.is_solid());
        assert!(!solid.uses_compositor_blur());
        assert!((solid.panel_opacity() - 1.0).abs() < 1e-6);
        assert!((solid.control_opacity(0.2, 0.9) - 0.9).abs() < 1e-6);
        assert!((solid.heavy_opacity(0.4) - 1.0).abs() < 1e-6);

        let clear = Material::new(100, true, true, false, false);
        assert!(clear.uses_compositor_blur());
        assert!((clear.panel_opacity() - 0.0).abs() < 1e-6);
        assert!((clear.control_opacity(0.2, 0.9) - 0.2).abs() < 1e-6);
        assert!((clear.heavy_opacity(0.4) - 0.4).abs() < 1e-6);

        let hc = Material::new(70, true, true, true, false);
        assert!(hc.is_solid());
        assert!(!hc.uses_compositor_blur());
        assert!((hc.panel_opacity() - 1.0).abs() < 1e-6);
    }
}
