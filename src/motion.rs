//! Closed-form analytical spring physics and refresh-rate-independent interpolation
//! shared across JAMeWi, JANODI, ReIsland, and ReCircles.

#[inline]
pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

#[inline]
pub fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    if (edge1 - edge0).abs() <= f64::EPSILON {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Refresh-rate-independent exponential smoothing blend factor (`1 - e^(-rate * dt)`).
#[inline]
pub fn exp_blend(rate: f64, dt: f64) -> f64 {
    if dt <= 0.0 || rate <= 0.0 {
        return 0.0;
    }
    1.0 - (-rate * dt).exp()
}

/// Move `value` toward `goal` by `blend`, snapping when within `0.002`.
/// Returns `true` while still moving.
#[inline]
pub fn ease(value: &mut f64, goal: f64, blend: f64) -> bool {
    *value += (goal - *value) * blend;
    if (*value - goal).abs() < 0.002 {
        *value = goal;
        return false;
    }
    true
}

/// Move `value` toward `goal` with exponential decay rate `rate` over timestep `dt` (seconds).
/// Returns `true` while still moving.
#[inline]
pub fn ease_dt(value: &mut f64, goal: f64, rate: f64, dt: f64) -> bool {
    if *value == goal {
        return false;
    }
    ease(value, goal, exp_blend(rate, dt))
}

/// Spring frequency and damping ratio, for [`Spring::advance_damped`].
pub type SpringTuning = (f64, f64);

/// An island that grows, and its neighbours making room, all use `SPREAD`. When it shrinks they
/// all use `GATHER`. Sharing them keeps the gap between islands steady while they move.
pub const SPREAD: SpringTuning = (19.0, 0.74);
pub const GATHER: SpringTuning = (17.5, 0.90);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub value: f64,
    pub velocity: f64,
    pub goal: f64,
}

impl Default for Spring {
    fn default() -> Self {
        Self::at(0.0)
    }
}

impl Spring {
    #[inline]
    pub const fn at(value: f64) -> Self {
        Self {
            value,
            velocity: 0.0,
            goal: value,
        }
    }

    #[inline]
    pub fn is_settled(&self) -> bool {
        (self.value - self.goal).abs() < 0.0005 && self.velocity.abs() < 0.01
    }

    /// Update `goal`, or snap immediately when `animate` is `false`.
    /// Returns `true` if the spring still needs ticks to settle.
    #[inline]
    pub fn retarget(&mut self, goal: f64, animate: bool) -> bool {
        if !animate {
            self.snap(goal);
            return false;
        }
        self.goal = goal;
        !self.is_settled()
    }

    /// Advance a critically damped (`zeta = 1.0`) spring over `dt` seconds.
    /// Zero overshoot, velocity-preserving on mid-flight interruptions, refresh-rate independent.
    #[inline]
    pub fn advance_critical(&mut self, dt: f64, omega: f64) -> bool {
        self.advance_damped(dt, omega, 1.0)
    }

    /// Closed-form analytical spring step (`zeta = 1.0` critically damped, `0.0 < zeta < 1.0`
    /// underdamped), velocity-preserving across mid-flight interruptions and refresh-rate independent.
    #[inline]
    pub fn advance_damped(&mut self, dt: f64, omega: f64, zeta: f64) -> bool {
        let offset = self.value - self.goal;
        if offset == 0.0 && self.velocity == 0.0 {
            return false;
        }
        if dt <= 0.0 {
            return !self.is_settled();
        }
        let z = zeta.clamp(0.2, 1.0);
        if z >= 0.999 {
            let slope = self.velocity + omega * offset;
            let decay = (-omega * dt).exp();
            self.value = self.goal + decay * (offset + slope * dt);
            self.velocity = decay * (self.velocity - omega * slope * dt);
        } else {
            let wd = omega * (1.0 - z * z).sqrt();
            let decay = (-z * omega * dt).exp();
            let a = offset;
            let b = (self.velocity + z * omega * offset) / wd;
            let (sin_t, cos_t) = (wd * dt).sin_cos();
            self.value = self.goal + decay * (a * cos_t + b * sin_t);
            self.velocity =
                decay * ((b * wd - z * omega * a) * cos_t - (a * wd + z * omega * b) * sin_t);
        }
        if self.is_settled() {
            *self = Self::at(self.goal);
            return false;
        }
        true
    }

