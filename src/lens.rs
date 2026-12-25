//! Lens: glass that stretches between two edges while it moves and settles into the app's own look.
//!
//! [`Edges`] and [`Lift`] drive the motion. [`shell`] paints a moving pane with the content it
//! carries, and [`bead`] lays a small lens over something already drawn. Neither is needed at
//! rest: when [`Lift::get`] returns zero, the application paints its normal frame.
//!
//! Only the band around the outline is shaded, and rows that share an edge share that work. The
//! interior is a constant fill under the content. The cost follows the outline, not the area,
//! and one thread is enough.

use std::cell::RefCell;
use std::ops::Range;

use gtk::cairo::{self, Context, Filter, Format, ImageSurface, Operator, RectangleInt};

use crate::appearance::Rgb;
use crate::motion::{Spring, lerp, smoothstep};
pub use crate::motion::{GATHER, SPREAD, SpringTuning};

/// Gloss that keeps a liquid feel without glare. `0.0` is matte.
pub const SOFT_GLOSS: f64 = 0.42;

/// Lift below this is invisible, so it counts as rest.
const REST_LIFT: f64 = 0.012;

const SWELL_POWER: f64 = 1.35;

fn unit(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

/// Two edges of one pane. An edge moving outward leads and an edge moving inward follows, so
/// the glass stretches as it travels and gathers itself when it stops.
#[derive(Clone, Copy, Debug, Default)]
pub struct Edges {
    pub start: Spring,
    pub end: Spring,
}

impl Edges {
    pub fn at(start: f64, end: f64) -> Self {
        Self { start: Spring::at(start), end: Spring::at(end) }
    }

    pub fn aim(&mut self, start: f64, end: f64) {
        self.start.goal = start;
        self.end.goal = end;
    }

    pub fn snap(&mut self) {
        self.start.snap(self.start.goal);
        self.end.snap(self.end.goal);
    }

    /// `lead` and `follow` are spring frequencies. Returns whether either edge still moves.
    pub fn advance(&mut self, dt: f64, lead: f64, follow: f64, zeta: f64) -> bool {
        let start = if self.start.goal < self.start.value { lead } else { follow };
        let end = if self.end.goal > self.end.value { lead } else { follow };
        self.start.advance_damped(dt, start, zeta) | self.end.advance_damped(dt, end, zeta)
    }

    pub fn middle(&self) -> f64 {
        (self.start.value + self.end.value) * 0.5
    }

    pub fn length(&self) -> f64 {
        self.end.value - self.start.value
    }

    /// Speed of the faster edge.
    pub fn speed(&self) -> f64 {
        self.start.velocity.abs().max(self.end.velocity.abs())
    }
}

/// How far a pane has lifted off its surface: quick to rise with speed, slower to settle.
#[derive(Clone, Copy, Debug, Default)]
pub struct Lift(Spring);

impl Lift {
    /// `slow` and `fast` are the speeds at which the pane starts to lift and is fully lifted.
    pub fn advance(&mut self, dt: f64, speed: f64, slow: f64, fast: f64) -> bool {
        self.0.goal = smoothstep(slow, fast, speed);
        let omega = if self.0.goal > self.0.value { 30.0 } else { 8.5 };
        let moving = self.0.advance_critical(dt, omega);
        if self.0.goal == 0.0 && self.0.value < REST_LIFT {
            self.0.snap(0.0);
            return false;
        }
        moving
    }

    /// `0.0` at rest, up to `1.0` at full speed.
    pub fn get(&self) -> f64 {
        let value = unit(self.0.value);
        if value < REST_LIFT { 0.0 } else { value }
    }

    /// Pick the pane up at a given lift, for example when another process hands it over.
    pub fn set(&mut self, value: f64) {
        self.0 = Spring::at(unit(value));
    }

    pub fn snap_to_rest(&mut self) {
        self.0 = Spring::at(0.0);
    }
}

/// A rounded rectangle whose sides can swell, with an optional round hole at its centre.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shape {
    pub cx: f64,
    pub cy: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    pub hole: f64,
    /// Outward swell in the middle of each side. Negative values draw the side in.
    pub top: f64,
    pub bottom: f64,
    pub side: f64,
}

impl Shape {
    fn radius(&self) -> f64 {
        self.radius.min(self.width * 0.5).min(self.height * 0.5).max(0.0)
    }

    /// Rectangle around the painted pane including its shadow: `(x, y, width, height)`.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        let side = self.side.max(0.0) + CAST_REACH;
        let top = self.top.max(0.0) + CAST_REACH - CAST_DROP;
        let bottom = self.bottom.max(0.0) + CAST_REACH + CAST_DROP;
        (
            self.cx - self.width * 0.5 - side,
            self.cy - self.height * 0.5 - top,
            self.width + side * 2.0,
            self.height + top + bottom,
        )
    }

    /// Cover the pane with whole-pixel rows for a compositor blur region. `scale` converts
    /// logical units to surface pixels. Equal neighbouring rows are merged.
    pub fn region_rows(&self, scale: f64, surface_width: i32, mut push: impl FnMut(RectangleInt)) {
        if scale <= 0.0 || self.width <= 0.0 || self.height <= 0.0 {
            return;
        }
        let left = ((self.cx - self.width * 0.5 - self.side.max(0.0)) * scale).floor() as i32;
        let right = ((self.cx + self.width * 0.5 + self.side.max(0.0)) * scale).ceil() as i32;
        let first = ((self.cy - self.height * 0.5 - self.top.max(0.0)) * scale).floor() as i32;
        let last = ((self.cy + self.height * 0.5 + self.bottom.max(0.0)) * scale).ceil() as i32;
        let (left, right) = (left.max(0), right.min(surface_width));
        let first = first.max(0);
        if right <= left || last <= first {
            return;
        }
        let columns = Columns::new(self, (right - left) as usize, |c| (f64::from(left) + c + 0.5) / scale);
        let field = Field::new(self, 0.0);
        let middle = (self.cx * scale) as i32 - left;
        let mut open: [Option<(i32, i32)>; 2] = [None; 2];
        let mut since = first;
        for row in first..=last {
            let mut spans: [Option<(i32, i32)>; 2] = [None; 2];
            if row < last {
                let line = field.row(((f64::from(row) + 0.5) / scale - self.cy) as f32);
                let reach = (f64::from(line.painted_half(0.0)) * scale) as i32 + 1;
                let ends = line.spans(&columns, middle - reach, middle + reach + 1, middle);
                spans = ends.map(|span| span.map(|(from, to)| (left + from, left + to)));
            }
            if spans != open {
                for (from, to) in open.into_iter().flatten() {
                    push(RectangleInt::new(from, since, to - from, row - since));
                }
                open = spans;
                since = row;
            }
        }
    }
}

/// Reach of the wide shadow under a lifted pane, and how far it falls, in logical units.
const CAST_REACH: f64 = 20.0;
const CAST_DROP: f64 = 7.0;

/// The application's own material, so a moving pane matches its resting one.
#[derive(Clone, Copy, Debug)]
pub struct Glass {
    pub fill: Rgb,
    pub fill_alpha: f64,
    pub rim: Rgb,
    pub rim_alpha: f64,
    pub rim_width: f64,
    /// Where the hairline sits relative to the outline.
    pub rim_offset: f64,
    pub shadow: Rgb,
    /// Distance, width and strength of each step of the application's shadow.
    pub shadow_steps: [(f64, f64, f64); 3],
    pub lift: f64,
    pub opacity: f64,
    /// `0.0` is matte. Higher values add edge light and let the pane clear a little in motion.
    pub gloss: f64,
    /// How strongly rows fade along the bottom edge while it travels.
    pub bottom_fade: f64,
}

/// Look of a small lens that slides over content already on the surface.
#[derive(Clone, Copy, Debug)]
pub struct Bead {
    pub tint: Rgb,
    pub tint_alpha: f64,
    /// Magnification at the middle.
    pub zoom: f64,
    pub gloss: f64,
    /// Width of the curved edge in logical units.
    pub bevel: f64,
    pub lift: f64,
    pub opacity: f64,
}

/// Outline of a [`Bead`] in logical units.
#[derive(Clone, Copy, Debug)]
pub enum Outline {
    Box { cx: f64, cy: f64, width: f64, height: f64, radius: f64 },
    Disc { cx: f64, cy: f64, radius: f64 },
    /// A rounded piece of a ring. Both ranges run from the smaller to the larger value, and
    /// the angles may lie outside a single turn.
    RingSector { cx: f64, cy: f64, angles: (f64, f64), radii: (f64, f64), corner: f64 },
}

