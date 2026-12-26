//! Silk progress bar: a flat rounded bar that opens into flowing translucent ribbons while active.
//!
//! At rest it is a plain fill on a track. Activity slims the fill to a bright thread and folds
//! ribbons around it that drift toward the front. Once there is nothing left to fill, they relax
//! into long, slow folds. While the total is unknown, a swell of silk travels along the track
//! and melts into the fill as soon as there is one. The ribbon hues follow the caller's accent,
//! and the folds scale with the height of the bar.
//!
//! The painter is meant to run on every display frame. Trigonometry is stepped along the bar
//! instead of evaluated per pixel, rows are plain `f32` loops the compiler can vectorize, and
//! the pixel buffer is reused. Redraw only [`SilkBar::bounds`] while nothing else moves.

use std::cell::RefCell;
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::ops::Range;

use gtk::cairo::{self, Context, Filter, Format, ImageSurface};

use crate::appearance::{Rgb, lerp_rgb};
use crate::motion::{Spring, lerp, smoothstep};

/// Height of a bar whose folds are drawn at full size. The lengths below are for this height.
const FULL_HEIGHT: f64 = 6.0;
/// How far the ribbons and the glow reach past the bar, in logical pixels.
const PAD_X: f64 = 5.0;
const PAD_Y: f64 = 9.0;
/// Half-thickness of the bright thread and of the track while the ribbons are open.
const THREAD: f64 = 1.3;
const RAIL: f64 = 1.05;
const SWING: f64 = 6.6;
/// Ribbon activity that no longer shows.
const HIDDEN: f64 = 0.002;
/// Distance from a fold's edge, in logical pixels, past which it no longer adds light.
const FADE: f64 = 1.2;

struct Ribbon {
    length: f64,
    pace: f64,
    height: f64,
    twist: f64,
    phase: f64,
    hue: f64,
    light: f64,
    alpha: f64,
}

const RIBBONS: [Ribbon; 4] = [
    Ribbon {
        length: 58.0,
        pace: 1.9,
        height: 1.00,
        twist: 1.15,
        phase: 0.0,
        hue: -26.0,
        light: 0.98,
        alpha: 0.80,
    },
    Ribbon {
        length: 43.0,
        pace: 2.5,
        height: 0.84,
        twist: 1.45,
        phase: 2.1,
        hue: 20.0,
        light: 1.06,
        alpha: 0.74,
    },
    Ribbon {
        length: 33.0,
        pace: 1.4,
        height: 0.66,
        twist: 1.75,
        phase: 4.0,
        hue: -52.0,
        light: 1.06,
        alpha: 0.58,
    },
    Ribbon {
        length: 49.0,
        pace: 3.1,
        height: 0.58,
        twist: 0.95,
        phase: 1.2,
        hue: 4.0,
        light: 1.20,
        alpha: 0.76,
    },
];

/// What the ribbons do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SilkFlow {
    /// No ribbons, only the flat bar. Use it for reduced motion too.
    #[default]
    Flat,
    /// Ribbons run toward the front while something fills up.
    Running,
    /// Long, slow folds along the whole bar, for a wait that is complete but still connected.
    Drifting,
}

impl SilkFlow {
    /// Ribbons for something in progress. Reduced motion gets the plain bar, and so does high
    /// contrast once the total is known. Until then the motion is all there is to see.
    pub fn in_progress(progress: Option<f64>, animate: bool, high_contrast: bool) -> Self {
        if animate && !(high_contrast && progress.is_some()) {
            Self::Running
        } else {
            Self::Flat
        }
    }
}

/// Seconds a swell takes along the track. Two of them share it, half that time apart.
const SWELL_TIME: f64 = 2.7;

/// Displayed fill, ribbon activity and drift. The caller supplies frame times in seconds and
/// advances it only while the bar is visible.
#[derive(Clone, Copy, Debug)]
pub struct SilkMotion {
    progress: Option<Spring>,
    activity: Spring,
    surge: Spring,
    /// 0 while running, 1 once drifting.
    calm: Spring,
    /// 0 with a known total, 1 while a swell stands in for the fill.
    roam: Spring,
    flow: f64,
    /// Position of the first swell on its way, from 0 to 1.
    swell: f64,
}

impl Default for SilkMotion {
    fn default() -> Self {
        Self {
            progress: None,
            activity: Spring::default(),
            surge: Spring::default(),
            calm: Spring::default(),
            roam: Spring::default(),
            flow: 0.0,
            // One swell in the middle, which is also what a bar without motion shows.
            swell: 0.5,
        }
    }
}

impl SilkMotion {
    /// A flat bar at rest at a fraction from 0 to 1.
    pub fn at(progress: f64) -> Self {
        Self {
            progress: Some(Spring::at(progress.clamp(0.0, 1.0))),
            ..Self::default()
        }
    }

    /// This motion with another fill, for a bar that is being dragged or one that jumps to a new
    /// item. The ribbons carry on as they are.
    pub fn showing(self, progress: f64) -> Self {
        Self {
            progress: Some(Spring::at(progress.clamp(0.0, 1.0))),
            roam: Spring::default(),
            ..self
        }
    }

