//! Material-style wavy progress indicator, kept for compatibility with ReLib 2.0 and earlier.
//! New code should use [`crate::silk_progress`], which JAMeWi, JANODI, ReIsland and ReCircles do.
//!
//! The timing and easing of the indeterminate sweep animation were inspired by Material Components
//! for Android. This Rust and Cairo implementation was written independently.
//! See `LICENSES/README.md` for the acknowledgment.

use std::f64::consts::TAU;
use std::ops::Range;

use gtk::cairo::{self, Context, LineCap, LineJoin};

use crate::appearance::Rgb;
use crate::motion::{Spring, lerp, smoothstep};

const WAVE_CYCLES_PER_SECOND: f64 = 0.95;
const SWEEP_DURATION: f64 = 1.8;

// Disjoint sweep timing inspired by Material Components for Android (see LICENSES/README.md),
// in track order. Each pair is the tail and head of a wave.
const SWEEP_EDGES: [(SweepEdge, SweepEdge); 2] = [
    (
        SweepEdge::new(1.267, SWEEP_DURATION, 0.20, 0.80),
        SweepEdge::new(1.000, 1.567, 0.40, 1.00),
    ),
    (
        SweepEdge::new(0.333, 1.183, 0.00, 0.65),
        SweepEdge::new(0.000, 0.750, 0.10, 0.45),
    ),
];

#[derive(Clone, Copy)]
struct SweepEdge {
    start: f64,
    end: f64,
    x1: f64,
    x2: f64,
}

impl SweepEdge {
    const fn new(start: f64, end: f64, x1: f64, x2: f64) -> Self {
        Self { start, end, x1, x2 }
    }

    fn position(self, elapsed: f64) -> f64 {
        let time = ((elapsed - self.start) / (self.end - self.start)).clamp(0.0, 1.0);
        if time == 0.0 || time == 1.0 {
            return time;
        }

        // Solve the time coordinate of cubic-bezier(x1, 0, x2, 1), then sample its position.
        let (mut lower, mut upper) = (0.0, 1.0);
        for _ in 0..20 {
            let t = (lower + upper) * 0.5;
            let rest = 1.0 - t;
            let x = t * (3.0 * rest * (rest * self.x1 + t * self.x2) + t * t);
            if x < time {
                lower = t;
            } else {
                upper = t;
            }
        }
        smoothstep(0.0, 1.0, (lower + upper) * 0.5)
    }
}

/// Displayed progress and traveling-wave phase. The caller decides when the wave is visible
/// and whether to animate, and supplies frame times in seconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct SnakeMotion {
    progress: Option<Spring>,
    phase: f64,
}

impl SnakeMotion {
    pub fn progress(&self) -> Option<f64> {
        self.progress.map(|spring| spring.value.clamp(0.0, 1.0))
    }

    pub fn phase(&self) -> f64 {
        self.phase
    }

    /// Set a fraction from 0 to 1, or clear the fraction for an unknown total.
    pub fn retarget(&mut self, progress: Option<f64>, animate: bool) {
        let Some(goal) = progress.map(|value| value.clamp(0.0, 1.0)) else {
            self.progress = None;
            return;
        };
        match &mut self.progress {
            Some(spring) if animate => {
                // Follow small steady updates without lag and spring across larger jumps.
                if (goal - spring.value).abs() < 0.02 && spring.velocity.abs() < 0.02 {
                    spring.snap(goal);
                } else {
                    spring.goal = goal;
                }
            }
            _ => self.progress = Some(Spring::at(goal)),
        }
    }

    /// Advance the fill and, when requested, the wave. Returns whether another frame is needed.
    pub fn advance(&mut self, dt: f64, wave_running: bool) -> bool {
        let fill_moving = self
            .progress
            .as_mut()
            .is_some_and(|spring| spring.advance_critical(dt, 24.0));
        if wave_running && dt > 0.0 {
            self.phase = (self.phase + dt * TAU * WAVE_CYCLES_PER_SECOND).rem_euclid(TAU);
        }
        fill_moving || wave_running
    }
}