impl Outline {
    /// Rectangle around the outline: `(x, y, width, height)`.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        use std::f64::consts::{FRAC_PI_2, TAU};
        match *self {
            Self::Box { cx, cy, width, height, .. } => (cx - width * 0.5, cy - height * 0.5, width, height),
            Self::Disc { cx, cy, radius } => (cx - radius, cy - radius, radius * 2.0, radius * 2.0),
            Self::RingSector { cx, cy, angles: (from, to), radii: (inner, outer), .. } => {
                if to - from >= TAU {
                    return (cx - outer, cy - outer, outer * 2.0, outer * 2.0);
                }
                let mut low = (f64::INFINITY, f64::INFINITY);
                let mut high = (f64::NEG_INFINITY, f64::NEG_INFINITY);
                let mut take = |angle: f64, radius: f64| {
                    let (x, y) = (cx + radius * angle.cos(), cy + radius * angle.sin());
                    low = (low.0.min(x), low.1.min(y));
                    high = (high.0.max(x), high.1.max(y));
                };
                for angle in [from, to] {
                    take(angle, inner);
                    take(angle, outer);
                }
                // The outer arc reaches furthest where it crosses an axis.
                let mut axis = (from / FRAC_PI_2).ceil();
                while axis * FRAC_PI_2 < to {
                    take(axis * FRAC_PI_2, outer);
                    axis += 1.0;
                }
                (low.0, low.1, high.0 - low.0, high.1 - low.1)
            }
        }
    }

    /// Distances and normals of a row of points. Free of branches inside the loops, so the
    /// compiler can work on many points at once.
    #[inline(always)]
    fn measure(&self, across: &[f32], y: f64, out: &mut Profile) {
        let n = across.len();
        let (d, nx, ny) = (&mut out.d[..n], &mut out.nx[..n], &mut out.ny[..n]);
        match *self {
            Self::Box { cx, cy, width, height, radius } => {
                let (cx, dy) = (cx as f32, (y - cy) as f32);
                let (hw, hh) = ((width * 0.5) as f32, (height * 0.5) as f32);
                let r = (radius.min(width * 0.5).min(height * 0.5)) as f32;
                let qy = dy.abs() - hh + r;
                for i in 0..n {
                    let dx = across[i] - cx;
                    let (dist, tx, ty) = corner(dx.abs() - hw + r, qy, r);
                    d[i] = dist;
                    nx[i] = tx.copysign(dx);
                    ny[i] = ty.copysign(dy);
                }
            }
            Self::Disc { cx, cy, radius } => {
                let (cx, dy, r) = (cx as f32, (y - cy) as f32, radius as f32);
                for i in 0..n {
                    let dx = across[i] - cx;
                    let len = (dx * dx + dy * dy).sqrt().max(1e-3);
                    d[i] = len - r;
                    nx[i] = dx / len;
                    ny[i] = dy / len;
                }
            }
            Self::RingSector { cx, cy, angles, radii, corner: r } => {
                let (cx, dy, r) = (cx as f32, (y - cy) as f32, r as f32);
                let (sin_a, cos_a) = (angles.0.sin() as f32, angles.0.cos() as f32);
                let (sin_b, cos_b) = (angles.1.sin() as f32, angles.1.cos() as f32);
                let middle = ((radii.0 + radii.1) * 0.5) as f32;
                let depth = ((radii.1 - radii.0) * 0.5) as f32;
                // Past half a turn the piece is what lies beyond either end, not between them.
                let wide = angles.1 - angles.0 > std::f64::consts::PI;
                for i in 0..n {
                    let dx = across[i] - cx;
                    let rho = (dx * dx + dy * dy).sqrt().max(1.0);
                    let past_a = dx * sin_a - dy * cos_a;
                    let past_b = dy * cos_b - dx * sin_b;
                    let use_a = (past_a > past_b) != wide;
                    let along = if use_a { past_a } else { past_b };
                    let (ex, ey) = if use_a { (sin_a, -cos_a) } else { (-sin_b, cos_b) };
                    let out = rho - middle;
                    let (dist, na, nr) = corner(along + r, out.abs() - depth + r, r);
                    let nr = nr.copysign(out) / rho;
                    d[i] = dist;
                    nx[i] = na * ex + nr * dx;
                    ny[i] = na * ey + nr * dy;
                }
            }
        }
    }
}

/// Distance and normal within one quarter of a rounded box, measured from its corner circle.
#[inline(always)]
fn corner(qx: f32, qy: f32, r: f32) -> (f32, f32, f32) {
    let len = (qx * qx + qy * qy).sqrt().max(1e-3);
    let round = (qx > 0.0) & (qy > 0.0);
    let across = if qx > qy { 1.0 } else { 0.0 };
    (
        if round { len } else { qx.max(qy) } - r,
        if round { qx / len } else { across },
        if round { qy / len } else { 1.0 - across },
    )
}

/// Run a loop with AVX2 where the processor has it.
macro_rules! vectorised {
    ($call:expr, $($name:ident: $ty:ty),*) => {{
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "avx2")]
            fn wide($($name: $ty),*) {
                $call
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: the processor was just checked for AVX2.
                unsafe { wide($($name),*) };
                return;
            }
        }
        $call
    }};
}

/* =========================================================================
   Outline of a pane
   ========================================================================= */

/// Per-column terms of the outline, computed once per frame.
#[derive(Default)]
struct Columns {
    dx: Vec<f32>,
    /// Share of the half width, and the swell profile at that point.
    u: Vec<f32>,
    arch: Vec<f32>,
}

impl Columns {
    fn new(shape: &Shape, len: usize, x: impl Fn(f64) -> f64) -> Self {
        let mut columns = Self::default();
        columns.fill(shape, len, x);
        columns
    }

    fn fill(&mut self, shape: &Shape, len: usize, x: impl Fn(f64) -> f64) {
        self.dx.clear();
        self.u.clear();
        self.arch.clear();
        let half = (shape.width * 0.5).max(0.5);
        let swells = shape.top != 0.0 || shape.bottom != 0.0;
        for c in 0..len {
            let dx = x(c as f64) - shape.cx;
            let u = (dx / half).abs().min(1.0);
            self.dx.push(dx as f32);
            self.u.push(u as f32);
            self.arch.push(if swells { (1.0 - u * u).powf(SWELL_POWER) as f32 } else { 0.0 });
        }
    }

    fn len(&self) -> usize {
        self.dx.len()
    }
}

/// Distance and normal of every column in the current row.
#[derive(Default)]
struct Profile {
    d: Vec<f32>,
    nx: Vec<f32>,
    ny: Vec<f32>,
    /// How directly the point faces the light, and its place in the [`Tables`].
    facing: Vec<f32>,
    at: Vec<i32>,
}

impl Profile {
    fn resize(&mut self, cols: usize) {
        for v in [&mut self.d, &mut self.nx, &mut self.ny, &mut self.facing] {
            v.resize(cols, 0.0);
        }
        self.at.resize(cols, 0);
    }
}

/// Per-frame terms of the outline.
#[derive(Clone, Copy)]
struct Field {
    half_w: f32,
    half_h: f32,
    r: f32,
    /// Radius of the rounder outline whose normals shade the interior, so they never fold.
    soft_r: f32,
    hole: f32,
    top: f32,
    bottom: f32,
    side: f32,
}

#[derive(Clone, Copy)]
struct Row {
    f: Field,
    dy: f32,
    ady: f32,
    /// Vertical swell of this row at the middle of the side, and horizontal swell at its end.
    rise: f32,
    push: f32,
}

impl Field {
    fn new(shape: &Shape, bevel: f64) -> Self {
        let limit = (shape.width * 0.5).min(shape.height * 0.5);
        Self {
            half_w: (shape.width * 0.5) as f32,
            half_h: (shape.height * 0.5) as f32,
            r: shape.radius() as f32,
            soft_r: shape.radius.max(bevel * 2.2).min(limit) as f32,
            hole: if shape.hole > 0.5 { shape.hole as f32 } else { 0.0 },
            top: shape.top as f32,
            bottom: shape.bottom as f32,
            side: shape.side as f32,
        }
    }

    fn row(&self, dy: f32) -> Row {
        let v = (dy / self.half_h).clamp(-1.0, 1.0);
        let swell = if v > 0.0 { self.bottom } else { self.top };
        // Steps too fine to see, so that long runs of rows share one profile.
        let push = if self.side == 0.0 {
            0.0
        } else {
            (self.side * (1.0 - v * v).powf(SWELL_POWER as f32) * 24.0).round() / 24.0
        };
        Row { f: *self, dy, ady: dy.abs(), rise: swell * v.abs(), push }
    }
}

impl Row {
    #[inline(always)]
    fn distance(&self, col: &Columns, c: usize) -> f32 {
        let f = &self.f;
        let qx = col.dx[c].abs() - self.push * col.u[c] - f.half_w + f.r;
        let qy = self.ady - self.rise * col.arch[c] - f.half_h + f.r;
        let (d, ..) = corner(qx, qy, f.r);
        if f.hole > 0.0 { d.max(f.hole - col.dx[c].hypot(self.dy)) } else { d }
    }

    /// The one or two runs of columns inside the pane, none of which lies outside `from..to`. A
    /// hole, or a side that is drawn in, splits a row in two.
    fn spans(&self, col: &Columns, from: i32, to: i32, middle: i32) -> [Option<(i32, i32)>; 2] {
        let (from, to) = (from.max(0), to.min(col.len() as i32));
        let inside = |c: i32| self.distance(col, c as usize) < 0.0;
        let (Some(first), Some(last)) = ((from..to).find(|&c| inside(c)), (from..to).rfind(|&c| inside(c))) else {
            return [None; 2];
        };
        if inside(middle.clamp(first, last)) {
            return [Some((first, last + 1)), None];
        }
        // Start next to the rim of the hole instead of walking across the whole pane.
        let step = col.dx[1] - col.dx[0];
        let half = (self.f.hole * self.f.hole - self.dy * self.dy).max(0.0).sqrt();
        let near = |x: f32| (((x - col.dx[0]) / step) as i32).clamp(first, last);
        let start = if half > 2.0 * step { near(-half) - 1 } else { first };
        let end = if half > 2.0 * step { near(half) + 2 } else { last };
        let gap_from = (start.max(first)..last).find(|&c| !inside(c)).unwrap_or(last);
        let gap_to = (gap_from..end.min(last)).rfind(|&c| !inside(c)).unwrap_or(gap_from);
        [Some((first, gap_from)), Some((gap_to + 1, last + 1))]
    }

    /// Everything the shading needs to know about a run of columns. Free of branches, so the
    /// compiler can work on many columns at once. Normals inside come from the rounder outline.
    #[inline(always)]
    fn measure<const HOLE: bool>(&self, col: &Columns, range: Range<usize>, origin: f32, last: f32, out: &mut Profile) {
        let f = self.f;
        let n = range.len();
        let (dx, u, arch) = (&col.dx[range.clone()], &col.u[range.clone()], &col.arch[range.clone()]);
        let d = &mut out.d[range.clone()];
        let nx = &mut out.nx[range.clone()];
        let ny = &mut out.ny[range.clone()];
        let facing = &mut out.facing[range.clone()];
        let at = &mut out.at[range];
        for i in 0..n {
            let x = dx[i];
            let qx = x.abs() - self.push * u[i] - f.half_w;
            let qy = self.ady - self.rise * arch[i] - f.half_h;
            let (mut dist, ..) = corner(qx + f.r, qy + f.r, f.r);
            let r = if dist < 0.0 { f.soft_r } else { f.r };
            let (_, tx, ty) = corner(qx + r, qy + r, r);
            let (mut tx, mut ty) = (tx.copysign(x), ty.copysign(self.dy));
            if HOLE {
                let len = (x * x + self.dy * self.dy).sqrt().max(1e-3);
                let inner = f.hole - len;
                let nearer = inner > dist;
                dist = if nearer { inner } else { dist };
                tx = if nearer { -x / len } else { tx };
                ty = if nearer { -self.dy / len } else { ty };
            }
            d[i] = dist;
            nx[i] = tx;
            ny[i] = ty;
            facing[i] = light_facing(tx, ty);
            at[i] = ((dist - origin) * STEPS + 0.5).max(0.0).min(last) as i32;
        }
    }