    /// Set a fraction from 0 to 1, or `None` while the total is unknown, and what the ribbons do.
    /// Without `animate` both apply at once.
    pub fn retarget(
        &mut self,
        progress: impl Into<Option<f64>>,
        flow: SilkFlow,
        animate: bool,
    ) {
        let goal = progress.into().map(|value| value.clamp(0.0, 1.0));
        let roam = f64::from(goal.is_none());
        // Nothing was shown yet, so there is nothing to blend from.
        let fresh = self.progress.is_none() && self.roam.goal == 0.0;
        let hidden = self.roam.value >= 1.0 - HIDDEN;
        if animate && !fresh {
            self.roam.goal = roam;
        } else {
            self.roam.snap(roam);
        }
        if let Some(goal) = goal {
            match &mut self.progress {
                Some(spring) if animate && !hidden => spring.goal = goal,
                _ => self.progress = Some(Spring::at(goal)),
            }
        }
        let was_open = self.activity.goal > 0.0;
        let open = flow != SilkFlow::Flat;
        let calm = f64::from(flow == SilkFlow::Drifting);
        if !animate {
            self.activity.snap(f64::from(open));
            self.surge.snap(0.0);
            self.calm.snap(calm);
            return;
        }
        self.activity.goal = f64::from(open);
        if !open {
            // Fold away at the current pace.
            return;
        }
        // One fuller breath as the ribbons open, and a softer one as they settle into drifting.
        if !was_open {
            self.surge.velocity += if calm > 0.0 { 4.0 } else { 5.5 };
        } else if calm > self.calm.goal {
            self.surge.velocity += 4.0;
        }
        if self.activity.value <= HIDDEN {
            self.calm.snap(calm);
        }
        self.calm.goal = calm;
    }

    /// The displayed fraction, or `None` while the total is unknown.
    pub fn progress(&self) -> Option<f64> {
        self.fill().filter(|_| self.roam.goal == 0.0)
    }

    fn fill(&self) -> Option<f64> {
        self.progress.map(|spring| spring.value.clamp(0.0, 1.0))
    }

    /// Whether the bar needs frames while it is visible.
    pub fn is_animating(&self) -> bool {
        self.activity.goal > 0.0
            || !self.activity.is_settled()
            || !self.roam.is_settled()
            || self.progress.is_some_and(|spring| !spring.is_settled())
    }

    /// Advance by seconds. Returns whether another frame is needed.
    pub fn advance(&mut self, dt: f64) -> bool {
        if let Some(spring) = &mut self.progress {
            spring.advance_critical(dt, 9.5);
        }
        let opening = self.activity.goal > self.activity.value;
        self.activity
            .advance_critical(dt, if opening { 6.5 } else { 9.0 });
        self.surge.advance_critical(dt, 3.6);
        self.calm.advance_critical(dt, 3.4);
        self.roam.advance_critical(dt, 7.0);
        if self.activity.value > 0.0 && dt > 0.0 {
            let pace = lerp(1.0, 0.42, self.calm.value);
            self.flow += dt * (pace + 0.9 * self.surge.value);
            if self.roam.value > 0.0 {
                self.swell = (self.swell + dt * pace / SWELL_TIME).fract();
            }
        }
        self.is_animating()
    }
}

/// Cairo drawing parameters in logical pixels.
#[derive(Clone, Copy, Debug)]
pub struct SilkBar {
    pub x: f64,
    pub center_y: f64,
    pub width: f64,
    /// Height of the flat bar at rest. The folds scale with it and are full size at 6 pixels,
    /// where they reach 9 pixels above and below the middle.
    pub height: f64,
    pub accent: Rgb,
    pub accent_opacity: f64,
    pub track: Rgb,
    pub track_opacity: f64,
    pub opacity: f64,
}

