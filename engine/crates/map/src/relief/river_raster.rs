//! Ported from `src/hoi4_agent_tools/map/relief/river-raster.ts`.
//!
//! River pixels (ADR 0056): the macro rivers of `hydrology.ts` become the one-pixel, orthogonally
//! connected paths of `rivers.bmp`. Each river is routed in short chunks by A* over the
//! full-resolution heights inside a corridor around its macro route; a river never touches another
//! river except where it joins one (a tributary ends beside its parent in a red pixel, a
//! distributary starts beside it in a yellow one), so no 2 x 2 block can form. Exactly one green
//! source marks the main branch of every connected river.
//!
//! Typed-array semantics the port keeps: `owner` is an `Int16Array` (a river number wraps on the
//! store), and the A* scratch arrays are fixed at `WINDOW_LIMIT` squared, where an out-of-range read
//! is `undefined` (NaN for a cost, -1 for a predecessor) and an out-of-range write is dropped.

// The clamps mirror the TS comparisons and `Math.min`/`Math.max` one for one: `f64::clamp`
// panics when the bounds cross and treats NaN differently from the TS expressions.
#![allow(clippy::manual_clamp)]

use std::cmp::Ordering;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::grid::{LAND, MinHeap};
use super::hydrology::{MacroRiver, RiverJunctionKind, RiverMouthKind};
use super::math::{js_round, noise2, seed_from_string, smoothstep};

/// Index values of `rivers.bmp`.
pub const RIVER_SOURCE_INDEX: u8 = 0;
pub const RIVER_TRIBUTARY_END_INDEX: u8 = 1;
pub const RIVER_DISTRIBUTARY_START_INDEX: u8 = 2;
pub const RIVER_LAND_INDEX: u8 = 255;
pub const RIVER_WATER_INDEX: u8 = 254;

/// The river width a game map carries for a computed width: the base game's rivers.bmp uses only
/// widths 3, 4, 6, 7, 9, 10 and 11, so 5 and 8 take the next wider width it does use.
pub fn game_river_width(width: u8) -> u8 {
    if width == 5 || width == 8 { width + 1 } else { width }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PixelRiver {
    pub id: String,
    pub named: bool,
    /// Pixel indices from the source to the mouth; empty when the river could not be routed.
    pub pixels: Vec<i32>,
    /// True when the path reaches water, the map edge or its parent river.
    pub complete: bool,
}

/// `RiverRasterNote['severity']`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiverRasterSeverity {
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiverRasterNote {
    pub code: String,
    pub severity: RiverRasterSeverity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// The TS `signal` field is dropped: the engine has its own cancellation.
#[derive(Debug)]
pub struct RiverRasterInput<'a> {
    pub rivers: &'a [MacroRiver],
    /// Macro grid size.
    pub macro_width: usize,
    pub macro_height: usize,
    /// Full-resolution kind (0 sea, 1 land, 2 lake).
    pub kind: &'a [u8],
    pub width: usize,
    pub height: usize,
    /// Float heights at full resolution. Beds are lowered in place so that heights never rise
    /// downstream, which keeps the flow downhill after quantisation.
    pub heights: &'a mut [f32],
    pub seed: f64,
    /// Most river pixels to keep: unnamed headwaters are dropped, smallest first, beyond it.
    pub pixel_cap: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RiverRasterResult {
    /// 255 land, 254 water, 0 to 11 river indices.
    pub bitmap: Vec<u8>,
    /// Order of the river at each river pixel; 0 elsewhere.
    pub order: Vec<u8>,
    pub rivers: Vec<PixelRiver>,
    pub pixels: usize,
    pub notes: Vec<RiverRasterNote>,
}

const WINDOW_LIMIT: i64 = 288;
const SCRATCH_SIZE: usize = (WINDOW_LIMIT * WINDOW_LIMIT) as usize;

#[derive(Debug, Clone, Copy)]
struct Window {
    x0: i64,
    y0: i64,
    width: i64,
    height: i64,
}

struct Scratch {
    cost: Vec<f32>,
    previous: Vec<i32>,
    stamp: Vec<i32>,
    heap: MinHeap,
    run: i32,
}

impl Scratch {
    fn new() -> Self {
        Self { cost: vec![0.0; SCRATCH_SIZE], previous: vec![0; SCRATCH_SIZE], stamp: vec![0; SCRATCH_SIZE], heap: MinHeap::new(1 << 15), run: 0 }
    }

    /// `cost[index]`: `undefined` (NaN) outside the array.
    fn cost_at(&self, index: i64) -> f64 {
        usize::try_from(index).ok().and_then(|i| self.cost.get(i)).map_or(f64::NAN, |&c| f64::from(c))
    }

    /// `previous[index]`: `undefined` ends the walk like -1.
    fn previous_at(&self, index: i64) -> i64 {
        usize::try_from(index).ok().and_then(|i| self.previous.get(i)).map_or(-1, |&p| i64::from(p))
    }

    fn stamp_is(&self, index: i64, run: i32) -> bool {
        usize::try_from(index).ok().and_then(|i| self.stamp.get(i)).is_some_and(|&s| s == run)
    }

    /// The three stores of a visited cell; dropped outside the arrays as typed arrays drop them.
    fn visit(&mut self, index: i64, run: i32, cost: f32, previous: i64) {
        let Ok(i) = usize::try_from(index) else { return };
        if i < SCRATCH_SIZE {
            self.stamp[i] = run;
            self.cost[i] = cost;
            // An `Int32Array` store.
            self.previous[i] = previous as i32;
        }
    }
}

struct PixelContext<'a> {
    width: i64,
    height: i64,
    kind: &'a [u8],
    heights: &'a [f32],
    /// River index plus one at river pixels (an `Int16Array`).
    owner: Vec<i16>,
    seed: f64,
}

impl PixelContext<'_> {
    fn total(&self) -> i64 {
        self.width * self.height
    }

    fn owner_at(&self, x: i64, y: i64) -> i32 {
        i32::from(self.owner[(y * self.width + x) as usize])
    }

    /// `kind[index] === LAND`, false outside the map (`undefined`).
    fn land_at(&self, index: i64) -> bool {
        index >= 0 && index < self.total() && self.kind[index as usize] == LAND
    }

    /// `owner[index] === value`, false outside the map (`undefined`).
    fn owned_by(&self, index: i64, value: i32) -> bool {
        index >= 0 && index < self.total() && i32::from(self.owner[index as usize]) == value
    }
}