    fn profile(&self, col: &Columns, range: Range<usize>, tables: &Tables, out: &mut Profile) {
        let (row, origin, last) = (*self, tables.origin, (tables.len - 1) as f32);
        if self.f.hole > 0.0 {
            vectorised!(
                row.measure::<true>(col, range, origin, last, out),
                row: Row, col: &Columns, range: Range<usize>, origin: f32, last: f32, out: &mut Profile
            )
        } else {
            vectorised!(
                row.measure::<false>(col, range, origin, last, out),
                row: Row, col: &Columns, range: Range<usize>, origin: f32, last: f32, out: &mut Profile
            )
        }
    }

    /// Rows that cross only straight sides look the same wherever they have the same swell.
    fn repeats(&self, other: &Self, depth: f32) -> bool {
        let clear = |row: &Self| {
            let f = &row.f;
            let limit = f.half_h - f.r.max(f.soft_r).max(depth) - f.top.abs().max(f.bottom.abs());
            f.hole == 0.0 && row.ady < limit
        };
        self.push == other.push && clear(self) && clear(other)
    }

    /// Half extent of the columns at least `depth` inside the outer outline, if there are any.
    fn calm_half(&self, depth: f32) -> Option<f32> {
        let f = &self.f;
        let py = self.ady + (-self.rise).max(0.0);
        if py > f.half_h - depth {
            return None;
        }
        let qy = py - f.half_h + f.r;
        let mut half = f.half_w - depth;
        if qy > 0.0 {
            let inner = f.r - depth;
            if inner <= qy {
                return None;
            }
            half = half.min(f.half_w - f.r + (inner * inner - qy * qy).sqrt());
        }
        half -= (-self.push).max(0.0);
        (half > 0.0).then_some(half)
    }

    /// Half extent of the columns that can receive any paint, `reach` past the outline.
    fn painted_half(&self, reach: f32) -> f32 {
        let f = &self.f;
        let py = self.ady - self.rise.max(0.0);
        let qy = py - f.half_h + f.r;
        let outer = f.r + reach;
        let half = if qy > 0.0 {
            if qy >= outer {
                return 0.0;
            }
            f.half_w - f.r + (outer * outer - qy * qy).sqrt()
        } else {
            f.half_w + reach
        };
        half + self.push.max(0.0)
    }
}

/* =========================================================================
   Pixels
   ========================================================================= */

type Px = [f32; 4];

/// Slightly warm light, in the byte order of Cairo's ARGB32.
const LIGHT: [f32; 3] = [0.965, 0.985, 1.0];

/// Premultiplied BGRA on a 0 to 255 scale.
fn premultiplied((r, g, b): Rgb, alpha: f64) -> Px {
    let a = unit(alpha);
    [b * a, g * a, r * a, a].map(|v| (v * 255.0) as f32)
}

#[inline(always)]
fn over(top: Px, under: Px) -> Px {
    let k = 1.0 - top[3] * (1.0 / 255.0);
    [top[0] + under[0] * k, top[1] + under[1] * k, top[2] + under[2] * k, top[3] + under[3] * k]
}

#[inline(always)]
fn times(c: Px, k: f32) -> Px {
    [c[0] * k, c[1] * k, c[2] * k, c[3] * k]
}

#[inline(always)]
fn blend(a: Px, b: Px, t: f32) -> Px {
    let k = 1.0 - t;
    [a[0] * k + b[0] * t, a[1] * k + b[1] * t, a[2] * k + b[2] * t, a[3] * k + b[3] * t]
}

/// Screen light onto a colour, so bright areas keep their hue.
#[inline(always)]
fn lit(c: Px, colour: [f32; 3], amount: f32) -> Px {
    let s = |v: f32, l: f32| v + l * amount * (255.0 - v);
    [s(c[0], colour[0]), s(c[1], colour[1]), s(c[2], colour[2]), s(c[3], 1.0)]
}

/// Two-corner light: strongest at the top left with a softer echo at the bottom right.
#[inline(always)]
fn light_facing(nx: f32, ny: f32) -> f32 {
    let f = -(nx * 0.46 + ny * 0.89);
    let side = if f > 0.0 { f } else { -0.58 * f };
    side * side.sqrt()
}

fn pack(p: Px) -> u32 {
    let a = p[3].min(255.0);
    let byte = |v: f32| (v.min(a) + 0.5) as u32;
    byte(p[0]) | byte(p[1]) << 8 | byte(p[2]) << 16 | byte(a) << 24
}

#[inline(always)]
fn unpack(p: u32) -> Px {
    let byte = |shift: u32| ((p >> shift) & 255) as f32;
    [byte(0), byte(8), byte(16), byte(24)]
}

#[inline(always)]
fn read(row: &[u8], c: usize) -> u32 {
    let p = &row[c * 4..c * 4 + 4];
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

#[inline(always)]
fn put(row: &mut [u8], c: usize, p: u32) {
    row[c * 4..c * 4 + 4].copy_from_slice(&p.to_le_bytes());
}

/// Scale a packed pixel by `k` out of 256.
#[inline(always)]
fn scaled(p: u32, k: u32) -> u32 {
    const PAIR: u32 = 0x00ff_00ff;
    ((((p & PAIR) * k) >> 8) & PAIR) | ((((p >> 8) & PAIR) * k) & !PAIR)
}

/// Stretch 0..=255 to 0..=256, so that full strength keeps a pixel unchanged.
#[inline(always)]
fn of_256(v: u32) -> u32 {
    v + (v >> 7)
}

#[inline(always)]
fn packed_over(top: u32, under: u32) -> u32 {
    top + scaled(under, 256 - of_256(top >> 24))
}

/// Pixels of a surface, for sampling between them.
struct Source<'a> {
    data: &'a [u8],
    stride: usize,
    cols: usize,
    rows: usize,
}

impl Source<'_> {
    fn row(&self, y: usize) -> &[u8] {
        &self.data[y * self.stride..y * self.stride + self.cols * 4]
    }

    /// Bilinear sample with pixel centres on whole numbers.
    #[inline(always)]
    fn sample(&self, x: f32, y: f32) -> u32 {
        let x = (x.clamp(0.0, (self.cols - 1) as f32 - 0.01) * 256.0) as usize;
        let y = (y.clamp(0.0, (self.rows - 1) as f32 - 0.01) * 256.0) as usize;
        let (tx, ty) = ((x & 255) as u32, (y & 255) as u32);
        let at = (y >> 8) * self.stride + (x >> 8) * 4;
        let (top, low) = (&self.data[at..at + 8], &self.data[at + self.stride..at + self.stride + 8]);
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::*;
            // SAFETY: SSE2 is part of x86-64, and both slices hold the eight bytes that are read.
            unsafe {
                let wide = |row: &[u8]| {
                    _mm_unpacklo_epi8(_mm_loadl_epi64(row.as_ptr().cast()), _mm_setzero_si128())
                };
                let weight = |w: u32| _mm_set1_epi16(w as i16);
                let rows = _mm_add_epi16(
                    _mm_mullo_epi16(wide(top), weight(256 - ty)),
                    _mm_mullo_epi16(wide(low), weight(ty)),
                );
                let across = _mm_unpacklo_epi64(weight(256 - tx), weight(tx));
                let pair = _mm_mullo_epi16(_mm_srli_epi16::<8>(rows), across);
                let sum = _mm_srli_epi16::<8>(_mm_add_epi16(pair, _mm_srli_si128::<8>(pair)));
                _mm_cvtsi128_si32(_mm_packus_epi16(sum, sum)) as u32
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let mix = |row: &[u8]| scaled(read(row, 0), 256 - tx) + scaled(read(row, 1), tx);
            scaled(mix(top), 256 - ty) + scaled(mix(low), ty)
        }
    }
}

/// `content`, weakened by `keep`, over `back`. Every lane of a `keep` entry holds the same
/// strength out of 255.
fn blend_row(out: &mut [u8], content: &[u8], back: &[u32], keep: &[u32]) {
    let n = back.len();
    assert!(out.len() == n * 4 && content.len() == n * 4 && keep.len() == n);
    let mut c = 0;
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        // SAFETY: SSE2 is part of x86-64. Each step reads and writes four pixels from `c`, and
        // the lengths checked above cover them. None of the accesses need alignment.
        unsafe {
            let zero = _mm_setzero_si128();
            let half = _mm_set1_epi16(128);
            let full = _mm_set1_epi16(255);
            // v / 255 for products of two bytes.
            let over_255 = |v: __m128i| {
                let v = _mm_add_epi16(v, half);
                _mm_srli_epi16::<8>(_mm_add_epi16(v, _mm_srli_epi16::<8>(v)))
            };
            let part = |s: __m128i, k: __m128i, b: __m128i| {
                let s = over_255(_mm_mullo_epi16(s, k));
                let a = _mm_shufflehi_epi16::<0xff>(_mm_shufflelo_epi16::<0xff>(s));
                _mm_add_epi16(s, over_255(_mm_mullo_epi16(b, _mm_sub_epi16(full, a))))
            };
            while c + 4 <= n {
                let s = _mm_loadu_si128(content.as_ptr().add(c * 4).cast());
                let b = _mm_loadu_si128(back.as_ptr().add(c).cast());
                let p = if _mm_movemask_epi8(_mm_cmpeq_epi8(s, zero)) == 0xffff {
                    b
                } else {
                    let k = _mm_loadu_si128(keep.as_ptr().add(c).cast());
                    let low = part(_mm_unpacklo_epi8(s, zero), _mm_unpacklo_epi8(k, zero), _mm_unpacklo_epi8(b, zero));
                    let high = part(_mm_unpackhi_epi8(s, zero), _mm_unpackhi_epi8(k, zero), _mm_unpackhi_epi8(b, zero));
                    _mm_packus_epi16(low, high)
                };
                _mm_storeu_si128(out.as_mut_ptr().add(c * 4).cast(), p);
                c += 4;
            }
        }
    }
    while c < n {
        let s = scaled(read(content, c), of_256(keep[c] & 255));
        put(out, c, packed_over(s, back[c]));
        c += 1;
    }
}