impl SilkBar {
    /// Everything this bar can paint, as x, y, width and height.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        let reach = self.reach().max(self.height * 0.5);
        (
            self.x - PAD_X,
            self.center_y - reach,
            self.width + 2.0 * PAD_X,
            2.0 * reach,
        )
    }

    fn size(&self) -> f64 {
        self.height / FULL_HEIGHT
    }

    fn reach(&self) -> f64 {
        PAD_Y * self.size()
    }

    pub fn draw(&self, cr: &Context, motion: &SilkMotion) -> Result<(), cairo::Error> {
        if self.width <= 2.0 || self.opacity <= 0.004 {
            return Ok(());
        }
        let progress = motion.fill().unwrap_or(0.0);
        let fill = if progress > 0.0 {
            (self.width * progress).max(self.height)
        } else {
            0.0
        };
        let activity = motion.activity.value.clamp(0.0, 1.0);
        if activity > HIDDEN || motion.roam.value > HIDDEN {
            return SCRATCH.with(|scratch| match scratch.try_borrow_mut() {
                Ok(mut scratch) => self.draw_open(cr, motion, fill, activity, &mut scratch),
                Err(_) => self.draw_open(cr, motion, fill, activity, &mut Scratch::default()),
            });
        }
        self.draw_flat(cr, self.width, self.track, self.track_opacity)?;
        if fill > 0.5 {
            self.draw_flat(cr, fill, self.accent, self.accent_opacity)?;
        }
        Ok(())
    }

    fn draw_flat(
        &self,
        cr: &Context,
        width: f64,
        (r, g, b): Rgb,
        opacity: f64,
    ) -> Result<(), cairo::Error> {
        let radius = (self.height * 0.5).min(width * 0.5);
        cr.new_path();
        cr.arc(
            self.x + radius,
            self.center_y,
            radius,
            FRAC_PI_2,
            PI + FRAC_PI_2,
        );
        cr.arc(
            self.x + width - radius,
            self.center_y,
            radius,
            -FRAC_PI_2,
            FRAC_PI_2,
        );
        cr.close_path();
        cr.set_source_rgba(r, g, b, (opacity * self.opacity).clamp(0.0, 1.0));
        cr.fill()
    }

    fn draw_open(
        &self,
        cr: &Context,
        motion: &SilkMotion,
        tip: f64,
        activity: f64,
        scratch: &mut Scratch,
    ) -> Result<(), cairo::Error> {
        // Sample once per device pixel, aligned to the pixel grid.
        let matrix = cr.matrix();
        let (device, _) = cr.target().device_scale();
        let scale = matrix.xx() * device;
        if !scale.is_finite() || scale <= 0.0 {
            return Ok(());
        }
        let left = (matrix.x0() + (self.x - PAD_X) * matrix.xx()) * device;
        let reach = self.reach();
        let top = (matrix.y0() + (self.center_y - reach) * matrix.yy()) * device;
        let (origin_x, origin_y) = (left.floor(), top.floor());
        let cols = ((self.width + 2.0 * PAD_X) * scale).ceil() as usize + 1;
        let rows = (2.0 * reach * scale).ceil() as usize + 1;
        let grid = Grid {
            x: (origin_x + 0.5 - left) / scale - PAD_X,
            y: (origin_y + 0.5 - top) / scale - reach,
            scale,
            cols,
            rows,
        };

        // A target that records drawing may still hold last frame's buffer. Leave it that one.
        let reusable = scratch.surface.take().and_then(|mut s| {
            let fits = s.width() == cols as i32 && s.height() == rows as i32;
            (fits && s.data().is_ok()).then_some(s)
        });
        let mut surface = match reusable {
            Some(surface) => surface,
            None => ImageSurface::create(Format::ARgb32, cols as i32, rows as i32)?,
        };
        let stride = surface.stride() as usize;
        {
            let mut pixels = surface
                .data()
                .map_err(|_| cairo::Error::SurfaceTypeMismatch)?;
            self.shade(motion, tip, activity, grid, scratch, &mut pixels, stride);
        }

        surface.set_device_scale(device, device);
        cr.save()?;
        cr.identity_matrix();
        cr.set_source_surface(&surface, origin_x / device, origin_y / device)?;
        cr.source().set_filter(Filter::Nearest);
        let painted = if self.opacity >= 0.999 {
            cr.paint()
        } else {
            cr.paint_with_alpha(self.opacity)
        };
        // Restoring releases the source, so the buffer can be written again next frame.
        let result = painted.and(cr.restore());
        surface.set_device_scale(1.0, 1.0);
        scratch.surface = Some(surface);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn shade(
        &self,
        motion: &SilkMotion,
        tip: f64,
        activity: f64,
        grid: Grid,
        scratch: &mut Scratch,
        pixels: &mut [u8],
        stride: usize,
    ) {
        let Grid {
            scale, cols, rows, ..
        } = grid;
        let rest = self.height * 0.5;
        let size = self.size();
        // Lines and folds of a smaller bar shrink less than its height, so they stay legible.
        let fine = lerp(1.0, size, 0.5);
        let calm = motion.calm.value.clamp(0.0, 1.0);
        let roam = motion.roam.value.clamp(0.0, 1.0);
        let roaming = roam > HIDDEN;
        let thread = lerp(rest, THREAD * fine, activity) + 0.55 * fine * calm * activity;
        let rail = lerp(rest, RAIL * fine, activity);
        let rail_opacity = self.track_opacity * lerp(1.0, 1.9, activity);
        let thread_opacity = lerp(self.accent_opacity, 1.0, activity);
        // A slow breath keeps a long wait from looking mechanical.
        let breath = 0.90 + 0.10 * (motion.flow * 0.85).sin();
        let energy = activity * (breath + 0.42 * motion.surge.value) * (1.0 - 0.18 * calm);
        // A short fill only has room for small folds.
        let room = lerp(0.30, 1.0, smoothstep(8.0, 60.0, tip));
        let enter = (tip * 0.42).clamp(0.1, 18.0);
        let leave = (tip * 0.46).clamp(0.1, lerp(24.0, 20.0, calm));
        // Drifting has no front, so the light that marks one fades out.
        let front = activity * (1.0 - calm) * (1.0 - roam);
        let stretch = (1.0 + 0.85 * calm) * fine;
        let glow_size = 2.7 * size;
        let swells = Swells::new(motion.swell, self.width);
        let hot = shift(self.accent, 12.0, 1.26);
        let filled = tip > 0.5;

        scratch.resize(cols);
        let Scratch {
            ribbons,
            halo,
            rail: rail_ends,
            thread: thread_ends,
            glow,
            thread_rgb,
            whole: whole_ends,
            lit,
            light,
            ..
        } = scratch;
        let mut waves = RIBBONS
            .each_ref()
            .map(|r| Wave::new(r, stretch, motion.flow, grid.x, 1.0 / scale));
        for ribbon in ribbons.iter_mut() {
            ribbon.reach = (f32::MAX, f32::MIN);
            ribbon.span = 0..0;
        }
        for c in 0..cols {
            let x = grid.x + c as f64 / scale;
            rail_ends[c] = cap_offset(x, self.width, rail);
            thread_ends[c] = cap_offset(x, tip, thread);
            let from_tip = (x - tip + thread) / glow_size;
            glow[c] = if filled && from_tip.abs() < 3.5 {
                (0.50 * front * (-from_tip * from_tip).exp()) as f32
            } else {
                0.0
            };
            let heat = 0.70 * front * smoothstep(-46.0, 0.0, x - tip);
            let (r, g, b) = lerp_rgb(self.accent, hot, heat);
            for (lane, v) in thread_rgb.iter_mut().zip([r, g, b]) {
                lane[c] = v as f32;
            }

            let mut envelope = room * smoothstep(0.0, enter, x) * smoothstep(0.0, leave, tip - x);
            if roaming {
                let swell = swells.at(x);
                envelope = lerp(envelope, swell, roam);
                whole_ends[c] = cap_offset(x, self.width, thread);
                lit[c] = (thread_opacity * roam * (swell * 1.6).min(1.0)) as f32;
            }
            halo[c] = (0.18 * envelope * energy) as f32;
            let shown = (envelope * 3.0).min(1.0) * (energy * 3.0).min(1.0);
            let swing = SWING * size * envelope * energy;
            for ((ribbon, wave), spec) in ribbons.iter_mut().zip(&mut waves).zip(&RIBBONS) {
                let (one, two, face) = wave.step();
                let (one, two) = (
                    (swing * spec.height * one) as f32,
                    (swing * spec.height * 0.92 * two) as f32,
                );
                ribbon.edge[c] = one;
                ribbon.low[c] = one.min(two);
                ribbon.high[c] = one.max(two);
                ribbon.body[c] = (lerp(0.46, 1.0, face) * spec.alpha * shown) as f32;
                ribbon.shine[c] = (0.46 * shown * face) as f32;
                if shown > 0.0 {
                    ribbon.reach.0 = ribbon.reach.0.min(ribbon.low[c]);
                    ribbon.reach.1 = ribbon.reach.1.max(ribbon.high[c]);
                    if ribbon.span.is_empty() {
                        ribbon.span.start = c;
                    }
                    ribbon.span.end = c + 1;
                }
            }
        }

        let tints = RIBBONS.each_ref().map(|r| {
            let body = shift(self.accent, r.hue, r.light);
            (rgb32(body), rgb32(lerp_rgb(body, (1.0, 1.0, 1.0), 0.55)))
        });
        let row = RowStyle {
            scale: scale as f32,
            rail: rail as f32,
            rail_colour: rgb32(self.track),
            rail_opacity: rail_opacity as f32,
            thread: thread as f32,
            thread_opacity: if filled {
                (thread_opacity * (1.0 - roam)) as f32
            } else {
                0.0
            },
            halo_height: (4.4 * size) as f32,
            glow_height: glow_size as f32,
            halo_colour: tints[0].0,
            glow_colour: rgb32(self.accent),
        };
        for r in 0..rows {
            let y = (grid.y + r as f64 / scale) as f32;
            let [red, green, blue, alpha] = &mut *light;
            row.base(
                y,
                [halo, rail_ends, thread_ends, glow],
                thread_rgb.each_ref().map(|lane| lane.as_slice()),
                red,
                green,
                blue,
                alpha,
            );
            if roaming {
                row.whole_thread(
                    y,
                    [whole_ends, lit],
                    thread_rgb.each_ref().map(|lane| lane.as_slice()),
                    red,
                    green,
                    blue,
                    alpha,
                );
            }
            for (ribbon, &(body, shine)) in ribbons.iter().zip(&tints) {
                let fade = FADE as f32;
                if y > ribbon.reach.0 - fade && y < ribbon.reach.1 + fade {
                    ribbon.add(y, body, shine, light);
                }
            }
            let [red, green, blue, alpha] = &*light;
            let line = &mut pixels[r * stride..r * stride + cols * 4];
            pack(red, green, blue, alpha, line);
        }
    }
}