/// `ToInt16` of a river number, as an `Int16Array` stores it.
fn owner_value(value: usize) -> i16 {
    value as i16
}

/// True when the pixel or any of its eight neighbours belongs to a river.
fn near_river(context: &PixelContext, x: i64, y: i64) -> bool {
    for dy in -1..=1 {
        let ny = y + dy;
        if ny < 0 || ny >= context.height {
            continue;
        }
        for dx in -1..=1 {
            let nx = x + dx;
            if nx < 0 || nx >= context.width {
                continue;
            }
            if context.owner_at(nx, ny) != 0 {
                return true;
            }
        }
    }
    false
}

/// Owners other than `allowed` among the eight neighbours of a pixel (and the pixel itself).
fn foreign_neighbour(context: &PixelContext, x: i64, y: i64, allowed: i32) -> bool {
    for dy in -1..=1 {
        let ny = y + dy;
        if ny < 0 || ny >= context.height {
            continue;
        }
        for dx in -1..=1 {
            let nx = x + dx;
            if nx < 0 || nx >= context.width {
                continue;
            }
            let value = context.owner_at(nx, ny);
            if value != 0 && value != allowed {
                return true;
            }
        }
    }
    false
}

/// True when a land pixel touches water orthogonally, or lies on the map border.
fn at_mouth(context: &PixelContext, x: i64, y: i64) -> bool {
    let (width, height) = (context.width, context.height);
    if x == 0 || y == 0 || x == width - 1 || y == height - 1 {
        return true;
    }
    let index = y * width + x;
    !context.land_at(index - 1) || !context.land_at(index + 1) || !context.land_at(index - width) || !context.land_at(index + width)
}

#[derive(Debug, Clone, Copy)]
struct Point {
    x: i64,
    y: i64,
}

#[derive(Debug, Clone, Copy)]
struct Guide {
    ax: i64,
    ay: i64,
    bx: i64,
    by: i64,
}

/// A test for goal pixels of a search.
type GoalTest = dyn Fn(&PixelContext, i64, i64) -> bool;

/// TS also passes the river being routed (`self`) and the one it joins (`parent`); `search` never
/// reads them, so they are not carried here.
struct SearchSpec<'a> {
    start: i64,
    window: Window,
    /// A pixel to reach (within `tolerance` Manhattan steps) or a test for goal pixels.
    goal: Option<i64>,
    tolerance: Option<i64>,
    goal_test: Option<&'a GoalTest>,
    /// True when goal pixels may stand beside the parent river (a tributary joining).
    join_goal: bool,
    /// Where the heuristic points when only a test is given.
    aim: Point,
    /// The corridor: a segment the route should stay near.
    guide: Guide,
}