/* =========================================================================
   Surfaces
   ========================================================================= */

/// A reusable pixel buffer that only grows.
#[derive(Default)]
struct Canvas {
    surface: Option<ImageSurface>,
}

impl Canvas {
    fn prepare(&mut self, cols: usize, rows: usize, device: f64, clear: bool) -> Result<&mut ImageSurface, cairo::Error> {
        let fits = self
            .surface
            .as_ref()
            .is_some_and(|s| s.width() as usize >= cols && s.height() as usize >= rows);
        if !fits {
            let (w, h) = self.surface.as_ref().map_or((0, 0), |s| (s.width(), s.height()));
            // Leave room for the next frames of a growing pane.
            let w = w.max((cols + cols / 4 + 32) as i32);
            let h = h.max((rows + rows / 4 + 32) as i32);
            self.surface = Some(ImageSurface::create(Format::ARgb32, w, h)?);
        } else if clear {
            let surface = self.surface.as_mut().expect("checked above");
            let stride = surface.stride() as usize;
            let mut data = pixels(surface)?;
            for row in data.chunks_mut(stride).take(rows) {
                row[..cols * 4].fill(0);
            }
        }
        let surface = self.surface.as_mut().expect("created above");
        surface.set_device_scale(device, device);
        Ok(surface)
    }
}

fn pixels(surface: &mut ImageSurface) -> Result<cairo::ImageSurfaceData<'_>, cairo::Error> {
    surface.data().map_err(|_| cairo::Error::SurfaceTypeMismatch)
}

#[derive(Default)]
struct Scratch {
    content: Canvas,
    out: Canvas,
    columns: Columns,
    profile: Profile,
    strip: Strip,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
    static BUFFER: RefCell<Canvas> = RefCell::new(Canvas::default());
    static BEAD: RefCell<(Canvas, Profile)> = RefCell::new(Default::default());
    static POUR: RefCell<Option<ImageSurface>> = const { RefCell::new(None) };
}

/// A whole-pixel box on the target, and how to get from its pixels to logical units.
#[derive(Clone, Copy)]
struct Frame {
    /// Position on the target in units of its own transform.
    x: f64,
    y: f64,
    /// Transform of the caller, and pixels per unit of that transform.
    scale: f64,
    origin: (f64, f64),
    device: f64,
    cols: usize,
    rows: usize,
}

impl Frame {
    fn new(cr: &Context, (x, y, w, h): (f64, f64, f64, f64)) -> Option<Self> {
        let m = cr.matrix();
        let (device, _) = cr.target().device_scale();
        let device = if device.is_finite() && device > 0.0 { device } else { 1.0 };
        let scale = m.xx();
        if !scale.is_finite() || scale <= 0.0 || !(w > 0.0 && h > 0.0) {
            return None;
        }
        let left = (m.x0() + x * scale).floor();
        let top = (m.y0() + y * scale).floor();
        let cols = ((m.x0() + (x + w) * scale).ceil() - left) * device;
        let rows = ((m.y0() + (y + h) * scale).ceil() - top) * device;
        (cols.is_finite() && rows.is_finite() && cols <= 16_000.0 && rows <= 16_000.0).then_some(Self {
            x: left,
            y: top,
            scale,
            origin: (m.x0(), m.y0()),
            device,
            cols: (cols.ceil() as usize).max(2),
            rows: (rows.ceil() as usize).max(2),
        })
    }

    /// Pixels per logical unit.
    fn density(&self) -> f64 {
        self.scale * self.device
    }

    fn logical_x(&self, pixel: f64) -> f64 {
        (self.x + pixel / self.device - self.origin.0) / self.scale
    }

    fn logical_y(&self, pixel: f64) -> f64 {
        (self.y + pixel / self.device - self.origin.1) / self.scale
    }

    /// Position among the pixel centres of the box.
    fn pixel_x(&self, logical: f64) -> f64 {
        (logical * self.scale + self.origin.0 - self.x) * self.device - 0.5
    }

    fn pixel_y(&self, logical: f64) -> f64 {
        (logical * self.scale + self.origin.1 - self.y) * self.device - 0.5
    }

    /// A context on `surface` that draws in the caller's logical units.
    fn context(&self, surface: &ImageSurface) -> Result<Context, cairo::Error> {
        let cr = Context::new(surface)?;
        cr.rectangle(0.0, 0.0, self.cols as f64 / self.device, self.rows as f64 / self.device);
        cr.clip();
        cr.translate(self.origin.0 - self.x, self.origin.1 - self.y);
        cr.scale(self.scale, self.scale);
        Ok(cr)
    }

    fn paint(&self, cr: &Context, surface: &ImageSurface, operator: Operator) -> Result<(), cairo::Error> {
        cr.save()?;
        cr.identity_matrix();
        cr.set_source_surface(surface, self.x, self.y)?;
        cr.source().set_filter(Filter::Nearest);
        cr.set_operator(operator);
        cr.rectangle(self.x, self.y, self.cols as f64 / self.device, self.rows as f64 / self.device);
        cr.fill()?;
        cr.restore()
    }
}

/// Draw through an image buffer when the caller needs [`bead`], which reads what is below it.
/// `bounds` is `(x, y, width, height)` in the caller's units.
pub fn buffered(
    cr: &Context,
    bounds: (f64, f64, f64, f64),
    draw: impl FnOnce(&Context) -> Result<(), cairo::Error>,
) -> Result<(), cairo::Error> {
    let Some(frame) = Frame::new(cr, bounds) else {
        return draw(cr);
    };
    let mut canvas = BUFFER.with(|b| std::mem::take(&mut *b.borrow_mut()));
    let result = (|| {
        let surface = canvas.prepare(frame.cols, frame.rows, frame.device, true)?;
        draw(&frame.context(surface)?)?;
        frame.paint(cr, surface, Operator::Over)
    })();
    BUFFER.with(|b| *b.borrow_mut() = canvas);
    result
}

/* =========================================================================
   Pane
   ========================================================================= */

/// Table entries per logical unit of distance.
const STEPS: f32 = 16.0;

/// Depth of the strip that gets exact shading: the outline, the hairline and its light.
const RIM_DEPTH: f32 = 3.2;

/// Coverage of a soft-edged band of `width` centred on zero, at `scale` pixels per unit.
fn band(distance: f64, width: f64, scale: f64) -> f64 {
    unit(0.5 - (distance.abs() - width * 0.5) * scale)
}

/// A function of distance, sampled finely enough to replace the exact curve.
struct Curve {
    values: Vec<f32>,
    from: f32,
}

impl Curve {
    fn new(from: f64, to: f64, f: impl Fn(f64) -> f64) -> Self {
        let count = ((to - from) * f64::from(STEPS)).ceil() as usize + 2;
        let values = (0..count).map(|i| f(from + i as f64 / f64::from(STEPS)) as f32).collect();
        Self { values, from: from as f32 }
    }

    #[inline(always)]
    fn at(&self, d: f32) -> f32 {
        let i = ((d - self.from) * STEPS + 0.5).max(0.0) as usize;
        self.values[i.min(self.values.len() - 1)]
    }
}

/// What a pixel at a given depth is made of.
#[derive(Clone, Copy, Default)]
struct Depth {
    /// Strength of the content, how far it bends in pixels, and its fade at the bottom edge.
    keep: f32,
    bend: f32,
    bottom: f32,
    rim: f32,
    narrow: f32,
    wide: f32,
    /// Alpha of the application's shadow and of the wide one, out of 255.
    step: u8,
    cast: u8,
}

/// Everything about the material that depends only on distance, sampled once per frame.
struct Tables {
    depth: Vec<Depth>,
    len: usize,
    origin: f32,
    density: f32,
    bevel: f64,
    /// Depth past which a pixel is plain fill and content.
    calm: f32,
    /// First entries of the exact strip, of the pixels past the outline and of plain shadow. A
    /// hairline can reach past the outline.
    exact_from: i32,
    outside_from: i32,
    shadow_from: i32,
    falloff: Falloff,
    fill: Px,
    fill_packed: u32,
    rim: Px,
    shades: Vec<u32>,
    glossy: bool,
    fades: bool,
}