/// Two swells of silk on their way along the track, which stand in for an unknown fill.
struct Swells {
    /// Middle and half of the length of each one.
    spans: [(f64, f64); 2],
    width: f64,
}

impl Swells {
    fn new(position: f64, width: f64) -> Self {
        let span = |at: f64| {
            // They set off and arrive gently, and stretch on the way.
            let middle = lerp(-0.32, 1.32, lerp(at, smoothstep(0.0, 1.0, at), 0.55));
            let half = lerp(0.20, 0.34, (PI * at).sin());
            (middle * width, (half * width).max(8.0))
        };
        Self {
            spans: [span(position), span((position + 0.5).fract())],
            width,
        }
    }

    /// How far the silk is open at a distance from the start of the bar.
    fn at(&self, x: f64) -> f64 {
        let open = |(middle, half): (f64, f64)| smoothstep(half, 0.0, (x - middle).abs());
        let taper = (self.width * 0.2).min(16.0);
        (open(self.spans[0]) + open(self.spans[1])).min(1.0)
            * smoothstep(0.0, taper, x)
            * smoothstep(0.0, taper, self.width - x)
    }
}

/// Device pixels in logical coordinates relative to the bar's start and middle.
#[derive(Clone, Copy)]
struct Grid {
    x: f64,
    y: f64,
    scale: f64,
    cols: usize,
    rows: usize,
}