/// One A* run over a window; returns pixel indices from the start to the goal, or `None`.
fn search(context: &PixelContext, scratch: &mut Scratch, spec: &SearchSpec) -> Option<Vec<i64>> {
    let width = context.width;
    let kind = context.kind;
    let heights = context.heights;
    let win = spec.window;
    scratch.run = scratch.run.wrapping_add(1);
    let run = scratch.run;
    scratch.heap.clear();
    let start_x = spec.start % width;
    let start_y = (spec.start - start_x) / width;
    let goal_x = spec.goal.map_or(spec.aim.x, |goal| goal % width);
    let goal_y = spec.goal.map_or(spec.aim.y, |goal| (goal - goal % width) / width);
    let wander_seed = context.seed;
    let seg_x = (spec.guide.bx - spec.guide.ax) as f64;
    let seg_y = (spec.guide.by - spec.guide.ay) as f64;
    let seg_length = seg_x * seg_x + seg_y * seg_y;
    let local = |x: i64, y: i64| -> i64 { (y - win.y0) * win.width + (x - win.x0) };
    let start_local = local(start_x, start_y);
    scratch.visit(start_local, run, 0.0, -1);
    scratch.heap.push(((goal_x - start_x).abs() + (goal_y - start_y).abs()) as f64, start_local as i32);
    let tolerance = spec.tolerance.unwrap_or(0);
    let mut expanded = 0_i64;
    let limit = win.width * win.height * 6;
    while !scratch.heap.is_empty() {
        let current = i64::from(scratch.heap.pop());
        let g = scratch.cost_at(current);
        let x = win.x0 + current % win.width;
        let y = win.y0 + (current - current % win.width) / win.width;
        if scratch.heap.pop_key > (g + ((goal_x - x).abs() + (goal_y - y).abs()) as f64) * 1.0001 + 0.01 {
            continue;
        }
        let goal_reached = match spec.goal_test {
            None => (x - goal_x).abs() + (y - goal_y).abs() <= tolerance,
            Some(test) => test(context, x, y),
        };
        if goal_reached && current != start_local {
            let mut path = Vec::new();
            let mut at = current;
            while at >= 0 {
                let ax = win.x0 + at % win.width;
                let ay = win.y0 + (at - at % win.width) / win.width;
                path.push(ay * width + ax);
                at = scratch.previous_at(at);
            }
            path.reverse();
            return Some(path);
        }
        expanded += 1;
        if expanded > limit {
            return None;
        }
        let here = y * width + x;
        // `heights[here]` is `undefined` when a start outside the window aliased past the map.
        let here_height = usize::try_from(here).ok().and_then(|i| heights.get(i)).map_or(f64::NAN, |&h| f64::from(h));
        for n in 0..4 {
            let nx = x + if n == 0 {
                1
            } else if n == 1 {
                -1
            } else {
                0
            };
            let ny = y + if n == 2 {
                1
            } else if n == 3 {
                -1
            } else {
                0
            };
            if nx < win.x0 || ny < win.y0 || nx >= win.x0 + win.width || ny >= win.y0 + win.height {
                continue;
            }
            let next = ny * width + nx;
            if kind[next as usize] != LAND {
                continue;
            }
            let is_goal = match spec.goal_test {
                Some(test) => test(context, nx, ny),
                None => spec.goal.is_some() && (nx - goal_x).abs() + (ny - goal_y).abs() <= tolerance,
            };
            // Cells beside another river are off limits, except where a tributary joins its parent.
            if !(spec.join_goal && is_goal) && near_river(context, nx, ny) {
                continue;
            }
            let (fx, fy) = (nx as f64, ny as f64);
            let mut step = 1.0;
            let rise = f64::from(heights[next as usize]) - here_height;
            if rise > 0.0 {
                step += 0.8 * rise;
            }
            step += 2.2 * (0.6 * noise2(wander_seed, fx / 10.0, fy / 10.0) + 0.4 * noise2(wander_seed + 3.0, fx / 4.0, fy / 4.0));
            if seg_length > 0.0 {
                let t = f64::max(0.0, f64::min(1.0, ((fx - spec.guide.ax as f64) * seg_x + (fy - spec.guide.ay as f64) * seg_y) / seg_length));
                let dx = fx - (spec.guide.ax as f64 + t * seg_x);
                let dy = fy - (spec.guide.ay as f64 + t * seg_y);
                step += 0.012 * (dx * dx + dy * dy).sqrt();
            }
            let candidate = (g + step) as f32;
            let target = local(nx, ny);
            if scratch.stamp_is(target, run) && scratch.cost_at(target) <= f64::from(candidate) {
                continue;
            }
            scratch.visit(target, run, candidate, current);
            let key = (f64::from(candidate) + ((goal_x - nx).abs() + (goal_y - ny).abs()) as f64) as f32;
            scratch.heap.push(f64::from(key), target as i32);
        }
    }
    None
}

/// True when the pixel would complete a 2 x 2 block of river pixels with the three around it.
fn forms_block(context: &PixelContext, x: i64, y: i64) -> bool {
    for (ox, oy) in [(-1, -1), (0, -1), (-1, 0), (0, 0)] {
        let bx = x + ox;
        let by = y + oy;
        if bx < 0 || by < 0 || bx + 1 >= context.width || by + 1 >= context.height {
            continue;
        }
        let mut others = 0;
        for (cx, cy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            if bx + cx == x && by + cy == y {
                continue;
            }
            if context.owner_at(bx + cx, by + cy) != 0 {
                others += 1;
            }
        }
        if others == 3 {
            return true;
        }
    }
    false
}

/// A pixel that touches the parent orthogonally at exactly one pixel, touches no other river and
/// closes no 2 x 2 block: where a branch may start or a tributary may end.
fn single_contact(context: &PixelContext, x: i64, y: i64, parent: i32) -> bool {
    if parent <= 0 {
        return false;
    }
    if foreign_neighbour(context, x, y, parent) {
        return false;
    }
    let mut beside = 0;
    for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        let nx = x + dx;
        let ny = y + dy;
        if nx < 0 || ny < 0 || nx >= context.width || ny >= context.height {
            continue;
        }
        if context.owner_at(nx, ny) == parent {
            beside += 1;
        }
    }
    beside == 1 && !forms_block(context, x, y)
}

/// Remove loops: a pixel that touches an earlier pixel of the path (other than its predecessor) cuts the path back.
fn remove_chords(path: &[i64], width: i64) -> Vec<i64> {
    let mut kept: Vec<i64> = Vec::new();
    // Lookups only; never iterated.
    let mut position: HashMap<i64, i64> = HashMap::new();
    for &pixel in path {
        let x = pixel % width;
        let mut cut = kept.len() as i64 - 1;
        for neighbour in [pixel - 1, pixel + 1, pixel - width, pixel + width] {
            if neighbour == pixel - 1 && x == 0 {
                continue;
            }
            if neighbour == pixel + 1 && x == width - 1 {
                continue;
            }
            if let Some(&at) = position.get(&neighbour)
                && at < cut
            {
                cut = at;
            }
        }
        while kept.len() as i64 > cut + 1 {
            if let Some(last) = kept.pop() {
                position.remove(&last);
            }
        }
        if position.contains_key(&pixel) {
            continue;
        }
        position.insert(pixel, kept.len() as i64);
        kept.push(pixel);
    }
    kept
}

fn window_for(points: &[i64], width: i64, height: i64, margin: i64) -> Window {
    let mut x0 = i64::MAX;
    let mut y0 = i64::MAX;
    let mut x1 = i64::MIN;
    let mut y1 = i64::MIN;
    for &pixel in points {
        let x = pixel % width;
        let y = (pixel - x) / width;
        if x < x0 {
            x0 = x;
        }
        if x > x1 {
            x1 = x;
        }
        if y < y0 {
            y0 = y;
        }
        if y > y1 {
            y1 = y;
        }
    }
    let wx0 = 0.max(x0 - margin);
    let wy0 = 0.max(y0 - margin);
    let wx1 = (width - 1).min(x1 + margin);
    let wy1 = (height - 1).min(y1 + margin);
    Window { x0: wx0, y0: wy0, width: WINDOW_LIMIT.min(wx1 - wx0 + 1), height: WINDOW_LIMIT.min(wy1 - wy0 + 1) }
}