    /// Snap a spring measured in logical pixels once the rest of its travel is too small to see,
    /// so that an animation does not keep redrawing identical frames. Returns whether it moves.
    pub fn settle_pixels(&mut self) -> bool {
        if (self.value - self.goal).abs() < 0.04 && self.velocity.abs() < 1.5 {
            self.snap(self.goal);
            return false;
        }
        true
    }

    pub fn snap(&mut self, goal: f64) {
        *self = Self::at(goal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_spring_converges_monotonically_without_overshoot() {
        let mut spring = Spring::at(0.0);
        spring.goal = 1.0;
        let mut prev = spring.value;
        for _ in 0..120 {
            let moving = spring.advance_critical(1.0 / 60.0, 28.0);
            assert!(spring.value >= prev - 1e-9);
            assert!(spring.value <= 1.0 + 1e-9);
            prev = spring.value;
            if !moving {
                break;
            }
        }
        assert_eq!(spring.value, 1.0);
        assert_eq!(spring.velocity, 0.0);
        assert!(spring.is_settled());
    }

    #[test]
    fn underdamped_spring_overshoots_and_settles() {
        let mut spring = Spring::at(0.0);
        spring.goal = 1.0;
        let mut peak = 0.0_f64;
        for _ in 0..240 {
            let moving = spring.advance_damped(1.0 / 60.0, 22.0, 0.65);
            peak = peak.max(spring.value);
            if !moving {
                break;
            }
        }
        assert!(peak > 1.02, "expected underdamped overshoot, got peak {peak}");
        assert_eq!(spring.value, 1.0);
        assert!(spring.is_settled());
    }

    #[test]
    fn spring_step_is_refresh_rate_independent() {
        let mut one_step = Spring::at(0.0);
        one_step.goal = 100.0;
        one_step.advance_damped(0.1, 20.0, 0.75);

        let mut ten_steps = Spring::at(0.0);
        ten_steps.goal = 100.0;
        for _ in 0..10 {
            ten_steps.advance_damped(0.01, 20.0, 0.75);
        }

        assert!((one_step.value - ten_steps.value).abs() < 1e-9);
        assert!((one_step.velocity - ten_steps.velocity).abs() < 1e-9);
    }

    #[test]
    fn pixel_springs_rest_on_their_goal_soon_after_they_stop_moving_visibly() {
        let run = |settle: bool| {
            let mut spring = Spring { value: 80.0, velocity: 0.0, goal: 372.0 };
            for frame in 1..600 {
                let mut moving = spring.advance_damped(1.0 / 144.0, SPREAD.0, SPREAD.1);
                moving &= !settle || spring.settle_pixels();
                if !moving {
                    assert_eq!(spring.value, 372.0);
                    return frame;
                }
            }
            panic!("spring did not settle");
        };
        assert!(run(true) * 4 < run(false) * 3, "{} of {}", run(true), run(false));
    }

    #[test]
    fn interpolation_and_ease_helpers_work() {
        assert!((lerp(10.0, 20.0, 0.25) - 12.5).abs() < 1e-9);
        assert_eq!(smoothstep(0.0, 1.0, -0.5), 0.0);
        assert_eq!(smoothstep(0.0, 1.0, 0.5), 0.5);
        assert_eq!(smoothstep(0.0, 1.0, 1.5), 1.0);
        assert_eq!(smoothstep(1.0, 1.0, 0.5), 0.0);
        assert_eq!(smoothstep(1.0, 1.0, 1.0), 1.0);

        let mut v = 0.0;
        let mut steps = 0;
        while ease_dt(&mut v, 1.0, 20.0, 1.0 / 60.0) {
            steps += 1;
            assert!(steps < 200);
        }
        assert_eq!(v, 1.0);
    }
}