/// Two edges of a ribbon and how much it faces the viewer, stepped one column at a time by
/// rotating unit vectors instead of calling `sin` for every column.
struct Wave {
    main: Turn,
    bend: Turn,
    twist: (f64, f64),
    half: (f64, f64),
}

struct Turn {
    at: (f64, f64),
    by: (f64, f64),
}

impl Turn {
    fn new(angle: f64, step: f64) -> Self {
        Self {
            at: angle.sin_cos(),
            by: step.sin_cos(),
        }
    }

    #[inline]
    fn next(&mut self) -> (f64, f64) {
        let now = self.at;
        self.at = turned(now, self.by);
        now
    }
}

/// Sine and cosine of the sum of two angles.
#[inline]
fn turned((s, c): (f64, f64), (ds, dc): (f64, f64)) -> (f64, f64) {
    (s * dc + c * ds, c * dc - s * ds)
}

impl Wave {
    fn new(ribbon: &Ribbon, stretch: f64, flow: f64, x: f64, dx: f64) -> Self {
        let length = ribbon.length * stretch;
        let angle = x / length * TAU - flow * ribbon.pace + ribbon.phase;
        let step = dx / length * TAU;
        Self {
            main: Turn::new(angle, step),
            bend: Turn::new(angle * 0.53 + flow * 0.7, step * 0.53),
            twist: ribbon.twist.sin_cos(),
            half: (ribbon.twist * 0.5).sin_cos(),
        }
    }

    #[inline]
    fn step(&mut self) -> (f64, f64, f64) {
        // The bend is at most 0.24 radians, where these series are exact to 1e-6.
        let bend = 0.24 * self.bend.next().0;
        let b2 = bend * bend;
        let bend = (bend * (1.0 - b2 / 6.0), 1.0 - b2 * 0.5 + b2 * b2 / 24.0);
        let angle = turned(self.main.next(), bend);
        (
            angle.0,
            turned(angle, self.twist).0,
            0.5 + 0.5 * turned(angle, self.half).1,
        )
    }
}

#[derive(Default)]
struct RibbonLanes {
    edge: Vec<f32>,
    low: Vec<f32>,
    high: Vec<f32>,
    body: Vec<f32>,
    shine: Vec<f32>,
    /// Rows and columns this ribbon touches in the current frame.
    reach: (f32, f32),
    span: Range<usize>,
}

impl RibbonLanes {
    /// Screen this ribbon onto a row. `light` holds what each channel still lets through, so
    /// screening is a single multiplication.
    fn add(&self, y: f32, body: [f32; 4], shine: [f32; 4], light: &mut [Vec<f32>; 4]) {
        let span = self.span.clone();
        let lanes = [&self.edge, &self.low, &self.high, &self.body, &self.shine];
        let [r, g, b, a] = light;
        screen_ribbon(
            y,
            body,
            shine,
            lanes.map(|lane| &lane[span.clone()]),
            &mut r[span.clone()],
            &mut g[span.clone()],
            &mut b[span.clone()],
            &mut a[span.clone()],
        );
    }
}

// The row loops take every lane as its own argument. That tells the compiler they do not
// overlap, which is what lets it vectorize them.

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn screen_ribbon(
    y: f32,
    body: [f32; 4],
    shine: [f32; 4],
    [edge, low, high, bodies, shines]: [&[f32]; 5],
    r: &mut [f32],
    g: &mut [f32],
    b: &mut [f32],
    a: &mut [f32],
) {
    let n = r.len();
    let (g, b, a) = (&mut g[..n], &mut b[..n], &mut a[..n]);
    let (edge, low, high) = (&edge[..n], &low[..n], &high[..n]);
    let (bodies, shines) = (&bodies[..n], &shines[..n]);
    for c in 0..n {
        let into = unit(y - low[c] + 0.5) * unit(high[c] + 0.5 - y);
        let fold = into * bodies[c];
        let d = (y - edge[c]) * 2.5;
        let gleam = falloff(d * d) * shines[c];
        r[c] *= (1.0 - body[0] * fold) * (1.0 - shine[0] * gleam);
        g[c] *= (1.0 - body[1] * fold) * (1.0 - shine[1] * gleam);
        b[c] *= (1.0 - body[2] * fold) * (1.0 - shine[2] * gleam);
        a[c] *= (1.0 - fold) * (1.0 - gleam);
    }
}

struct RowStyle {
    scale: f32,
    rail: f32,
    rail_colour: [f32; 4],
    rail_opacity: f32,
    thread: f32,
    thread_opacity: f32,
    halo_height: f32,
    glow_height: f32,
    halo_colour: [f32; 4],
    glow_colour: [f32; 4],
}