/// A free land pixel near the centre of a macro cell.
fn cell_pixel(context: &PixelContext, cell: i64, macro_width: i64) -> i64 {
    let mx = cell % macro_width;
    let my = (cell - mx) / macro_width;
    let (width, height) = (context.width, context.height);
    let cx = (width - 1).min(2 * mx + 1);
    let cy = (height - 1).min(2 * my + 1);
    let mut best = -1;
    let mut best_score = i64::MAX;
    for dy in -2..=2 {
        for dx in -2..=2 {
            let x = cx + dx;
            let y = cy + dy;
            if x < 0 || y < 0 || x >= width || y >= height {
                continue;
            }
            let pixel = y * width + x;
            if context.kind[pixel as usize] != LAND || near_river(context, x, y) {
                continue;
            }
            let score = dx * dx + dy * dy;
            if score < best_score {
                best_score = score;
                best = pixel;
            }
        }
    }
    best
}

/// The pixel of a river nearest to a point, within `radius` pixels.
fn nearest_owned(context: &PixelContext, cx: i64, cy: i64, value: i32, radius: i64) -> Option<Point> {
    let mut best = None;
    let mut best_distance = i64::MAX;
    for dy in -radius..=radius {
        let y = cy + dy;
        if y < 0 || y >= context.height {
            continue;
        }
        for dx in -radius..=radius {
            let x = cx + dx;
            if x < 0 || x >= context.width || context.owner_at(x, y) != value {
                continue;
            }
            let d = dx * dx + dy * dy;
            if d < best_distance {
                best_distance = d;
                best = Some(Point { x, y });
            }
        }
    }
    best
}

/// Smoothed pixel-space polyline of a macro river, one point per macro cell, ends fixed, with small
/// bends added: a river on a macro cell grid would otherwise run in the straight 45 degree and axis
/// lines the grid favours.
fn smoothed_points(cells: &[i32], macro_width: usize, seed: f64) -> Vec<[f64; 2]> {
    let n = cells.len();
    let mw = macro_width as f64;
    let xs: Vec<f64> = cells.iter().map(|&cell| 2.0 * (f64::from(cell) % mw) + 0.5).collect();
    let ys: Vec<f64> = cells.iter().map(|&cell| 2.0 * (f64::from(cell) / mw).floor() + 0.5).collect();
    let mut points: Vec<[f64; 2]> = Vec::with_capacity(n);
    for i in 0..n {
        let r = 3.min(i).min(n - 1 - i);
        let mut x = 0.0;
        let mut y = 0.0;
        for j in i - r..=i + r {
            x += xs[j];
            y += ys[j];
        }
        let span = (2 * r + 1) as f64;
        points.push([x / span, y / span]);
    }
    if n < 6 {
        return points;
    }
    let mut length = 0.0;
    let mut arc = vec![0.0_f64; n];
    for i in 1..n {
        let ex = points[i][0] - points[i - 1][0];
        let ey = points[i][1] - points[i - 1][1];
        length += (ex * ex + ey * ey).sqrt();
        arc[i] = length;
    }
    let amplitude = f64::min(9.0, 3.0 + 0.02 * length);
    let mut bent = Vec::with_capacity(n);
    for i in 0..n {
        let a = points[i.saturating_sub(2)];
        let b = points[(n - 1).min(i + 2)];
        let mut tx = b[0] - a[0];
        let mut ty = b[1] - a[1];
        let norm = (tx * tx + ty * ty).sqrt();
        if norm == 0.0 {
            bent.push(points[i]);
            continue;
        }
        tx /= norm;
        ty /= norm;
        let taper = smoothstep(i.min(n - 1 - i) as f64 / 6.0);
        let offset = f64::max(-1.0, f64::min(1.0, (noise2(seed, arc[i] / 17.0, 0.5) * 2.0 - 1.0) * 1.8)) * amplitude * taper;
        bent.push([points[i][0] - ty * offset, points[i][1] + tx * offset]);
    }
    bent
}

/// Four-connected pixels along a polyline: short steps along the larger axis give natural staircases.
fn orthogonal_trace(points: &[[f64; 2]], from: i64, width: i64, height: i64) -> Vec<i64> {
    let mut cx = from % width;
    let mut cy = (from - cx) / width;
    let mut path = vec![from];
    for &[px, py] in points {
        let tx = (width - 1).min(0.max(js_round(px) as i64));
        let ty = (height - 1).min(0.max(js_round(py) as i64));
        while cx != tx || cy != ty {
            let dx = tx - cx;
            let dy = ty - cy;
            if dx != 0 && dx.abs() >= dy.abs() {
                cx += if dx > 0 { 1 } else { -1 };
            } else {
                cy += if dy > 0 { 1 } else { -1 };
            }
            path.push(cy * width + cx);
        }
    }
    path
}

/// `a - b` of a `||` comparator chain: `None` when it is 0 or NaN, which falls through.
fn decisive(difference: f64) -> Option<Ordering> {
    if difference > 0.0 {
        Some(Ordering::Greater)
    } else if difference < 0.0 {
        Some(Ordering::Less)
    } else {
        None
    }
}

/// `Math.min`: NaN wins, and -0 is below +0 (`f64::min` would drop a NaN).
pub(super) fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a == 0.0 && a.is_sign_negative() { a } else { b }
    } else if a < b {
        a
    } else {
        b
    }
}