/// Animation clock for an indeterminate bar. The default pose is also suitable for
/// reduced motion. Pass this clock to [`SnakeBar::draw_indeterminate`].
#[derive(Clone, Copy, Debug)]
pub struct SnakeSweep {
    elapsed: f64,
}

impl Default for SnakeSweep {
    fn default() -> Self {
        // Start with the short wave visible near the middle, including when motion is disabled.
        Self { elapsed: 1.47 }
    }
}

impl SnakeSweep {
    /// Advance by seconds while visible and animations are allowed. Returns whether to keep ticking.
    pub fn advance(&mut self, dt: f64, running: bool) -> bool {
        if running && dt.is_finite() && dt > 0.0 {
            self.elapsed = (self.elapsed + dt).rem_euclid(SWEEP_DURATION);
        }
        running
    }

    fn segments(&self) -> impl Iterator<Item = Range<f64>> {
        SWEEP_EDGES.into_iter().filter_map(|(tail, head)| {
            let start = tail.position(self.elapsed);
            let end = head.position(self.elapsed);
            (end > start).then_some(start..end)
        })
    }

    fn wave_phase(&self) -> f64 {
        // Let the crests drift independently of the ends. Two wavelengths per loop keep
        // the phase continuous when the sweep restarts.
        2.0 * TAU * self.elapsed / SWEEP_DURATION
    }
}

/// Wave shape at a given size and activity level. It can be held fixed while scrubbing.
#[derive(Clone, Copy, Debug)]
pub struct SnakeWave {
    wavelength: f64,
    amplitude: f64,
}

impl SnakeWave {
    /// `expansion` blends the compact and expanded sizes. `activity` blends flat and wavy.
    pub fn new(expansion: f64, activity: f64, progress: Option<f64>, width: f64) -> Self {
        let wavelength = lerp(15.0, 20.0, expansion);
        let envelope = progress.map_or(1.0, |fraction| {
            smoothstep(0.0, 0.05, fraction)
                * smoothstep(1.0, 0.96, fraction)
                * smoothstep(2.0, wavelength * 0.70, width * fraction)
        });
        Self {
            wavelength,
            amplitude: lerp(2.2, 3.3, expansion) * activity * envelope,
        }
    }
}

/// Cairo drawing parameters in logical pixels. A missing fraction draws the full-width
/// wave used for an unknown total. Omit the bar entirely when there is no progress to show.
pub struct SnakeBar {
    pub x: f64,
    pub center_y: f64,
    pub width: f64,
    pub progress: Option<f64>,
    pub expansion: f64,
    pub wave: SnakeWave,
    pub phase: f64,
    pub accent: Rgb,
    pub track: Rgb,
    pub high_contrast: bool,
    pub opacity: f64,
}

impl SnakeBar {
    /// Draw the active wave, remaining track, and end stop dot.
    pub fn draw(&self, cr: &Context) -> Result<(), cairo::Error> {
        self.with_stroke(cr, |stroke_width| self.draw_parts(cr, stroke_width))
    }