impl Tables {
    fn new(shape: &Shape, glass: &Glass, density: f64) -> Self {
        let lift = unit(glass.lift);
        let gloss = unit(glass.gloss);
        let shine = gloss * lift;
        let short = shape.width.min(shape.height);
        let body = if shape.hole > 0.5 { short * 0.5 - shape.hole } else { short };
        let bevel = lerp(1.0, 26.0, lift).min(body * 0.32).max(0.5);
        let calm = bevel.max(f64::from(RIM_DEPTH)) + 0.5;
        let origin = -calm - 0.5;
        let glow = |d: f64, width: f64| (-((d + width * 0.9) / width).powi(2)).exp();
        let cast = lerp(0.09, 0.26, gloss) * lift;
        let bottom_fade = unit(glass.bottom_fade);
        let soft = 0.5 / density;
        let rim_end = (glass.rim_offset + glass.rim_width * 0.5).max(0.0) + soft;
        let len = ((CAST_REACH + CAST_DROP + 1.0 - origin) * f64::from(STEPS)) as usize;
        let depth = (0..len)
            .map(|i| {
                let d = origin + i as f64 / f64::from(STEPS);
                let mut entry = Depth::default();
                if d < rim_end.max(1.0) {
                    let curve = (1.0 - unit(-d / bevel)).powi(3);
                    // The app clips its content one unit inside the outline.
                    let inside = unit(0.5 - (d + 1.0) * density);
                    entry.keep = ((1.0 - 0.55 * lift * curve) * inside) as f32;
                    // Matte glass does not bend its content.
                    entry.bend = (curve * 0.6 * shine * lift * bevel * density) as f32;
                    entry.bottom = (0.96 * bottom_fade * smoothstep(-bevel, -(2.0_f64.min(bevel * 0.5)), d)) as f32;
                    entry.rim = (glass.rim_alpha * band(d - glass.rim_offset, glass.rim_width, density)) as f32;
                    entry.narrow = (0.88 * shine * glow(d, 0.95)) as f32;
                    entry.wide = (0.16 * shine * glow(d, 5.0)) as f32;
                }
                let clear = glass
                    .shadow_steps
                    .iter()
                    .fold(1.0, |k, &(at, width, alpha)| k * (1.0 - alpha * band(d - at, width, density)));
                entry.step = ((1.0 - clear) * 255.0 + 0.5) as u8;
                // The last units before its reach fade out, so the wide shadow has no visible end.
                let end = smoothstep(CAST_REACH, CAST_REACH - 7.0, d);
                entry.cast = (cast * (-(d.max(0.0) / 12.0).powi(2)).exp() * end * 255.0 + 0.5) as u8;
                entry
            })
            .collect();
        let fill = premultiplied(glass.fill, glass.fill_alpha * (1.0 - 0.30 * shine));
        let entry = |d: f32| ((d - origin as f32) * STEPS + 0.5) as i32;
        Self {
            depth,
            len,
            origin: origin as f32,
            density: density as f32,
            bevel,
            calm: calm as f32,
            exact_from: entry(-RIM_DEPTH),
            outside_from: entry(soft as f32) + 1,
            shadow_from: entry(rim_end as f32) + 1,
            falloff: Falloff::new(glass, bevel, density, cast),
            fill,
            fill_packed: pack(fill),
            rim: premultiplied(glass.rim, 1.0),
            shades: (0..=255).map(|a| pack(premultiplied(glass.shadow, f64::from(a) / 255.0))).collect(),
            glossy: shine > 0.0,
            fades: bottom_fade > 0.004,
        }
    }

    /// The app draws its shadow one unit lower, and the wide shadow falls further below. The app's
    /// own shadow stays out of a hole.
    #[inline(always)]
    fn shade(&self, at: i32, ny: f32, in_hole: bool) -> u32 {
        let last = self.len as i32 - 1;
        let entry = |drop: f32| &self.depth[(at - (ny * drop * STEPS) as i32).clamp(0, last) as usize];
        let step = if in_hole { 0 } else { u32::from(entry(1.0).step) };
        let cast = u32::from(entry(CAST_DROP as f32).cast);
        self.shades[(step + cast - ((step * cast + 128) >> 8)).min(255) as usize]
    }
}

/// The parts of [`Tables`] that are smooth enough to be worked out for many pixels at once.
#[derive(Clone, Copy)]
struct Falloff {
    density: f32,
    /// Place, half width and strength of each step of the application's shadow.
    steps: [(f32, f32, f32); 3],
    cast: f32,
    shadow: [f32; 3],
    fill: Px,
    wide: f32,
    /// How much the edge weakens the content, and how far it bends it in pixels.
    dim: f32,
    bend: f32,
    per_bevel: f32,
    bottom: f32,
    fade_from: f32,
    per_fade: f32,
}

/// Round a value between 0 and 255 to a whole number, in a way that suits vector code.
#[inline(always)]
fn whole(v: f32) -> u32 {
    (v + 8_388_608.0).to_bits() & 255
}

impl Falloff {
    fn new(glass: &Glass, bevel: f64, density: f64, cast: f64) -> Self {
        let lift = unit(glass.lift);
        let shine = unit(glass.gloss) * lift;
        let (r, g, b) = glass.shadow;
        let fade_to = -(2.0_f64.min(bevel * 0.5));
        Self {
            density: density as f32,
            steps: glass.shadow_steps.map(|(at, width, alpha)| (at as f32, (width * 0.5) as f32, alpha as f32)),
            cast: cast as f32,
            shadow: [b as f32, g as f32, r as f32],
            fill: premultiplied(glass.fill, glass.fill_alpha * (1.0 - 0.30 * shine)),
            wide: (0.16 * shine) as f32,
            dim: (0.55 * lift) as f32,
            bend: (0.6 * shine * lift * bevel * density) as f32,
            per_bevel: (1.0 / bevel) as f32,
            bottom: (0.96 * unit(glass.bottom_fade)) as f32,
            fade_from: -bevel as f32,
            per_fade: (1.0 / (fade_to + bevel)) as f32,
        }
    }

    /// Pixels past the outline: the application's shadow and the wide one below it.
    #[inline(always)]
    fn outside(&self, stepped: bool, d: &[f32], ny: &[f32], back: &mut [u32], keep: &mut [u32]) {
        let n = d.len();
        let (ny, back) = (&ny[..n], &mut back[..n]);
        let on = if stepped { 1.0 } else { 0.0 };
        for i in 0..n {
            let near = d[i] - ny[i];
            let mut clear = 1.0;
            for (at, half, alpha) in self.steps {
                let cover = 0.5 - ((near - at).abs() - half) * self.density;
                clear *= 1.0 - on * alpha * cover.clamp(0.0, 1.0);
            }
            let far = (d[i] - ny[i] * CAST_DROP as f32).max(0.0);
            let z = (far * far * (1.0 / 144.0)).min(2.8);
            // A polynomial for exp(-z) up to the reach of the shadow.
            let fall = 0.99828 + z * (-0.98049 + z * (0.44697 + z * (-0.10865 + z * 0.01123)));
            // The last units before its reach fade out, so the wide shadow has no visible end.
            let end = ((CAST_REACH as f32 - far) * (1.0 / 7.0)).clamp(0.0, 1.0);
            clear *= 1.0 - self.cast * fall * end * end * (3.0 - 2.0 * end);
            let alpha = (1.0 - clear) * 255.0;
            back[i] = whole(self.shadow[0] * alpha)
                | whole(self.shadow[1] * alpha) << 8
                | whole(self.shadow[2] * alpha) << 16
                | whole(alpha) << 24;
        }
        keep[..n].fill(0);
    }

    /// Pixels between the hairline and the calm middle: a faint glow, and content that weakens
    /// and bends toward the edge.
    #[inline(always)]
    fn inside(&self, seen: [&[f32]; 3], back: &mut [u32], keep: &mut [u32], bend: &mut [f32]) {
        let n = seen[0].len();
        let (d, ny, facing) = (seen[0], &seen[1][..n], &seen[2][..n]);
        let (back, keep, bend) = (&mut back[..n], &mut keep[..n], &mut bend[..n]);
        for i in 0..n {
            let t = (1.0 + d[i] * self.per_bevel).clamp(0.0, 1.0);
            let curve = t * t * t;
            let z = (d[i] + 4.5) * (1.0 / 5.0);
            // 1 / (1 + z / 16)^16 stands in for exp(-z).
            let glow = 1.0 / (1.0 + z * z * (1.0 / 16.0));
            let glow = glow * glow;
            let glow = glow * glow;
            let glow = glow * glow;
            let glow = facing[i] * self.wide * glow * glow;
            let lit = |v: f32| whole(v + (255.0 - v) * glow);
            back[i] = lit(self.fill[0]) | lit(self.fill[1]) << 8 | lit(self.fill[2]) << 16 | lit(self.fill[3]) << 24;
            let low = ((d[i] - self.fade_from) * self.per_fade).clamp(0.0, 1.0);
            let fade = 1.0 - ny[i].max(0.0) * self.bottom * low * low * (3.0 - 2.0 * low);
            keep[i] = whole((1.0 - self.dim * curve) * fade * 255.0) * 0x0101_0101;
            bend[i] = curve * self.bend;
        }
    }
}

/// One row of the pane without its content, and how strongly the content shows through.
#[derive(Default)]
struct Strip {
    back: Vec<u32>,
    keep: Vec<u32>,
    /// How far the content of each column bends, in pixels.
    bend: Vec<f32>,
    /// Content after bending, for the columns that need it.
    bent: Vec<u8>,
}

impl Strip {
    fn resize(&mut self, cols: usize) {
        self.back.resize(cols, 0);
        self.keep.resize(cols, 0);
        self.bend.resize(cols, 0.0);
        self.bent.resize(cols * 4, 0);
    }

    /// `hole` are the columns of the row that lie in the hole.
    fn shade(&mut self, tables: &Tables, profile: &Profile, range: Range<usize>, hole: &Range<usize>) {
        // Neighbouring columns mostly need the same kind of work, so take them in runs.
        let kind = |at: i32| (at >= tables.exact_from) as u8 + (at >= tables.shadow_from) as u8;
        let mut from = range.start;
        while from < range.end {
            let of = kind(profile.at[from]);
            let length = profile.at[from..range.end].iter().take_while(|&&at| kind(at) == of).count();
            let run = from..from + length;
            from = run.end;
            let in_hole = hole.contains(&run.start);
            let falloff = tables.falloff;
            let (d, ny) = (&profile.d[run.clone()], &profile.ny[run.clone()]);
            let (back, keep) = (&mut self.back[run.clone()], &mut self.keep[run.clone()]);
            match of {
                2 => outside(falloff, !in_hole, d, ny, back, keep),
                1 => {
                    for c in run {
                        self.rim(tables, profile, c, in_hole);
                    }
                }
                _ => {
                    let seen = [d, ny, &profile.facing[run.clone()]];
                    inside(falloff, seen, back, keep, &mut self.bend[run]);
                }
            }
        }

        fn outside(f: Falloff, stepped: bool, d: &[f32], ny: &[f32], back: &mut [u32], keep: &mut [u32]) {
            vectorised!(
                f.outside(stepped, d, ny, back, keep),
                f: Falloff, stepped: bool, d: &[f32], ny: &[f32], back: &mut [u32], keep: &mut [u32]
            )
        }
        fn inside(f: Falloff, seen: [&[f32]; 3], back: &mut [u32], keep: &mut [u32], bend: &mut [f32]) {
            vectorised!(
                f.inside(seen, back, keep, bend),
                f: Falloff, seen: [&[f32]; 3], back: &mut [u32], keep: &mut [u32], bend: &mut [f32]
            )
        }
    }