impl RowStyle {
    /// Track, soft light, bright thread and the glow at its tip.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn base(
        &self,
        y: f32,
        [halo, rail_ends, thread_ends, glow]: [&[f32]; 4],
        [tr, tg, tb]: [&[f32]; 3],
        r: &mut [f32],
        g: &mut [f32],
        b: &mut [f32],
        a: &mut [f32],
    ) {
        let y2 = y * y;
        let halo_row = (-y2 / (self.halo_height * self.halo_height)).exp();
        let glow_row = (-y2 / (self.glow_height * self.glow_height)).exp();
        let (rc, hc, gc) = (self.rail_colour, self.halo_colour, self.glow_colour);
        let n = r.len();
        let (g, b, a) = (&mut g[..n], &mut b[..n], &mut a[..n]);
        let (halo, glow) = (&halo[..n], &glow[..n]);
        let (rail_ends, thread_ends) = (&rail_ends[..n], &thread_ends[..n]);
        let (tr, tg, tb) = (&tr[..n], &tg[..n], &tb[..n]);
        for c in 0..n {
            let rail = self.rail_opacity * self.cover(rail_ends[c], y2, self.rail);
            let soft = halo[c] * halo_row;
            let thread = self.thread_opacity * self.cover(thread_ends[c], y2, self.thread);
            let ball = glow[c] * glow_row;
            let channel = |rail_c: f32, halo_c: f32, thread_c: f32, glow_c: f32| {
                let under = rail_c * rail * (1.0 - soft) + halo_c * soft;
                let under = under * (1.0 - thread) + thread_c * thread;
                (1.0 - under) * (1.0 - glow_c * ball)
            };
            r[c] = channel(rc[0], hc[0], tr[c], gc[0]);
            g[c] = channel(rc[1], hc[1], tg[c], gc[1]);
            b[c] = channel(rc[2], hc[2], tb[c], gc[2]);
            a[c] = channel(1.0, 1.0, 1.0, 1.0);
        }
    }

    /// The thread along the whole bar, lit only where a swell passes.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn whole_thread(
        &self,
        y: f32,
        [ends, lit]: [&[f32]; 2],
        [tr, tg, tb]: [&[f32]; 3],
        r: &mut [f32],
        g: &mut [f32],
        b: &mut [f32],
        a: &mut [f32],
    ) {
        if y.abs() > self.thread + 1.0 {
            return;
        }
        let y2 = y * y;
        let n = r.len();
        let (g, b, a) = (&mut g[..n], &mut b[..n], &mut a[..n]);
        let (ends, lit) = (&ends[..n], &lit[..n]);
        let (tr, tg, tb) = (&tr[..n], &tg[..n], &tb[..n]);
        for c in 0..n {
            let thread = lit[c] * self.cover(ends[c], y2, self.thread);
            // The lanes hold what each channel lets through, so cover them from below.
            let over = |under: f32, colour: f32| {
                1.0 - ((1.0 - under) * (1.0 - thread) + colour * thread)
            };
            r[c] = over(r[c], tr[c]);
            g[c] = over(g[c], tg[c]);
            b[c] = over(b[c], tb[c]);
            a[c] = over(a[c], 1.0);
        }
    }

    #[inline]
    fn cover(&self, dx2: f32, y2: f32, radius: f32) -> f32 {
        clamp01(0.5 - ((dx2 + y2).sqrt() - radius) * self.scale)
    }
}

/// Buffers kept between frames, one lane per column.
#[derive(Default)]
struct Scratch {
    surface: Option<ImageSurface>,
    ribbons: [RibbonLanes; 4],
    halo: Vec<f32>,
    rail: Vec<f32>,
    thread: Vec<f32>,
    glow: Vec<f32>,
    thread_rgb: [Vec<f32>; 3],
    /// The thread of an unknown total: ends and brightness.
    whole: Vec<f32>,
    lit: Vec<f32>,
    light: [Vec<f32>; 4],
}

impl Scratch {
    fn resize(&mut self, cols: usize) {
        let ribbons = self.ribbons.iter_mut().flat_map(|r| {
            [
                &mut r.edge,
                &mut r.low,
                &mut r.high,
                &mut r.body,
                &mut r.shine,
            ]
        });
        let base = [
            &mut self.halo,
            &mut self.rail,
            &mut self.thread,
            &mut self.glow,
            &mut self.whole,
            &mut self.lit,
        ];
        let colours = self.thread_rgb.iter_mut().chain(&mut self.light);
        for lane in ribbons.chain(base).chain(colours) {
            lane.resize(cols, 0.0);
        }
    }
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::default();
}

#[inline]
fn clamp01(v: f32) -> f32 {
    v.max(0.0).min(1.0)
}

/// Smoothstep over the unit interval.
#[inline]
fn unit(v: f32) -> f32 {
    let t = clamp01(v);
    t * t * (3.0 - 2.0 * t)
}

/// Close to `exp(-t)` for the soft edges: `(1 - t/16)^16`, which needs no division.
#[inline]
fn falloff(t: f32) -> f32 {
    let e = (1.0 - t * (1.0 / 16.0)).max(0.0);
    let e = e * e;
    let e = e * e;
    let e = e * e;
    e * e
}

/// Squared horizontal distance to the straight part of a rounded bar from 0 to `end`.
fn cap_offset(x: f64, end: f64, radius: f64) -> f32 {
    let nearest = x.clamp(radius, (end - radius).max(radius));
    ((x - nearest) * (x - nearest)) as f32
}

/// Turn the light each channel lets through into premultiplied native-endian ARGB.
#[inline(never)]
fn pack(r: &[f32], g: &[f32], b: &[f32], a: &[f32], out: &mut [u8]) {
    // Adding 1.5 * 2^23 leaves the rounded integer in the low bits of the float.
    const SHIFT: f32 = 12_582_912.0;
    let byte = |v: f32| (v * 255.0 + SHIFT).to_bits() & 0xff;
    let lanes = r.iter().zip(g).zip(b).zip(a);
    for (px, (((r, g), b), a)) in out.as_chunks_mut::<4>().0.iter_mut().zip(lanes) {
        let alpha = 1.0 - a;
        let channel = |v: f32| byte((1.0 - v).min(alpha));
        let argb = byte(alpha) << 24 | channel(*r) << 16 | channel(*g) << 8 | channel(*b);
        *px = argb.to_ne_bytes();
    }
}

