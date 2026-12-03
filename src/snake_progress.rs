//! Material-style wavy progress indicator shared by the two islands.

use std::f64::consts::TAU;

use gtk::cairo::{self, Context, LineCap, LineJoin};

use crate::appearance::Rgb;
use crate::motion::{Spring, lerp, smoothstep};

const WAVE_CYCLES_PER_SECOND: f64 = 0.95;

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
        if self.width <= 2.0 || self.opacity <= 0.004 {
            return Ok(());
        }

        cr.save()?;
        cr.set_line_cap(LineCap::Round);
        cr.set_line_join(LineJoin::Round);
        let stroke_width = lerp(2.2, 3.0, self.expansion);
        cr.set_line_width(stroke_width);
        let result = self.draw_parts(cr, stroke_width);
        result.and(cr.restore())
    }

    fn draw_parts(&self, cr: &Context, stroke_width: f64) -> Result<(), cairo::Error> {
        let Some(progress) = self.progress else {
            let steps = ((self.width / 1.5).ceil() as usize).clamp(4, 260);
            return self.stroke_wave(cr, self.width, steps, 0.85, 0.90);
        };

        let fraction = progress.clamp(0.0, 1.0);
        let active_width = self.width * fraction;
        let gap = lerp(4.5, 5.5, self.expansion);
        let track_start = if active_width < 1.0 {
            self.x
        } else {
            self.x + active_width + gap
        };
        let track_end = self.x + self.width;
        if track_end > track_start + 1.0 {
            cr.new_path();
            cr.move_to(track_start, self.center_y);
            cr.line_to(track_end, self.center_y);
            let track_opacity = if self.high_contrast { 0.46 } else { 0.24 };
            color(cr, self.track, track_opacity * self.opacity);
            cr.stroke()?;

            if fraction < 0.97 && track_end > track_start + stroke_width * 1.4 {
                cr.new_path();
                cr.arc(track_end, self.center_y, stroke_width * 0.52, 0.0, TAU);
                color(cr, self.accent, 0.78 * self.opacity);
                cr.fill()?;
            }
        }

        if active_width >= 1.0 {
            let steps = ((active_width / 1.4).ceil() as usize).clamp(2, 260);
            self.stroke_wave(cr, active_width, steps, 1.0, 1.0)?;
        } else if fraction > 0.002 {
            cr.new_path();
            cr.arc(self.x, self.center_y, stroke_width * 0.5, 0.0, TAU);
            color(cr, self.accent, self.opacity);
            cr.fill()?;
        }
        Ok(())
    }

    fn stroke_wave(
        &self,
        cr: &Context,
        width: f64,
        steps: usize,
        amplitude_scale: f64,
        opacity_scale: f64,
    ) -> Result<(), cairo::Error> {
        let amplitude = self.wave.amplitude * amplitude_scale;
        cr.new_path();
        cr.move_to(self.x, self.center_y + amplitude * (-self.phase).sin());
        for step in 1..=steps {
            let dx = width * (step as f64 / steps as f64);
            let theta = dx / self.wave.wavelength * TAU - self.phase;
            cr.line_to(self.x + dx, self.center_y + amplitude * theta.sin());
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