    /// One exactly shaded pixel at the outline: its soft edge, the hairline and its light.
    #[inline(always)]
    fn rim(&mut self, tables: &Tables, profile: &Profile, c: usize, in_hole: bool) {
        let soft = 0.5 / tables.density;
        let (at, d, ny) = (profile.at[c], profile.d[c], profile.ny[c]);
        let depth = &tables.depth[at as usize];
        let mut keep = depth.keep;
        if tables.fades {
            keep *= 1.0 - ny.max(0.0) * depth.bottom;
        }
        let mut p = tables.fill;
        let mut cover = 1.0;
        if d > -soft {
            cover = (0.5 - d * tables.density).clamp(0.0, 1.0);
            let under = tables.shade(at.max(tables.outside_from), ny, in_hole);
            p = blend(unpack(under), p, cover);
            keep *= cover;
        }
        // The hairline has its own soft edge, so it goes on last, as the app draws it.
        p = over(times(tables.rim, depth.rim), p);
        if tables.glossy {
            p = lit(p, LIGHT, profile.facing[c] * depth.narrow * cover);
            p = lit(p, LIGHT, profile.facing[c] * depth.wide * cover);
        }
        self.back[c] = pack(p);
        self.keep[c] = (keep * 255.0 + 0.5) as u32 * 0x0101_0101;
        self.bend[c] = depth.bend;
    }
}

/// Paint a moving pane and the content it carries.
///
/// `content` draws in the caller's logical units. It is clipped to the pane and eased into its
/// edge.
pub fn shell(
    cr: &Context,
    shape: &Shape,
    glass: &Glass,
    content: impl FnOnce(&Context) -> Result<(), cairo::Error>,
) -> Result<(), cairo::Error> {
    if glass.opacity <= 0.002 || shape.width <= 0.5 || shape.height <= 0.5 {
        return Ok(());
    }
    let Some(frame) = Frame::new(cr, shape.bounds()) else {
        return Ok(());
    };
    // Taken out while drawing, so content may itself use a lens.
    let mut scratch = SCRATCH.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let result = (|| {
        let layer = scratch.content.prepare(frame.cols, frame.rows, frame.device, true)?;
        content(&frame.context(layer)?)?;
        let out = scratch.out.prepare(frame.cols, frame.rows, frame.device, false)?;
        compose(&frame, shape, glass, layer, out, &mut scratch.columns, &mut scratch.profile, &mut scratch.strip)?;
        frame.paint(cr, out, Operator::Over)
    })();
    SCRATCH.with(|s| *s.borrow_mut() = scratch);
    result
}

#[allow(clippy::too_many_arguments)]
fn compose(
    frame: &Frame,
    shape: &Shape,
    glass: &Glass,
    layer: &mut ImageSurface,
    out: &mut ImageSurface,
    columns: &mut Columns,
    profile: &mut Profile,
    strip: &mut Strip,
) -> Result<(), cairo::Error> {
    let (cols, rows) = (frame.cols, frame.rows);
    profile.resize(cols);
    strip.resize(cols);
    columns.fill(shape, cols, |c| frame.logical_x(c + 0.5));
    let tables = Tables::new(shape, glass, frame.density());
    let field = Field::new(shape, tables.bevel);
    let opacity = of_256((unit(glass.opacity) * 255.0 + 0.5) as u32);

    let (stride_in, stride_out) = (layer.stride() as usize, out.stride() as usize);
    let source = pixels(layer)?;
    let mut target = pixels(out)?;
    let source = Source { data: &source, stride: stride_in, cols, rows };
    let middle = frame.pixel_x(shape.cx);
    let span = |half: f32| {
        let half = f64::from(half) * frame.density();
        let from = (middle - half).ceil().clamp(0.0, cols as f64) as usize;
        let to = ((middle + half).floor() + 1.0).clamp(0.0, cols as f64) as usize;
        from..to.max(from)
    };

    let mut previous: Option<Row> = None;
    for y in 0..rows {
        let row = field.row((frame.logical_y(y as f64 + 0.5) - shape.cy) as f32);
        let line = &mut target[y * stride_out..y * stride_out + cols * 4];
        let reach = row.painted_half(CAST_REACH as f32);
        let painted = if reach > 0.0 { span(reach) } else { 0..0 };
        line[..painted.start * 4].fill(0);
        line[painted.end * 4..].fill(0);

        // Calm columns need no shading. A hole splits them in two.
        let mut calm = [painted.end..painted.end, painted.end..painted.end];
        if let Some(half) = row.calm_half(tables.calm) {
            let inner = span(half);
            let hole = field.hole + tables.calm;
            if field.hole > 0.0 && row.ady < hole {
                let gap = span((hole * hole - row.dy * row.dy).sqrt());
                calm = [inner.start..gap.start.max(inner.start), gap.end.min(inner.end)..inner.end];
            } else {
                calm[0] = inner;
            }
        }
        let hole = if row.ady < field.hole {
            span((field.hole * field.hole - row.dy * row.dy).sqrt())
        } else {
            0..0
        };
        let edges = [
            painted.start..calm[0].start.clamp(painted.start, painted.end),
            calm[0].end.min(painted.end)..calm[1].start.max(calm[0].end).min(painted.end),
            calm[1].end.min(painted.end)..painted.end,
        ];

        if !previous.is_some_and(|p| p.repeats(&row, tables.calm)) {
            for range in edges.iter().filter(|r| !r.is_empty()) {
                row.profile(columns, range.clone(), &tables, profile);
                strip.shade(&tables, profile, range.clone(), &hole);
            }
            for range in calm.iter().filter(|r| !r.is_empty()) {
                strip.back[range.clone()].fill(tables.fill_packed);
                strip.keep[range.clone()].fill(u32::MAX);
            }
        }
        previous = Some(row);

        let mut content = source.row(y);
        if tables.glossy {
            strip.bent.copy_from_slice(content);
            for c in edges.iter().flat_map(Clone::clone) {
                let bend = strip.bend[c];
                // Less than a fifth of a pixel does not show.
                if bend > 0.2 && strip.keep[c] != 0 {
                    let (x, y) = (c as f32 - profile.nx[c] * bend, y as f32 - profile.ny[c] * bend);
                    put(&mut strip.bent, c, source.sample(x, y));
                }
            }
            content = &strip.bent;
        }
        let bytes = painted.start * 4..painted.end * 4;
        blend_row(&mut line[bytes.clone()], &content[bytes], &strip.back[painted.clone()], &strip.keep[painted.clone()]);
        if opacity < 256 {
            for c in painted {
                let p = read(line, c);
                put(line, c, scaled(p, opacity));
            }
        }
    }
    Ok(())
}

/* =========================================================================
   Bead
   ========================================================================= */

/// Lay a small lens over what has been drawn so far.
///
/// `centre` is the point the magnification grows from. The target has to be an image surface
/// without an offset, which [`buffered`] and the content of a [`shell`] provide. Any other
/// target is left as it is.
pub fn bead(cr: &Context, outline: &Outline, centre: (f64, f64), look: Bead) -> Result<(), cairo::Error> {
    const PAD: f64 = 7.0;
    let lift = unit(look.lift) * unit(look.opacity);
    if lift <= 0.004 {
        return Ok(());
    }
    let Ok(target) = ImageSurface::try_from(cr.target()) else {
        return Ok(());
    };
    if target.device_offset() != (0.0, 0.0) {
        return Ok(());
    }
    let (x, y, w, h) = outline.bounds();
    let Some(mut frame) = Frame::new(cr, (x - PAD, y - PAD, w + PAD * 2.0, h + PAD * 2.0)) else {
        return Ok(());
    };
    // Keep the box on the target.
    let device = frame.device;
    let right = (frame.x + frame.cols as f64 / device).min((f64::from(target.width()) / device).floor());
    let bottom = (frame.y + frame.rows as f64 / device).min((f64::from(target.height()) / device).floor());
    (frame.x, frame.y) = (frame.x.max(0.0), frame.y.max(0.0));
    if right - frame.x < 2.0 || bottom - frame.y < 2.0 {
        return Ok(());
    }
    frame.cols = ((right - frame.x) * device) as usize;
    frame.rows = ((bottom - frame.y) * device) as usize;

    let (mut canvas, mut profile) = BEAD.with(|b| std::mem::take(&mut *b.borrow_mut()));
    let result = (|| {
        let out = canvas.prepare(frame.cols, frame.rows, device, false)?;
        shade_bead(&frame, outline, centre, look, lift, &target, out, &mut profile)?;
        frame.paint(cr, out, Operator::Source)
    })();
    BEAD.with(|b| *b.borrow_mut() = (canvas, profile));
    result
}

#[allow(clippy::too_many_arguments)]
fn shade_bead(
    frame: &Frame,
    outline: &Outline,
    centre: (f64, f64),
    look: Bead,
    lift: f64,
    target: &ImageSurface,
    out: &mut ImageSurface,
    profile: &mut Profile,
) -> Result<(), cairo::Error> {
    fn measure(outline: &Outline, across: &[f32], y: f64, profile: &mut Profile) {
        vectorised!(
            outline.measure(across, y, profile),
            outline: &Outline, across: &[f32], y: f64, profile: &mut Profile
        )
    }

    let skin = Skin::new(&look, lift, frame.density(), 0.05);
    let (cols, rows) = (frame.cols, frame.rows);
    let across: Vec<f32> = (0..cols).map(|c| frame.logical_x(c as f64 + 0.5) as f32).collect();
    let (mx, my) = (frame.pixel_x(centre.0) as f32, frame.pixel_y(centre.1) as f32);
    profile.resize(cols);

    let (left, top) = ((frame.x * frame.device) as usize, (frame.y * frame.device) as usize);
    let (stride_in, stride_out) = (target.stride() as usize, out.stride() as usize);
    let mut data = pixels(out)?;
    target.flush();
    let shade = |seen: &[u8]| {
        let source = Source { data: &seen[top * stride_in + left * 4..], stride: stride_in, cols, rows };
        for y in 0..rows {
            let was = source.row(y);
            let row = &mut data[y * stride_out..y * stride_out + cols * 4];
            row.copy_from_slice(was);
            measure(outline, &across, frame.logical_y(y as f64 + 0.5), profile);
            for c in 0..cols {
                let d = profile.d[c];
                if d > Skin::REACH {
                    continue;
                }
                let (nx, ny) = (profile.nx[c], profile.ny[c]);
                let p = skin.pixel(d, nx, ny, read(was, c), |z, m| {
                    source.sample(mx + (c as f32 - mx) * z - nx * m, my + (y as f32 - my) * z - ny * m)
                });
                put(row, c, p);
            }
        }
    };
    target.with_data(shade).map_err(|_| cairo::Error::SurfaceTypeMismatch)
}