    /// Draw short, traveling waves on a stationary track. The sweep supplies the motion
    /// and the bar's expansion supplies the wave size, independently of any fill fraction.
    pub fn draw_indeterminate(&self, cr: &Context, sweep: &SnakeSweep) -> Result<(), cairo::Error> {
        let bar = Self {
            wave: SnakeWave::new(self.expansion, 1.0, None, self.width),
            ..*self
        };
        bar.with_stroke(cr, |stroke_width| {
            let gap = lerp(4.5, 5.5, bar.expansion).min(bar.width * 0.05);
            let phase = sweep.wave_phase();
            let segments = sweep.segments();
            cr.new_path();
            let mut has_track = false;
            let mut track_start = 0.0;
            for segment in segments {
                let start = segment.start * bar.width;
                let end = segment.end * bar.width;
                let edge_alpha = smoothstep(0.0, stroke_width, end - start);
                let track_end = start - gap * edge_alpha;
                if track_end > track_start + 1.0 {
                    cr.move_to(bar.x + track_start, bar.center_y);
                    cr.line_to(bar.x + track_end, bar.center_y);
                    has_track = true;
                }
                track_start = end + gap * edge_alpha;
            }
            if bar.width > track_start + 1.0 {
                cr.move_to(bar.x + track_start, bar.center_y);
                cr.line_to(bar.x + bar.width, bar.center_y);
                has_track = true;
            }
            if has_track {
                let track_opacity = if bar.high_contrast { 0.46 } else { 0.24 };
                color(cr, bar.track, track_opacity * bar.opacity);
                cr.stroke()?;
            }
            for segment in sweep.segments() {
                let start = segment.start * bar.width;
                let end = segment.end * bar.width;
                let length = end - start;
                // Ease in the round cap and track gap as a wave enters or leaves the bar.
                let edge_alpha = smoothstep(0.0, stroke_width, length);
                let steps = ((length / 1.4).ceil() as usize).clamp(2, 260);
                bar.stroke_wave(cr, start..end, steps, phase, 1.0, edge_alpha)?;
            }
            Ok(())
        })
    }

    fn with_stroke(
        &self,
        cr: &Context,
        draw: impl FnOnce(f64) -> Result<(), cairo::Error>,
    ) -> Result<(), cairo::Error> {
        if self.width <= 2.0 || self.opacity <= 0.004 {
            return Ok(());
        }

        cr.save()?;
        cr.set_line_cap(LineCap::Round);
        cr.set_line_join(LineJoin::Round);
        let stroke_width = lerp(2.2, 3.0, self.expansion);
        cr.set_line_width(stroke_width);
        let result = draw(stroke_width);
        result.and(cr.restore())
    }

    fn draw_parts(&self, cr: &Context, stroke_width: f64) -> Result<(), cairo::Error> {
        let Some(progress) = self.progress else {
            let steps = ((self.width / 1.5).ceil() as usize).clamp(4, 260);
            return self.stroke_wave(cr, 0.0..self.width, steps, self.phase, 0.85, 0.90);
        };

        let fraction = progress.clamp(0.0, 1.0);
        let active_width = self.width * fraction;
        let gap = lerp(4.5, 5.5, self.expansion);
        let track_start = if active_width < 1.0 {
            0.0
        } else {
            active_width + gap
        };
        self.stroke_track(cr, track_start, self.width)?;
        if fraction < 0.97 && self.width > track_start + (stroke_width * 1.4).max(1.0) {
            cr.new_path();
            cr.arc(
                self.x + self.width,
                self.center_y,
                stroke_width * 0.52,
                0.0,
                TAU,
            );
            color(cr, self.accent, 0.78 * self.opacity);
            cr.fill()?;
        }

        if active_width >= 1.0 {
            let steps = ((active_width / 1.4).ceil() as usize).clamp(2, 260);
            self.stroke_wave(cr, 0.0..active_width, steps, self.phase, 1.0, 1.0)?;
        } else if fraction > 0.002 {
            cr.new_path();
            cr.arc(self.x, self.center_y, stroke_width * 0.5, 0.0, TAU);
            color(cr, self.accent, self.opacity);
            cr.fill()?;
        }
        Ok(())
    }

    fn stroke_track(&self, cr: &Context, start: f64, end: f64) -> Result<(), cairo::Error> {
        if end > start + 1.0 {
            cr.new_path();
            cr.move_to(self.x + start, self.center_y);
            cr.line_to(self.x + end, self.center_y);
            let track_opacity = if self.high_contrast { 0.46 } else { 0.24 };
            color(cr, self.track, track_opacity * self.opacity);
            cr.stroke()?;
        }
        Ok(())
    }

