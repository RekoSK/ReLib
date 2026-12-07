//! Material-style wavy progress indicator shared by the two islands.

use std::f64::consts::TAU;
use std::ops::Range;

use gtk::cairo::{self, Context, LineCap, LineJoin};

use crate::appearance::Rgb;
use crate::motion::{Spring, lerp, smoothstep};

const WAVE_CYCLES_PER_SECOND: f64 = 0.95;
const SWEEP_INTERVAL: f64 = 1.1;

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
#[derive(Clone, Copy, Debug, Default)]
pub struct SnakeSweep {
    elapsed: f64,
}

impl SnakeSweep {
    /// Advance by seconds while visible and animations are allowed. Returns whether to keep ticking.
    pub fn advance(&mut self, dt: f64, running: bool) -> bool {
        if running && dt.is_finite() && dt > 0.0 {
            self.elapsed = (self.elapsed + dt).rem_euclid(SWEEP_INTERVAL);
        }
        running
    }

    fn segments(&self) -> impl Iterator<Item = (f64, Range<f64>)> {
        let phase = self.elapsed / (2.0 * SWEEP_INTERVAL);
        [phase, phase + 0.5].into_iter().filter_map(|phase| {
            // Stagger the waves by half a trip. Each one wraps beyond the ends of the track.
            let center = lerp(-0.15, 1.15, phase);
            let half_length = lerp(0.06, 0.14, (phase * TAU * 0.5).sin().powi(2));
            let start = (center - half_length).max(0.0);
            let end = (center + half_length).min(1.0);
            (end > start).then_some((center, start..end))
        })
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
            let mut track_start = 0.0;
            for (center, segment) in sweep.segments() {
                let start = segment.start * bar.width;
                let end = segment.end * bar.width;
                let length = end - start;
                // Ease in the round cap and track gap as a wave enters or leaves the bar.
                let edge_alpha = smoothstep(0.0, stroke_width, length);
                bar.stroke_track(cr, track_start, start - gap * edge_alpha)?;
                let steps = ((length / 1.4).ceil() as usize).clamp(2, 260);
                let phase = center * bar.width / bar.wave.wavelength * TAU;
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
    fn indeterminate_waves_advance_pause_and_wrap_outside_the_track() {
        let mut sweep = SnakeSweep::default();
        let resting: Vec<_> = sweep.segments().collect();
        assert_eq!(resting.len(), 1);
        assert!(sweep.advance(SWEEP_INTERVAL * 0.25, true));
        let moving: Vec<_> = sweep.segments().collect();
        assert_eq!(moving.len(), 2);
        assert!(moving[1].0 > resting[0].0);
        assert!(moving[0].1.end < moving[1].1.start);
        assert!(!sweep.advance(0.5, false));
        assert_eq!(sweep.segments().collect::<Vec<_>>(), moving);

        sweep.advance(SWEEP_INTERVAL * 0.75 - 0.00001, true);
        let before_wrap: Vec<_> = sweep.segments().collect();
        sweep.advance(0.00002, true);
        let after_wrap: Vec<_> = sweep.segments().collect();
        assert_eq!(before_wrap.len(), 1);
        assert_eq!(after_wrap.len(), 1);
        assert!((before_wrap[0].0 - after_wrap[0].0).abs() < 0.0001);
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