/// How a small lens changes the pixels near its outline, by distance.
struct Skin {
    zoom: Curve,
    bend: Curve,
    tinted: Curve,
    edge: Curve,
    echo: Curve,
    below: Curve,
    tint: Px,
    tint_packed: u32,
    tint_light: [f32; 3],
    milk: Px,
    milk_packed: u32,
    density: f32,
}

impl Skin {
    /// Furthest a lens darkens its surroundings, in logical units.
    const REACH: f32 = 7.0;

    /// `density` is pixels per logical unit and `milk` how much the body brightens at full shine.
    fn new(look: &Bead, lift: f64, density: f64, milk: f64) -> Self {
        let gloss = unit(look.gloss);
        let shine = gloss * lift;
        let bevel = look.bevel.max(0.5);
        let inward = |d: f64| unit(-d / bevel);
        let curve = |d: f64| (1.0 - inward(d)).powi(3);
        let inner = |f: &dyn Fn(f64) -> f64| Curve::new(-bevel.max(f64::from(RIM_DEPTH)) - 1.0, 1.0, f);
        // Under a third of the bevel. Beyond that the bend folds back and mirrors letters.
        let reach = bevel * lift * (0.9 * gloss).min(0.29) * density;
        let tint = premultiplied(look.tint, 1.0);
        let milk = (milk * shine * 255.0) as f32;
        let milk = [LIGHT[0] * milk, LIGHT[1] * milk, LIGHT[2] * milk, milk];
        Self {
            zoom: inner(&|d| lerp(1.0, 1.0 / look.zoom.max(0.1), lift * smoothstep(0.0, 0.9, inward(d)))),
            bend: inner(&|d| curve(d) * reach),
            tinted: inner(&|d| look.tint_alpha * lift * lerp(0.7, 1.35, curve(d))),
            edge: inner(&|d| 0.90 * shine * (-((d + 0.72 * 0.9) / 0.72).powi(2)).exp()),
            echo: inner(&|d| 0.22 * shine * curve(d)),
            below: Curve::new(-2.0, 8.5, |d| 0.30 * shine * (-(d.max(0.0) / 2.8).powi(2)).exp()),
            tint,
            tint_packed: pack(tint),
            tint_light: [tint[0] / 255.0, tint[1] / 255.0, tint[2] / 255.0],
            milk,
            milk_packed: pack(milk),
            density: density as f32,
        }
    }

    /// The pixel at distance `d` with its normal. `was` is what lies there without the lens, and
    /// `seen` samples what the lens shows for a zoom and a bend in pixels.
    #[inline(always)]
    fn pixel(&self, d: f32, nx: f32, ny: f32, was: u32, seen: impl Fn(f32, f32) -> u32) -> u32 {
        let soft = 0.5 / self.density;
        let dark = |d: f32| (self.below.at(d - 1.4 * ny) * 255.0 + 0.5) as u32;
        if d >= soft {
            return packed_over(dark(d) << 24, was);
        }
        let seen = seen(self.zoom.at(d), self.bend.at(d));
        let stain = self.tinted.at(d);
        let glow = self.echo.at(d) * (ny + 0.25).clamp(0.0, 1.0);
        if d < -RIM_DEPTH {
            let mut p = seen;
            if stain > 0.002 {
                p = packed_over(scaled(self.tint_packed, (stain * 256.0) as u32), p);
            }
            p = packed_over(self.milk_packed, p);
            if glow > 0.004 {
                p = pack(lit(unpack(p), self.tint_light, glow));
            }
            return p;
        }
        let mut p = over(self.milk, over(times(self.tint, stain), unpack(seen)));
        p = lit(p, LIGHT, light_facing(nx, ny) * self.edge.at(d));
        p = lit(p, self.tint_light, glow);
        if d > -soft {
            let under = packed_over(dark(d) << 24, was);
            p = blend(unpack(under), p, 0.5 - d * self.density);
        }
        pack(p)
    }
}

/* =========================================================================
   Pour
   ========================================================================= */

/// Two views of the same size, one flowing over the other behind a round, liquid front.
#[derive(Clone, Copy)]
pub struct Pour<'a> {
    pub below: &'a ImageSurface,
    pub above: &'a ImageSurface,
    /// Where the front comes from, in logical units from the pictures' top left corner.
    pub centre: (f64, f64),
    pub radius: f64,
    /// The front stays below this, in the same units as `centre`. Above it `below` shows.
    pub top: f64,
    /// Pixels of the pictures per logical unit.
    pub density: f64,
}

/// Compose a [`Pour`] and hand the finished picture to `paint`. Only the front itself is shaded;
/// the rest is copied, so a front across a whole menu costs little more than showing one picture.
pub fn pour(
    pour: &Pour,
    look: Bead,
    paint: impl FnOnce(&ImageSurface) -> Result<(), cairo::Error>,
) -> Result<(), cairo::Error> {
    let (cols, rows) = (pour.below.width() as usize, pour.below.height() as usize);
    if (pour.above.width() as usize, pour.above.height() as usize) != (cols, rows) || cols < 2 || rows < 2 {
        return Err(cairo::Error::InvalidSize);
    }
    let kept = POUR.with(|p| p.borrow_mut().take());
    // Exactly the size of the pictures, because `paint` gets the whole surface.
    let mut out = match kept.filter(|s| (s.width() as usize, s.height() as usize) == (cols, rows)) {
        Some(surface) => surface,
        None => ImageSurface::create(Format::ARgb32, cols as i32, rows as i32)?,
    };
    let (sx, sy) = pour.below.device_scale();
    out.set_device_scale(sx, sy);
    let result = (|| {
        pour.below.flush();
        pour.above.flush();
        let stride_out = out.stride() as usize;
        let mut data = pixels(&mut out)?;
        let (stride_below, stride_above) = (pour.below.stride() as usize, pour.above.stride() as usize);
        let mut inner = Ok(());
        let outer = pour.below.with_data(|below| {
            inner = pour.above.with_data(|above| {
                let below = Source { data: below, stride: stride_below, cols, rows };
                let above = Source { data: above, stride: stride_above, cols, rows };
                compose_pour(pour, &look, &below, &above, &mut data, stride_out);
            });
        });
        drop(data);
        outer.and(inner).map_err(|_| cairo::Error::SurfaceTypeMismatch)?;
        paint(&out)
    })();
    POUR.with(|p| *p.borrow_mut() = Some(out));
    result
}