    fn stroke_wave(
        &self,
        cr: &Context,
        span: Range<f64>,
        steps: usize,
        phase: f64,
        amplitude_scale: f64,
        opacity_scale: f64,
    ) -> Result<(), cairo::Error> {
        if steps == 0 {
            return Ok(());
        }
        let amplitude = self.wave.amplitude * amplitude_scale;
        cr.new_path();
        if amplitude.abs() <= 1e-9 || !self.wave.wavelength.is_finite() || self.wave.wavelength == 0.0
        {
            cr.move_to(self.x + span.start, self.center_y);
            cr.line_to(self.x + span.end, self.center_y);
            color(cr, self.accent, self.opacity * opacity_scale);
            return cr.stroke();
        }
        let dx_step = (span.end - span.start) / (steps as f64);
        let inv_wl_tau = TAU / self.wave.wavelength;
        let theta0 = span.start * inv_wl_tau - phase;
        let dtheta = dx_step * inv_wl_tau;
        let (mut sin_t, mut cos_t) = theta0.sin_cos();
        let (sin_d, cos_d) = dtheta.sin_cos();
        cr.move_to(self.x + span.start, self.center_y + amplitude * sin_t);
        for step in 1..=steps {
            let next_sin = sin_t * cos_d + cos_t * sin_d;
            let next_cos = cos_t * cos_d - sin_t * sin_d;
            sin_t = next_sin;
            cos_t = next_cos;
            let dx = if step == steps {
                span.end
            } else {
                span.start + (step as f64) * dx_step
            };
            cr.line_to(self.x + dx, self.center_y + amplitude * sin_t);
        }
        color(cr, self.accent, self.opacity * opacity_scale);
        cr.stroke()
    }
}