/// `Math.max`: NaN wins, and +0 is above -0.
pub(super) fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a == 0.0 && a.is_sign_negative() { b } else { a }
    } else if a > b {
        a
    } else {
        b
    }
}

/// Turn the macro rivers into river pixels.
pub fn rasterize_rivers(input: RiverRasterInput) -> RiverRasterResult {
    let RiverRasterInput { rivers, macro_width, kind, width: width_px, height: height_px, heights, seed: input_seed, pixel_cap, .. } = input;
    let width = width_px as i64;
    let height = height_px as i64;
    let total = width_px * height_px;
    let mw = macro_width as i64;
    let mut context = PixelContext { width, height, kind, heights: &*heights, owner: vec![0_i16; total], seed: seed_from_string(input_seed, "river-pixels") };
    let mut scratch = Scratch::new();
    let mut notes: Vec<RiverRasterNote> = Vec::new();
    let mut out: Vec<PixelRiver> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut skipped = 0_usize;
    let empty_river = |river: &MacroRiver| PixelRiver { id: river.id.clone(), named: river.named, pixels: Vec::new(), complete: false };
    for (index, river) in rivers.iter().enumerate() {
        // TS checks its abort signal every 16 rivers here; the engine has its own cancellation.
        let self_value = owner_value(index + 1);
        let parent_river = if river.parent >= 0 { out.get(river.parent as usize) } else { None };
        if river.parent >= 0 && parent_river.is_none_or(|p| p.pixels.is_empty()) {
            out.push(empty_river(river));
            if river.named {
                failed.push(river.id.clone());
            } else {
                skipped += 1;
            }
            continue;
        }
        let parent: i32 = if river.parent >= 0 { river.parent + 1 } else { 0 };
        let cells = &river.cells;
        // Where the parent river's pixels really run, near the macro cell it joins.
        let anchor = if river.join_cell < 0 {
            None
        } else {
            let join = i64::from(river.join_cell);
            nearest_owned(&context, (width - 1).min(2 * (join % mw) + 1), (height - 1).min(2 * (join / mw) + 1), parent, 40)
        };
        let points = smoothed_points(cells, macro_width, seed_from_string(input_seed, &format!("bend:{}", river.id)));
        // The first pixel.
        let mut start: i64 = -1;
        let mut first = 0_usize;
        if let (RiverJunctionKind::Distributary, Some(anchor)) = (river.junction, anchor) {
            let mut best = f64::INFINITY;
            let aim = points[(points.len() - 1).min(3)];
            for dy in -8..=8 {
                for dx in -8..=8 {
                    let px = anchor.x + dx;
                    let py = anchor.y + dy;
                    if px < 1 || py < 1 || px >= width - 1 || py >= height - 1 {
                        continue;
                    }
                    if context.owner_at(px, py) != parent {
                        continue;
                    }
                    for (ox, oy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                        let sx = px + ox;
                        let sy = py + oy;
                        let pixel = sy * width + sx;
                        if kind[pixel as usize] != LAND || context.owner[pixel as usize] != 0 {
                            continue;
                        }
                        if !single_contact(&context, sx, sy, parent) {
                            continue;
                        }
                        let (fx, fy) = (sx as f64, sy as f64);
                        let score = (fx - aim[0]) * (fx - aim[0]) + (fy - aim[1]) * (fy - aim[1]);
                        if score < best {
                            best = score;
                            start = pixel;
                        }
                    }
                }
            }
            first = 1;
        } else {
            // A source beside another river moves a little downstream.
            let mut k = 0_i64;
            while k < 8.min(cells.len() as i64 - 3) && start < 0 {
                start = cell_pixel(&context, i64::from(cells[k as usize]), mw);
                if start >= 0 {
                    first = k as usize + 1;
                }
                k += 1;
            }
        }
        let end_river = river.ends_in == RiverMouthKind::River;
        if start < 0 || (end_river && anchor.is_none()) {
            out.push(empty_river(river));
            if river.named {
                failed.push(river.id.clone());
            } else {
                skipped += 1;
            }
            continue;
        }
        let traced = orthogonal_trace(points.get(first..).unwrap_or(&[]), start, width, height);
        let valid = |context: &PixelContext, pixel: i64| -> bool { kind[pixel as usize] == LAND && !near_river(context, pixel % width, pixel / width) };
        let mut path: Vec<i64> = vec![start];
        let lookahead = 48;
        let mut i = 1;
        while i < traced.len() {
            let pixel = traced[i];
            if valid(&context, pixel) {
                path.push(pixel);
                i += 1;
                continue;
            }
            // Blocked: join the trace again at the next free pixel by a short search.
            let mut next: Option<usize> = None;
            for (j, &candidate) in traced.iter().enumerate().take(traced.len().min(i + lookahead)).skip(i + 1) {
                if valid(&context, candidate) {
                    next = Some(j);
                    break;
                }
            }
            let here = path[path.len() - 1];
            let mut found: Option<Vec<i64>> = None;
            if let Some(next) = next {
                for margin in [8, 20, 40] {
                    let target = traced[next];
                    let hx = here % width;
                    let hy = (here - hx) / width;
                    let tx = target % width;
                    let ty = (target - tx) / width;
                    found = search(
                        &context,
                        &mut scratch,
                        &SearchSpec {
                            start: here,
                            window: window_for(&[here, target], width, height, margin),
                            goal: Some(target),
                            tolerance: Some(0),
                            goal_test: None,
                            join_goal: false,
                            aim: Point { x: tx, y: ty },
                            guide: Guide { ax: hx, ay: hy, bx: tx, by: ty },
                        },
                    );
                    // A detour much longer than the gap it closes would draw a loop around the obstacle.
                    if found.as_ref().is_some_and(|f| f.len() as f64 > 2.2 * ((tx - hx).abs() + (ty - hy).abs()) as f64 + 14.0) {
                        found = None;
                    }
                    if found.is_some() {
                        break;
                    }
                }
            }
            // Nothing to rejoin: the trace ran into water or another river, and the end search takes over.
            let (Some(found), Some(next)) = (found, next) else { break };
            path.extend_from_slice(&found[1..]);
            i = next + 1;
        }
        // The end: the mouth for most rivers, the parent for tributaries.
        let mut complete = false;
        let here = path[path.len() - 1];
        let hx = here % width;
        let hy = (here - hx) / width;
        if !end_river && at_mouth(&context, hx, hy) {
            complete = true;
        } else {
            let last = points[points.len() - 1];
            let jx = anchor.map_or_else(|| js_round(last[0]) as i64, |a| a.x);
            let jy = anchor.map_or_else(|| js_round(last[1]) as i64, |a| a.y);
            let margins: &[i64] = if end_river { &[10, 24, 48, 90] } else { &[10, 24, 48] };
            for &margin in margins {
                let target = if end_river { jy * width + jx } else { here };
                let reach = if margin > 60 { 120 } else { 30 };
                let join_test = move |context: &PixelContext, x: i64, y: i64| -> bool {
                    let index = y * width + x;
                    context.land_at(index) && (x - jx).abs() + (y - jy).abs() <= reach && context.owned_by(index, 0) && single_contact(context, x, y, parent)
                };
                let mouth_test = move |context: &PixelContext, x: i64, y: i64| -> bool {
                    let index = y * width + x;
                    context.owned_by(index, 0) && context.land_at(index) && at_mouth(context, x, y)
                };
                let goal_test: &GoalTest = if end_river { &join_test } else { &mouth_test };
                let found = search(
                    &context,
                    &mut scratch,
                    &SearchSpec {
                        start: here,
                        window: window_for(&[here, target], width, height, margin + if end_river { 16 } else { 0 }),
                        goal: None,
                        tolerance: None,
                        goal_test: Some(goal_test),
                        join_goal: end_river,
                        aim: Point { x: jx, y: jy },
                        guide: Guide { ax: hx, ay: hy, bx: jx, by: jy },
                    },
                );
                if let Some(found) = found {
                    path.extend_from_slice(&found[1..]);
                    complete = true;
                    break;
                }
            }
        }
        let path = remove_chords(&path, width);
        for &pixel in &path {
            context.owner[pixel as usize] = self_value;
        }
        if !complete && river.named {
            failed.push(river.id.clone());
        } else if !complete {
            skipped += 1;
        }
        if (path.len() < 4 || !complete) && !river.named {
            for &pixel in &path {
                context.owner[pixel as usize] = 0;
            }
            out.push(empty_river(river));
            continue;
        }
        // An `Int32Array.from` of the path.
        out.push(PixelRiver { id: river.id.clone(), named: river.named, pixels: path.iter().map(|&p| p as i32).collect(), complete });
    }
    if !failed.is_empty() {
        notes.push(RiverRasterNote {
            code: "MAP_RIVER_PIXEL_ROUTE_INCOMPLETE".into(),
            severity: RiverRasterSeverity::Warning,
            message: format!("{} river(s) could not be routed to the end at full resolution: {}", failed.len(), failed[..failed.len().min(8)].join(", ")),
            details: Some(json!({ "rivers": failed[..failed.len().min(50)], "count": failed.len() })),
        });
    }

    if skipped > 0 {
        notes.push(RiverRasterNote {
            code: "MAP_RIVER_STREAMS_DROPPED".into(),
            severity: RiverRasterSeverity::Info,
            message: format!("{skipped} short stream(s) of the accumulation network found no room at full resolution and were dropped"),
            details: Some(json!({ "streams": skipped })),
        });
    }

    // The pixel budget: drop the smallest unnamed headwaters (rivers nothing else joins) first.
    if let Some(cap) = pixel_cap {
        let mut used: usize = out.iter().map(|river| river.pixels.len()).sum();
        if used > cap {
            let mut children = vec![0_i32; rivers.len()];
            for (index, river) in rivers.iter().enumerate() {
                if !out[index].pixels.is_empty() && river.parent >= 0 {
                    children[river.parent as usize] += 1;
                }
            }
            let mut order: Vec<usize> = (0..rivers.len()).filter(|&index| !rivers[index].named && !out[index].pixels.is_empty()).collect();
            let last_catchment = |index: usize| rivers[index].catchment.last().map_or(f64::NAN, |&c| f64::from(c));
            order.sort_by(|&a, &b| {
                decisive(f64::from(rivers[a].order) - f64::from(rivers[b].order))
                    .or_else(|| decisive(last_catchment(a) - last_catchment(b)))
                    .unwrap_or_else(|| a.cmp(&b))
            });
            let mut dropped = 0_usize;
            let mut pass = 0;
            while pass < 6 && used > cap {
                for &index in &order {
                    if used <= cap {
                        break;
                    }
                    if out[index].pixels.is_empty() || children[index] > 0 {
                        continue;
                    }
                    used -= out[index].pixels.len();
                    for &pixel in &out[index].pixels {
                        context.owner[pixel as usize] = 0;
                    }
                    out[index] = empty_river(&rivers[index]);
                    let parent = rivers[index].parent;
                    if parent >= 0 {
                        children[parent as usize] -= 1;
                    }
                    dropped += 1;
                }
                pass += 1;
            }
            let over = used > cap;
            notes.push(RiverRasterNote {
                code: "MAP_RIVER_DENSITY".into(),
                severity: if over { RiverRasterSeverity::Warning } else { RiverRasterSeverity::Info },
                message: format!(
                    "The rivers came to more than {cap} pixels, the most a map should carry, so {dropped} small headwater stream(s) were dropped{}",
                    if over { format!("; the named rivers alone use {used}") } else { String::new() }
                ),
                details: Some(json!({ "cap": cap, "dropped": dropped, "pixels": used })),
            });
        }
    }
    drop(context);

    // Beds: heights never rise downstream, then the bitmap.
    let mut bitmap: Vec<u8> = kind[..total].iter().map(|&k| if k == LAND { RIVER_LAND_INDEX } else { RIVER_WATER_INDEX }).collect();
    let mut order = vec![0_u8; total];
    let mut pixels = 0_usize;
    for (index, river) in rivers.iter().enumerate() {
        let pixel_river = &out[index];
        let path = &pixel_river.pixels;
        if path.is_empty() {
            continue;
        }
        let mut level = f64::INFINITY;
        let cell_count = river.cells.len();
        for (k, &pixel) in path.iter().enumerate() {
            let pixel = pixel as usize;
            let cell = (cell_count.saturating_sub(1)).min(((k as f64 * cell_count as f64) / path.len() as f64).floor() as usize);
            let w = river.width[cell];
            level = js_min(level, f64::from(heights[pixel]) - (0.25 + 0.06 * (f64::from(w) - 3.0)));
            heights[pixel] = js_max(96.0, level) as f32;
            bitmap[pixel] = game_river_width(w);
            order[pixel] = 255.min(river.order) as u8;
        }
        if river.parent < 0 {
            bitmap[path[0] as usize] = RIVER_SOURCE_INDEX;
        } else if river.junction == RiverJunctionKind::Tributary && pixel_river.complete {
            bitmap[path[path.len() - 1] as usize] = RIVER_TRIBUTARY_END_INDEX;
        } else if river.junction == RiverJunctionKind::Distributary {
            bitmap[path[0] as usize] = RIVER_DISTRIBUTARY_START_INDEX;
        }
        pixels += path.len();
    }
    RiverRasterResult { bitmap, order, rivers: out, pixels, notes }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(width: i64, height: i64, kind: &[u8], heights: &'static [f32]) -> PixelContext<'static> {
        let kind: &'static [u8] = Box::leak(kind.to_vec().into_boxed_slice());
        PixelContext { width, height, kind, heights, owner: vec![0; (width * height) as usize], seed: 1.0 }
    }

    fn river(id: &str, cells: Vec<i32>, parent: i32, join_cell: i32, junction: RiverJunctionKind, ends_in: RiverMouthKind) -> MacroRiver {
        let n = cells.len();
        MacroRiver {
            id: id.into(),
            name: None,
            named: true,
            cells,
            parent,
            join_cell,
            junction,
            size: 2.0,
            ends_in,
            catchment: vec![1.0; n],
            width: vec![3; n],
            order: 1,
            climb: 0.0,
        }
    }

    #[test]
    fn remove_chords_cuts_loops_back() {
        // A U-turn on a 10-wide grid: 0 1 2 12 11 10 -> 10 touches 0, cutting 1, 2, 12, 11.
        assert_eq!(remove_chords(&[0, 1, 2, 12, 11, 10], 10), vec![0, 10]);
        // A straight run keeps every pixel; a repeated pixel is dropped.
        assert_eq!(remove_chords(&[0, 1, 2, 3], 10), vec![0, 1, 2, 3]);
        assert_eq!(remove_chords(&[5, 5], 10), vec![5]);
        // Row wrap is not adjacency: 9 and 10 are on different rows of a 10-wide grid.
        assert_eq!(remove_chords(&[8, 9, 19, 20, 10], 10), vec![8, 9, 19, 20, 10]);
    }

    #[test]
    fn orthogonal_trace_steps_along_the_larger_axis() {
        let path = orthogonal_trace(&[[3.0, 1.0]], 0, 10, 10);
        // Ties go to x: (2, 0) to (3, 1) still steps along x first.
        assert_eq!(path, vec![0, 1, 2, 3, 13]);
        // Rounding is `Math.round` and clamps to the map.
        let clamped = orthogonal_trace(&[[-4.5, 0.5]], 11, 10, 10);
        assert_eq!(clamped, vec![11, 10]);
    }

    #[test]
    fn window_is_clamped_and_capped() {
        let w = window_for(&[5, 1000 * 20 + 999], 1000, 1000, 8);
        assert_eq!((w.x0, w.y0, w.width, w.height), (0, 0, 288, 29));
    }

    #[test]
    fn contact_and_block_rules() {
        static HEIGHTS: [f32; 25] = [100.0; 25];
        let mut c = context(5, 5, &[LAND; 25], &HEIGHTS);
        // Parent river 1 along row 2.
        for x in 0..5 {
            c.owner[(2 * 5 + x) as usize] = 1;
        }
        assert!(single_contact(&c, 2, 1, 1));
        assert!(!single_contact(&c, 2, 1, 0));
        assert!(!single_contact(&c, 2, 1, 2), "river 1 is foreign to parent 2");
        assert!(near_river(&c, 2, 1));
        assert!(!near_river(&c, 2, 0));
        c.owner[5 + 1] = 1;
        assert!(forms_block(&c, 2, 1), "1,1 + 1,2 + 2,2 with 2,1 closes a block");
        assert!(at_mouth(&c, 0, 3));
        assert!(!at_mouth(&c, 2, 2));
        assert_eq!(nearest_owned(&c, 2, 4, 1, 3).map(|p| (p.x, p.y)), Some((2, 2)));
        assert_eq!(owner_value(32_768), i16::MIN);
    }

    #[test]
    fn search_finds_a_land_route_around_water() {
        // 9 x 5 land with a water wall at x = 4 except the bottom row.
        let mut kind = vec![LAND; 45];
        for y in 0..4 {
            kind[y * 9 + 4] = 0;
        }
        static HEIGHTS: [f32; 45] = [100.0; 45];
        let c = context(9, 5, &kind, &HEIGHTS);
        let mut scratch = Scratch::new();
        let spec = SearchSpec {
            start: 9 + 1,
            window: window_for(&[10, 9 + 7], 9, 5, 8),
            goal: Some(9 + 7),
            tolerance: Some(0),
            goal_test: None,
            join_goal: false,
            aim: Point { x: 7, y: 1 },
            guide: Guide { ax: 1, ay: 1, bx: 7, by: 1 },
        };
        let path = search(&c, &mut scratch, &spec).expect("a route under the wall");
        assert_eq!(path[0], 10);
        assert_eq!(*path.last().unwrap(), 16);
        assert!(path.contains(&(4 * 9 + 4)), "the only crossing is the bottom row");
        for pair in path.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert_eq!((a % 9 - b % 9).abs() + (a / 9 - b / 9).abs(), 1);
            assert_eq!(kind[b as usize], LAND);
        }
        // Same run again: the stamp makes the scratch reusable and the result identical.
        assert_eq!(search(&c, &mut scratch, &spec), Some(path));
    }

    #[test]
    fn rasterize_routes_a_river_to_the_sea_and_lowers_its_bed() {
        // 40 x 20 map: land on x < 34, sea beyond. Macro grid 20 x 10.
        let (width, height) = (40_usize, 20_usize);
        let mut kind = vec![0_u8; width * height];
        for y in 0..height {
            for x in 0..34 {
                kind[y * width + x] = LAND;
            }
        }
        let mut heights: Vec<f32> = (0..width * height).map(|i| 140.0 - (i % width) as f32).collect();
        let cells: Vec<i32> = (2..17).map(|mx| 5 * 20 + mx).collect();
        let rivers = vec![river("r", cells, -1, -1, RiverJunctionKind::None, RiverMouthKind::Sea)];
        let run = |heights: &mut [f32]| {
            rasterize_rivers(RiverRasterInput {
                rivers: &rivers,
                macro_width: 20,
                macro_height: 10,
                kind: &kind,
                width,
                height,
                heights,
                seed: 7.0,
                pixel_cap: None,
            })
        };
        let mut again = heights.clone();
        let result = run(&mut heights);
        assert_eq!(result, run(&mut again));
        assert_eq!(heights, again);
        let river = &result.rivers[0];
        assert!(river.complete, "{:?}", result.notes);
        assert!(result.notes.is_empty());
        assert_eq!(result.pixels, river.pixels.len());
        assert_eq!(result.bitmap[river.pixels[0] as usize], RIVER_SOURCE_INDEX);
        let mut previous = f32::INFINITY;
        for (k, &pixel) in river.pixels.iter().enumerate() {
            let pixel = pixel as usize;
            assert_eq!(kind[pixel], LAND);
            assert!(heights[pixel] <= previous && heights[pixel] >= 96.0);
            previous = heights[pixel];
            assert_eq!(result.order[pixel], 1);
            if k > 0 {
                assert_eq!(result.bitmap[pixel], 3);
            }
        }
        let last = *river.pixels.last().unwrap() as usize;
        assert_eq!(last % width, 33, "the river ends on the shore");
        assert_eq!(result.bitmap.iter().filter(|&&b| b <= 11).count(), river.pixels.len());
        assert_eq!(result.bitmap[39], RIVER_WATER_INDEX);
    }

    #[test]
    fn unroutable_rivers_give_notes_and_the_cap_drops_headwaters() {
        let (width, height) = (40_usize, 20_usize);
        let mut kind = vec![0_u8; width * height];
        for y in 0..height {
            for x in 0..34 {
                kind[y * width + x] = LAND;
            }
        }
        let mut heights = vec![120.0_f32; width * height];
        let mut stream = river("stream:1", (2..17).map(|mx| 5 * 20 + mx).collect(), -1, -1, RiverJunctionKind::None, RiverMouthKind::Sea);
        stream.named = false;
        // A tributary of a river that is never routed (its parent index points past it).
        let orphan = river("orphan", vec![1, 2, 3, 4], 5, 3, RiverJunctionKind::Tributary, RiverMouthKind::River);
        let rivers = vec![stream, orphan];
        let result = rasterize_rivers(RiverRasterInput {
            rivers: &rivers,
            macro_width: 20,
            macro_height: 10,
            kind: &kind,
            width,
            height,
            heights: &mut heights,
            seed: 3.0,
            pixel_cap: Some(5),
        });
        assert!(result.rivers[1].pixels.is_empty());
        assert_eq!(result.notes[0].code, "MAP_RIVER_PIXEL_ROUTE_INCOMPLETE");
        assert_eq!(result.notes[0].message, "1 river(s) could not be routed to the end at full resolution: orphan");
        let density = result.notes.iter().find(|n| n.code == "MAP_RIVER_DENSITY").expect("cap note");
        assert_eq!(density.severity, RiverRasterSeverity::Info);
        assert_eq!(density.details.as_ref().unwrap()["dropped"], 1);
        assert!(result.rivers[0].pixels.is_empty());
        assert_eq!(result.pixels, 0);
        assert!(result.bitmap.iter().all(|&b| b == RIVER_LAND_INDEX || b == RIVER_WATER_INDEX));
    }
}