fn compose_pour(pour: &Pour, look: &Bead, below: &Source, above: &Source, out: &mut [u8], stride: usize) {
    let (cols, density) = (below.cols, pour.density);
    let skin = Skin::new(look, unit(look.lift) * unit(look.opacity), density, 0.0);
    let reach = f64::from(Skin::REACH);
    let depth = look.bevel.max(f64::from(RIM_DEPTH)) + 0.5;
    let (mx, my) = (pour.centre.0 * density - 0.5, pour.centre.1 * density - 0.5);
    // Columns whose centres lie within `radius` of the middle, in pixels.
    let chord = |radius: f64, dy: f64| -> Range<usize> {
        let half = radius * radius - dy * dy;
        if radius <= 0.0 || half <= 0.0 {
            return 0..0;
        }
        let half = half.sqrt();
        let from = (mx - half).ceil().clamp(0.0, cols as f64) as usize;
        let to = ((mx + half).floor() + 1.0).clamp(0.0, cols as f64) as usize;
        from..to.max(from)
    };
    let per_pixel = (1.0 / density) as f32;
    let radius = (pour.radius * density) as f32;
    for y in 0..below.rows {
        let row = &mut out[y * stride..y * stride + cols * 4];
        let (under, over) = (below.row(y), above.row(y));
        let dy = y as f64 - my;
        let outer = chord((pour.radius + reach) * density, dy);
        if outer.is_empty() || (y as f64) < pour.top * density {
            row.copy_from_slice(under);
            continue;
        }
        let mut inner = chord((pour.radius - depth) * density, dy);
        if inner.is_empty() {
            inner = outer.end..outer.end;
        }
        row[..outer.start * 4].copy_from_slice(&under[..outer.start * 4]);
        row[inner.start * 4..inner.end * 4].copy_from_slice(&over[inner.start * 4..inner.end * 4]);
        row[outer.end * 4..].copy_from_slice(&under[outer.end * 4..]);
        for c in (outer.start..inner.start).chain(inner.end..outer.end) {
            let (dx, dy) = (c as f32 - mx as f32, dy as f32);
            let from_middle = (dx * dx + dy * dy).sqrt().max(1e-3);
            let (nx, ny) = (dx / from_middle, dy / from_middle);
            let d = (from_middle - radius) * per_pixel;
            let p = skin.pixel(d, nx, ny, read(under, c), |_, bend| {
                if bend > 0.2 { above.sample(c as f32 - nx * bend, y as f32 - ny * bend) } else { read(over, c) }
            });
            put(row, c, p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 1.0 / 144.0;

    fn pane() -> Shape {
        Shape {
            cx: 150.3,
            cy: 120.6,
            width: 180.0,
            height: 120.0,
            radius: 28.0,
            bottom: 12.0,
            side: 5.0,
            ..Shape::default()
        }
    }

    fn ring() -> Shape {
        Shape { cx: 150.0, cy: 130.0, width: 190.0, height: 190.0, radius: 95.0, hole: 40.0, ..Shape::default() }
    }

    fn glass() -> Glass {
        Glass {
            fill: (0.1, 0.08, 0.07),
            fill_alpha: 0.75,
            rim: (0.9, 0.6, 0.4),
            rim_alpha: 0.45,
            rim_width: 1.0,
            rim_offset: -0.5,
            shadow: (0.0, 0.0, 0.0),
            shadow_steps: [(1.4, 2.8, 0.11), (4.0, 2.8, 0.065), (6.6, 2.8, 0.023)],
            lift: 0.8,
            opacity: 1.0,
            gloss: SOFT_GLOSS,
            bottom_fade: 0.4,
        }
    }

    /// Paint on a surface of 300 by 260 logical units and return its pixels as rows of BGRA.
    fn paint(scale: f64, draw: impl FnOnce(&Context)) -> (Vec<u8>, usize, usize) {
        let (w, h) = ((300.0 * scale) as i32, (260.0 * scale) as i32);
        let mut surface = ImageSurface::create(Format::ARgb32, w, h).unwrap();
        {
            let cr = Context::new(&surface).unwrap();
            cr.scale(scale, scale);
            draw(&cr);
        }
        let stride = surface.stride() as usize;
        (surface.data().unwrap().to_vec(), w as usize, stride)
    }

    fn stripes(cr: &Context) -> Result<(), cairo::Error> {
        for i in 0..60 {
            cr.rectangle(f64::from(i) * 5.0, 0.0, 2.0, 260.0);
        }
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.fill()
    }

    #[test]
    fn an_outward_edge_leads_and_the_pane_stretches_on_the_way() {
        let mut edges = Edges::at(0.0, 100.0);
        edges.aim(200.0, 300.0);
        let mut longest: f64 = 0.0;
        for _ in 0..400 {
            let moving = edges.advance(DT, 21.0, 12.5, 0.8);
            longest = longest.max(edges.length());
            if !moving {
                break;
            }
        }
        assert!(longest > 120.0, "{longest}");
        assert!((edges.start.value - 200.0).abs() < 0.01 && (edges.end.value - 300.0).abs() < 0.01);
    }

    #[test]
    fn lift_rises_with_speed_and_comes_to_a_full_rest() {
        let mut lift = Lift::default();
        for _ in 0..40 {
            lift.advance(DT, 900.0, 50.0, 700.0);
        }
        assert!(lift.get() > 0.9);
        let mut frames = 0;
        while lift.advance(DT, 0.0, 50.0, 700.0) {
            frames += 1;
            assert!(frames < 200);
        }
        assert_eq!(lift.get(), 0.0);
    }

    #[test]
    fn blur_rows_cover_the_pane_and_leave_its_hole_open() {
        for scale in [1.0, 1.2, 2.0] {
            for shape in [pane(), ring(), Shape { top: -9.0, ..pane() }] {
                let still = Glass { lift: 0.02, gloss: 0.0, bottom_fade: 0.0, ..glass() };
                let (pixels, w, stride) = paint(scale, |cr| shell(cr, &shape, &still, |_| Ok(())).unwrap());
                let mut covered = vec![false; pixels.len() / stride * w];
                shape.region_rows(scale, w as i32, |r| {
                    for y in r.y()..r.y() + r.height() {
                        for x in r.x()..r.x() + r.width() {
                            let seen = &mut covered[y as usize * w + x as usize];
                            assert!(!*seen, "rows overlap");
                            *seen = true;
                        }
                    }
                });
                for (i, covered) in covered.iter().enumerate() {
                    let alpha = pixels[i / w * stride + i % w * 4 + 3];
                    assert!(alpha < 160 || *covered, "{scale}: pane without blur at {},{}", i % w, i / w);
                    assert!(alpha > 70 || !*covered, "{scale}: blur without pane at {},{}", i % w, i / w);
                }
            }
        }
    }

    #[test]
    fn content_stays_inside_the_pane_and_the_hole_stays_clear() {
        let shape = ring();
        let (pixels, w, stride) = paint(1.2, |cr| shell(cr, &shape, &glass(), stripes).unwrap());
        for y in 0..pixels.len() / stride {
            for x in 0..w {
                let (lx, ly) = ((x as f64 + 0.5) / 1.2 - shape.cx, (y as f64 + 0.5) / 1.2 - shape.cy);
                let radius = lx.hypot(ly);
                if radius < shape.hole - 1.5 || radius > shape.width * 0.5 + 1.5 {
                    let p = &pixels[y * stride + x * 4..][..4];
                    assert_eq!(&p[..3], &[0, 0, 0], "colour outside the glass at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn matte_glass_leaves_its_middle_untouched() {
        let shape = Shape { bottom: 0.0, side: 0.0, ..pane() };
        let matte = Glass { gloss: 0.0, bottom_fade: 0.0, ..glass() };
        let (moving, _, stride) = paint(1.0, |cr| shell(cr, &shape, &matte, stripes).unwrap());
        let (plain, ..) = paint(1.0, |cr| {
            cr.set_source_rgba(matte.fill.0, matte.fill.1, matte.fill.2, matte.fill_alpha);
            cr.paint().unwrap();
            stripes(cr).unwrap();
        });
        for y in 100..140 {
            for x in 100..200 {
                for byte in 0..4 {
                    let i = y * stride + x * 4 + byte;
                    assert!(moving[i].abs_diff(plain[i]) <= 2, "{x},{y}");
                }
            }
        }
    }

    #[test]
    fn a_bead_changes_only_what_it_covers() {
        let look = Bead {
            tint: (1.0, 0.5, 0.2),
            tint_alpha: 0.1,
            zoom: 1.1,
            gloss: SOFT_GLOSS,
            bevel: 9.0,
            lift: 1.0,
            opacity: 1.0,
        };
        let outlines = [
            Outline::Box { cx: 150.0, cy: 130.0, width: 90.0, height: 40.0, radius: 20.0 },
            Outline::Disc { cx: 150.0, cy: 130.0, radius: 30.0 },
            Outline::RingSector { cx: 150.0, cy: 130.0, angles: (-0.4, 0.5), radii: (50.0, 100.0), corner: 12.0 },
        ];
        let (before, _, stride) = paint(1.2, |cr| stripes(cr).unwrap());
        for outline in outlines {
            let (after, ..) = paint(1.2, |cr| {
                buffered(cr, (0.0, 0.0, 300.0, 260.0), |cr| {
                    stripes(cr)?;
                    bead(cr, &outline, (150.0, 130.0), look)
                })
                .unwrap();
            });
            assert_ne!(before, after);
            let (x, y, w, h) = outline.bounds();
            let near = |v: f64, from: f64, size: f64| v > from - 11.0 && v < from + size + 11.0;
            for (i, (a, b)) in before.iter().zip(&after).enumerate() {
                let (px, py) = ((i % stride / 4) as f64 / 1.2, (i / stride) as f64 / 1.2);
                if !(near(px, x, w) && near(py, y, h)) {
                    assert!(a.abs_diff(*b) <= 1, "{outline:?} changed {px},{py}");
                }
            }
        }
    }

    #[test]
    fn a_pour_shows_one_picture_inside_its_front_and_the_other_outside() {
        let picture = |red: f64, blue: f64| {
            let surface = ImageSurface::create(Format::ARgb32, 200, 160).unwrap();
            let cr = Context::new(&surface).unwrap();
            cr.set_source_rgb(red, 0.0, blue);
            cr.paint().unwrap();
            drop(cr);
            surface
        };
        let (below, above) = (picture(1.0, 0.0), picture(0.0, 1.0));
        let look = Bead {
            tint: (1.0, 0.5, 0.2),
            tint_alpha: 0.0,
            zoom: 1.0,
            gloss: SOFT_GLOSS,
            bevel: 12.0,
            lift: 1.0,
            opacity: 1.0,
        };
        for radius in [0.0, 6.0, 60.0, 400.0] {
            let flow = Pour { below: &below, above: &above, centre: (40.0, 100.0), radius, top: 0.0, density: 1.2 };
            pour(&flow, look, |out| {
                out.with_data(|data| {
                    let stride = out.stride() as usize;
                    for y in 0..160 {
                        for x in 0..200 {
                            let (lx, ly) = ((x as f64 + 0.5) / 1.2 - 40.0, (y as f64 + 0.5) / 1.2 - 100.0);
                            let d = lx.hypot(ly) - radius;
                            let p = &data[y * stride + x * 4..][..4];
                            if d > 7.2 {
                                assert_eq!(p, &[0, 0, 255, 255], "{radius}: {x},{y}");
                            } else if d < -13.0 {
                                assert_eq!(p, &[255, 0, 0, 255], "{radius}: {x},{y}");
                            } else if d < -1.0 {
                                assert!(p[0] > 200, "{radius}: {x},{y} {p:?}");
                            }
                        }
                    }
                })
                .unwrap();
                Ok(())
            })
            .unwrap();
        }
    }

    #[test]
    fn the_vector_blend_matches_the_plain_one() {
        let bytes = |seed: u32| (0..64u32).map(move |i| (i.wrapping_mul(2_654_435_761).wrapping_add(seed) >> 13) as u8);
        // Premultiplied colours never exceed their alpha.
        let valid = |seed: u32| -> Vec<u8> {
            let raw: Vec<u8> = bytes(seed).collect();
            raw.chunks(4).flat_map(|p| [p[0].min(p[3]), p[1].min(p[3]), p[2].min(p[3]), p[3]]).collect()
        };
        let (content, below) = (valid(7), valid(99));
        let back: Vec<u32> = (0..16).map(|c| read(&below, c)).collect();
        let keep: Vec<u32> = bytes(3).take(16).map(|k| u32::from(k) * 0x0101_0101).collect();
        let mut out = vec![0; 64];
        blend_row(&mut out, &content, &back, &keep);
        for c in 0..16 {
            let want = packed_over(scaled(read(&content, c), of_256(keep[c] & 255)), back[c]);
            for shift in [0, 8, 16, 24] {
                let (a, b) = (read(&out, c) >> shift & 255, want >> shift & 255);
                assert!(a.abs_diff(b) <= 2, "pixel {c}: {a} and {b}");
            }
        }
    }
}