fn color(cr: &Context, (r, g, b): Rgb, opacity: f64) {
    cr.set_source_rgba(r, g, b, opacity.clamp(0.0, 1.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indeterminate_waves_ease_stretch_and_contract_at_different_speeds() {
        let segment_at = |elapsed| SnakeSweep { elapsed }.segments().next().unwrap();
        let first = segment_at(0.04);
        let second = segment_at(0.08);
        assert_eq!(first.start, 0.0);
        assert_eq!(second.start, 0.0);
        assert!(second.end - first.end > first.end);

        let stretched = segment_at(0.44);
        let catching_up = segment_at(0.92);
        let short_wave = segment_at(1.47);
        assert!(stretched.end - stretched.start > 0.55);
        assert_eq!(catching_up.end, 1.0);
        assert!(catching_up.start > 0.80);
        assert!(short_wave.end - short_wave.start < stretched.end - stretched.start);

        let overlap: Vec<_> = SnakeSweep { elapsed: 1.10 }.segments().collect();
        assert_eq!(overlap.len(), 2);
        assert!(overlap[0].end < overlap[1].start);
    }

    #[test]
    fn indeterminate_waves_pause_and_wrap_only_at_the_ends() {
        let mut sweep = SnakeSweep::default();
        let resting = sweep.segments().next().unwrap();
        let phase = sweep.wave_phase();
        assert!(resting.start > 0.0 && resting.end < 1.0);
        assert!(!sweep.advance(0.5, false));
        assert_eq!(sweep.segments().next().unwrap(), resting);
        assert_eq!(sweep.wave_phase(), phase);

        let dt = 0.00001;
        sweep.elapsed = SWEEP_DURATION - dt;
        assert!(sweep.segments().next().unwrap().start > 0.999);
        let before_wrap = sweep.wave_phase().sin();
        assert!(sweep.advance(2.0 * dt, true));
        assert!(sweep.segments().next().unwrap().end < 0.001);
        assert!((sweep.wave_phase().sin() - before_wrap).abs() < 0.001);
    }

    #[test]
    fn fill_retargets_independently_of_wave_phase() {
        let mut motion = SnakeMotion::default();
        motion.retarget(Some(0.2), true);
        motion.retarget(Some(0.8), true);
        assert_eq!(motion.progress(), Some(0.2));

        assert!(motion.advance(0.05, false));
        let progress = motion.progress().unwrap();
        assert!(progress > 0.2 && progress < 0.8);
        assert_eq!(motion.phase(), 0.0);

        assert!(motion.advance(0.05, true));
        let phase = motion.phase();
        assert!(phase > 0.0);
        motion.retarget(Some(1.0), false);
        assert_eq!(motion.progress(), Some(1.0));
        assert!(!motion.advance(0.05, false));
        assert_eq!(motion.phase(), phase);
        motion.retarget(None, false);
        assert_eq!(motion.progress(), None);
    }

    #[test]
    fn stroke_wave_recurrence_matches_reference_sin_and_renders_cleanly() {
        let wavelength = 20.0;
        let phase = 1.234;
        let start = 12.5;
        let end = 387.75;
        let mut max_err = 0.0_f64;

        for steps in 2..=260 {
            let dx_step = (end - start) / (steps as f64);
            let inv_wl_tau = TAU / wavelength;
            let theta0 = start * inv_wl_tau - phase;
            let dtheta = dx_step * inv_wl_tau;
            let (mut sin_t, mut cos_t) = theta0.sin_cos();
            let (sin_d, cos_d) = dtheta.sin_cos();

            let ref0 = (start / wavelength * TAU - phase).sin();
            max_err = max_err.max((sin_t - ref0).abs());

            for step in 1..=steps {
                let next_sin = sin_t * cos_d + cos_t * sin_d;
                let next_cos = cos_t * cos_d - sin_t * sin_d;
                sin_t = next_sin;
                cos_t = next_cos;
                let dx = if step == steps {
                    end
                } else {
                    start + (step as f64) * dx_step
                };
                let ref_val = (dx / wavelength * TAU - phase).sin();
                max_err = max_err.max((sin_t - ref_val).abs());
            }
        }
        assert!(
            max_err < 1e-11,
            "wave recurrence drift too large: {max_err:e}"
        );

        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 420, 48).unwrap();
        let cr = cairo::Context::new(&surface).unwrap();
        let bar = SnakeBar {
            x: 10.0,
            center_y: 24.0,
            width: 400.0,
            progress: Some(0.65),
            expansion: 1.0,
            wave: SnakeWave::new(1.0, 1.0, Some(0.65), 400.0),
            phase: 0.7,
            accent: (0.95, 0.55, 0.25),
            track: (0.25, 0.20, 0.18),
            high_contrast: false,
            opacity: 1.0,
        };
        bar.draw(&cr).unwrap();
        let sweep = SnakeSweep::default();
        bar.draw_indeterminate(&cr, &sweep).unwrap();

        // Zero-amplitude flat fast path renders without error and sets pixels along center_y.
        let mut flat_surface =
            cairo::ImageSurface::create(cairo::Format::ARgb32, 200, 32).unwrap();
        let flat_cr = cairo::Context::new(&flat_surface).unwrap();
        let flat_bar = SnakeBar {
            x: 10.0,
            center_y: 16.0,
            width: 180.0,
            progress: Some(0.5),
            expansion: 0.0,
            wave: SnakeWave::new(0.0, 0.0, Some(0.5), 180.0),
            phase: 0.0,
            accent: (1.0, 1.0, 1.0),
            track: (0.2, 0.2, 0.2),
            high_contrast: false,
            opacity: 1.0,
        };
        flat_bar.draw(&flat_cr).unwrap();
        drop(cr);
        drop(flat_cr);
        let data = surface.data().unwrap();
        assert!(data.iter().any(|&b| b != 0));
        let flat_data = flat_surface.data().unwrap();
        assert!(flat_data.iter().any(|&b| b != 0));
    }
}