fn rgb32((r, g, b): Rgb) -> [f32; 4] {
    [r as f32, g as f32, b as f32, 1.0]
}

/// Rotate hue by degrees and scale lightness.
fn shift((r, g, b): Rgb, degrees: f64, light: f64) -> Rgb {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (l, d) = ((max + min) * 0.5, max - min);
    let lit = (l * light).min(1.0);
    if d < 1e-6 {
        return (lit, lit, lit);
    }
    let saturation = (d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6)).min(1.0);
    let sector = if max == r {
        (g - b) / d
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    let hue = (sector * 60.0 + degrees).rem_euclid(360.0);
    let spread = saturation * lit.min(1.0 - lit);
    let channel = |n: f64| {
        let k = (n + hue / 30.0).rem_euclid(12.0);
        lit - spread * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    (channel(0.0), channel(8.0), channel(4.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BAR: SilkBar = SilkBar {
        x: 12.0,
        center_y: 14.0,
        width: 136.0,
        height: 6.0,
        accent: (0.98, 0.56, 0.36),
        accent_opacity: 0.90,
        track: (1.0, 0.84, 0.68),
        track_opacity: 0.14,
        opacity: 1.0,
    };

    fn render(motion: &SilkMotion, scale: f64) -> (Vec<u8>, usize) {
        render_bar(&BAR, motion, scale)
    }

    fn render_bar(bar: &SilkBar, motion: &SilkMotion, scale: f64) -> (Vec<u8>, usize) {
        let (w, h) = ((160.0 * scale) as i32, (28.0 * scale) as i32);
        let mut surface = ImageSurface::create(Format::ARgb32, w, h).unwrap();
        {
            let cr = Context::new(&surface).unwrap();
            cr.scale(scale, scale);
            bar.draw(&cr, motion).unwrap();
        }
        let stride = surface.stride() as usize;
        (surface.data().unwrap().to_vec(), stride)
    }

    fn flowing(flow: SilkFlow, progress: impl Into<Option<f64>>, seconds: f64) -> SilkMotion {
        let mut motion = SilkMotion::default();
        motion.retarget(progress, flow, true);
        for _ in 0..(seconds * 144.0) as usize {
            motion.advance(1.0 / 144.0);
        }
        motion
    }

    #[test]
    fn flows_while_active_and_settles_flat() {
        let mut motion = SilkMotion::default();
        motion.retarget(0.5, SilkFlow::Flat, true);
        assert!(!motion.is_animating());
        motion.retarget(0.5, SilkFlow::Running, true);
        assert!((0..600).all(|_| motion.advance(1.0 / 144.0)));
        motion.retarget(0.5, SilkFlow::Flat, true);
        assert!(motion.is_animating());
        assert!((0..600).any(|_| !motion.advance(1.0 / 144.0)));
        assert_eq!(motion.activity.value, 0.0);

        motion.retarget(0.7, SilkFlow::Running, false);
        assert_eq!(motion.progress(), Some(0.7));
        assert_eq!(motion.activity.value, 1.0);
        motion.retarget(0.7, SilkFlow::Flat, false);
        assert!(!motion.is_animating());
    }

    #[test]
    fn plain_bar_for_reduced_motion_and_for_high_contrast_with_a_total() {
        for (progress, animate, contrast, flow) in [
            (Some(0.4), true, false, SilkFlow::Running),
            (None, true, false, SilkFlow::Running),
            (None, true, true, SilkFlow::Running),
            (Some(0.4), true, true, SilkFlow::Flat),
            (Some(0.4), false, false, SilkFlow::Flat),
            (None, false, false, SilkFlow::Flat),
        ] {
            assert_eq!(SilkFlow::in_progress(progress, animate, contrast), flow);
        }
    }

    /// Advance and render frame by frame. Panics if two neighbouring frames differ too much.
    fn assert_smooth(motion: &mut SilkMotion, frames: usize) {
        let mut before = render(motion, 1.2).0;
        for _ in 0..frames {
            motion.advance(1.0 / 144.0);
            let after = render(motion, 1.2).0;
            let change: u64 = before
                .iter()
                .zip(&after)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum();
            assert!(change / (before.len() as u64) < 4, "jumped by {change}");
            before = after;
        }
    }

    #[test]
    fn unknown_total_travels_and_melts_into_the_fill() {
        let mut motion = SilkMotion::default();
        motion.retarget(None, SilkFlow::Running, true);
        assert_eq!((motion.progress(), motion.roam.value), (None, 1.0));
        assert_smooth(&mut motion, 600);
        assert!(motion.is_animating());

        // The fill starts at its first known fraction instead of growing from nothing.
        motion.retarget(0.4, SilkFlow::Running, true);
        assert_eq!(motion.progress(), Some(0.4));
        assert!(motion.roam.value > 0.99);
        assert_smooth(&mut motion, 260);
        assert_eq!(motion.roam.value, 0.0);

        // A total can also be lost again, and a bar without motion rests on a centred swell.
        motion.retarget(None, SilkFlow::Running, true);
        assert_eq!(motion.progress(), None);
        assert_smooth(&mut motion, 200);
        let mut still = SilkMotion::default();
        still.retarget(None, SilkFlow::Flat, false);
        assert!(!still.advance(0.5));
        let (pixels, stride) = render(&still, 1.0);
        let row = &pixels[stride * 14..stride * 15];
        let alpha = |x: usize| row[x * 4 + 3];
        assert!(alpha(12 + 68) > 200 && alpha(12 + 4) < 60 && alpha(12 + 132) < 60);
    }

    #[test]
    fn showing_moves_the_fill_and_keeps_the_ribbons() {
        let motion = flowing(SilkFlow::Running, 0.3, 2.0);
        let held = motion.showing(0.8);
        assert_eq!(held.progress(), Some(0.8));
        assert_eq!((held.flow, held.activity), (motion.flow, motion.activity));
    }

    #[test]
    fn running_ribbons_settle_into_drifting_without_a_jump() {
        let mut motion = flowing(SilkFlow::Running, 0.99, 3.0);
        motion.retarget(1.0, SilkFlow::Drifting, true);
        assert_smooth(&mut motion, 720);
        assert!(motion.is_animating());
        assert_eq!(motion.calm.value, 1.0);

        // Unplugging keeps the slow pace while the ribbons fold away.
        motion.retarget(1.0, SilkFlow::Flat, true);
        assert!((0..600).any(|_| !motion.advance(1.0 / 144.0)));
        assert_eq!((motion.calm.value, motion.activity.value), (1.0, 0.0));
        // The next charge starts running at once instead of easing out of the old drift.
        motion.retarget(0.6, SilkFlow::Running, true);
        assert_eq!(motion.calm.value, 0.0);
    }

    #[test]
    fn motion_is_independent_of_the_refresh_rate() {
        let run = |flow: SilkFlow, hz: usize| {
            let mut motion = SilkMotion::default();
            motion.retarget(0.2, SilkFlow::Flat, false);
            motion.retarget(1.0, flow, true);
            for _ in 0..hz {
                motion.advance(1.0 / hz as f64);
            }
            motion
        };
        let run_unknown = |hz: usize| {
            let mut motion = SilkMotion::default();
            motion.retarget(None, SilkFlow::Running, true);
            for _ in 0..hz {
                motion.advance(1.0 / hz as f64);
            }
            motion
        };
        for flow in [SilkFlow::Running, SilkFlow::Drifting] {
            let (slow, fast) = (run(flow, 60), run(flow, 240));
            assert!((slow.progress().unwrap() - fast.progress().unwrap()).abs() < 1e-6);
            assert!((slow.activity.value - fast.activity.value).abs() < 1e-6);
            assert!((slow.calm.value - fast.calm.value).abs() < 1e-6);
            assert!((slow.flow - fast.flow).abs() < 0.02);
        }
        let (slow, fast) = (run_unknown(60), run_unknown(240));
        assert!((slow.swell - fast.swell).abs() < 1e-6);
    }

    #[test]
    fn paints_only_inside_its_bounds() {
        let states = [
            (SilkFlow::Running, Some(0.0)),
            (SilkFlow::Running, Some(0.02)),
            (SilkFlow::Running, Some(0.5)),
            (SilkFlow::Running, Some(1.0)),
            (SilkFlow::Running, None),
            (SilkFlow::Drifting, Some(1.0)),
        ];
        for (height, scale) in [(6.0, 1.0), (6.0, 1.2), (6.0, 2.0), (4.0, 1.2), (4.0, 2.0)] {
            let bar = SilkBar { height, ..BAR };
            let (bx, by, bw, bh) = bar.bounds();
            assert!(bh <= 3.0 * height + 1e-9);
            for (flow, progress) in states {
                for seconds in [0.05, 0.3, 2.0] {
                    let motion = flowing(flow, progress, seconds);
                    let (pixels, stride) = render_bar(&bar, &motion, scale);
                    for (i, px) in pixels.chunks_exact(4).enumerate() {
                        if px[3] == 0 {
                            continue;
                        }
                        let (x, y) = ((i % (stride / 4)) as f64, (i / (stride / 4)) as f64);
                        assert!(x + 1.0 >= bx * scale && x <= (bx + bw) * scale + 1.0);
                        assert!(y + 1.0 >= by * scale && y <= (by + bh) * scale + 1.0);
                        assert!(px[..3].iter().all(|c| *c <= px[3]), "not premultiplied");
                    }
                }
            }
        }
    }

    #[test]
    fn stepped_waves_match_direct_trigonometry() {
        for (ribbon, flow) in RIBBONS.iter().zip([0.0, 3.7, 250.0, 9000.0]) {
            let dx = 1.0 / 2.4;
            let stretch = 1.0 + 0.85 * (flow / 9000.0);
            let mut wave = Wave::new(ribbon, stretch, flow, -PAD_X, dx);
            for c in 0..900 {
                let x = -PAD_X + f64::from(c) * dx;
                let q = x / (ribbon.length * stretch) * TAU - flow * ribbon.pace + ribbon.phase;
                let q = q + 0.24 * (q * 0.53 + flow * 0.7).sin();
                let (one, two, face) = wave.step();
                assert!((one - q.sin()).abs() < 1e-4);
                assert!((two - (q + ribbon.twist).sin()).abs() < 1e-4);
                assert!((face - 0.5 - 0.5 * (q + ribbon.twist * 0.5).cos()).abs() < 1e-4);
            }
        }
    }
}
