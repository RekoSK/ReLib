//! Material-style wavy progress indicator shared by the two islands.

use std::f64::consts::TAU;
use std::ops::Range;

use gtk::cairo::{self, Context, LineCap, LineJoin};

use crate::appearance::Rgb;
use crate::motion::{Spring, lerp, smoothstep};

const WAVE_CYCLES_PER_SECOND: f64 = 0.95;
const SWEEP_DURATION: f64 = 1.8;

// Material's disjoint timing, in track order. Each pair is the tail and head of a wave.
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
            let mut track_start = 0.0;
            for segment in sweep.segments() {
                let start = segment.start * bar.width;
                let end = segment.end * bar.width;
                let length = end - start;
                // Ease in the round cap and track gap as a wave enters or leaves the bar.
                let edge_alpha = smoothstep(0.0, stroke_width, length);
                bar.stroke_track(cr, track_start, start - gap * edge_alpha)?;
                let steps = ((length / 1.4).ceil() as usize).clamp(2, 260);
                bar.stroke_wave(cr, start..end, steps, phase, 1.0, edge_alpha)?;
                track_start = end + gap * edge_alpha;
            }
            bar.stroke_track(cr, track_start, bar.width)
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
        let amplitude = self.wave.amplitude * amplitude_scale;
        let wave_y = |dx: f64| {
            let theta = dx / self.wave.wavelength * TAU - phase;
            self.center_y + amplitude * theta.sin()
        };
        cr.new_path();
        cr.move_to(self.x + span.start, wave_y(span.start));
        for step in 1..=steps {
            let dx = lerp(span.start, span.end, step as f64 / steps as f64);
            cr.line_to(self.x + dx, wave_y(dx));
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
}
